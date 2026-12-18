// 最小 HTTP/1.1 客户端：http://（本地引擎）与 https://（第三方 API、或自己开了 TLS 的引擎）
// 两条出站路共用同一套手写报文：
//   - 不引入 reqwest/hyper，保持桩的依赖与体积可控
//   - 支持 chunked 与 EOF 两种结束方式；行读取适配 NDJSON(Ollama) 与 SSE(OpenAI)
//   - https 用 rustls + webpki 内置根证书，验链 + 验主机名，一条都不放宽，也没有「跳过校验」开关。
//     接第三方必须走 https：同一个 `Authorization: Bearer …`，明文发到 443 就等于把 key 送出去。
use anyhow::{anyhow, Context, Result};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use std::sync::{Arc, OnceLock};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use url::Url;

/// 明文 TCP 与 TCP+rustls 在这里抹平成同一对接口语：`Body` 里只放 reader、`Response` 里只放
/// writer，上层（engine/ollama/openai）不需要知道对面是不是 TLS。
type Reader = Box<dyn AsyncRead + Unpin + Send>;
type Writer = Box<dyn AsyncWrite + Unpin + Send>;

pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub body: Body,
    /// 写方向的所有权必须留在 Response 里：一旦被 drop，tokio 就关掉写方向（FIN），
    /// 服务端把它当成客户端断连并取消请求上下文 —— 流式响应会立刻中断。
    _writer: Writer,
}

#[derive(PartialEq)]
enum State {
    ChunkHeader,
    ChunkData,
    ChunkTrailer,
    Eof,
}

pub struct Body {
    reader: BufReader<Reader>,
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

/// `Host:` 头：端口正好是该协议默认端口时不带端口。
///
/// 写 `https://api.x/` 时发 `Host: api.x`，不是 `Host: api.x:443`：对面按 SNI + Host 做虚拟
/// 主机路由，多带一个默认端口就有被挑头的可能（本地引擎无所谓，第三方服务未必）。
fn host_header(host: &str, port: u16, tls: bool) -> String {
    let default = if tls { 443 } else { 80 };
    if port == default {
        host.to_string()
    } else {
        format!("{host}:{port}")
    }
}

/// 进程级 TLS 配置：根证书只装一次（OnceLock）。桩**没有连接复用** —— 每次请求都新建
/// 一条连接、重新握手；但根证书解析只在这一次做，不会每帧再解析一遍 webpki 那一百多条。
/// 真要省的是握手之外的固定开销，不是把信任库塞回每帧。
static TLS_CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();

/// 额外信任根（`ca_file`）：PEM bundle 的路径，启动时登记一次。
///
/// 为什么要有这一条（需求 9 的长期证书口径）：卫星的 19191 和桩自己机器上的引擎常常是
/// **自建 satnet CA / 内网 CA** 签的长期证书，不在 webpki 公共根里。只认公共根的话，
/// provider 要么去搞公网域名+公共 CA（多数没有），要么偷偷退回明文——两条都不是我们要的。
///
/// 语义是**追加**，不是替换，也不是放宽：
/// * 装完之后仍然完整验链、验主机名（`ServerName`）；
/// * 没有 `danger`/`accept_invalid`/跳过校验的任何开关；
/// * 解析不出来的证书**计入日志并继续**（坏的一行不该让整份 bundle 失效），
///   但「一条都没装进去」会被明确说出来——否则后面全是 UnknownIssuer，排查成本全在运维身上。
static EXTRA_CA: OnceLock<String> = OnceLock::new();

/// 启动时登记额外信任根文件。空串 = 不登记（行为与 0.1.10 一致：只认 webpki 内置根）。
pub fn register_extra_ca(path: &str) {
    if path.trim().is_empty() {
        return;
    }
    let _ = EXTRA_CA.set(path.trim().to_string());
}

/// 当前信任根的数量（诊断/自检用）。
pub fn trust_root_count() -> usize {
    build_roots().len()
}

/// 把一份 PEM bundle 里的证书装进 `roots`，返回 `(块总数, 装进来的条数)`。
///
/// 为什么单独拆出来：CA 轮换的运维口径是**同一份 `ca_file` 里先并列新旧两份 CA**
/// （桩只认一个路径，见 `config.rs`），这条口径以前只有文字、没有断言。这里把它
/// 变成可测的东西：多证书 bundle 必须**逐条**装入，一行坏数据不废掉整份 bundle，
/// 而「一条都没装进去」必须能被调用方看见（不能假装信任存在）。
///
/// rustls 没开 pem feature（桩的依赖面刻意保持小），PEM 用 localapi 那套自己切块。
fn load_extra_roots(roots: &mut RootCertStore, path: &str) -> Result<(usize, usize), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("读 {path} 失败：{e}"))?;
    let blocks = crate::localapi::pem_blocks(&text).map_err(|e| format!("解析 {path} 失败：{e}"))?;
    let mut valid = 0usize;
    for (label, der) in &blocks {
        if label != "CERTIFICATE" {
            continue;
        }
        if roots.add(CertificateDer::from(der.as_slice())).is_ok() {
            valid += 1;
        }
    }
    Ok((blocks.len(), valid))
}

