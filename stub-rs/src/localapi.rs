//! 桩的本机直连入口（需求 1）：`https://127.0.0.1:19191` 上的 OpenAI/Ollama 语义，
//! 直接打本机引擎，**不经过卫星、不产生积分转移**，只记本机台账。
//!
//! # 为什么必须存在
//!
//! 需求 1 要的是「本地也能直连」：这台机器自己的应用、`--self-check`、排障脚本，
//! 以及「全部卫星都挂了」时的兜底（见设计文档 §5 降级表最后一行：
//! 「全部卫星 → 本机直连仍可用」）。没有这个入口，provider 自己机器上的应用
//! 反而要绕一圈公网卫星才能用自己本地的引擎。
//!
//! # 与卫星隧道共用同一道闸
//!
//! 这里**不另起一套并发计数**：请求照样进 `Sessions`，名额从 `enginepool` 按
//! scope（一路真实引擎）领取。所以本地正在跑一笔时，任何已连卫星派下来的单子
//! 会被当场拒（`429 satnet_busy`），不会把 `max_concurrency=1` 的引擎卖两次。
//!
//! # 证书：长期证书 + 通用 API 客户端怎么信任（需求 9 原文口径）
//!
//! 原文要求「按 HTTPS 建立连接和升级 websocket」，且**不要依赖三个月一换的 SSL 证书**。
//! 这里的做法：
//!
//! * 证书/私钥从 `[local] local_cert` / `local_key` 读（默认 `<状态目录>/local-tls/leaf.crt|.key`）；
//! * 用 `scripts/gen-local-cert.sh` 签**长期**证书：一张 10 年有效期的本机私有 CA，
//!   给叶子签 2 年（SAN 含 `IP:127.0.0.1`、`IP:::1`、`DNS:localhost`、以及 provider 自己的域名/IP）；
//! * **通用客户端信任方式**（不是只给我们自己测）：把 `ca.crt` 交给客户端信任即可——
//!   `curl --cacert ca.crt`、`SSL_CERT_FILE=/path/ca.crt`（Go/OpenSSL 全家）、
//!   `REQUESTS_CA_BUNDLE=/path/ca.crt`（Python requests / openai sdk）、
//!   `NODE_EXTRA_CA_CERTS=/path/ca.crt`（Node fetch/axios）、
//!   Windows/macOS 直接把 `ca.crt` 导入系统信任库；
//! * **轮换**：换叶子不需要动客户端（CA 不变）——`gen-local-cert.sh --rotate-leaf`
//!   重签 `leaf.crt|leaf.key`，桩这边**热加载**（见 `watch_cert`），不用重启进程；
//!   CA 本身要换时，先发新 CA（客户端同时信任两份），再签新叶子，最后停旧 CA；
//! * 剩余寿命低于 `local_warn_days`（默认 30 天）时启动日志点名；已经过期的证书
//!   直接拒绝加载——过期的本机入口只会让客户端报一堆无法解释的 TLS 错误。
//!
//! 桩连**卫星**那条 TLS（wss）走的是另一条信任路径：webpki 内置根 + 目录里的
//! `spki_sha256` pin（`satdir.rs`），两边不共用信任根，也都没有「跳过校验」开关。

use crate::config::Config;
use crate::engine::Engine;
use crate::enginepool::Pool;
use crate::frames::{Frame, T_REQ};
use crate::modelname::Policy;
use crate::session::Sessions;
use anyhow::{anyhow, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, RwLock};
use tokio_rustls::TlsAcceptor;

/// 请求头上限：够放一条长 prompt 的分块请求头，也不给无界内存留口子。
const MAX_HEAD_BYTES: usize = 64 * 1024;
/// 请求体上限，与 hello 里申报的 `max_body_bytes` 一致。
const MAX_BODY_BYTES: i64 = 4 * 1024 * 1024;
/// TLS 握手上限：本机入口不该被一个不握手的连接占住任务。
const HANDSHAKE_TIMEOUT_SECS: u64 = 10;

/// 从证书里读出来的、要落到日志里的东西。
#[derive(Debug, Clone, Default)]
pub struct CertInfo {
    pub not_before: String,
    pub not_after: String,
    /// 叶子 DER 的 sha256（小写 hex）——现场比对「客户端看到的到底是哪张」。
    pub fingerprint: String,
    pub path: String,
}

