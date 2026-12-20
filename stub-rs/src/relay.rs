// 消费侧中继：本机入口收到单子后，**作为客户端**连卫星的 `19191` `/v1/*`。
//
// 与隧道那条路的方向正好相反：
//   隧道：卫星 → 桩（供给侧。卫星挑中这台机器，把单子推进来，桩跑本地引擎）
//   中继：桩 → 卫星（消费侧。本机应用要买算力，桩替它去卫星下单，单子在哪台机器上跑由卫星决定）
//
// # 出示的是「记录在中心的那张 apikey」
// 消费凭据不是桩自己造的东西，而是中心签发的 `satcred/1` 快照里那张 apikey —— 也就是
// 用户在中心令牌页上已有的那张 key（`SatCredentialGrant.token_id` 指的就是它）。卫星拿到的
// 只是 **SHA-256 摘要**（中心不发明文，卫星不存明文），所以桩必须把明文 key 原样带上：
// `Authorization: Bearer <中心 apikey>`。三张 key 各有各的位置，混了就当场失效：
//   * `link_secret`   —— 供给侧隧道鉴权（`/satnet/tunnel` 的 Bearer）
//   * 引擎 api-key    —— 桩→本地引擎那一段（`STUB_API_KEY` / `[[engines]].api_key_env`）
//   * 中心 apikey     —— 消费侧这一段（`relay_token_env`，默认 `SATNET_API_KEY`）
//
// 明文 key 只从**环境变量**读，不落配置文件：配置文件会被面板读、会被导出、会进备份。
// 同理它绝不写日志、不进 `--print-paths`、不进 hello 帧。
//
// # 为什么中继**不领本地引擎的并发闸**
// 这一单在别的机器上跑。若中继也去 `enginepool` 领一格，「只想买算力、不供货」的机器
// 就必须留一个空闲引擎才能下单 —— 那是把消费入口绑在供应能力上。反过来，如果卫星把这一单
// 又派回本机隧道，那条路径自己会领闸（`Sessions::run`），两处不会重复计数。
//
// # 信任路径复用隧道那一条
// 中继连的还是卫星 `19191`：内嵌平台 CA + 目录里的 `spki_sha256` pin。有 pin 就用 pinned
// 配置，构不出来就报错，**不降级成只验链**（`httpclient::tls_config_pinned` 的约定）。
// 明文 `http://` 只允许回环（本机联调用），公网地址一律拒 —— 同一张 Bearer 发明文到公网
// 就等于把用户的钱包钥匙寄出去。
//
// # 状态码不是装饰
// 401/403/400/413/422 不回退本地引擎（回退会把「你没被授权」洗成「本机跑通了」，是最难查
// 的一类故障）；404/408/429/5xx 才允许退回本机引擎，且回退结果与失败原因都会在诊断里留痕。
use crate::config::Config;
use crate::frames::*;
use crate::httpclient;
use anyhow::{anyhow, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;

/// 一次转发要带给卫星的东西（借用，避免 exchange 的签名长到没人愿意读）。
struct Job<'a> {
    method: &'a str,
    path: &'a str,
    body: &'a [u8],
    extra: &'a BTreeMap<String, String>,
    sid: &'a str,
}

/// 状态行/响应头读取上限。卫星的响应头正常不超过 1KB，给 64KB 是留给调试代理。
const MAX_RESP_HEAD_BYTES: usize = 64 * 1024;
/// 一次 body 读取的切片大小：够 SSE 一行，也不至于把内存吃成一个整包。
const READ_SLICE: usize = 8 * 1024;
const DEFAULT_RELAY_TIMEOUT_MS: u64 = 300_000;

/// 一个可拨的卫星消费入口。`endpoint` 里的 `https://` 与 `wss://` 到这里都归成
/// 「同一个 host:port、必须 TLS」—— 卫星的 19191 是一个端口两套表面。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub sat_id: String,
    pub host: String,
    pub port: u16,
    pub tls: bool,
    /// 目录给的叶子 SPKI pin（`base64(SHA-256(SPKI DER))`）。有就必须匹配，构不出 pinned
    /// 配置就直接失败，不退回「只验链」。
    pub pin: Option<String>,
}

impl Target {
    /// 目录条目 → 消费入口。目录那边已经保证方案是 https/wss（`satdir::dialable`）。
    pub fn from_endpoint(sat_id: &str, endpoint: &str, pin: Option<String>) -> Option<Target> {
        let rest = endpoint
            .strip_prefix("https://")
            .or_else(|| endpoint.strip_prefix("wss://"))?;
        // 目录里给的是**带路径的**接入点（`wss://host:19191/satnet/tunnel`）：消费侧要的是
        // 同一个 host:port，路径是隧道那一条的。不先切掉路径，`split_host_port` 的
        // rsplit_once(':') 会把 `/tunnel` 当成端口段，于是永远拨不出去。
        let rest = rest.split('/').next().unwrap_or("").trim_end_matches('/');
        let (host, port) = crate::config::split_host_port(rest)?;
        Some(Target {
            sat_id: sat_id.to_string(),
            host,
            port,
            tls: true,
            pin,
        })
    }

    /// 配置里手写的 `relay = "https://host:19191"`。明文只允许回环（本机联调）。
    pub fn parse_fixed(spec: &str) -> Result<Target> {
        let s = spec.trim();
        let (rest, tls) = if let Some(r) = s.strip_prefix("https://") {
            (r, true)
        } else if let Some(r) = s.strip_prefix("http://") {
            (r, false)
        } else if let Some(r) = s.strip_prefix("wss://") {
            (r, true)
        } else {
            return Err(anyhow!(
                "relay = {s:?} 既不是 off/auto/<sat_id>，也不是 https://host:port"
            ));
        };
        let rest = rest.split('/').next().unwrap_or("").trim_end_matches('/');
        let (host, port) = crate::config::split_host_port(rest).ok_or_else(|| {
            anyhow!("relay = {s:?} 缺端口：写成 https://host:19191（默认端口就是 19191）")
        })?;
        if !tls && !crate::config::host_is_loopback(&host) {
            return Err(anyhow!(
                "relay = {s:?} 是明文 http 且指向非回环地址 {host}：同一张 Bearer 发明文到公网 \
                 = 把用户的 key 寄出去。要连卫星就写 https://"
            ));
        }
        Ok(Target {
            sat_id: "fixed".to_string(),
            host,
            port,
            tls,
            pin: None,
        })
    }

