// 最小 HTTP/1.1 客户端（仅 http://，面向本地引擎）：
//   - 不引入 reqwest/hyper，保持桩的依赖与体积可控
//   - 支持 chunked 与 EOF 两种结束方式；行读取适配 NDJSON(Ollama) 与 SSE(OpenAI)
// 说明：M0 的本地引擎都是 loopback/http；若引擎启用 TLS，请在引擎侧放本地反代，
//       或等 M1 把这段换成 rustls 版本。
use anyhow::{anyhow, Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use url::Url;

pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub body: Body,
    /// 必须持有写半端：一旦 OwnedWriteHalf 被 drop，tokio 会关闭写方向（FIN），
    /// 服务端会把它当成客户端断连并取消请求上下文 —— 流式响应会立刻中断。
    _writer: tokio::net::tcp::OwnedWriteHalf,
}

#[derive(PartialEq)]
enum State {
    ChunkHeader,
    ChunkData,
    ChunkTrailer,
    Eof,
}

pub struct Body {
    reader: BufReader<tokio::net::tcp::OwnedReadHalf>,
    chunked: bool,
    state: State,
    want: usize,
    pending: Vec<u8>,
    pos: usize,
}

impl Body {
    /// 非流式响应整体读取（JSON API 用）。
    pub async fn read_all_text(&mut self) -> Result<String> {
        let mut acc: Vec<String> = Vec::new();
        while let Some(line) = self.read_line().await? {
            acc.push(line);
        }
        Ok(acc.join("\n"))
    }

    /// 真正的行读取：把 pending 里的字节攒成一行再返回。
    pub async fn read_line(&mut self) -> Result<Option<String>> {
        if !self.chunked {
            loop {
                let mut s = String::new();
                let n = self.reader.read_line(&mut s).await?;
                if n == 0 {
                    return Ok(None);
                }
                let t = s.trim_end_matches(['\r', '\n']);
                if !t.is_empty() {
                    return Ok(Some(t.to_string()));
                }
            }
        }
        let mut out: Vec<u8> = Vec::new();
        loop {
            if self.pos >= self.pending.len() {
                self.pending.clear();
                self.pos = 0;
                if !self.fill_chunk().await? {
                    if out.is_empty() {
                        return Ok(None);
                    }
                    return Ok(Some(String::from_utf8_lossy(&out).into_owned()));
                }
            }
            while self.pos < self.pending.len() {
                let b = self.pending[self.pos];
                self.pos += 1;
                if b == b'\n' {
                    if out.is_empty() {
                        // 空行：SSE 的事件分隔，调用方会跳过；NDJSON 不会出现
                        return Ok(Some(String::new()));
                    }
                    return Ok(Some(String::from_utf8_lossy(&out).into_owned()));
                }
                if b != b'\r' {
                    out.push(b);
                }
            }
        }
    }

    /// 填充一个 chunk；false = 流结束。
    async fn fill_chunk(&mut self) -> Result<bool> {
        loop {
            match self.state {
                State::Eof => return Ok(false),
                State::ChunkHeader => {
                    let mut s = String::new();
                    let n = self.reader.read_line(&mut s).await?;
                    if n == 0 {
                        self.state = State::Eof;
                        continue;
                    }
                    let t = s.trim();
                    if t.is_empty() {
                        continue;
                    }
                    match usize::from_str_radix(t, 16) {
                        Ok(0) => self.state = State::Eof,
                        Ok(sz) => {
                            self.want = sz;
                            self.state = State::ChunkData;
                        }
                        Err(e) => return Err(anyhow!("bad chunk size {t:?}: {e}")),
                    }
                }
                State::ChunkData => {
                    let mut buf = vec![0u8; self.want];
                    self.reader.read_exact(&mut buf).await?;
                    self.pending = buf;
                    self.pos = 0;
                    self.state = State::ChunkTrailer;
                    return Ok(true);
                }
                State::ChunkTrailer => {
                    let mut crlf = [0u8; 2];
                    if self.reader.read_exact(&mut crlf).await.is_err() {
                        self.state = State::Eof;
                        continue;
                    }
                    self.state = State::ChunkHeader;
                }
            }
        }
    }
}

/// 最后一个参数是引擎的 api-key（空 = 不带 `Authorization`）。
///
/// 为什么密钥在桩这边、而不是中心把 key 发过来：隧道那一跳的鉴权用的是 link_secret，
/// 中心 `satnet.passthroughHeaders` 的白名单里根本没有 Authorization（有意不透传，避免
/// 消费端凭证跑到 provider 机器上）。所以引擎密钥只能由 provider 自己在桩上配，
/// 并且只出现在「桩 → 引擎」这一跳上。
pub async fn get(base: &str, path: &str, api_key: &str) -> Result<Response> {
    request("GET", base, path, None, api_key).await
}

pub async fn post_json(base: &str, path: &str, body: &str, api_key: &str) -> Result<Response> {
    request("POST", base, path, Some(body), api_key).await
}