pub fn fingerprint_hex(der: &[u8]) -> String {
    let h = Sha256::digest(der);
    h.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// PEM / DER 读取（不引入 x509 依赖：桩的依赖面越小，交叉编译与审计越省事）
// ---------------------------------------------------------------------------

/// 拆 PEM 块。只认 `-----BEGIN X-----` / `-----END X-----`，中间 base64。
/// 逐行剥空白再解码：PEM 里换行、CRLF、空格都不该让本机入口起不来。
pub fn pem_blocks(text: &str) -> Result<Vec<(String, Vec<u8>)>> {
    let mut out = Vec::new();
    let mut cur: Option<(String, String)> = None;
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("-----BEGIN ") {
            if let Some((label, _b64)) = cur.take() {
                return Err(anyhow!("PEM 块 {label} 没闭合就开始下一个了"));
            }
            let label = rest.trim_end_matches("-----").trim().to_string();
            cur = Some((label, String::new()));
        } else if l.starts_with("-----END ") {
            let (label, b64) = cur
                .take()
                .ok_or_else(|| anyhow!("PEM 里有 END 没有 BEGIN：{l}"))?;
            let compact: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
            let der = B64
                .decode(compact)
                .map_err(|e| anyhow!("PEM 块 {label} base64 解不开：{e}"))?;
            out.push((label, der));
        } else if let Some((_, b64)) = cur.as_mut() {
            b64.push_str(l);
        }
    }
    if let Some((label, _)) = cur {
        return Err(anyhow!("PEM 块 {label} 结尾缺失"));
    }
    if out.is_empty() {
        return Err(anyhow!("文件里没有 PEM 块"));
    }
    Ok(out)
}

/// DER 的最小 walker：只取「标签 + 内容」，够定位 validity 与做指纹。
fn der_read(t: &[u8], at: usize) -> Option<(u8, usize, usize)> {
    if at >= t.len() {
        return None;
    }
    let tag = t[at];
    let mut i = at + 1;
    if i >= t.len() {
        return None;
    }
    let first = t[i];
    i += 1;
    let len = if first < 0x80 {
        first as usize
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 || n > 4 || i + n > t.len() {
            return None;
        }
        let mut v = 0usize;
        for _ in 0..n {
            v = (v << 8) | t[i] as usize;
            i += 1;
        }
        v
    };
    if i + len > t.len() {
        return None;
    }
    Some((tag, i, len))
}

fn der_time(tag: u8, v: &[u8]) -> String {
    let s = String::from_utf8_lossy(v).to_string();
    // UTCTime: YYMMDDHHMMSSZ（YY<50 → 20YY，其余 19YY）；GeneralizedTime: YYYYMMDDHHMMSSZ
    match (tag, s.as_str()) {
        (23, x) if x.len() >= 13 => {
            let (yy, rest) = x.split_at(2);
            let pre = if yy.parse::<u32>().unwrap_or(0) < 50 {
                "20"
            } else {
                "19"
            };
            format!("{pre}{yy}-{}-{} {}:{}:{}Z", &rest[0..2], &rest[2..4], &rest[4..6], &rest[6..8], &rest[8..10])
        }
        (24, x) if x.len() >= 15 => format!(
            "{}-{}-{} {}:{}:{}Z",
            &x[0..4],
            &x[4..6],
            &x[6..8],
            &x[8..10],
            &x[10..12],
            &x[12..14]
        ),
        _ => s,
    }
}

/// 从叶子 DER 里取 notBefore/notAfter。解不出来返回空串（不炸：宁缺毋滥）。
pub fn cert_validity(der: &[u8]) -> (String, String) {
    let bad = || (String::new(), String::new());
    // Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm, signatureValue }
    let Some((_, cert_body, _)) = der_read(der, 0) else {
        return bad();
    };
    let Some((_, tbs_body, tbs_len)) = der_read(der, cert_body) else {
        return bad();
    };
    let end = tbs_body + tbs_len;
    let mut at = tbs_body;
    // version [0] EXPLICIT 是可选的（v1 证书没有）
    if let Some((tag, v, l)) = der_read(der, at) {
        if tag == 0xa0 {
            at = v + l;
        }
    }
    // 顺序：serialNumber INTEGER, signature SEQ, issuer Name SEQ, validity SEQ{notBefore,notAfter}
    for _ in 0..3 {
        match der_read(der, at) {
            Some((_, v, l)) => at = v + l,
            None => return bad(),
        }
    }
    let Some((_, val_body, val_len)) = der_read(der, at) else {
        return bad();
    };
    if val_body + val_len > end {
        return bad();
    }
    let Some((t1, a1, l1)) = der_read(der, val_body) else {
        return bad();
    };
    let nb = der_time(t1, &der[a1..a1 + l1]);
    let na = match der_read(der, a1 + l1) {
        Some((t2, a2, l2)) if a2 + l2 <= val_body + val_len => der_time(t2, &der[a2..a2 + l2]),
        _ => String::new(),
    };
    (nb, na)
}