    fn host_header(&self) -> String {
        if (self.tls && self.port == 443) || (!self.tls && self.port == 80) {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// 给人看的一行（不含凭据）。
    pub fn label(&self) -> String {
        format!(
            "{} {}{}{}",
            self.sat_id,
            if self.tls { "https://" } else { "http://" },
            self.host_header(),
            if self.pin.is_some() { " +pin" } else { "" }
        )
    }
}

/// 只放行 OpenAI/Ollama 的推理与目录路径。
///
/// 为什么要白名单而不是「原样转发」：桩手里有用户的中心 apikey，通配转发等于让本机任意
/// 进程借这张 key 去敲卫星上的任何路由（含管理面的 URL —— 那些路由不认这张 key，但故障
/// 现场谁都不知道是桩帮忙打出来的）。白名单同时把「中继能干什么」写死在一处。
pub fn path_allowed(method: &str, path: &str) -> bool {
    let p = match path.split_once('?') {
        Some((p, _)) => p,
        None => path,
    };
    match method {
        "GET" => p == "/v1/models" || p == "/api/tags",
        "POST" => {
            p == "/v1/chat/completions"
                || p == "/v1/completions"
                || p == "/v1/embeddings"
                || p == "/v1/responses"
                || p == "/api/chat"
                || p == "/api/generate"
                || p == "/api/embed"
                || p == "/api/show"
        }
        _ => false,
    }
}

/// 哪些卫星应答允许「退回本机引擎」。
///
/// 反过来说清楚哪些不回退：401/403 是「这张 key 在这台卫星上不被接受」，400/413/422 是
/// 「请求本身不对」。这些情况本机跑通只会让调用方以为平台一切正常，而实际上没人收到钱。
pub fn retry_local(status: u16) -> bool {
    matches!(status, 404 | 408 | 429 | 500 | 502 | 503 | 504)
}

/// 拼给卫星的请求报文（不含 TLS，纯函数便于测）。
///
/// `extra` 只带白名单进来的头；**调用方自己的 Authorization 一定不在这里** —— 本机入口的
/// 令牌是「谁能用这台桩」，卫星要的是「这张 apikey 是谁」，两者不是一回事。
pub fn build_request(
    method: &str,
    path: &str,
    t: &Target,
    body: &[u8],
    token: &str,
    extra: &BTreeMap<String, String>,
    version: &str,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 256);
    out.extend_from_slice(format!("{method} {path} HTTP/1.1\r\n").as_bytes());
    out.extend_from_slice(format!("host: {}\r\n", t.host_header()).as_bytes());
    out.extend_from_slice(format!("user-agent: stubd/{version}\r\n").as_bytes());
    if !token.is_empty() {
        out.extend_from_slice(format!("authorization: Bearer {token}\r\n").as_bytes());
    }
    if method == "POST" {
        out.extend_from_slice(b"content-type: application/json\r\n");
        out.extend_from_slice(format!("content-length: {}\r\n", body.len()).as_bytes());
    }
    for (k, v) in extra {
        let kl = k.to_ascii_lowercase();
        if kl == "x-satnet-timeout-ms" || kl == "accept" {
            out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
        }
    }
    // 一单一条连接：不做 keep-alive，就不需要连接复用状态机，也不需要处理「响应没读干净
    // 就复用」这一整类脏数据。卫星侧按 connection: close 收尾即可。
    out.extend_from_slice(b"connection: close\r\n\r\n");
    out.extend_from_slice(body);
    out
}

/// 响应体的结束方式。卫星/代理可能三种都给：chunked（流式最常见）、content-length、
/// 或者干脆靠关连接收尾。
enum Framing {
    Chunked,
    Length(u64),
    Eof,
}

async fn read_head<R>(r: &mut BufReader<R>) -> Result<(u16, String, Framing)>
where
    R: AsyncRead + Unpin,
{
    let mut line = String::new();
    let n = r.read_line(&mut line).await?;
    if n == 0 {
        return Err(anyhow!("对端在状态行之前就把连接关了"));
    }
    let parts: Vec<&str> = line.trim_end().splitn(3, ' ').collect();
    if parts.len() < 2 || !parts[0].starts_with("HTTP/") {
        return Err(anyhow!("状态行不像 HTTP 响应：{line:?}"));
    }
    let status: u16 = parts[1]
        .parse()
        .map_err(|_| anyhow!("状态行里的状态码读不出：{line:?}"))?;
    let mut content_type = "application/octet-stream".to_string();
    let mut framing = Framing::Eof;
    let mut length: Option<u64> = None;
    let mut chunked = false;
    let mut spent = line.len();
    loop {
        let mut h = String::new();
        let n = r.read_line(&mut h).await?;
        if n == 0 {
            break;
        }
        spent += n;
        if spent > MAX_RESP_HEAD_BYTES {
            return Err(anyhow!("响应头超过 {MAX_RESP_HEAD_BYTES} 字节，按故障处理"));
        }
        let t = h.trim_end();
        if t.is_empty() {
            break;
        }
        if let Some((k, v)) = t.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let v = v.trim();
            match kl.as_str() {
                "content-type" => content_type = v.to_string(),
                "transfer-encoding" => {
                    if v.to_ascii_lowercase().contains("chunked") {
                        chunked = true;
                    }
                }
                "content-length" => length = v.parse().ok(),
                _ => {}
            }
        }
    }
    if chunked {
        framing = Framing::Chunked;
    } else if let Some(n) = length {
        framing = Framing::Length(n);
    }
    Ok((status, content_type, framing))
}

async fn pump_body<R, F>(r: &mut BufReader<R>, framing: Framing, mut on_chunk: F) -> Result<()>
where
    R: AsyncRead + Unpin,
    F: FnMut(&[u8]),
{
    let mut buf = vec![0u8; READ_SLICE];
    match framing {
        Framing::Length(n) => {
            let mut left = n;
            while left > 0 {
                let want = std::cmp::min(left as usize, READ_SLICE);
                let got = r.read(&mut buf[..want]).await?;
                if got == 0 {
                    return Err(anyhow!(
                        "响应体比 content-length 短：承诺 {n} 字节，读到 {} 字节就断了",
                        n - left
                    ));
                }
                on_chunk(&buf[..got]);
                left -= got as u64;
            }
        }
        Framing::Chunked => loop {
            let mut line = String::new();
            let n = r.read_line(&mut line).await?;
            if n == 0 {
                return Err(anyhow!("chunked 响应在半途断流"));
            }
            let size_str = line
                .trim_end()
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            let size = usize::from_str_radix(&size_str, 16)
                .map_err(|_| anyhow!("chunked 长度行不是十六进制：{line:?}"))?;
            if size == 0 {
                // 尾随的 trailer 头读到空行为止（现在没有 trailer，但不该被当成 body）。
                loop {
                    let mut t = String::new();
                    if r.read_line(&mut t).await? == 0 || t.trim_end().is_empty() {
                        break;
                    }
                }
                return Ok(());
            }
            let mut done = 0usize;
            while done < size {
                let want = std::cmp::min(size - done, READ_SLICE);
                let got = r.read(&mut buf[..want]).await?;
                if got == 0 {
                    return Err(anyhow!(
                        "chunked 块没读满：声明 {size} 字节，读到 {done} 字节就断了"
                    ));
                }
                on_chunk(&buf[..got]);
                done += got;
            }
            // 每个块后面是 CRLF。
            let mut crlf = [0u8; 2];
            r.read_exact(&mut crlf).await.ok();
        },
        Framing::Eof => loop {
            let got = r.read(&mut buf[..]).await?;
            if got == 0 {
                return Ok(());
            }
            on_chunk(&buf[..got]);
        },
    }
    Ok(())
}

