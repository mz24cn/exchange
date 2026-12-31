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
//! # 本机入口的传输：明文环回是默认，HTTPS 要证书（需求 9 的口径修正）
//!
//! 两条形态，取决于有没有证书：
//!
//! * **没配证书 → 明文 HTTP，且只允许绑环回**（`127.0.0.1:19191`）。这是默认形态，
//!   与 ollama/vLLM 本机口的心智一致：调用方（`curl`、openai sdk、任意 OpenAI 兼容
//!   客户端）**不需要做任何信任动作**。代价要说清楚：同机其他进程 / 用 host network
//!   的容器也能连进来，所以令牌仍然建议配（`local_token_env`）。
//! * **配了 `local_cert`/`local_key` → HTTPS**。两条来路：
//!   ① **公共 CA 签的证书**（Let's Encrypt 等，SAN 要覆盖客户端连接时用的名字）——
//!      这是**首选**：通用客户端本来就信它，零配置；
//!   ② `scripts/gen-local-cert.sh` 自签的长期 CA + 长期叶子（10 年 CA / 2 年叶子，
//!      SAN 含 `IP:127.0.0.1`、`IP:::1`、`DNS:localhost` 加 provider 自己的域名/IP）——
//!      **要求调用方显式信任那张 CA**（`--cacert` / `SSL_CERT_FILE` /
//!      `REQUESTS_CA_BUNDLE` / `NODE_EXTRA_CA_CERTS` / 系统信任库）。别人机器上的
//!      通用应用做不到这一点，所以 ② 是兜底路线而不是默认路线，别把它当主路径宣传。
//! * 非环回绑定（`0.0.0.0`、局域网 IP）必须 **HTTPS + 访问令牌**，缺一启动就失败：
//!   明文过网等于把令牌和这台机器的引擎一起送出去。
//! * **轮换**：换叶子不需要动客户端（CA 不变）——`gen-local-cert.sh --rotate-leaf`
//!   重签 `leaf.crt|leaf.key`，桩这边**热加载**（见 `watch_cert`），不用重启进程；
//!   已经过期的证书直接拒绝加载——过期的本机入口只会让客户端报一堆无法解释的 TLS 错误。
//!
//! 桩连**卫星**那条 TLS（wss）是另一条信任路径：内嵌 CA + 目录里的 `spki_sha256` pin，
//! 两边不共用信任根，也都没有「跳过验证」开关（见 `httpclient.rs` / `satdir.rs`）。
use crate::config::Config;
use crate::enginepool::Pool;
use crate::frames::{Frame, T_REQ};
use crate::relay::Relay;
use crate::session::Sessions;
use crate::ChanRuntime;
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
/// 请求体上限，与 hello 里申报的 `max_body_bytes` 一致（卫星按申报值过滤，两边同一个数）。
/// 2026-12-27：4 MiB → 32 MiB，与卫星 `[consumer] max_request_bytes`、隧道 `max_body_bytes`
/// 同高。再往上要先看 stun：请求体在 `req` 帧里不分片，且 tungstenite 消息默认上限 64 MiB。
const MAX_BODY_BYTES: i64 = 32 * 1024 * 1024;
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
            format!(
                "{pre}{yy}-{}-{} {}:{}:{}Z",
                &rest[0..2],
                &rest[2..4],
                &rest[4..6],
                &rest[6..8],
                &rest[8..10]
            )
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

#[derive(Debug)]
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
        let n = io
            .read(&mut byte)
            .await
            .map_err(|e| anyhow!("读请求头: {e}"))?;
        if n == 0 {
            return Err(anyhow!("连接在请求头之前关闭"));
        }
        buf.push(byte[0]);
        // 明文口被 TLS 客户端敲：必须当场说破，不能让它变成"读取请求头: 无效的 HTTP
        // version 格式"那种谁都对不上号的报错。TLS 记录首字节是 0x16（旧式兼容 ClientHello
        // 是 0x80）；只可能出现在**第一个**字节上，所以判断就在第一次迭代里。
        if buf.len() == 1 && (buf[0] == 0x16 || buf[0] == 0x80) {
            return Err(anyhow!(
                "这个入口是明文 HTTP，而对端发来的是 TLS ClientHello（首字节 0x16）。\n  \
                 要么把连接地址写成 http://127.0.0.1:19191，要么给桩配 local_cert/local_key \
                 起 HTTPS（配了证书，这个口就只走 TLS）"
            ));
        }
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
        return Err(anyhow!("请求体 {want} 字节 > 上限 {} 字节", MAX_BODY_BYTES));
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
            let n = io
                .read(&mut chunk)
                .await
                .map_err(|e| anyhow!("读请求体: {e}"))?;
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

/// `host:port` 里取 host（`[::1]:19191` 这种带方括号的也认）。取不出来时**不当环回**，
/// 保守一点：宁可让调用方显式写对，也不要"看着像环回就明文绑出去"。
fn listen_host(listen: &str) -> &str {
    match listen.rsplit_once(':') {
        Some((h, _)) => h.trim().trim_start_matches('[').trim_end_matches(']'),
        None => listen.trim(),
    }
}