/// 读证书链 + 私钥，产出 rustls 用的 `ServerConfig` 与证书信息。
pub fn build_server_config(
    cert_path: &str,
    key_path: &str,
    now: i64,
) -> Result<(rustls::ServerConfig, CertInfo)> {
    let cert_text = std::fs::read_to_string(cert_path)
        .map_err(|e| anyhow!("读本机证书 {cert_path} 失败：{e}"))?;
    let key_text = std::fs::read_to_string(key_path)
        .map_err(|e| anyhow!("读本机私钥 {key_path} 失败：{e}"))?;
    let chain: Vec<CertificateDer<'static>> = pem_blocks(&cert_text)?
        .into_iter()
        .filter(|(label, _)| label == "CERTIFICATE")
        .map(|(_, der)| CertificateDer::from(der))
        .collect();
    if chain.is_empty() {
        return Err(anyhow!("{cert_path} 里没有 CERTIFICATE 块"));
    }
    let key = pem_blocks(&key_text)?
        .into_iter()
        .find(|(label, _)| label == "PRIVATE KEY")
        .map(|(_, der)| PrivateKeyDer::try_from(der))
        .transpose()
        .map_err(|e| anyhow!("本机私钥 {key_path} 不是 PKCS#8：{e}"))?
        .ok_or_else(|| {
            anyhow!(
                "{key_path} 里没有 PKCS#8 私钥（BEGIN PRIVATE KEY）。\n  \
                 EC 裸私钥转一下：openssl pkcs8 -topk8 -nocrypt -in <裸密钥> -out {key_path}"
            )
        })?;

    let info = CertInfo {
        not_before: cert_validity(&chain[0]).0,
        not_after: cert_validity(&chain[0]).1,
        fingerprint: fingerprint_hex(&chain[0]),
        path: cert_path.to_string(),
    };
    // 过期的本机入口只会让客户端拿到一堆解释不了的 TLS 错误，比不起更强。
    if let Some(exp) = parse_utc(&info.not_after) {
        if exp <= now {
            return Err(anyhow!(
                "本机证书已过期（not_after={}）：换叶子不用动客户端，见 scripts/gen-local-cert.sh --rotate-leaf",
                info.not_after
            ));
        }
    }
    let mut cfg = rustls::ServerConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|e| anyhow!("本机入口 TLS 配置失败：{e}（证书/私钥不匹配？SAN 缺失？）"))?;
    cfg.alpn_protocols = Vec::new();
    Ok((cfg, info))
}

/// `YYYY-MM-DD HH:MM:SSZ` → unix 秒。解不出来给 None（不猜）。
pub fn parse_utc(s: &str) -> Option<i64> {
    let (date, time) = s.split_once(' ')?;
    let y: i64 = date.get(0..4)?.parse().ok()?;
    let mo: i64 = date.get(5..7)?.parse().ok()?;
    let d: i64 = date.get(8..10)?.parse().ok()?;
    let h: i64 = time.get(0..2)?.parse().ok()?;
    let mi: i64 = time.get(3..5)?.parse().ok()?;
    let se: i64 = time.get(6..8)?.parse().ok()?;
    // days_from_civil（Howard Hinnant）：不引 chrono，桩依赖面保持小。
    let y0 = y - if mo <= 2 { 1 } else { 0 };
    let era = (if y0 >= 0 { y0 } else { y0 - 399 }) / 400;
    let yoe = y0 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146097 + doe - 719468) * 86400 + h * 3600 + mi * 60 + se)
}

fn days_left(not_after: &str, now: i64) -> Option<i64> {
    parse_utc(not_after).map(|exp| (exp - now) / 86_400)
}