/// 卫星给 4xx/5xx 时，把「下一步做什么」写进桩的回话里。
///
/// 这一段是消费路径上最容易白跑的地方：401 的成因有四五种（开关没开、没授予这台卫星、
/// 额度用尽、快照还没下发到这台卫星），而卫星回给桩的只有状态码和一行短语。
fn status_hint(status: u16, phrase: &str) -> String {
    match status {
        401 => format!(
            "卫星不认这张消费凭据（401）。逐项核对：\n  \
             ① 中心开关 satnet.credentials_enabled 要为真（默认是 false，刻意默认关）\n  \
             ② 这张 apikey 要**授予这台卫星**：中心 POST /api/satnet/admin/credentials\n     \
             {{\"sat_id\":\"<sat_id>\",\"token_id\":<这张 key 的 id>,\"quota_micro\":<微额度>,\"expires_at\":<unix 秒>}}\n  \
             ③ 中心签的凭据快照（satcred/1）要真的下发到这台卫星：卫星 /healthz 看凭据快照的 epoch\n  \
             ④ 卫星侧 [credentials] 要认中心的签名公钥（默认复用 [directory].trust_keys）\n  \
             另注：这里填的必须是**中心的 apikey**，不是 link_secret、也不是引擎 key（{phrase}）"
        ),
        403 => format!(
            "卫星认了这张 key 但拒绝这次调用（403）：多半是这台卫星给它的额度/模型范围不够，\n  \
             或快照已过到期时间。中心 POST /api/satnet/admin/credentials 重新授予（{phrase}）"
        ),
        404 => format!(
            "这台卫星上没有这个模型/路径（404）：卫星侧会把「没有这个模型」与「候选全被剔除 \
             （含自成交）」用同一句话回，桩不做区分（{phrase}）"
        ),
        413 => "请求体超过卫星上限（413）：换更短的上下文，或让中心调大该卫星的 max_body".to_string(),
        429 => "卫星当前排不出算力（429）：换模型、稍等，或让桩退回本机引擎（本机配了引擎时会自动退）".to_string(),
        503 => format!("卫星此刻不接单（503，含排空/未就绪）：等它恢复或换卫星（{phrase}）"),
        s if s >= 500 => format!("卫星侧故障（{s} {phrase}）：桩会按配置决定是否退回本机引擎"),
        _ => format!("卫星回 {status} {phrase}"),
    }
}

/// 拨号/握手失败时给方向。TLS 部分复用隧道那条路径的说明（同一套信任根，同一套解释）。
fn dial_hint(e: &std::io::Error) -> String {
    let s = e.to_string();
    if s.contains("invalid peer certificate")
        || s.contains("UnknownIssuer")
        || s.contains("NotValidForName")
        || s.contains("certificate expired")
    {
        format!("TLS 没过去：{}（卫星用的是平台自签 CA，已内嵌在桩里；`--print-paths` 能看到本机桩带的是哪份信任根）", httpclient::tls_help(e))
    } else if s.contains("Connection refused") || s.contains("Connection refused") {
        "对端端口没起（19191 是卫星的对外入口；确认 satnetd 在 listen，且中心目录里的 endpoint 就是它）".to_string()
    } else {
        "连不上：地址不通、防火墙、或 endpoint 写错（`stubd --print-dir` 看当前选路顺序）"
            .to_string()
    }
}

pub struct Relay {
    /// `auto` / `<sat_id>` / `https://host:port`。
    want: String,
    /// want 是 URL 时的固定目标。
    fixed: Option<Target>,
    /// 目录给的候选（随目录刷新整体替换）。
    targets: RwLock<Vec<Target>>,
    rr: AtomicUsize,
    token: String,
    token_env: String,
    fallback_engine: bool,
    timeout_ms: u64,
    /// 中继**跑完且卫星回 2xx**的单子数。
    ok: AtomicU64,
    /// 中继跑完但卫星回了非 2xx 的单子数（含 401 这类不退回首单）。
    sat_non2xx: AtomicU64,
    /// 连不上、超时、拨号后读不到响应头：这一类是「没到卫星的推理路由」的失败。
    failed: AtomicU64,
    fallback_used: AtomicU64,
    last_error: Mutex<String>,
}

impl Relay {
    /// `None` = 未启用（`relay = "off"`，默认）。启用但配错 = Err：这是显式打开的功能，
    /// 静默降级成「只有本机引擎」会让调用方以为平台通了。
    pub fn from_config(cfg: &Config) -> Result<Option<Arc<Relay>>> {
        let want = cfg.relay.trim().to_string();
        if want.is_empty() || want.eq_ignore_ascii_case("off") || want.eq_ignore_ascii_case("none")
        {
            return Ok(None);
        }
        if cfg.relay_token.trim().is_empty() {
            return Err(anyhow!(
                "relay = {want:?} 打开了消费中继，但环境变量 {} 里没有值：本机入口不会替你去卫星下单。\n  \
                 那里要填的是**中心的 apikey**（中心令牌页上那张 key），不是 link_secret、不是引擎 key。\n  \
                 卫星只按 SHA-256 摘要认它（satcred/1），所以还要满足三件事，否则每一单都会 401：\n  \
                 ① 中心 satnet.credentials_enabled = true（默认 false）\n  \
                 ② 这张 key 已授予这台卫星：POST /api/satnet/admin/credentials\n  \
                 ③ 卫星 [credentials] 认中心签名公钥（默认复用 [directory].trust_keys）\n  \
                 不需要消费算力就把 relay 留成 off。",
                if cfg.relay_token_env.trim().is_empty() {
                    crate::config::DEFAULT_RELAY_TOKEN_ENV
                } else {
                    cfg.relay_token_env.trim()
                }
            ));
        }
        let fixed = if want.contains("://") {
            Some(Target::parse_fixed(&want)?)
        } else {
            None
        };
        // relay = "<sat_id>" 要靠目录才能解析；目录没开就是拼错，当场说清。
        if fixed.is_none() && !want.eq_ignore_ascii_case("auto") && !cfg.dir_enabled {
            return Err(anyhow!(
                "relay = {want:?} 指名要看目录里的卫星，但目录没开（dir_trust_keys + dir_cache \n  \
                 都配了才算开）。要么把 relay 改成 auto，要么把目录配上（`stubd --print-dir` 自检）。"
            ));
        }
        Ok(Some(Arc::new(Relay {
            want,
            fixed,
            targets: RwLock::new(Vec::new()),
            rr: AtomicUsize::new(0),
            token: cfg.relay_token.clone(),
            token_env: cfg.relay_token_env.clone(),
            fallback_engine: cfg.relay_fallback_engine,
            timeout_ms: if cfg.relay_timeout_ms == 0 {
                DEFAULT_RELAY_TIMEOUT_MS
            } else {
                cfg.relay_timeout_ms
            },
            ok: AtomicU64::new(0),
            sat_non2xx: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            fallback_used: AtomicU64::new(0),
            last_error: Mutex::new(String::new()),
        })))
    }

    pub fn want(&self) -> &str {
        &self.want
    }

    pub fn token_env(&self) -> &str {
        &self.token_env
    }

    pub fn fallback_engine(&self) -> bool {
        self.fallback_engine
    }

    /// 本机入口问一句：这一单要不要交给中继。白名单在 `path_allowed` 里，不在这里。
    pub fn want_target(&self, method: &str, path: &str) -> bool {
        path_allowed(method, path)
    }

    /// 本机入口决定「退回本地引擎」时记一笔：这个数不为零就说明卫星那边排不出算力，
    /// 而本机应用感觉不到 —— 没有计数，它就永远只是「好像有点慢」。
    pub fn note_fallback(&self) {
        self.fallback_used.fetch_add(1, Ordering::Relaxed);
    }