/// 本机入口走 HTTPS 还是明文：**两个都在 = HTTPS；两个都不在 = 明文**。
///
/// 只有两种"配错了"是硬错误，不是降级：
/// * 只有一半（多半是拼错路径）——静默降级成明文会把「我以为上了 TLS」这件事藏起来；
/// * 明文却绑非环回——同网段谁都能花这台机器的引擎，令牌还会明文过网。
/// 本机口的渠道选择也接受查询参数 `?channel=`（curl 手测时比加 header 省事）。
fn query_channel(path: &str) -> Option<&str> {
    let (_, q) = path.split_once('?')?;
    q.split('&').find_map(|kv| kv.strip_prefix("channel="))
}

/// 本机直连口上的一路渠道：一份 Sessions（source=local）+ 给人看的引擎名 + 渠道标签。
struct LocalChan {
    label: Option<String>,
    engine_name: String,
    sessions: Arc<Sessions>,
}

fn https_mode(cert_exists: bool, key_exists: bool, loopback: bool) -> Result<bool, &'static str> {
    if cert_exists != key_exists {
        return Err("证书只有一半：要么两个都指对，要么两个都别配");
    }
    if !cert_exists && !loopback {
        return Err("明文只允许绑环回：非环回必须配 local_cert/local_key");
    }
    Ok(cert_exists)
}