/// 启动/热加载时该说的话：剩余寿命、指纹、客户端怎么信任。
pub fn announce(info: &CertInfo, warn_days: i64, now: i64) {
    let left = days_left(&info.not_after, now);
    match left {
        Some(d) if d < warn_days => eprintln!(
            "[stubd] 本机入口证书 {} 剩余 {d} 天（预警线 {warn_days} 天）：\
             换叶子不影响客户端信任（CA 不变）：scripts/gen-local-cert.sh --rotate-leaf",
            info.not_after
        ),
        Some(d) => eprintln!(
            "[stubd] 本机入口 TLS：{} 有效期至 {}（剩 {d} 天）指纹 sha256={}…",
            info.path,
            info.not_after,
            info.fingerprint.get(..16).unwrap_or(&info.fingerprint)
        ),
        None => eprintln!(
            "[stubd] 本机入口 TLS：{} 指纹 sha256={}…（读不到有效期，按不预警处理）",
            info.path,
            info.fingerprint.get(..16).unwrap_or(&info.fingerprint)
        ),
    }
    eprintln!(
        "[stubd] 客户端信任方式：把签发用的 CA 交给客户端（curl --cacert ca.crt / \
         SSL_CERT_FILE / REQUESTS_CA_BUNDLE / NODE_EXTRA_CA_CERTS），不要 --insecure。"
    );
}

// ---------------------------------------------------------------------------
// HTTP/1.1 最小实现（够用、无 keep-alive、无依赖）
// ---------------------------------------------------------------------------

struct Head {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Head {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

async fn read_head<S>(io: &mut S) -> Result<Head>
where
    S: AsyncReadExt + Unpin,
{
    let mut buf: Vec<u8> = Vec::with_capacity(2048);
    let mut byte = [0u8; 1];
    let mut head_end: Option<usize> = None;
    while buf.len() < MAX_HEAD_BYTES {
        let n = io.read(&mut byte).await.map_err(|e| anyhow!("读请求头: {e}"))?;
        if n == 0 {
            return Err(anyhow!("连接在请求头之前关闭"));
        }
        buf.push(byte[0]);
        if buf.len() >= 4 && &buf[buf.len() - 4..] == b"\r\n\r\n" {
            head_end = Some(buf.len());
            break;
        }
    }
    let head_end = head_end.ok_or_else(|| anyhow!("请求头超过 {MAX_HEAD_BYTES} 字节"))?;
    let text = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = text.split("\r\n");
    let line = lines.next().unwrap_or_default();
    let mut it = line.split_whitespace();
    let method = it.next().unwrap_or("GET").to_string();
    let path = it.next().unwrap_or("/").to_string();
    if !path.starts_with('/') {
        return Err(anyhow!("请求目标不是路径：{path}"));
    }
    let mut headers = Vec::new();
    for l in lines {
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            let k = k.trim().to_string();
            let v = v.trim().to_string();
            // 头名里出现 CR/LF 早已被分行切碎；这里只挡明显越界
            if k.contains(['\r', '\n']) || v.contains(['\r', '\n']) {
                return Err(anyhow!("请求头里含 CR/LF"));
            }
            headers.push((k, v));
        }
    }
    let want = match headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.trim().parse::<i64>())
    {
        Some(Ok(v)) => v,
        Some(Err(_)) => return Err(anyhow!("content-length 不是整数")),
        None => 0,
    };
    if want > MAX_BODY_BYTES {
        return Err(anyhow!(
            "请求体 {want} 字节 > 上限 {} 字节",
            MAX_BODY_BYTES
        ));
    }
    let mut body: Vec<u8> = Vec::new();
    if want > 0 {
        let already = buf.len() - head_end;
        let want_us = want as usize;
        if already > want_us {
            return Err(anyhow!("请求头之后多出 {} 字节", already - want_us));
        }
        body.extend_from_slice(&buf[head_end..]);
        while body.len() < want_us {
            let mut chunk = vec![0u8; (want_us - body.len()).min(64 * 1024)];
            let n = io.read(&mut chunk).await.map_err(|e| anyhow!("读请求体: {e}"))?;
            if n == 0 {
                return Err(anyhow!("请求体不完整：{} / {want_us}", body.len()));
            }
            chunk.truncate(n);
            body.extend_from_slice(&chunk);
        }
    }
    Ok(Head {
        method,
        path,
        headers,
        body,
    })
}

fn status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