    /// 目录刷新后整体替换候选。只在集合变化时打一行（目录每 5 分钟刷一次，不刷就不打）。
    pub fn set_targets(&self, next: Vec<Target>) {
        let prev: Vec<String> = self
            .targets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|t| t.label())
            .collect();
        let now: Vec<String> = next.iter().map(|t| t.label()).collect();
        if prev == now {
            return;
        }
        *self.targets.write().unwrap_or_else(|e| e.into_inner()) = next.clone();
        if next.is_empty() {
            eprintln!(
                "[stubd] 消费中继：目录里现在没有可用卫星（候选全被剔除或目录为空）；\
                 本机入口会退回本地引擎（若配了）。原因见 `stubd --print-dir`。"
            );
        } else {
            let list: Vec<String> = next.iter().map(|t| t.label()).collect();
            eprintln!(
                "[stubd] 消费中继：候选卫星 {} 台 → {}",
                next.len(),
                list.join(", ")
            );
        }
    }

    pub fn target_labels(&self) -> Vec<String> {
        self.targets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|t| t.label())
            .collect()
    }

    /// 选一台。`relay = <sat_id>` 时只认那台；`auto` 时在候选里轮转（卫星侧自己挑桩，
    /// 桩这边只需要不把单子全砸到同一台）。
    fn pick(&self) -> Option<Target> {
        if let Some(f) = &self.fixed {
            return Some(f.clone());
        }
        let g = self.targets.read().unwrap_or_else(|e| e.into_inner());
        if g.is_empty() {
            return None;
        }
        if !self.want.eq_ignore_ascii_case("auto") {
            return g.iter().find(|t| t.sat_id == self.want).cloned();
        }
        let i = self.rr.fetch_add(1, Ordering::Relaxed) % g.len();
        Some(g[i].clone())
    }

    fn note_err(&self, msg: &str) {
        self.failed.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut m) = self.last_error.lock() {
            *m = msg.to_string();
        }
    }

    /// /healthz 里的中继这一段（只有聚合计数与候选列表，永远没有凭据）。
    pub fn status(&self) -> serde_json::Value {
        json!({
            "mode": self.want,
            "targets": self.target_labels(),
            "token_env": self.token_env,
            "token_set": !self.token.is_empty(),
            "fallback_engine": self.fallback_engine,
            "timeout_ms": self.timeout_ms,
            "ok": self.ok.load(Ordering::Relaxed),
            "sat_non2xx": self.sat_non2xx.load(Ordering::Relaxed),
            "failed": self.failed.load(Ordering::Relaxed),
            "fallback_used": self.fallback_used.load(Ordering::Relaxed),
            "last_error": self.last_error.lock().map(|s| s.clone()).unwrap_or_default(),
        })
    }

    fn frame(tx: &mpsc::UnboundedSender<Value>, v: Value) {
        let _ = tx.send(v);
    }

    fn send_err(
        &self,
        tx: &mpsc::UnboundedSender<Value>,
        sid: &str,
        status: u16,
        code: &str,
        msg: &str,
    ) {
        self.note_err(msg);
        let body =
            json!({"error": {"message": msg, "type": "satnet_error", "code": code}}).to_string();
        Self::frame(
            tx,
            json!({"t": T_RESP_HEAD, "sid": sid, "seq": 0, "status": status,
                   "headers": {"Content-Type": "application/json"}}),
        );
        Self::frame(
            tx,
            json!({"t": T_RESP_BODY, "sid": sid, "seq": 1, "b64": B64.encode(body.as_bytes())}),
        );
        Self::frame(
            tx,
            json!({"t": T_RESP_END, "sid": sid, "seq": 2, "status": status,
                   "err_code": code, "message": msg, "usage_source": "none", "via": "relay"}),
        );
    }

    /// 与 `Sessions::start` 同签名：本机入口不需要知道这一单是本地引擎跑还是中继到卫星。
    pub fn start(self: &Arc<Self>, tx: mpsc::UnboundedSender<Value>, f: Frame) {
        let sid = f.sid.clone().unwrap_or_default();
        let method = f.method.clone().unwrap_or_else(|| "POST".to_string());
        let path = f
            .path
            .clone()
            .unwrap_or_else(|| "/v1/chat/completions".to_string());
        if !path_allowed(&method, &path) {
            self.send_err(
                &tx,
                &sid,
                404,
                "relay_path_denied",
                &format!(
                    "消费中继只转发推理与模型目录路径，不转发 {method} {path}。\n  \
                     中继手里是用户的中心 apikey，通配转发等于让本机任意进程借这张 key 去敲卫星的其它路由。"
                ),
            );
            return;
        }
        let body = match B64.decode(f.b64.clone().unwrap_or_default()) {
            Ok(b) => b,
            Err(e) => {
                self.send_err(&tx, &sid, 400, "body_base64", &e.to_string());
                return;
            }
        };
        let extra = f.headers.clone().unwrap_or_default();
        let t = match self.pick() {
            Some(t) => t,
            None => {
                let why = if self.targets.read().map(|g| g.is_empty()).unwrap_or(true) {
                    format!(
                        "目录里现在没有可拨的卫星消费入口（relay={:?}）。\n  \
                         查：stubd --print-dir（看 epoch、被剔除原因、当前选路顺序），\n  \
                         以及本机是否配了 dir_trust_keys 与 dir_cache。",
                        self.want
                    )
                } else {
                    format!(
                        "relay={:?} 指名的卫星不在当前候选里：拼错了，或它已被中心从目录里撤下。",
                        self.want
                    )
                };
                self.send_err(&tx, &sid, 503, "relay_no_target", &why);
                return;
            }
        };
        let core = Arc::clone(self);
        tokio::spawn(async move {
            let dur = Duration::from_millis(core.timeout_ms);
            let job = Job {
                method: &method,
                path: &path,
                body: &body,
                extra: &extra,
                sid: &sid,
            };
            let r = tokio::time::timeout(dur, core.exchange(&t, &job, &tx)).await;
            match r {
                Err(_) => core.send_err(
                    &tx,
                    &sid,
                    504,
                    "relay_timeout",
                    &format!(
                        "中继到 {} 超过 {} ms 没结束（含首字节等待）：超时由桩这边掐掉，\n  \
                         这一单可能已经在卫星侧产生用量，结算以卫星/中心的用量行为准。",
                        t.label(),
                        core.timeout_ms
                    ),
                ),
                // exchange 自己按状态码分类计数（它知道卫星回了什么），这里只管没跑成的。
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let msg = format!("中继到 {} 失败：{e}", t.label());
                    core.send_err(&tx, &sid, 502, "relay_failed", &msg);
                }
            }
        });
    }

    /// 一次完整的「拨号 → 发请求 → 把响应转成帧」。帧语义与 `Sessions` 一致，
    /// 本机入口那一侧看不出差别。
    ///
    /// 失败只有一种出口：Err。调用方（`start`）把它转成 502 + 处置话术，本机入口再按
    /// `retry_local` 决定要不要退回本地引擎 —— 回退的决策点只有一个，不在这里。
    async fn exchange(
        &self,
        t: &Target,
        j: &Job<'_>,
        tx: &mpsc::UnboundedSender<Value>,
    ) -> Result<()> {
        let (method, path, body, extra, sid) = (j.method, j.path, j.body, j.extra, j.sid);
        let (reader, mut writer) = dial(t).await?;
        // 读方向包一层 BufReader：状态行/头/chunk 长度行都要按行读，裸流上做逐字节 read 是灾难。
        let mut br = BufReader::new(reader);
        let req = build_request(
            method,
            path,
            t,
            body,
            &self.token,
            extra,
            env!("CARGO_PKG_VERSION"),
        );
        writer
            .write_all(&req)
            .await
            .map_err(|e| anyhow!("把请求发给 {} 失败：{e}", t.label()))?;
        writer
            .flush()
            .await
            .map_err(|e| anyhow!("把请求发给 {} 时 flush 失败：{e}", t.label()))?;

        let (status, content_type, framing) = read_head(&mut br)
            .await
            .map_err(|e| anyhow!("读 {} 的响应头失败：{e}", t.label()))?;
        Self::frame(
            tx,
            json!({"t": T_RESP_HEAD, "sid": sid, "seq": 0, "status": status,
                   "headers": {"Content-Type": content_type}, "via": "relay",
                   "sat_id": t.sat_id}),
        );
        // 正文先攒着：非 2xx 时它是「卫星自己怎么说」的证据（多半是一行短语），要摘进
        // 处置话术里；2xx 时它直接转成帧，不落这份拷贝。
        let mut collected: Vec<u8> = Vec::new();
        let mut seq = 1u64;
        let mut on_chunk = |chunk: &[u8]| {
            if !(200..300).contains(&status) {
                if collected.len() < 8 * 1024 {
                    collected.extend_from_slice(chunk);
                }
                return;
            }
            Self::frame(
                tx,
                json!({"t": T_RESP_BODY, "sid": sid, "seq": seq, "b64": B64.encode(chunk)}),
            );
            seq += 1;
        };
        // 非 2xx 也要把正文读完：不读干净就断连，对端会把这算成它这边的问题。
        let first_err = pump_body(&mut br, framing, &mut on_chunk)
            .await
            .err()
            .map(|e| e.to_string());
        if (200..300).contains(&status) {
            self.ok.fetch_add(1, Ordering::Relaxed);
            if let Some(e) = first_err {
                return Err(anyhow!("响应中途断流：{e}"));
            }
        } else {
            self.sat_non2xx.fetch_add(1, Ordering::Relaxed);
            let phrase: String = String::from_utf8_lossy(&collected)
                .chars()
                .take(200)
                .collect();
            let hint = status_hint(status, &phrase);
            eprintln!("[stubd] 消费中继：{} 回 {status}", t.label());
            // 这里**不发 resp_body**：状态与处置话术走 err 帧，让本机入口决定这一单是回给
            // 调用方还是先退回本地引擎。状态行一旦发给调用方就没有回头路了。
            Self::frame(
                tx,
                json!({"t": T_ERR, "sid": sid, "seq": seq, "err_code": format!("sat_{status}"),
                       "message": hint, "sat_id": t.sat_id}),
            );
        }
        Self::frame(
            tx,
            json!({"t": T_RESP_END, "sid": sid, "seq": seq + 1, "status": status,
                   "via": "relay", "sat_id": t.sat_id}),
        );
        // 写半边活到读结束：tokio 一旦 FIN，对端会把响应截断（与 httpclient 同一个约定）。
        drop(writer);
        Ok(())
    }
}