/// 把 `[local]` 配置变成一台真在监听的本机入口：**有证书 = HTTPS，没证书 = 明文 HTTP**。
///
/// 返回 `Ok(None)` 只有一种情况：`--no-local` / `STUB_LOCAL_DISABLE=1` 显式关掉。
/// 返回 `Err` 表示"配了但要不起"（端口被占、证书只有一半、明文却要绑非环回、
/// 证书过期、密钥不匹配）——调用方照常跑卫星隧道，但必须把原因原样打出来。
pub async fn start(
    cfg: Arc<Config>,
    chans: Arc<Vec<ChanRuntime>>,
    pool: Pool,
    relay: Option<Arc<Relay>>,
) -> Result<Option<tokio::task::JoinHandle<()>>> {
    if !cfg.local_enabled {
        eprintln!("[stubd] 本机入口：已按配置关闭（--no-local）；本机应用要直连请去掉这个开关。");
        return Ok(None);
    }
    let cert_exists = Path::new(&cfg.local_cert).is_file();
    let key_exists = Path::new(&cfg.local_key).is_file();
    let loopback = crate::config::host_is_loopback(listen_host(&cfg.local_listen));
    let tls_on = match https_mode(cert_exists, key_exists, loopback) {
        Ok(v) => v,
        Err(why) => {
            return Err(anyhow!(
                "本机入口不起（{why}）：cert={} exists={cert_exists}, key={} exists={key_exists}\n  \
                 要 HTTPS：把 local_cert/local_key 指向一张覆盖「客户端连接时用的名字」的证书\n  \
                 （公共 CA 签的最好，通用客户端零配置；自签用 scripts/gen-local-cert.sh --state-dir {}，\n  \
                 但那样调用方必须显式信任那张 CA）；\n  \
                 要明文：两个都别配，并把 local_listen 留在 {want}。\n  \
                 （卫星隧道不受影响：这一条只影响本机应用直连。）",
                cfg.local_cert,
                cfg.local_key,
                state_dir_hint(&cfg.local_cert),
                want = crate::config::DEFAULT_LOCAL_LISTEN
            ));
        }
    };
    if !tls_on {
        eprintln!(
            "[stubd] 本机入口：没有证书文件（cert={} key={}），本次按**明文 HTTP** 起，只绑环回；\
             卫星隧道不受影响。\n  \
             要转 HTTPS：① local_cert/local_key 填一张覆盖连接名字的证书（公共 CA 签的最省事：通用客户端\n  \
             零配置）；② 或 scripts/gen-local-cert.sh --state-dir {} --san IP:127.0.0.1 --san DNS:localhost\n  \
             自签长期 CA —— 走这条，调用方必须显式信任那张 CA，第三方应用做不到，所以它不是默认路线。",
            cfg.local_cert,
            cfg.local_key,
            state_dir_hint(&cfg.local_cert)
        );
    }
    // HTTPS 才有 acceptor 与证书热加载任务；明文没有证书可轮转。
    let (acceptor, cert_note, cert_fp) = if tls_on {
        let (server_cfg, info) = build_server_config(&cfg.local_cert, &cfg.local_key, now_unix())?;
        announce(&info, cfg.local_warn_days, now_unix());
        let acc = Arc::new(RwLock::new(TlsAcceptor::from(Arc::new(server_cfg))));
        let cert_for_watch = (cfg.local_cert.clone(), cfg.local_key.clone());
        let warn_days = cfg.local_warn_days;
        let acceptor_for_watch = acc.clone();
        // 热加载：轮换叶子不需要重启（见模块头「轮换」）。
        tokio::spawn(async move {
            watch_cert(acceptor_for_watch, cert_for_watch, warn_days).await;
        });
        let note = Arc::new(format!(
            "{}（有效期至 {}）",
            info.path,
            if info.not_after.is_empty() {
                "读不到"
            } else {
                info.not_after.as_str()
            }
        ));
        (Some(acc), note, info.fingerprint.clone())
    } else {
        (None, Arc::new("明文（无证书）".to_string()), String::new())
    };

    // 先探端口再绑：同机 satnetd 占着 0.0.0.0:19191 时，桩绑环回会成功但没人连得到桩
    // （用户连到的还是 satnetd）。绑成功不代表这个端口能用。
    if let Some(holder) = public_port_taken(&cfg.local_listen) {
        return Err(anyhow!("{}", port_taken_error(&cfg.local_listen, &holder)));
    }
    let listener = tokio::net::TcpListener::bind(&cfg.local_listen)
        .await
        .map_err(|e| anyhow!("本机入口绑 {} 失败：{e}", cfg.local_listen))?;
    let actual = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| cfg.local_listen.clone());

    // 一路渠道 = 一份 Sessions（source=local）+ 共享的引擎级闸。
    // 注意 `pool` 是从 main 传进来的同一个池：本机直连口和卫星隧道共用一份名额，
    // 每条渠道各自一把闸（闸按引擎 scope 记账），互不叠加。
    // 台账按渠道分文件（`ledger_path_for`）：append 写，两路追同一个文件会交错成对不上号。
    let locals: Arc<Vec<LocalChan>> = Arc::new(
        chans
            .iter()
            .map(|c| LocalChan {
                label: c.label.clone(),
                engine_name: c.engine.name().to_string(),
                sessions: Arc::new(
                    Sessions::new(
                        c.engine.clone(),
                        pool.clone(),
                        c.spec.engine.max_concurrency.max(1),
                        cfg.body_chunk_bytes,
                        cfg.ledger_path_for(&c.spec),
                        c.spec.engine.timeout_ms,
                        c.naming.clone(),
                        "local",
                    )
                    .with_channel(c.label.clone()),
                ),
            })
            .collect(),
    );
    if locals.len() > 1 {
        eprintln!(
            "[stubd] 本机直连口默认走**主渠道**（{}）；要指定哪一路，请求头带 `X-Satnet-Channel: <id>`\n  \
             —— 可用的渠道：{}。不在桩侧按模型猜渠道：选路是卫星/中心的事，桩只认标签。",
            locals[0].label.as_deref().unwrap_or("default"),
            locals.iter().map(|l| l.label.clone().unwrap_or_else(|| "-".into())).collect::<Vec<_>>().join(", ")
        );
    }

    let token = cfg.local_token.clone();
    let token_env = cfg.local_token_env.clone();
    let engine_name = locals[0].engine_name.clone();

    let scheme = if tls_on { "https" } else { "http" };
    eprintln!(
        "[stubd] 本机直连入口：{scheme}://{actual}/v1/models（鉴权={}）；\
         与卫星隧道共用同一道引擎闸（scope={}）；{}",
        if token.is_empty() {
            "无（仅环回）"
        } else {
            token_env.as_str()
        },
        locals
            .iter()
            .map(|l| l.sessions.scope().to_string())
            .collect::<Vec<_>>()
            .join(","),
        if tls_on {
            format!(
                "证书 {cert_note} sha256={}…",
                cert_fp.get(..16).unwrap_or(&cert_fp)
            )
        } else {
            "明文（仅环回）：建议仍配 local_token_env 的令牌 —— 同机其他进程/容器也能连进来"
                .to_string()
        }
    );

    if let Some(r) = &relay {
        let n = r.target_labels().len();
        eprintln!(
            "[stubd] 消费中继：relay={}（凭据只从环境变量 {} 读，值是**中心发的 apikey**）；\
             退回本机引擎={}；一单上限 {} ms；当前候选卫星 {} 台{}。",
            r.want(),
            r.token_env(),
            if r.fallback_engine() { "开" } else { "关" },
            cfg.relay_timeout_ms,
            n,
            if n == 0 {
                "（目录还没给出候选，先跑 stubd --print-dir）"
            } else {
                ""
            }
        );
    }

    let relay_for_api = relay.clone();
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
            let acceptor = match acceptor.clone() {
                Some(a) => Some(a.read().await.clone()),
                None => None,
            };
            let locals = locals.clone();
            let relay = relay_for_api.clone();
            let token = token.clone();
            let engine_name = engine_name.clone();
            let actual_for_log = actual.clone();
            let cert_note = cert_note.clone();
            seq = seq.wrapping_add(1);
            let sid = format!("local-{sid_base}-{seq}");
            tokio::spawn(async move {
                let io = match acceptor {
                    // 明文（只可能绑环回）：直接读 HTTP 报文，不做 TLS 握手。
                    None => Sess::Plain(tcp),
                    Some(acc) => {
                        let ho = tokio::time::timeout(
                            std::time::Duration::from_secs(HANDSHAKE_TIMEOUT_SECS),
                            acc.accept(tcp),
                        );
                        match ho.await {
                            Err(_) => {
                                eprintln!("[stubd] 本机入口：{peer} TLS 握手超时（客户端在敲 http:// 还是证书没信任？）");
                                return;
                            }
                            Ok(Err(e)) => {
                                // 绝大多数是「客户端没信任这张 CA」——把出路说清楚，而不是只留一句 alert
                                eprintln!(
                                    "[stubd] 本机入口：{peer} TLS 握手失败：{e}\n  \
                                     ① 客户端信任这张 CA：curl --cacert <ca.crt> / SSL_CERT_FILE / \
                                     REQUESTS_CA_BUNDLE / NODE_EXTRA_CA_CERTS（Java: -Djavax.net.ssl.trustStore）；\n  \
                                     ② 不想让调用方做任何信任动作：把 local_cert/local_key 换成**公共 CA 签的**\n  \
                                     证书（通用客户端零配置）；③ 或退回明文环回（两个都不配，只绑 127.0.0.1）。\n  \
                                     本端证书 {cert_note}；监听 {actual_for_log}"
                                );
                                return;
                            }
                            Ok(Ok(s)) => Sess::Tls(s),
                        }
                    }
                };
                handle_conn(io, locals, relay, token, engine_name, sid).await;
            });
        }
    });
    Ok(Some(handle))
}