async fn write_plain<S: AsyncWriteExt + Unpin>(
    io: &mut S,
    status: u16,
    body: &str,
    content_type: &str,
) -> Result<()> {
    io.write_all(format!("HTTP/1.1 {status} {}\r\n", status_text(status)).as_bytes())
        .await?;
    io.write_all(format!("content-type: {content_type}\r\n").as_bytes())
        .await?;
    io.write_all(format!("content-length: {}\r\n", body.len()).as_bytes())
        .await?;
    io.write_all(b"connection: close\r\n\r\n").await?;
    io.write_all(body.as_bytes()).await?;
    Ok(())
}

/// 恒定时间比较：本机入口的令牌不该被计时攻击白嫖（同网段 0.0.0.0 绑定时这条有用）。
fn token_ok(have: Option<&str>, want: &str) -> bool {
    let Some(got) = have else { return false };
    let got = got.strip_prefix("Bearer ").unwrap_or(got).trim();
    if got.len() != want.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in got.bytes().zip(want.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// 服务主体
// ---------------------------------------------------------------------------

/// 把 `[local]` 配置变成一台真在监听的 HTTPS 服务。
///
/// 返回 `Ok(None)` 表示**按配置应该不起**（没有证书文件），调用方按提示继续跑
/// 纯供给模式；返回 `Err` 表示配了但要不起来（端口被占、证书过期、密钥不匹配）。
pub async fn start(
    cfg: Arc<Config>,
    engine: Engine,
    pool: Pool,
    naming: Policy,
) -> Result<Option<tokio::task::JoinHandle<()>>> {
    if !cfg.local_enabled {
        eprintln!("[stubd] 本机入口：已按配置关闭（--no-local）；本机应用要直连请去掉这个开关。");
        return Ok(None);
    }
    let cert_exists = Path::new(&cfg.local_cert).is_file();
    let key_exists = Path::new(&cfg.local_key).is_file();
    if !cert_exists || !key_exists {
        eprintln!(
            "[stubd] 本机入口：没有证书文件（cert={} exists={cert_exists}, key={} exists={key_exists}），\
             本次**不起**本机直连口；卫星隧道不受影响。\n  \
             要开：scripts/gen-local-cert.sh --state-dir {} --san IP:127.0.0.1 --san DNS:localhost\n  \
             （签的是长期 CA + 长期叶子，不是 90 天证书；客户端只需信任一次 CA。）",
            cfg.local_cert,
            cfg.local_key,
            state_dir_hint(&cfg.local_cert)
        );
        return Ok(None);
    }
    let (server_cfg, info) = build_server_config(&cfg.local_cert, &cfg.local_key, now_unix())?;
    announce(&info, cfg.local_warn_days, now_unix());

    let listener = tokio::net::TcpListener::bind(&cfg.local_listen)
        .await
        .map_err(|e| anyhow!("本机入口绑 {} 失败：{e}", cfg.local_listen))?;
    let actual = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| cfg.local_listen.clone());

    // 一条引擎 = 一个 Sessions（source=local）+ 共享的引擎级闸。
    // 注意 `pool` 是从 main 传进来的同一个池：本机直连口和卫星隧道共用一份名额。
    let sessions = Arc::new(Sessions::new(
        engine.clone(),
        pool,
        engine_max_concurrency(&cfg),
        cfg.body_chunk_bytes,
        cfg.ledger_path.clone(),
        engine_timeout_ms(&cfg),
        naming,
        "local",
    ));

    let acceptor = Arc::new(RwLock::new(TlsAcceptor::from(Arc::new(server_cfg))));
    let cert_for_watch = (cfg.local_cert.clone(), cfg.local_key.clone());
    let warn_days = cfg.local_warn_days;
    let acceptor_for_watch = acceptor.clone();
    // 热加载：轮换叶子不需要重启（见模块头「轮换」）。
    tokio::spawn(async move {
        watch_cert(acceptor_for_watch, cert_for_watch, warn_days).await;
    });

    let token = cfg.local_token.clone();
    let token_env = cfg.local_token_env.clone();
    let engine_name = engine.name().to_string();
    // 握手失败时要在这条日志里带上证书路径与有效期：现场只用对着这一行就能判断
    // 「客户端是没信任 CA」还是「证书到期了」。
    let cert_note = std::sync::Arc::new(format!(
        "{}（有效期至 {}）",
        info.path,
        if info.not_after.is_empty() {
            "读不到"
        } else {
            info.not_after.as_str()
        }
    ));
    eprintln!(
        "[stubd] 本机直连入口：https://{actual}/v1/models（鉴权={}）；\
         与卫星隧道共用同一道引擎闸（scope={}）；\
         证书 {} sha256={}…",
        if token.is_empty() {
            "无（仅回环）"
        } else {
            token_env.as_str()
        },
        sessions.scope(),
        info.path,
        info.fingerprint.get(..16).unwrap_or(&info.fingerprint)
    );

    let sid_base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0);
    let mut seq: u64 = 0;
    let handle = tokio::spawn(async move {
        loop {
            let (tcp, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("[stubd] 本机入口 accept 失败：{e}");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    continue;
                }
            };
            let _ = tcp.set_nodelay(true);
            let acceptor = { acceptor.read().await.clone() };
            let sessions = sessions.clone();
            let token = token.clone();
            let engine_name = engine_name.clone();
            let actual_for_log = actual.clone();
            let cert_note = cert_note.clone();
            seq = seq.wrapping_add(1);
            let sid = format!("local-{sid_base}-{seq}");
            tokio::spawn(async move {
                let ho = tokio::time::timeout(
                    std::time::Duration::from_secs(HANDSHAKE_TIMEOUT_SECS),
                    acceptor.accept(tcp),
                );
                let tls = match ho.await {
                    Err(_) => {
                        eprintln!("[stubd] 本机入口：{peer} TLS 握手超时（客户端在敲 http:// 还是证书没信任？）");
                        return;
                    }
                    Ok(Err(e)) => {
                        // 绝大多数是「客户端没信任这张 CA」——把办法说清楚，而不是只留一句 alert
                        eprintln!(
                            "[stubd] 本机入口：{peer} TLS 握手失败：{e}\n  \
                             客户端信任方式：curl --cacert <ca.crt> / SSL_CERT_FILE / \
                             REQUESTS_CA_BUNDLE / NODE_EXTRA_CA_CERTS（Java: -Djavax.net.ssl.trustStore）；\n  \
                             本端证书 {cert_note}；监听 {actual_for_log}",
                            cert_note = cert_note,
                        );
                        return;
                    }
                    Ok(Ok(s)) => s,
                };
                handle_conn(tls, sessions, token, engine_name, sid).await;
            });
        }
    });
    Ok(Some(handle))
}