/// 明文 TCP 与 TCP+rustls 抹平成同一对接口语义（同 `httpclient::connect`）。
/// 写方向必须一路活到读结束，所以这里返回两个半边而不是就地读完。
async fn dial(
    t: &Target,
) -> Result<(
    Box<dyn AsyncRead + Unpin + Send>,
    Box<dyn AsyncWrite + Unpin + Send>,
)> {
    let sock = TcpStream::connect((t.host.as_str(), t.port))
        .await
        .map_err(|e| anyhow!("连 {} 失败：{e}\n  {}", t.host_header(), dial_hint(&e)))?;
    sock.set_nodelay(true).ok();
    if !t.tls {
        let (r, w) = sock.into_split();
        return Ok((Box::new(r), Box::new(w)));
    }
    let cfg = match &t.pin {
        Some(pin) => httpclient::tls_config_pinned(pin).map_err(|e| {
            anyhow!(
                "按目录给的 pin 构造 TLS 配置失败（{}）：{e}\n  \
                 pin 对不上不要退成「只验链」：让中心重签目录（satdirctl）。",
                t.sat_id
            )
        })?,
        None => httpclient::tls_config(),
    };
    let name = ServerName::try_from(t.host.clone())
        .map_err(|_| anyhow!("中继目标的主机名没法用作 TLS 目标：{}", t.host))?;
    let stream = TlsConnector::from(cfg)
        .connect(name, sock)
        .await
        .map_err(|e| {
            anyhow!(
                "与 {} 建立 TLS 失败：{e}\n  {}",
                t.host_header(),
                dial_hint(&e)
            )
        })?;
    let (r, w) = tokio::io::split(stream);
    Ok((Box::new(r), Box::new(w)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::Frame;
    // 假卫星走 std 同步 IO（tokio 的 AsyncReadExt/AsyncWriteExt 也同名在 scope 里，
    // 但 std::net::TcpStream 只实现 std 那一套，方法解析不会歧义）。
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc as stdmpsc;

    /// 手搭一个 Relay（不绕 `from_config`：那一段要的是「配置成不成」，另有测试）。
    fn rel(mode: &str, token: Option<&str>) -> Arc<Relay> {
        let fixed = if mode.contains("://") {
            Some(Target::parse_fixed(mode).expect("fixed relay 解析"))
        } else {
            None
        };
        Arc::new(Relay {
            want: mode.to_string(),
            fixed,
            targets: RwLock::new(Vec::new()),
            rr: AtomicUsize::new(0),
            token: token.unwrap_or("").to_string(),
            token_env: "SATNET_API_KEY".to_string(),
            fallback_engine: true,
            timeout_ms: 4_000,
            ok: AtomicU64::new(0),
            sat_non2xx: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            fallback_used: AtomicU64::new(0),
            last_error: Mutex::new(String::new()),
        })
    }

    fn tgt(sat: &str, host: &str, port: u16) -> Target {
        // 测试里的「卫星」是本机明文回环；真路径只吃 https/wss（见 from_endpoint）。
        Target {
            sat_id: sat.to_string(),
            host: host.to_string(),
            port,
            tls: false,
            pin: None,
        }
    }

    /// 一次性假卫星：接一个连接，按 `resp` 原样回话，并把它看到的请求交出来。
    fn fake_satellite(resp: String) -> (u16, stdmpsc::Receiver<String>) {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind 假卫星");
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = stdmpsc::channel();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = l.accept() {
                let mut seen = Vec::new();
                let mut buf = [0u8; 8];
                // 读到头部结束即可（正文按 content-length 来，测试不发正文外的东西）。
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    seen.extend_from_slice(&buf[..n]);
                    if seen.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&seen).to_string());
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        });
        (port, rx)
    }

    fn http_resp(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\
             \r\n\r\n{}",
            body.len(),
            body
        )
    }

    fn req(method: &str, path: &str, body: &str, headers: Vec<(&str, &str)>) -> Frame {
        let mut h = BTreeMap::new();
        for (k, v) in headers {
            h.insert(k.to_string(), v.to_string());
        }
        Frame {
            t: T_REQ.to_string(),
            sid: Some("sid-7".to_string()),
            method: Some(method.to_string()),
            path: Some(path.to_string()),
            headers: (!h.is_empty()).then_some(h),
            b64: Some(B64.encode(body.as_bytes())),
            ..Default::default()
        }
    }

    /// 发一单，把中继吐出的帧全收回来（start 是 fire-and-forget，任务结束时 tx 自然关闭）。
    async fn run(r: &Arc<Relay>, f: Frame) -> Vec<Value> {
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        r.start(tx, f);
        let mut out = Vec::new();
        while let Some(v) = rx.recv().await {
            out.push(v);
        }
        out
    }

    fn find<'a>(fs: &'a [Value], t: &str) -> Option<&'a Value> {
        fs.iter().find(|f| f["t"] == t)
    }

    fn err_of(fs: &[Value]) -> String {
        find(fs, T_ERR)
            .and_then(|f| f["message"].as_str())
            .unwrap_or_default()
            .to_string()
    }

    #[test]
    fn only_inference_and_model_catalog_paths_are_forwarded() {
        // 中继手里是用户的中心 apikey：通配转发等于让本机任意进程借它去敲卫星的其它路由。
        assert!(path_allowed("POST", "/v1/chat/completions"));
        assert!(path_allowed("POST", "/v1/chat/completions?stream=1"));
        assert!(path_allowed("POST", "/api/chat"));
        assert!(path_allowed("GET", "/v1/models"));
        assert!(path_allowed("GET", "/api/tags"));
        assert!(!path_allowed("GET", "/v1/chat/completions"));
        assert!(!path_allowed("DELETE", "/v1/models"));
        assert!(!path_allowed("POST", "/v1/admin/revoke"));
        assert!(!path_allowed("POST", "/satnet/tunnel"));
        assert!(!path_allowed("POST", "/admin/keys"));
    }

    #[test]
    fn which_satellite_verdicts_may_be_answered_locally() {
        // 能退回本机的只有「这里排不出算力」；凭据与被拒的请求绝不退回，
        // 否则「你没被授权」会被洗成「本机跑通了」——最难查的一类故障。
        assert!(retry_local(404));
        assert!(retry_local(408));
        assert!(retry_local(429));
        assert!(retry_local(500) && retry_local(502) && retry_local(503) && retry_local(504));
        assert!(!retry_local(401));
        assert!(!retry_local(403));
        assert!(!retry_local(400));
        assert!(!retry_local(413));
        assert!(!retry_local(422));
    }

    #[test]
    fn the_request_carries_the_center_key_and_nothing_else_the_caller_supplied() {
        let t = Target {
            sat_id: "sat-cn-main".into(),
            host: "x.ei.ac.cn".into(),
            port: 19191,
            tls: true,
            pin: None,
        };
        let mut extra = BTreeMap::new();
        // 本机入口的令牌与调用方自带的 Authorization：都不能再去卫星那边冒充身份。
        extra.insert(
            "authorization".to_string(),
            "Bearer local-stub-token".to_string(),
        );
        extra.insert("x-stub-internal".to_string(), "1".to_string());
        extra.insert("accept".to_string(), "text/event-stream".to_string());
        extra.insert("x-satnet-timeout-ms".to_string(), "60000".to_string());
        let raw = build_request(
            "POST",
            "/v1/chat/completions",
            &t,
            b"{\"model\":\"qwen3:4b\"}",
            "sk-center-9f3a1c4e7b2d",
            &extra,
            "0.1.11",
        );
        let s = String::from_utf8(raw).unwrap();
        assert!(
            s.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"),
            "{s}"
        );
        assert!(s.contains("host: x.ei.ac.cn:19191\r\n"), "{s}");
        assert!(
            s.contains("authorization: Bearer sk-center-9f3a1c4e7b2d\r\n"),
            "{s}"
        );
        assert_eq!(s.matches("authorization:").count(), 1, "{s}");
        assert!(!s.contains("local-stub-token"), "{s}");
        assert!(!s.contains("x-stub-internal"), "{s}");
        assert!(s.contains("accept: text/event-stream\r\n"), "{s}");
        assert!(s.contains("x-satnet-timeout-ms: 60000\r\n"), "{s}");
        assert!(s.contains("content-length: 20\r\n"), "{s}");
        assert!(s.contains("user-agent: stubd/0.1.11\r\n"), "{s}");
        // 一单一条连接：不 keep-alive，就不需要连接复用与「响应没读干净就复用」这类脏状态。
        assert!(s.contains("connection: close\r\n\r\n"), "{s}");
    }

    #[test]
    fn host_header_drops_the_port_only_when_it_is_the_default_one() {
        let mut t = Target {
            sat_id: "s".into(),
            host: "x.ei.ac.cn".into(),
            port: 443,
            tls: true,
            pin: None,
        };
        assert_eq!(t.host_header(), "x.ei.ac.cn");
        t.port = 19191;
        assert_eq!(t.host_header(), "x.ei.ac.cn:19191");
        t.tls = false;
        t.port = 80;
        assert_eq!(t.host_header(), "x.ei.ac.cn");
    }

    #[test]
    fn directory_targets_are_https_or_wss_only() {
        // 目录侧 satdir::dialable 已保证方案是 https/wss；这里再兜一道，
        // 明文 target 会让 Bearer 以明文过公网。
        let a = Target::from_endpoint(
            "sat-cn-main",
            "wss://x.ei.ac.cn:19191/satnet/tunnel",
            Some("twtiyJBUN0XjAve0UqL+LRTERtRz7euO603Wh1Ed/j4=".into()),
        )
        .expect("wss endpoint");
        assert_eq!((a.host.as_str(), a.port), ("x.ei.ac.cn", 19191));
        assert!(a.tls);
        assert!(a.pin.is_some());
        assert_eq!(
            Target::from_endpoint("s", "ws://10.0.0.9:19191/tunnel", None),
            None
        );
        assert_eq!(
            Target::from_endpoint("s", "http://10.0.0.9:19191", None),
            None
        );
        assert!(Target::from_endpoint("s", "https://x.ei.ac.cn:19191", None).is_some());
        // 带路径与带尾斜杠都要能解析：目录里给的就是这两种写法。
        let b = Target::from_endpoint("s", "https://x.ei.ac.cn:19191/satnet/tunnel", None)
            .expect("带路径");
        assert_eq!((b.host.as_str(), b.port), ("x.ei.ac.cn", 19191));
        let c = Target::from_endpoint("s", "wss://x.ei.ac.cn:19191/", None).expect("尾斜杠");
        assert_eq!((c.host.as_str(), c.port), ("x.ei.ac.cn", 19191));
        let d = Target::parse_fixed("https://x.ei.ac.cn:19191/satnet/tunnel").expect("写死带路径");
        assert_eq!((d.host.as_str(), d.port), ("x.ei.ac.cn", 19191));
    }

    #[test]
    fn a_handwritten_relay_target_is_https_unless_it_is_loopback() {
        let f = Target::parse_fixed("https://x.ei.ac.cn:19191").unwrap();
        assert_eq!(
            (f.sat_id.as_str(), f.host.as_str(), f.port),
            ("fixed", "x.ei.ac.cn", 19191)
        );
        assert!(Target::parse_fixed("wss://x.ei.ac.cn:19191").is_ok());
        let loose = Target::parse_fixed("http://127.0.0.1:19191").unwrap();
        assert!(!loose.tls);
        let e = Target::parse_fixed("http://10.0.0.9:19191")
            .unwrap_err()
            .to_string();
        assert!(e.contains("明文") && e.contains("key"), "{e}");
        let e2 = Target::parse_fixed("x.ei.ac.cn:19191")
            .unwrap_err()
            .to_string();
        assert!(e2.contains("https://host:port"), "{e2}");
    }

    #[tokio::test]
    async fn a_non_inference_path_is_refused_before_any_dial() {
        let r = rel("auto", Some("sk-x"));
        let fs = run(&r, req("POST", "/admin/keys", "{}", vec![])).await;
        let end = find(&fs, T_RESP_END).expect("要有收尾帧");
        assert_eq!(end["status"], 404);
        assert_eq!(end["err_code"], "relay_path_denied");
        // 目录里有没有卫星都一样：路径不在白名单就不该拨号（没有 resp_head 帧，
        // 因为这一单从头到尾没到过卫星，状态行是桩自己给的）。
        assert_eq!(find(&fs, T_RESP_HEAD).unwrap()["status"], 404);
        assert_eq!(r.status()["failed"], 1, "被拒也要留一笔，诊断要看得到");
    }

    #[tokio::test]
    async fn no_target_in_the_directory_says_so_instead_of_trying_the_local_engine() {
        let r = rel("auto", Some("sk-x"));
        let fs = run(
            &r,
            req("POST", "/v1/chat/completions", "{\"model\":\"x\"}", vec![]),
        )
        .await;
        let end = find(&fs, T_RESP_END).expect("要有收尾帧");
        assert_eq!(end["status"], 503);
        assert_eq!(end["err_code"], "relay_no_target");
        let body = B64
            .decode(find(&fs, T_RESP_BODY).unwrap()["b64"].as_str().unwrap())
            .unwrap();
        let msg = String::from_utf8_lossy(&body).to_string();
        // 处置话术要指到 --print-dir：现场只有这一条路能快速判断是目录没开还是卫星被撤。
        assert!(msg.contains("--print-dir"), "{msg}");
    }

    #[tokio::test]
    async fn a_named_satellite_that_is_not_a_candidate_is_named_back() {
        let r = rel("sat-typo", Some("sk-x"));
        r.set_targets(vec![tgt("sat-cn-main", "127.0.0.1", 1)]);
        let fs = run(&r, req("POST", "/v1/chat/completions", "{}", vec![])).await;
        let end = find(&fs, T_RESP_END).unwrap();
        assert_eq!(end["err_code"], "relay_no_target");
        let body = String::from_utf8_lossy(
            &B64.decode(find(&fs, T_RESP_BODY).unwrap()["b64"].as_str().unwrap())
                .unwrap(),
        )
        .to_string();
        assert!(
            body.contains("sat-typo") && body.contains("拼错了"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn a_relayed_order_presents_the_center_key_and_returns_the_satellites_answer() {
        let body = r#"{"choices":[{"message":{"content":"你好"}}]}"#;
        let (port, seen) = fake_satellite(http_resp("200 OK", body));
        let r = rel("sat-cn-main", Some("sk-center-9f3a1c4e7b2d"));
        r.set_targets(vec![tgt("sat-cn-main", "127.0.0.1", port)]);
        let fs = run(
            &r,
            req(
                "POST",
                "/v1/chat/completions",
                r#"{"model":"qwen3:4b","messages":[]}"#,
                vec![("authorization", "Bearer caller-local-token")],
            ),
        )
        .await;
        let head = seen.recv().expect("假卫星没收到请求");
        assert!(
            head.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(
            head.contains("authorization: Bearer sk-center-9f3a1c4e7b2d\r\n"),
            "{head}"
        );
        assert!(!head.contains("caller-local-token"), "{head}");
        assert!(
            head.contains(&format!("host: 127.0.0.1:{port}\r\n")),
            "{head}"
        );

        let head_frame = find(&fs, T_RESP_HEAD).expect("要有响应头帧");
        assert_eq!(head_frame["status"], 200);
        assert_eq!(head_frame["via"], "relay");
        assert_eq!(head_frame["sat_id"], "sat-cn-main");
        let got = B64
            .decode(find(&fs, T_RESP_BODY).unwrap()["b64"].as_str().unwrap())
            .unwrap();
        assert_eq!(got, body.as_bytes());
        assert_eq!(find(&fs, T_RESP_END).unwrap()["via"], "relay");
        assert_eq!(r.status()["ok"], 1);
    }

    #[tokio::test]
    async fn a_streaming_answer_is_forwarded_chunk_by_chunk_in_order() {
        // 流式是消费侧最常走的一条：中继不能攒完再放，也不能把 chunk 边界糊成一团。
        let chunks = [
            "data: {\"c\":\"你\"}\n\n",
            "data: {\"c\":\"好\"}\n\n",
            "data: [DONE]\n\n",
        ];
        let mut resp = String::from("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n");
        for c in chunks {
            resp.push_str(&format!("{:x}\r\n{}\r\n", c.len(), c));
        }
        resp.push_str("0\r\n\r\n");
        let (port, _seen) = fake_satellite(resp);
        let r = rel("sat-cn-main", Some("sk-x"));
        r.set_targets(vec![tgt("sat-cn-main", "127.0.0.1", port)]);
        let fs = run(
            &r,
            req("POST", "/v1/chat/completions", "{\"stream\":true}", vec![]),
        )
        .await;
        let bodies: Vec<String> = fs
            .iter()
            .filter(|f| f["t"] == T_RESP_BODY)
            .map(|f| String::from_utf8(B64.decode(f["b64"].as_str().unwrap()).unwrap()).unwrap())
            .collect();
        assert_eq!(bodies.concat(), chunks.concat());
        let seqs: Vec<u64> = fs
            .iter()
            .filter(|f| f["t"] == T_RESP_BODY)
            .map(|f| f["seq"].as_u64().unwrap())
            .collect();
        let mut sorted = seqs.clone();
        sorted.sort();
        assert_eq!(seqs, sorted, "帧序不能乱");
        assert_eq!(find(&fs, T_RESP_END).unwrap()["status"], 200);
    }

    #[tokio::test]
    async fn an_unauthorized_satellite_verdict_stays_the_satellites_verdict() {
        let (port, _seen) = fake_satellite(http_resp("401 Unauthorized", "quota exhausted\n"));
        let r = rel("sat-cn-main", Some("sk-x"));
        r.set_targets(vec![tgt("sat-cn-main", "127.0.0.1", port)]);
        let fs = run(&r, req("POST", "/v1/chat/completions", "{}", vec![])).await;
        let msg = err_of(&fs);
        // 话术里必须带着「谁来核对、核对什么」：401 的成因有四种，缺一条就会反复空跑。
        assert!(msg.contains("credentials_enabled"), "{msg}");
        assert!(msg.contains("admin/credentials"), "{msg}");
        assert!(msg.contains("satcred/1"), "{msg}");
        assert!(msg.contains("quota exhausted"), "{msg}");
        assert_eq!(find(&fs, T_ERR).unwrap()["err_code"], "sat_401");
        assert_eq!(find(&fs, T_ERR).unwrap()["sat_id"], "sat-cn-main");
        // 这一单不能退回本机引擎：判据在 relay 之外，但值在这里钉死，免得两处漂移。
        assert!(!retry_local(401));
        // 计数要分清三种：卫星回了话（sat_non2xx）、没到卫星（failed）、跑通（ok）。
        // 只看 ok=0 会把「凭据没被接受」读成「网络不通」。
        assert_eq!(r.status()["failed"], 0);
        assert_eq!(r.status()["sat_non2xx"], 1);
        assert_eq!(r.status()["ok"], 0);
    }

    #[tokio::test]
    async fn a_model_the_satellite_lacks_says_who_lacks_it() {
        let (port, _seen) = fake_satellite(http_resp("404 Not Found", "unknown model\n"));
        let r = rel("sat-cn-main", Some("sk-x"));
        r.set_targets(vec![tgt("sat-cn-main", "127.0.0.1", port)]);
        let fs = run(
            &r,
            req(
                "POST",
                "/v1/chat/completions",
                "{\"model\":\"nope\"}",
                vec![],
            ),
        )
        .await;
        let msg = err_of(&fs);
        // 卫星把「没有这个模型」和「候选全被剔除（含自成交）」用同一句话回；桩不做区别，
        // 但要把这个含糊写明白，否则排查的人会去查凭据。
        assert!(msg.contains("自成交"), "{msg}");
        assert!(msg.contains("unknown model"), "{msg}");
        assert_eq!(find(&fs, T_ERR).unwrap()["err_code"], "sat_404");
        assert!(retry_local(404));
    }

    #[tokio::test]
    async fn an_unreachable_target_is_reported_as_a_relay_failure_not_a_model_answer() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let r = rel("sat-cn-main", Some("sk-x"));
        r.set_targets(vec![tgt("sat-cn-main", "127.0.0.1", port)]);
        let fs = run(&r, req("POST", "/v1/chat/completions", "{}", vec![])).await;
        let end = find(&fs, T_RESP_END).unwrap();
        assert_eq!(end["status"], 502);
        assert_eq!(end["err_code"], "relay_failed");
        assert!(
            end["message"].as_str().unwrap().contains("连 127.0.0.1"),
            "{end}"
        );
        assert_eq!(r.status()["failed"], 1);
        // 拨号失败要留下方向：19191 没起 / endpoint 写错 / 防火墙，是三种不同的现场。
        assert!(!r.status()["last_error"].as_str().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_satellite_that_never_answers_is_cut_by_the_stub_with_its_own_number() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let hold = std::thread::spawn(move || {
            if let Ok((s, _)) = l.accept() {
                std::thread::sleep(std::time::Duration::from_secs(3));
                drop(s);
            }
        });
        let mut c = rel("sat-cn-main", Some("sk-x"));
        Arc::get_mut(&mut c).unwrap().timeout_ms = 300; // 超时由配置定，测试里压到 300ms
        let r = c;
        r.set_targets(vec![tgt("sat-cn-main", "127.0.0.1", port)]);
        let fs = run(&r, req("POST", "/v1/chat/completions", "{}", vec![])).await;
        let end = find(&fs, T_RESP_END).unwrap();
        assert_eq!(end["status"], 504);
        assert_eq!(end["err_code"], "relay_timeout");
        // 超时由桩掐掉，但这一单可能已在卫星侧产生用量：结算以卫星/中心的用量行为准，
        // 这句话必须在回话里，否则用户会以为超时＝没花钱。
        assert!(
            end["message"].as_str().unwrap().contains("结算以卫星"),
            "{end}"
        );
        assert!(end["message"].as_str().unwrap().contains("300 ms"), "{end}");
        hold.join().ok();
    }

    #[tokio::test]
    async fn auto_round_robins_and_named_mode_picks_one() {
        let r = rel("auto", Some("sk-x"));
        r.set_targets(vec![
            tgt("sat-a", "127.0.0.1", 1),
            tgt("sat-b", "127.0.0.1", 2),
            tgt("sat-c", "127.0.0.1", 3),
        ]);
        let picked: Vec<String> = (0..6).map(|_| r.pick().unwrap().sat_id.clone()).collect();
        assert_eq!(
            picked,
            vec!["sat-a", "sat-b", "sat-c", "sat-a", "sat-b", "sat-c"]
        );
        let named = rel("sat-c", Some("sk-x"));
        named.set_targets(vec![
            tgt("sat-a", "127.0.0.1", 1),
            tgt("sat-c", "127.0.0.1", 3),
        ]);
        assert_eq!(named.pick().unwrap().sat_id, "sat-c");
        // 指定 URL 时目录为空也照打：写死目标 = 调用方已经决定去哪家。
        let fixed = rel("http://127.0.0.1:19191", Some("sk-x"));
        assert_eq!(fixed.pick().unwrap().port, 19191);
    }

    #[tokio::test]
    async fn the_health_snapshot_never_leaks_the_key_it_holds() {
        let r = rel("auto", Some("sk-secret-center-key-8f2b"));
        r.set_targets(vec![tgt("sat-cn-main", "x.ei.ac.cn", 19191)]);
        let s = r.status();
        let dump = s.to_string();
        assert!(!dump.contains("sk-secret-center-key-8f2b"), "{dump}");
        assert_eq!(s["token_set"], true);
        assert_eq!(s["token_env"], "SATNET_API_KEY");
        assert_eq!(s["mode"], "auto");
        assert_eq!(s["targets"].as_array().unwrap().len(), 1);
        assert!(s["targets"][0]
            .as_str()
            .unwrap()
            .contains("x.ei.ac.cn:19191"));
        r.note_fallback();
        assert_eq!(r.status()["fallback_used"], 1);
    }

    #[test]
    fn target_labels_show_the_pin_so_a_pinned_dial_is_obvious_in_logs() {
        let mut t = tgt("sat-cn-main", "x.ei.ac.cn", 19191);
        t.pin = Some("twtiyJBUN0XjAve0UqL+LRTERtRz7euO603Wh1Ed/j4=".into());
        assert_eq!(t.label(), "sat-cn-main http://x.ei.ac.cn:19191 +pin");
    }

    #[test]
    fn hints_keep_the_authors_separate() {
        // 「卫星说的」与「桩/本机引擎说的」不能混：同一数字，作者不同，处置就不同。
        let h401 = status_hint(401, "bad key");
        assert!(
            h401.contains("卫星不认这张消费凭据") && h401.contains("不是 link_secret"),
            "{h401}"
        );
        let h429 = status_hint(429, "");
        assert!(
            h429.contains("卫星当前排不出算力") && h429.contains("退回本机引擎"),
            "{h429}"
        );
        let h503 = status_hint(503, "draining");
        assert!(h503.contains("排空") && h503.contains("draining"), "{h503}");
        // 没收口的状态不猜语义，只把卫星原话带回去。
        let other = status_hint(418, "teapot");
        assert!(other.contains("418") && other.contains("teapot"), "{other}");
        assert!(!other.contains("credentials"), "{other}");
    }

    #[test]
    fn dial_hints_point_at_the_right_layer() {
        let refused = std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "Connection refused (os error 111)",
        );
        assert!(
            dial_hint(&refused).contains("19191"),
            "{}",
            dial_hint(&refused)
        );
        let tls = std::io::Error::other("invalid peer certificate: UnknownIssuer");
        let h = dial_hint(&tls);
        // TLS 不过去要先指向内嵌信任根，而不是让人去查卫星的域名。
        assert!(h.contains("内嵌") && h.contains("--print-paths"), "{h}");
        let other = std::io::Error::other("Network unreachable");
        assert!(
            dial_hint(&other).contains("--print-dir"),
            "{}",
            dial_hint(&other)
        );
    }
}