async fn request(
    method: &str,
    base: &str,
    path: &str,
    body: Option<&str>,
    api_key: &str,
) -> Result<Response> {
    let u = Url::parse(base).with_context(|| format!("bad engine base {base:?}"))?;
    if u.scheme() != "http" {
        return Err(anyhow!(
            "引擎地址只支持 http://（当前 {}）：引擎开了 TLS 就在本机放个明文反代指过去，\n  \
             或者等把这段换成 rustls 版本；--api-key 只影响出站头，不改变这一点",
            u.scheme()
        ));
    }
    // 密钥会被拼进 HTTP 请求头，CRLF 就是「请求头注入」：宁可直接拒了，也不让一行
    // 多余的头 / 一个伪造的请求体从配置里溜出去（配置来自文件、env 或命令行）。
    if api_key
        .chars()
        .any(|c| matches!(c, '\r' | '\n' | '\0'))
    {
        return Err(anyhow!("api-key 含 CR/LF/NUL，拒绝发给引擎（会被当成 HTTP 头分隔符）"));
    }
    let host = u
        .host_str()
        .ok_or_else(|| anyhow!("engine base 缺少 host: {base}"))?
        .to_string();
    let port = u.port_or_known_default().unwrap_or(80);
    let base_path = u.path().trim_end_matches('/').to_string();
    let req_path = format!("{base_path}{path}");

    let stream = TcpStream::connect((host.as_str(), port))
        .await
        .with_context(|| format!("连接 {host}:{port} 失败（本地引擎是否已启动？）"))?;
    stream.set_nodelay(true).ok();
    let (reader, mut writer) = stream.into_split();

    let payload = body.unwrap_or("");
    let mut head = format!(
        "{method} {req_path} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: */*\r\nConnection: close\r\n"
    );
    // provider 自己配的引擎密钥（--api-key / STUB_API_KEY / 配置文件 api_key）。
    // 只加在出站请求上：中心送进来的帧里没有也不该有引擎密钥（见上面的注释）。
    if !api_key.is_empty() {
        head.push_str(&format!("Authorization: Bearer {api_key}\r\n"));
    }
    if body.is_some() {
        head.push_str("Content-Type: application/json\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    head.push_str("\r\n");

    writer.write_all(head.as_bytes()).await?;
    if !payload.is_empty() {
        writer.write_all(payload.as_bytes()).await?;
    }
    writer.flush().await?;

    let mut reader = BufReader::new(reader);
    let mut status_line = String::new();
    if reader.read_line(&mut status_line).await? == 0 {
        return Err(anyhow!("引擎无响应"));
    }
    let mut parts = status_line.trim_end().splitn(3, ' ');
    let _ver = parts.next().unwrap_or("");
    let status: u16 = parts
        .next()
        .unwrap_or("0")
        .parse()
        .with_context(|| format!("非法状态行 {status_line:?}"))?;

    let mut chunked = false;
    let mut content_type = String::from("application/json");
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            break;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let v = v.trim().to_string();
            if kl == "transfer-encoding" && v.contains("chunked") {
                chunked = true;
            } else if kl == "content-type" {
                content_type = v;
            }
        }
    }

    Ok(Response {
        status,
        content_type,
        body: Body {
            reader,
            chunked,
            state: State::ChunkHeader,
            want: 0,
            pending: Vec::new(),
            pos: 0,
        },
        _writer: writer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 起一个只回 200 的假引擎，把桩真正发出去的请求头原样抓回来。
    /// 「密钥有没有真的加上」只能这么验，读代码看不出来。
    async fn capture_request(path: &str, api_key: &str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = vec![0u8; 8192];
            let n = tokio::io::AsyncReadExt::read(&mut sock, &mut buf)
                .await
                .unwrap_or(0);
            let _ = tokio::io::AsyncWriteExt::write_all(
                &mut sock,
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
            )
            .await;
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let base = format!("http://{addr}");
        let mut resp = get(&base, path, api_key).await.expect("request");
        let _ = resp.body.read_all_text().await;
        drop(resp);
        server.await.expect("fake engine task")
    }

    #[tokio::test]
    async fn engine_api_key_leaves_as_bearer_header() {
        let raw = capture_request("/v1/models", "sk-abc123").await;
        assert!(
            raw.contains("Authorization: Bearer sk-abc123\r\n"),
            "出站请求里没有 Bearer 头：{raw}"
        );
    }

    #[tokio::test]
    async fn empty_api_key_sends_no_authorization_at_all() {
        // 不配密钥时必须一条 Authorization 都不带：有些引擎（老版 llama-server）
        // 见到空的/陌生的 Authorization 会直接 401。
        let raw = capture_request("/v1/models", "").await;
        assert!(
            !raw.to_ascii_lowercase().contains("authorization"),
            "没配密钥却发了鉴权头：{raw}"
        );
    }

    #[tokio::test]
    async fn crlf_in_key_is_refused_instead_of_becoming_a_header() {
        match get("http://127.0.0.1:1", "/x", "k\r\nX-Injected: 1").await {
            Ok(_) => panic!("带 CRLF 的密钥必须被拒，而不是当成额外的头发出去"),
            Err(e) => assert!(e.to_string().contains("CR/LF/NUL"), "报错内容不对：{e}"),
        }
    }
}