/// 本机入口的连接：明文（只可能环回）或 TLS。`handle_conn` 不必知道是哪一种。
enum Sess {
    Plain(tokio::net::TcpStream),
    Tls(tokio_rustls::server::TlsStream<tokio::net::TcpStream>),
}

impl tokio::io::AsyncRead for Sess {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match std::pin::Pin::into_inner(self) {
            Sess::Plain(s) => std::pin::Pin::new(s).poll_read(cx, buf),
            Sess::Tls(s) => std::pin::Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl tokio::io::AsyncWrite for Sess {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match std::pin::Pin::into_inner(self) {
            Sess::Plain(s) => std::pin::Pin::new(s).poll_write(cx, buf),
            Sess::Tls(s) => std::pin::Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match std::pin::Pin::into_inner(self) {
            Sess::Plain(s) => std::pin::Pin::new(s).poll_flush(cx),
            Sess::Tls(s) => std::pin::Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match std::pin::Pin::into_inner(self) {
            Sess::Plain(s) => std::pin::Pin::new(s).poll_shutdown(cx),
            Sess::Tls(s) => std::pin::Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// 一条连接：读一个请求 → 走 Sessions（同一道闸、同一份台账）→ 回 HTTP。
async fn handle_conn<S>(
    mut io: S,
    locals: Arc<Vec<LocalChan>>,
    relay: Option<Arc<Relay>>,
    token: String,
    engine_name: String,
    sid: String,
) where
    S: AsyncReadExt + AsyncWriteExt + Unpin,
{
    let head = match read_head(&mut io).await {
        Ok(h) => h,
        Err(e) => {
            // 运维侧必须看得见：这条同时覆盖了"明文口被 TLS 客户端敲"这种只有现场才知道的
            // 误配，只回给客户端一个 400 等于把线索丢了。
            eprintln!("[stubd] 本机入口：{sid} 请求头读不了：{e}");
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
        let caps: Vec<crate::enginepool::Capacity> =
            locals.iter().map(|l| l.sessions.capacity()).collect();
        let us = |v: u64| v as usize;
        let _ = write_plain(
            &mut io,
            200,
            &json!({
                "ok": true,
                "engine": engine_name,
                // 一台桩多条渠道：容量是按路相加的，scope 逐路列出（逗号分隔，与上报帧一致）
                "scope": caps.iter().map(|c| c.scope.clone()).collect::<Vec<_>>().join(","),
                "channels": locals.iter().map(|l| json!({
                    "channel": l.label.clone().unwrap_or_default(),
                    "engine": l.engine_name.clone(),
                    "scope": l.sessions.scope().to_string(),
                })).collect::<Vec<_>>(),
                "max_concurrency": caps.iter().map(|c| c.max).sum::<usize>(),
                "active": caps.iter().map(|c| c.active).sum::<usize>(),
                "admitted": us(caps.iter().map(|c| c.admitted).sum()),
                "rejected": us(caps.iter().map(|c| c.rejected).sum()),
                "peak": caps.iter().map(|c| c.peak).sum::<usize>(),
                "holders": caps.iter().flat_map(|c| c.holders.clone()).collect::<Vec<_>>(),
                // 消费中继那一段：只有聚合计数与候选列表，永远没有凭据本身。
                "relay": relay.as_ref().map(|r| r.status()).unwrap_or(json!(null)),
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

    // 渠道选择（本机口）：**只认显式标签**，不按模型名猜渠道。选路是卫星/中心的事；
    // 桩自己按模型名挑引擎，等于把「这一单结算到哪条渠道」变成桩的临时决定。
    let want = head
        .header("x-satnet-channel")
        .or_else(|| query_channel(&head.path))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty() && v != "-");
    let idx = match want.as_deref() {
        // 没写 channel：走名字叫 `default` 的那一路（顶层老键的续身）；没有 default 才退回
        // 第一段。**不是「主渠道」**：渠道之间平等，只是老机器的流水一直在那条上。
        None => locals
            .iter()
            .position(|l| l.label.as_deref() == Some("default"))
            .unwrap_or(0),
        Some(w) => match locals.iter().position(|l| l.label.as_deref() == Some(w)) {
            Some(i) => i,
            None => {
                let have: Vec<&str> = locals.iter().filter_map(|l| l.label.as_deref()).collect();
                let _ = write_plain(
                    &mut io,
                    503,
                    &json!({"error":{"message":format!(
                        "这一桩的渠道是 {have:?}，没有 channel={w}（本机口按显式标签走那一路，不会换一路去顶）"),
                        "type":"stub_error","code":"channel_unavailable"}})
                        .to_string(),
                    "application/json",
                )
                .await;
                return;
            }
        },
    };
    let sessions = locals[idx].sessions.clone();
    let engine_name = locals[idx].engine_name.clone();

    let mut hdrs = BTreeMap::new();
    if let Some(v) = head.header("x-satnet-timeout-ms") {
        hdrs.insert("x-satnet-timeout-ms".to_string(), v.to_string());
    }
    let frame = Frame {
        // 带标签出去（`[[channels]]` 写法）：桩内按标签选引擎，台账/结算都落在这一路。
        channel: locals[idx].label.clone(),
        t: T_REQ.to_string(),
        sid: Some(sid.clone()),
        method: Some(head.method.clone()),
        path: Some(head.path.clone()),
        headers: Some(hdrs),
        b64: Some(B64.encode(&head.body)),
        ..Frame::default()
    };

    // 这一单往哪儿走。中继（桩 → 卫星）在前，本机引擎在后：两路用的是同一套帧语义与同一段
    // 出口渲染，调用方看不出差别。
    //
    // 只试一次中继，回退的条件卡在两条同时成立：
    //   ① 一个字节都还没发给调用方（状态行都没发出去 —— 见 pump 的注释）；
    //   ② 卫星的回话属于「排不出算力」这一类（404/408/429/5xx）。
    // 401/403/400 一类不回退：把「这张 key 没被授权」洗成「本机引擎跑通了」是最难查的故障 ——
    // 调用方拿到了回答，而平台上没有这一单，钱也没走到任何地方。
    let via_relay = relay
        .as_ref()
        .map(|r| r.want_target(&head.method, &head.path))
        .unwrap_or(false);
    let may_fall_back = relay.as_ref().map(|r| r.fallback_engine()).unwrap_or(false);
    let mut attempt = 0u8;
    let out = loop {
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        if attempt == 0 && via_relay {
            if let Some(r) = relay.clone() {
                r.start(tx, frame.clone());
            }
        } else {
            // 注意 `pool` 是从 main 传进来的同一个池：本机直连口和卫星隧道共用一份名额。
            sessions.start(tx, frame.clone());
        }
        let out = pump(&mut io, &mut rx, wants_stream).await;
        if attempt == 0
            && via_relay
            && may_fall_back
            && !out.committed
            && crate::relay::retry_local(out.status)
        {
            eprintln!(
                "[stubd] 本机入口：卫星这一路回 {} 且没有吐字节给调用方 —— 退回本机引擎（{engine_name}）",
                out.status
            );
            if let Some(r) = &relay {
                r.note_fallback();
            }
            attempt = 1;
            continue;
        }
        break out;
    };
    finish(&mut io, out).await;
}

/// 一次尝试（中继或本机引擎）的产出。
struct Packed {
    status: u16,
    content_type: String,
    buffered: Vec<u8>,
    last_err: Option<(u16, String)>,
    /// 已经给调用方发过状态行/字节 = 这一单只能这么跑完了。
    committed: bool,
    /// 上游给过 `resp_head` = 状态码是上游给的，桩不许替它改（见 `session.rs` 同一段注释）。
    /// 没给过 = 这一单**根本没到上游**（连不上、地址端口写错），此时 200 是桩自己编的。
    head_seen: bool,
}

/// 把 resp_head / resp_body / resp_end / err 渲染成给本机应用的 HTTP。
///
/// **状态行推迟到第一个响应字节**才发。理由不是好看：中继那条路允许在「卫星排不出算力」时
/// 退回本机引擎，而状态行一旦发出去就没有第二路可走。流式客户端在第一个 token 之前本来也
/// 没有内容可渲染，所以这个推迟不会让任何人多等一个 RTT。
async fn pump<S>(io: &mut S, rx: &mut mpsc::UnboundedReceiver<Value>, wants_stream: bool) -> Packed
where
    S: AsyncReadExt + AsyncWriteExt + Unpin,
{
    let mut p = Packed {
        status: 200,
        content_type: "application/json".to_string(),
        buffered: Vec::new(),
        last_err: None,
        committed: false,
        head_seen: false,
    };
    while let Some(v) = rx.recv().await {
        let kind = v.get("t").and_then(|t| t.as_str()).unwrap_or("");
        match kind {
            "resp_head" => {
                p.status = v.get("status").and_then(|s| s.as_u64()).unwrap_or(200) as u16;
                p.head_seen = true;
                p.content_type = v
                    .get("headers")
                    .and_then(|h| h.get("Content-Type"))
                    .and_then(|c| c.as_str())
                    .unwrap_or("application/json")
                    .to_string();
            }
            "resp_body" => {
                let raw = B64
                    .decode(v.get("b64").and_then(|b| b.as_str()).unwrap_or(""))
                    .unwrap_or_default();
                if raw.is_empty() {
                    continue;
                }
                if wants_stream {
                    if !p.committed {
                        let _ = io
                            .write_all(
                                format!("HTTP/1.1 {} {}\r\n", p.status, status_text(p.status))
                                    .as_bytes(),
                            )
                            .await;
                        let _ = io
                            .write_all(format!("content-type: {}\r\n", p.content_type).as_bytes())
                            .await;
                        let _ = io
                            .write_all(b"transfer-encoding: chunked\r\nconnection: close\r\n\r\n")
                            .await;
                        p.committed = true;
                    }
                    let _ = io
                        .write_all(format!("{:x}\r\n", raw.len()).as_bytes())
                        .await;
                    let _ = io.write_all(&raw).await;
                    let _ = io.write_all(b"\r\n").await;
                } else {
                    p.buffered.extend_from_slice(&raw);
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
                // 上游（卫星/引擎）在帧里带了状态码就用它的；没有就按协议错误算 400。
                let st = v.get("status").and_then(|s| s.as_u64()).unwrap_or(0) as u16;
                p.last_err = Some((
                    if st == 0 { 400 } else { st },
                    json!({"error":{"message":msg,"type":"satnet_error","code":code}}).to_string(),
                ));
            }
            "resp_end" => {
                let end_status = v.get("status").and_then(|s| s.as_u64()).unwrap_or(0) as u16;
                if end_status != 0 {
                    p.status = end_status;
                }
                // 桩自己的 Sessions 在「引擎压根没接上」这类结局里也是用 resp_end 收尾的
                // （`session.rs` 的 Done 分支：status 沿用 head_status，没有 head 就是 200，
                // 真正的死因放在 err_code/message 里）。这里只读 status 就等于把
                // 「连接 127.0.0.1:8080 失败」洗成「上游没有返回内容」，还顺手把状态码留成 200 ——
                // 调用方拿到一个没有 choices 的 200，看起来就是「返回空」。
                //
                // 卫星侧对同一组帧早就是这么判的（`satnetd/src/consumer.rs`：end_err 且没 head ⇒ 502）。
                // 本机口和隧道口必须是同一套判定，否则同一台桩、同一笔失败，两条路给出两种答案。
                let code = v
                    .get("err_code")
                    .and_then(|c| c.as_str())
                    .filter(|s| !s.is_empty());
                if let Some(code) = code {
                    if !p.committed && p.buffered.is_empty() {
                        // 没 head = 没到上游，200 是桩编的，改 502；有 head = 上游给的状态码，不改。
                        let st = if p.head_seen { p.status } else { 502 };
                        p.status = st;
                        let msg = v
                            .get("message")
                            .filter(|m| m.is_string() && !m.as_str().unwrap_or("").is_empty())
                            .and_then(|m| m.as_str())
                            .unwrap_or(code);
                        p.last_err = Some((
                            st,
                            json!({"error":{"message":msg,"type":"stub_error","code":code}})
                                .to_string(),
                        ));
                    }
                }
                break;
            }
            _ => {}
        }
    }
    p
}

async fn finish<S>(mut io: S, p: Packed)
where
    S: AsyncWriteExt + Unpin,
{
    if p.committed {
        let _ = io.write_all(b"0\r\n\r\n").await;
        let _ = io.flush().await;
        return;
    }
    if !p.buffered.is_empty() {
        let _ = write_plain(
            &mut io,
            p.status,
            &String::from_utf8_lossy(&p.buffered),
            &p.content_type,
        )
        .await;
    } else if let Some((_, body)) = &p.last_err {
        let _ = write_plain(&mut io, p.status, body, "application/json").await;
    } else {
        // 一个字节都没回来，就不能报成功：`200 + 没有 choices` 在调用方那里等于「返回空」，
        // 而这不是一个可以重试或报警的信号。上游真给了 4xx（比如卫星回 404 没有货）就保留它。
        let st = if p.status < 400 { 502 } else { p.status };
        let _ = write_plain(
            &mut io,
            st,
            &json!({"error":{"message":"上游没有返回内容","type":"stub_error","code":"empty_upstream"}}).to_string(),
            "application/json",
        )
        .await;
    }
    let _ = io.flush().await;
}

/// 证书/私钥文件变了就重新装载（轮换不重启）。变了但装不上 → **保持旧的**继续服务。
async fn watch_cert(acceptor: Arc<RwLock<TlsAcceptor>>, paths: (String, String), warn_days: i64) {
    let mut last: Option<(Option<i64>, Option<i64>, usize, usize)> = None;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        let cur = match (std::fs::metadata(&paths.0), std::fs::metadata(&paths.1)) {
            (Ok(a), Ok(b)) => (
                mtime_secs(&a),
                mtime_secs(&b),
                a.len() as usize,
                b.len() as usize,
            ),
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

/// 绑之前先探：**这个端口在这台机器上是不是已经被别的进程占着了**。
///
/// 为什么必须主动探，而不是等 bind 报错：19191 是约定的对外入口端口，satnetd 也用它。
/// 同机若跑着 satnetd（绑 `0.0.0.0:19191`），桩绑 `127.0.0.1:19191` 会**成功** ——
/// 用户连上的却仍是 satnetd，现场只看到"配了没反应"。绑成功不等于这个端口能用。
///
/// 顺序很重要：必须**先探再绑**。自己绑上之后再探，wildcard 必然 EADDRINUSE，自证 occupied。
fn public_port_taken(addr: &str) -> Option<String> {
    let port = addr.rsplit(':').next()?.parse::<u16>().ok()?;
    for probe in [format!("0.0.0.0:{port}"), format!("[::]:{port}")] {
        match std::net::TcpListener::bind(&probe) {
            Ok(l) => drop(l),
            // 全网卡或别的地址上有人 → 这个端口不能再当入口用
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return Some(probe),
            // 权限不足、机器没 IPv6 之类：探测不下结论，别把能跑的桩拦死
            Err(_) => {}
        }
    }
    None
}

/// 一条本机入口被拦下的说明。写得长是有意的：撞端口的人最需要知道"该改哪一侧"。
fn port_taken_error(listen: &str, holder: &str) -> String {
    format!(
        "本机入口不起：{listen} 这个端口在这台机器上已被别的进程占用（探测 {holder} 时 EADDRINUSE）。\n  \
         19191 是约定的**对外入口端口**，satnetd 也用它：一台机器上 19191 只能有一个进程。\n  \
         默认部署本来就不冲突 —— satnetd 在卫星机、stubd 在 provider 机，各自 19191。\n  \
         确实要同机（调试）：二选一并让客户端知道端口 ——\n  \
         ① 给桩换端口：--local-listen 127.0.0.1:19192（或 config 的 local_listen）；\n  \
         ② 或给 satnetd 换 listen，并同步更新中心目录里该卫星的 endpoint。"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本机入口的传输形态：两个都在 = HTTPS；都不在且环回 = 明文；
    /// 只有一半、或明文想绑非环回 = 启动失败（不静默降级）。
    // ---- 同机端口归属（19191 是 satnetd 与 stubd 共用的约定入口端口）-------------
    //
    // 桩绑 127.0.0.1:19191 在 satnetd 已绑 0.0.0.0:19191 的机器上会**成功**，于是"看起来
    // 起了、其实没人连得到"。唯一的拦法是绑之前自己去探全网卡层面。
    /// 明文口被 TLS 客户端敲：报错必须当场说破"这一侧没开 TLS"。按 HTTP 解析只会得到
    /// "无效的 HTTP version 格式"，那种报错没人会往端口模式上想。
    #[tokio::test]
    async fn a_tls_client_on_the_plaintext_port_is_named_not_misparsed() {
        for first in [0x16u8, 0x80] {
            let mut cur = std::io::Cursor::new(vec![first, 0x03, 0x01, 0x00, 0x10, 0x01, 0x00]);
            let msg = match read_head(&mut cur).await {
                Ok(h) => panic!("ClientHello 被当成 HTTP 解析了：{h:?}"),
                Err(e) => e.to_string(),
            };
            assert!(msg.contains("明文 HTTP"), "{msg}");
            assert!(msg.contains("ClientHello"), "{msg}");
            assert!(msg.contains("local_cert"), "没给出路：{msg}");
        }
        // 正常请求头照旧解析：首字节判断不能把普通 GET 误吞。
        let mut ok =
            std::io::Cursor::new(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec());
        let head = read_head(&mut ok).await.expect("普通 GET 必须过");
        assert_eq!(head.path, "/healthz");
        assert_eq!(head.method, "GET");
    }

    #[test]
    fn port_taken_probe_sees_another_process_on_the_same_port() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("占一个端口");
        let port = l.local_addr().expect("local_addr").port();
        let got = public_port_taken(&format!("127.0.0.1:{port}"));
        assert!(
            got.as_ref().map(|h| h.contains(&port.to_string())) == Some(true),
            "别的进程占着 {port}，探测必须发现：{got:?}"
        );
        drop(l);
        assert_eq!(
            public_port_taken(&format!("127.0.0.1:{port}")),
            None,
            "释放之后必须认为可用，否则桩自己把自己拦死"
        );
    }

    #[test]
    fn port_taken_probe_does_not_invent_a_conflict() {
        // 端口号都解析不出来时不能报"被占用"——那是配置写错，另一条路径会说清楚。
        assert_eq!(public_port_taken("no-port-here"), None);
        // 说明里必须给出"改哪一侧"，运维才不用猜 satnetd 和 stubd 谁该让路。
        let msg = port_taken_error("127.0.0.1:19191", "0.0.0.0:19191");
        assert!(msg.contains("已被别的进程占用"), "{msg}");
        assert!(msg.contains("satnetd"), "{msg}");
        assert!(msg.contains("19192"), "{msg}");
    }

    #[test]
    fn local_transport_mode_is_explicit_never_a_silent_downgrade() {
        assert_eq!(https_mode(true, true, true), Ok(true));
        assert_eq!(https_mode(true, true, false), Ok(true));
        assert_eq!(https_mode(false, false, true), Ok(false));
        assert!(
            https_mode(false, false, false).is_err(),
            "明文绑非环回必须拒绝"
        );
        assert!(https_mode(true, false, true).is_err(), "证书只一半必须拒绝");
        assert!(https_mode(false, true, true).is_err(), "私钥只一半必须拒绝");
    }

    /// 监听地址里的 host 解析：带方括号的 IPv6 也算对，空/无端口不算环回。
    #[test]
    fn listen_host_handles_ipv6_and_bare_host() {
        assert_eq!(listen_host("127.0.0.1:19191"), "127.0.0.1");
        assert_eq!(listen_host("[::1]:19191"), "::1");
        assert_eq!(listen_host("0.0.0.0:19191"), "0.0.0.0");
        assert_eq!(listen_host("localhost:19191"), "localhost");
        assert_eq!(listen_host("127.0.0.1"), "127.0.0.1");
        assert!(crate::config::host_is_loopback(listen_host("[::1]:19191")));
        assert!(!crate::config::host_is_loopback(listen_host(
            "0.0.0.0:19191"
        )));
    }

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
        let text2 = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            b
        );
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
        assert_eq!(status_text(502), "Bad Gateway");
    }

    // ---- 桩自己这一侧怎么把「失败」写回调用方 ------------------------------------------
    //
    // 现场事故形状：`[[channels]] base = "http://127.0.0.1:8080/v1"` 而本机跑的是
    // ollama:11434 —— 连不上，桩回 `HTTP/1.1 200` + `{"code":"empty_upstream"}`。
    // 调用方看到的是「200 但没有 choices」，也就是「返回空」；而同一笔走卫星 https 口
    // 拿到的是 502 + 「连接 127.0.0.1:8080 失败」。同一台桩两条路两种答案。
    //
    /// 喂一帧一帧的产出，拿回桩写给本机应用的**原始 HTTP 报文**。
    async fn render(frames: Vec<Value>, wants_stream: bool) -> String {
        let (tx, rx) = mpsc::unbounded_channel::<Value>();
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let h = tokio::spawn(async move {
            let mut server = server;
            let mut rx = rx;
            let p = pump(&mut server, &mut rx, wants_stream).await;
            finish(&mut server, p).await;
            let _ = server.flush().await;
            // 关掉写半边，client 才能读到 EOF
            drop(server);
        });
        for f in frames {
            tx.send(f).expect("帧发得出");
        }
        drop(tx);
        let mut out = Vec::new();
        client
            .read_to_end(&mut out)
            .await
            .expect("读到 EOF");
        h.await.expect("渲染任务不 panic");
        String::from_utf8_lossy(&out).to_string()
    }

    #[tokio::test]
    async fn an_engine_that_was_never_reached_is_a_502_with_the_real_reason() {
        let reason = "连接 127.0.0.1:8080 失败（对端没起、地址或端口写错、或中间设备拦了，都走到这句）";
        // 桩的 Sessions 对「连不上」就是这么发帧的：没有 head（head_status 停在 200），
        // 死因在 err_code/message 里 —— 见 session.rs 的 Done 分支。
        let out = render(
            vec![json!({"t":"resp_end","sid":"s1","seq":0,"status":200,
                        "err_code":reason,"message":reason})],
            false,
        )
        .await;
        assert!(out.starts_with("HTTP/1.1 502"), "没到上游不能报成功：{out}");
        assert!(out.contains("127.0.0.1:8080"), "死因被丢了：{out}");
        assert!(
            !out.contains("empty_upstream"),
            "「上游没有返回内容」是假原因：{out}"
        );
    }

    #[tokio::test]
    async fn an_upstream_answer_keeps_its_own_status() {
        // 上游答了（有 head）= 状态码是上游给的，桩不许替它改成 5xx（卫星侧同一套规则）。
        let out = render(
            vec![
                json!({"t":"resp_head","sid":"s1","seq":0,"status":401,
                       "headers":{"Content-Type":"application/json"}}),
                json!({"t":"resp_end","sid":"s1","seq":1,"status":401,
                       "err_code":"key quota exhausted","message":"key quota exhausted"}),
            ],
            false,
        )
        .await;
        assert!(out.starts_with("HTTP/1.1 401"), "上游的状态码被改了：{out}");
        assert!(out.contains("quota exhausted"), "死因被丢了：{out}");
    }

    #[tokio::test]
    async fn a_200_that_carries_no_bytes_is_not_reported_as_success() {
        let out = render(
            vec![
                json!({"t":"resp_head","sid":"s1","seq":0,"status":200,
                       "headers":{"Content-Type":"application/json"}}),
                json!({"t":"resp_end","sid":"s1","seq":1,"status":200,"err_code":""}),
            ],
            false,
        )
        .await;
        assert!(out.starts_with("HTTP/1.1 502"), "200 且一个字节都没有：{out}");
        assert!(out.contains("empty_upstream"), "原因还是空的：{out}");
    }

    #[tokio::test]
    async fn a_real_body_still_passes_through_verbatim() {
        // 反过来：真有正文就必须原样交出去，err_code 是空串（成功单也带这个字段）。
        let body = r#"{"choices":[{"message":{"content":"PONG"}}]}"#;
        let out = render(
            vec![
                json!({"t":"resp_head","sid":"s1","seq":0,"status":200,
                       "headers":{"Content-Type":"application/json"}}),
                json!({"t":"resp_body","sid":"s1","seq":1,"b64":B64.encode(body.as_bytes())}),
                json!({"t":"resp_end","sid":"s1","seq":2,"status":200,"err_code":""}),
            ],
            false,
        )
        .await;
        assert!(out.starts_with("HTTP/1.1 200"), "成功单被改状态码：{out}");
        assert!(out.contains("PONG"), "正文被吃了：{out}");
    }

    #[tokio::test]
    async fn a_no_route_404_keeps_404_instead_of_becoming_502() {
        // 卫星「没有货」那一类：状态码要留着，调用方才知道是路由问题不是引擎故障。
        let out = render(
            vec![json!({"t":"resp_end","sid":"s1","seq":0,"status":404})],
            false,
        )
        .await;
        assert!(out.starts_with("HTTP/1.1 404"), "404 被改成 502：{out}");
        assert!(out.contains("empty_upstream"), "{out}");
    }
}
