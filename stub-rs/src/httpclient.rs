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

pub async fn get(base: &str, path: &str) -> Result<Response> {
    request("GET", base, path, None).await
}

pub async fn post_json(base: &str, path: &str, body: &str) -> Result<Response> {
    request("POST", base, path, Some(body)).await
}

async fn request(method: &str, base: &str, path: &str, body: Option<&str>) -> Result<Response> {
    let u = Url::parse(base).with_context(|| format!("bad engine base {base:?}"))?;
    if u.scheme() != "http" {
        return Err(anyhow!(
            "本地引擎只支持 http://（当前 {}）；TLS 请在引擎侧处理或等 M1",
            u.scheme()
        ));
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