fn build_roots() -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(path) = EXTRA_CA.get() {
        match load_extra_roots(&mut roots, path) {
            Ok((total, valid)) => {
                let base = webpki_roots::TLS_SERVER_ROOTS.len();
                eprintln!(
                    "[stubd] 额外信任根 {path}：{valid}/{total} 条装入（信任根合计 {} 条）",
                    base + valid
                );
            }
            Err(e) => eprintln!(
                "[stubd] 额外信任根**没装进去**：{e}\n  \
                 后面连卫星/引擎若报 UnknownIssuer 就是这里：ca_file 里要是 CA 证书本身（PEM），\n  \
                 不是叶子证书、也不是私钥；桩不接受私钥，也不会因此跳过校验。"
            ),
        }
    }
    roots
}

pub fn tls_config() -> Arc<ClientConfig> {
    if let Some(c) = TLS_CONFIG.get() {
        return c.clone();
    }
    // builder() 取进程级默认加密后端，没装上会 panic（0.1.0 的包连 wss 就是这么炸的）：先显式装一次。
    crate::tls::install_crypto_provider();
    let cfg = ClientConfig::builder()
        .with_root_certificates(build_roots())
        .with_no_client_auth();
    TLS_CONFIG.get_or_init(|| Arc::new(cfg)).clone()
}

/// 建到引擎的出站流。`tls = true` 时做完整握手：验链、验主机名，任何一步不过**都不回退明文**。
async fn connect(host: &str, port: u16, tls: bool, cfg: Arc<ClientConfig>) -> Result<(Reader, Writer)> {
    let sock = TcpStream::connect((host, port))
        .await
        .with_context(|| format!("连接 {host}:{port} 失败（对端没起、地址或端口写错、或中间设备拦了，都走到这句）"))?;
    sock.set_nodelay(true).ok();
    if !tls {
        let (r, w) = sock.into_split();
        return Ok((Box::new(r), Box::new(w)));
    }
    // SNI 与证书主机名核对都用这个名字；写成 IP 也能走（rustls 按证书里的 IP SAN 验）。
    let name = ServerName::try_from(host.to_string())
        .map_err(|_| anyhow!("engine base 的主机名没法用作 TLS 目标：{host}"))?;
    let stream = TlsConnector::from(cfg)
        .connect(name, sock)
        .await
        .map_err(|e| anyhow!("与 {host}:{port} 建立 TLS 失败：{e}\n  {}", tls_help(&e)))?;
    // TLS 流没有 into_split（加解密有状态），用 tokio::io::split 让读写共用同一个流对象。
    let (r, w) = tokio::io::split(stream);
    Ok((Box::new(r), Box::new(w)))
}

/// 握手失败时把出路写进错误，别让 provider 去猜。桩只认 webpki 内置根证书：不读系统信任库，
/// 也不提供任何「跳过校验」——那种开关一旦存在，总有一天会被写进别人的配置里。
pub fn tls_help(e: &std::io::Error) -> &'static str {
    let s = e.to_string();
    if s.contains("NotValidForName") {
        "证书里的名字与 engine base 的主机名不一致（换域名、走 CDN 时常见）：把 base 写成证书覆盖的那个名字"
    } else if s.contains("Expired") || s.contains("expired") {
        "引擎证书已过期：先续证书，桩这边不放宽校验"
    } else if s.contains("invalid peer certificate") || s.contains("UnknownIssuer") || s.contains("unknown issuer") {
        "证书链验不过：桩只认 webpki 内置根证书（不读系统信任库，也没有跳过校验的开关）。\n  \
         自签或内网 CA 签的证书认不出——要么给引擎配一张公网可信 CA 的证书，\n  \
         要么在引擎那台机器上放个明文反代做 TLS 终止，桩只连本机那一段"
    } else {
        "对端不像 TLS 服务（端口指到明文 HTTP 服务上了？），或握手被中间设备打断"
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
    request_with(method, base, path, body, api_key, tls_config()).await
}