/// 一条连接：读一个请求 → 走 Sessions（同一道闸、同一份台账）→ 回 HTTP。
async fn handle_conn<S>(mut io: S, sessions: Arc<Sessions>, token: String, engine_name: String, sid: String)
where
    S: AsyncReadExt + AsyncWriteExt + Unpin,
{
    let head = match read_head(&mut io).await {
        Ok(h) => h,
        Err(e) => {
            let _ = write_plain(
                &mut io,
                400,
                &json!({"error":{"message": e.to_string(), "type":"stub_error", "code":"bad_request"}}).to_string(),
                "application/json",
            )
            .await;
            return;
        }
    };
    if !token.is_empty() && !token_ok(head.header("authorization"), &token) {
        let _ = write_plain(
            &mut io,
            401,
            &json!({"error":{"message":format!("需要本机入口令牌（Bearer，来自环境变量 {t}）", t = "STUB_LOCAL_TOKEN"),
                              "type":"stub_error","code":"unauthorized"}})
                .to_string(),
            "application/json",
        )
        .await;
        return;
    }
    if head.method == "GET" && (head.path == "/healthz" || head.path == "/") {
        let c = sessions.capacity();
        let _ = write_plain(
            &mut io,
            200,
            &json!({
                "ok": true,
                "engine": engine_name,
                "scope": c.scope,
                "max_concurrency": c.max,
                "active": c.active,
                "admitted": c.admitted,
                "rejected": c.rejected,
                "peak": c.peak,
                "holders": c.holders,
            })
            .to_string(),
            "application/json",
        )
        .await;
        return;
    }

    // 其余全部交给 Sessions：模型目录、GET 探针、POST 生成，都在那里过闸。
    let is_post = head.method == "POST";
    if !(is_post || head.method == "GET") {
        let _ = write_plain(
            &mut io,
            405,
            &json!({"error":{"message":format!("不支持的方法 {}", head.method),
                              "type":"stub_error","code":"method_not_allowed"}})
                .to_string(),
            "application/json",
        )
        .await;
        return;
    }
    let wants_stream = is_post
        && serde_json::from_slice::<Value>(&head.body)
            .ok()
            .and_then(|v| v.get("stream").and_then(|s| s.as_bool()))
            .unwrap_or(false);

    let mut hdrs = BTreeMap::new();
    if let Some(v) = head.header("x-satnet-timeout-ms") {
        hdrs.insert("x-satnet-timeout-ms".to_string(), v.to_string());
    }
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let frame = Frame {
        t: T_REQ.to_string(),
        sid: Some(sid.clone()),
        method: Some(head.method.clone()),
        path: Some(head.path.clone()),
        headers: Some(hdrs),
        b64: Some(B64.encode(&head.body)),
        ..Frame::default()
    };
    sessions.start(tx.clone(), frame);

    let mut status: u16 = 200;
    let mut content_type = "application/json".to_string();
    let mut head_sent = false;
    let mut buffered: Vec<u8> = Vec::new();
    let mut wrote_any = false;
    let mut last_err: Option<(u16, String)> = None;

    while let Some(v) = rx.recv().await {
        let kind = v.get("t").and_then(|t| t.as_str()).unwrap_or("");
        match kind {
            "resp_head" => {
                status = v.get("status").and_then(|s| s.as_u64()).unwrap_or(200) as u16;
                content_type = v
                    .get("headers")
                    .and_then(|h| h.get("Content-Type"))
                    .and_then(|c| c.as_str())
                    .unwrap_or("application/json")
                    .to_string();
                if wants_stream {
                    let _ = io
                        .write_all(format!("HTTP/1.1 {status} {}\r\n", status_text(status)).as_bytes())
                        .await;
                    let _ = io
                        .write_all(format!("content-type: {content_type}\r\n").as_bytes())
                        .await;
                    let _ = io.write_all(b"transfer-encoding: chunked\r\nconnection: close\r\n\r\n").await;
                    head_sent = true;
                }
            }
            "resp_body" => {
                let raw = B64
                    .decode(v.get("b64").and_then(|b| b.as_str()).unwrap_or(""))
                    .unwrap_or_default();
                if wants_stream && head_sent {
                    wrote_any = true;
                    let _ = io
                        .write_all(format!("{:x}\r\n", raw.len()).as_bytes())
                        .await;
                    let _ = io.write_all(&raw).await;
                    let _ = io.write_all(b"\r\n").await;
                } else {
                    buffered.extend_from_slice(&raw);
                }
            }
            "err" => {
                let code = v
                    .get("err_code")
                    .and_then(|c| c.as_str())
                    .unwrap_or("stub_error")
                    .to_string();
                let msg = v
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_string();
                last_err = Some((400, json!({"error":{"message":msg,"type":"stub_error","code":code}}).to_string()));
            }
            "resp_end" => {
                let end_status = v.get("status").and_then(|s| s.as_u64()).unwrap_or(0) as u16;
                if end_status != 0 {
                    status = end_status;
                }
                break;
            }
            _ => {}
        }
    }

    if wants_stream && head_sent {
        if wrote_any {
            let _ = io.write_all(b"0\r\n\r\n").await;
        } else if let Some((_, body)) = last_err {
            let _ = write_plain(&mut io, status, &body, "application/json").await;
        }
        let _ = io.flush().await;
        return;
    }
    if !buffered.is_empty() {
        let _ = write_plain(&mut io, status, &String::from_utf8_lossy(&buffered), &content_type).await;
    } else if let Some((_, body)) = last_err {
        let _ = write_plain(&mut io, status, &body, "application/json").await;
    } else {
        let _ = write_plain(
            &mut io,
            status,
            &json!({"error":{"message":"引擎没有返回内容","type":"stub_error","code":"empty_upstream"}}).to_string(),
            "application/json",
        )
        .await;
    }
    let _ = io.flush().await;
}

/// 证书/私钥文件变了就重新装载（轮换不重启）。变了但装不上 → **保持旧的**继续服务。
async fn watch_cert(
    acceptor: Arc<RwLock<TlsAcceptor>>,
    paths: (String, String),
    warn_days: i64,
) {
    let mut last: Option<(Option<i64>, Option<i64>, usize, usize)> = None;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        let cur = match (std::fs::metadata(&paths.0), std::fs::metadata(&paths.1)) {
            (Ok(a), Ok(b)) => (mtime_secs(&a), mtime_secs(&b), a.len() as usize, b.len() as usize),
            _ => continue,
        };
        if last == Some(cur) {
            continue;
        }
        last = Some(cur);
        match build_server_config(&paths.0, &paths.1, now_unix()) {
            Ok((sc, info)) => {
                announce(&info, warn_days, now_unix());
                *acceptor.write().await = TlsAcceptor::from(Arc::new(sc));
                eprintln!("[stubd] 本机入口证书已热加载（轮换不需要重启进程）");
            }
            Err(e) => eprintln!(
                "[stubd] 本机入口证书热加载失败，继续用旧证书：{e}\n  \
                 （新证书装不上就不换：宁可服务旧证书，也不要本机入口当场掉线）"
            ),
        }
    }
}

fn mtime_secs(m: &std::fs::Metadata) -> Option<i64> {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn state_dir_hint(cert: &str) -> String {
    PathBuf::from(cert)
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ".".to_string())
}