/// 同一套报文，信任锚由调用方给。生产路径只有上面那一个调用点（webpki 内置根）；
/// 测试要拿自签证书跑完整握手，就自己造配置——不去改进程级的默认配置，
/// 否则「默认配置连不上自签证书」这条就测不到了。
async fn request_with(
    method: &str,
    base: &str,
    path: &str,
    body: Option<&str>,
    api_key: &str,
    cfg: Arc<ClientConfig>,
) -> Result<Response> {
    let u = Url::parse(base).with_context(|| format!("bad engine base {base:?}"))?;
    // http = 本地引擎；https = 第三方 API / 自己开了 TLS 的引擎。其它协议（ws://、socks5://…）
    // 在这里没有语义，直接拒——不然会被当 http 连上去，报出一条对不上号的错。
    let tls = match u.scheme() {
        "http" => false,
        "https" => true,
        other => {
            return Err(anyhow!(
                "引擎协议只认 http://（本地引擎）与 https://（第三方 API）：当前是 {other}://。\n  \
                 --api-key 只加出站 Authorization 头，不改变协议本身"
            ))
        }
    };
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
    let port = u.port_or_known_default().unwrap_or(if tls { 443 } else { 80 });
    let base_path = u.path().trim_end_matches('/').to_string();
    let req_path = format!("{base_path}{path}");

    let (reader, mut writer) = connect(host.as_str(), port, tls, cfg).await?;

    let payload = body.unwrap_or("");
    let mut head = format!(
        "{method} {req_path} HTTP/1.1\r\nHost: {}\r\nAccept: */*\r\nConnection: close\r\n",
        host_header(&host, port, tls)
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

    // ---- https 引擎：接第三方 API 走的就是这条路 ---------------------------------------
    //
    // 第三方的 key 跟本地引擎的 key 用的是同一个 `Authorization` 头，所以 https 必须是真 TLS：
    // 握手不成只能报错，绝不能退回明文。下面四条分别钉住：Host 头只省默认端口、
    // 协议白名单、对面是明文服务时发出去的是 ClientHello 而不是 GET、
    // 以及一次完整的 TLS 往返（验链 + 验主机名，且 key 确实在密文里）。
    // 证书是 tests/fixtures/ 里那张自签的（SAN=localhost，见该目录 README）。
    use rustls::pki_types::pem::PemObject;
    const TEST_ENGINE_CERT_PEM: &str = include_str!("../tests/fixtures/engine-localhost.crt");
    const TEST_ENGINE_KEY_PEM: &str = include_str!("../tests/fixtures/engine-localhost.key");

    /// 只信这张自签证书的客户端配置：**只换信任锚**，验链与验主机名照常。
    fn client_config_trusting(cert_pem: &str) -> Arc<ClientConfig> {
        let mut roots = RootCertStore::empty();
        let der = rustls::pki_types::CertificateDer::pem_slice_iter(cert_pem.as_bytes())
            .next()
            .expect("测试证书 PEM 里没找到证书")
            .expect("测试证书 PEM 解析失败");
        roots.add(der).expect("测试证书加不进信任库");
        Arc::new(
            ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    }

    /// 起一个真 TLS 引擎：自签证书、回一条 /v1/models，返回监听地址与服务端抓到的请求原文。
    async fn spawn_tls_engine() -> (std::net::SocketAddr, tokio::task::JoinHandle<String>) {
        crate::tls::install_crypto_provider();
        let certs: Vec<rustls::pki_types::CertificateDer<'static>> =
            rustls::pki_types::CertificateDer::pem_slice_iter(TEST_ENGINE_CERT_PEM.as_bytes())
                .map(|c| c.expect("测试证书 PEM"))
                .collect();
        let key = rustls::pki_types::PrivateKeyDer::pem_slice_iter(TEST_ENGINE_KEY_PEM.as_bytes())
            .next()
            .expect("测试私钥 PEM 里没找到私钥")
            .expect("测试私钥 PEM 解析失败");
        let server_cfg = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .expect("TLS 服务端配置");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));
        let handle = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.expect("accept");
            // 对面不信任这张证书时，握手断在这里 —— 服务端一个字都读不到，也就没有明文可回。
            let mut tls = match acceptor.accept(sock).await {
                Ok(t) => t,
                Err(_) => return String::new(),
            };
            let mut buf = vec![0u8; 8192];
            let n = tokio::io::AsyncReadExt::read(&mut tls, &mut buf)
                .await
                .unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = "{\"models\":[\"tls-only\"]}";
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            tokio::io::AsyncWriteExt::write_all(&mut tls, head.as_bytes())
                .await
                .expect("写响应头");
            tokio::io::AsyncWriteExt::write_all(&mut tls, body.as_bytes())
                .await
                .expect("写响应体");
            // 主动 shutdown（发 close_notify）：桩这边才看得到干净的 EOF，而不是「连接被硬切」。
            let _ = tokio::io::AsyncWriteExt::shutdown(&mut tls).await;
            req
        });
        (addr, handle)
    }

    #[test]
    fn host_header_only_drops_the_default_port() {
        assert_eq!(host_header("api.x", 443, true), "api.x");
        assert_eq!(host_header("api.x", 8443, true), "api.x:8443");
        assert_eq!(host_header("127.0.0.1", 80, false), "127.0.0.1");
        assert_eq!(host_header("127.0.0.1", 11434, false), "127.0.0.1:11434");
    }

    #[tokio::test]
    async fn schemes_other_than_http_and_https_are_refused_before_connecting() {
        // ws:// / socks5:// 在这里没有语义：当 http 连出去只会报出一条对不上号的错。
        for base in ["ws://127.0.0.1:11434", "socks5://127.0.0.1:1080"] {
            match get(base, "/v1/models", "").await {
                Ok(_) => panic!("{base} 不该被当成 http 连出去"),
                Err(e) => assert!(
                    e.to_string().contains("只认 http://"),
                    "{base} 的报错没说要什么：{e}"
                ),
            }
        }
    }

    #[tokio::test]
    async fn https_against_a_plain_engine_sends_hello_not_a_plaintext_get() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = vec![0u8; 4096];
            let n = tokio::io::AsyncReadExt::read(&mut sock, &mut buf)
                .await
                .unwrap_or(0);
            // 像明文 HTTP 服务那样回一句：桩应当当成握手失败，而不是把这句当响应解析。
            let _ = tokio::io::AsyncWriteExt::write_all(
                &mut sock,
                b"HTTP/1.1 400 Bad Request\r\n\r\n",
            )
            .await;
            buf[..n].to_vec()
        });
        let base = format!("https://localhost:{}", addr.port());
        let err = match get(&base, "/v1/models", "sk-x").await {
            Ok(_) => panic!("对面不是 TLS 服务，必须失败"),
            Err(e) => e,
        };
        let hello = server.await.expect("假引擎任务");
        assert_eq!(
            hello.first(),
            Some(&0x16),
            "出站第一个字节不是 TLS 记录（0x16）：{}",
            String::from_utf8_lossy(&hello)
        );
        assert!(
            !hello.starts_with(b"GET "),
            "https 出站里出现了明文请求：{}",
            String::from_utf8_lossy(&hello)
        );
        assert!(
            hello.windows(9).any(|w| w == b"localhost"),
            "ClientHello 里没带 SNI=localhost，虚拟主机路由会挑错站点"
        );
        let msg = err.to_string();
        assert!(msg.contains("建立 TLS 失败"), "没说清是 TLS 的事：{msg}");
        assert!(msg.contains("不像 TLS 服务"), "没给出路：{msg}");
    }

    #[tokio::test]
    async fn builtin_roots_reject_a_self_signed_engine_cert() {
        // 默认信任锚（webpki 内置根）连自签 TLS 引擎必须失败——这条钉的是「桩没有偷偷放宽校验」，
        // 也是给运维的那条错：报错里必须写清自签证书该怎么办。
        let (addr, _server) = spawn_tls_engine().await;
        let base = format!("https://localhost:{}", addr.port());
        let msg = match get(&base, "/v1/models", "sk-x").await {
            Ok(_) => panic!("自签证书不该被默认信任锚接受"),
            Err(e) => e.to_string(),
        };
        assert!(msg.contains("证书链验不过"), "报错没点到证书链：{msg}");
        assert!(msg.contains("反代") || msg.contains("公网可信 CA"), "没给出路：{msg}");
    }

    #[tokio::test]
    async fn https_round_trip_keeps_verification_and_sends_the_key() {
        let (addr, server) = spawn_tls_engine().await;
        let base = format!("https://localhost:{}", addr.port());
        // 信任锚换成那张自签证书，其它一切照常：验链、验主机名、TLS 里跑请求。
        let cfg = client_config_trusting(TEST_ENGINE_CERT_PEM);
        let mut resp = match request_with("GET", &base, "/v1/models", None, "sk-tls", cfg).await {
            Ok(r) => r,
            Err(e) => panic!("完整 TLS 往返应成功：{e}"),
        };
        assert_eq!(resp.status, 200);
        let body = resp.body.read_all_text().await.expect("响应体");
        assert!(body.contains("tls-only"), "响应体不对：{body}");
        let req = server.await.expect("TLS 引擎任务");
        assert!(req.contains("GET /v1/models"), "请求行不对：{req}");
        assert!(
            req.contains("Authorization: Bearer sk-tls"),
            "key 没在 TLS 里发出去：{req}"
        );
        // 端口是随机高位端口，Host 必须带上它；换成 443 那种默认端口就不该带（见上面纯函数用例）。
        assert!(
            req.contains(&format!("Host: localhost:{}\r\n", addr.port())),
            "Host 头不对：{req}"
        );
    }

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

    // ---- 追加信任根（需求 8/9：长期证书、CA 轮换）------------------------------------
    //
    // CA 轮换的口径是「同一份 ca_file 里先并列新旧两份 CA，再换叶子，最后停旧 CA」。
    // 桩只接一个 `ca_file` 路径，所以这条口径完全押在 bundle 的多证书语义上 —— 以前
    // 只有文档，没有断言。下面两条把这条门槛钉住：多 CA 必须逐条装入；只递了私钥这类
    // **进不了根**的东西时必须报「0 条」，让运维看见「信任其实没装上」，而不是连上去
    // 抓一条 UnknownIssuer 再回头猜。
    fn fixture(name: &str) -> String {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
    }

    fn temp_bundle(tag: &str, content: &str) -> String {
        let p = std::env::temp_dir().join(format!(
            "stubd-ca-bundle-{}-{}-{}.pem",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::write(&p, content).expect("write bundle");
        p.display().to_string()
    }

    #[test]
    fn ca_bundle_with_two_roots_installs_both() {
        // 新旧两份 CA 并列：这就是 CA 轮换窗口里那份 ca_file。
        let bundle = temp_bundle(
            "two",
            &format!(
                "{}{}",
                fixture("extra-ca-test.crt"),
                fixture("engine-localhost.crt")
            ),
        );
        let mut roots = RootCertStore::empty();
        let (total, valid) = load_extra_roots(&mut roots, &bundle).expect("bundle 应当可解析");
        let _ = std::fs::remove_file(&bundle);
        assert_eq!(total, 2, "两份证书就该切出两块：{total}");
        assert_eq!(valid, 2, "两份都得装进信任根：{valid}/{total}");
        assert_eq!(roots.len(), 2, "RootCertStore 里必须是两条独立信任根");
    }

    #[test]
    fn ca_bundle_that_holds_no_ca_is_reported_as_zero() {
        // 误把私钥当 ca_file：块切得出来，但一条都进不了信任根 —— 必须能被看见。
        let bundle = temp_bundle("keyonly", &fixture("engine-localhost.key"));
        let mut roots = RootCertStore::empty();
        let (total, valid) = load_extra_roots(&mut roots, &bundle).expect("bundle 应当可解析");
        let _ = std::fs::remove_file(&bundle);
        assert!(total >= 1, "至少切出一块：{total}");
        assert_eq!(valid, 0, "私钥不是 CA，绝不能算装好信任根");
        assert_eq!(roots.len(), 0, "信任根为空时必须为空，不能假装有");

        // 读不到文件同样不能吞：调用方拿 Err 打「没装进去」那段日志。
        let mut r2 = RootCertStore::empty();
        assert!(load_extra_roots(&mut r2, "/nonexistent/satnet-ca-bundle.pem").is_err());
    }
}