fn local_fingerprint_hint(listen: &str) -> String {
    format!("见本机入口启动日志（{listen}）")
}

fn engine_max_concurrency(cfg: &Config) -> usize {
    cfg.engines
        .first()
        .map(|e| e.max_concurrency)
        .unwrap_or(cfg.max_concurrency)
        .max(1)
}

fn engine_timeout_ms(cfg: &Config) -> u64 {
    cfg.engines
        .first()
        .map(|e| e.timeout_ms)
        .unwrap_or(cfg.engine_timeout_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PEM 块切分：证书链两块 + 中间夹注释/空行都得扛住。
    #[test]
    fn pem_blocks_tolerate_wrapping_and_chains() {
        let der = vec![1u8, 2, 3, 4];
        let b = B64.encode(&der);
        let text = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n\n\
             -----BEGIN CERTIFICATE-----\n{}\n\n-----END CERTIFICATE-----\n",
            b, b
        );
        let got = pem_blocks(&text).expect("parse");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "CERTIFICATE");
        assert_eq!(got[0].1, der);
        // PKCS#8 私钥块也要认
        let text2 = format!("-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n", b);
        let got2 = pem_blocks(&text2).expect("parse key");
        assert_eq!(got2[0].0, "PRIVATE KEY");
        // 缺 END 必须报错，不能半块当整块
        assert!(pem_blocks("-----BEGIN CERTIFICATE-----\nYQ==\n").is_err());
    }

    /// 日期换算不能引 chrono，但也不能算错一天：跨年/闰年都算一遍。
    #[test]
    fn utc_parsing_is_exactly_right() {
        assert_eq!(parse_utc("1970-01-01 00:00:00Z"), Some(0));
        assert_eq!(parse_utc("2000-02-29 12:00:00Z"), Some(951825600));
        assert_eq!(parse_utc("2024-01-01 00:00:00Z"), Some(1_704_067_200));
        // 2034-06-16 12:00:00Z = 2034072000（date -u -d '2034-06-16T12:00:00Z' +%s）
        assert_eq!(parse_utc("2034-06-16 12:00:00Z"), Some(2_034_072_000));
        assert_eq!(parse_utc("不是一年"), None);
        // 30 天预警线在长期证书上不该触发：这正是「不靠 90 天证书」的那条要求
        let far = parse_utc("2034-06-16 12:00:00Z").unwrap();
        let soon = parse_utc("2024-01-31 00:00:00Z").unwrap();
        let now = parse_utc("2024-01-01 00:00:00Z").unwrap();
        assert!(days_left("2034-06-16 12:00:00Z", now).unwrap() > 30);
        assert!(days_left("2024-01-31 00:00:00Z", now).unwrap() <= 30);
        assert!(far > soon);
    }

    /// 令牌比较：长度相同但内容不同必须失败；前缀写法都要认。
    #[test]
    fn token_check_is_not_a_prefix_match() {
        assert!(token_ok(Some("Bearer abc123"), "abc123"));
        assert!(token_ok(Some("abc123"), "abc123"));
        assert!(!token_ok(Some("Bearer abc12"), "abc123"));
        assert!(!token_ok(Some("Bearer abc1234"), "abc123"));
        assert!(!token_ok(Some("Bearer xbc123"), "abc123"));
        assert!(!token_ok(None, "abc123"));
    }

    #[test]
    fn status_text_covers_the_codes_this_endpoint_emits() {
        assert_eq!(status_text(429), "Too Many Requests");
        assert_eq!(status_text(401), "Unauthorized");
        assert_eq!(status_text(404), "Not Found");
    }
}
