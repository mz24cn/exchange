// 最小 HTTP/1.1 客户端：http://（本地引擎）与 https://（第三方 API、或自己开了 TLS 的引擎）
// 两条出站路共用同一套手写报文：
//   - 不引入 reqwest/hyper，保持桩的依赖与体积可控
//   - 支持 chunked 与 EOF 两种结束方式；行读取适配 NDJSON(Ollama) 与 SSE(OpenAI)
//   - https 用 rustls + webpki 内置根证书，验链 + 验主机名，一条都不放宽，也没有「跳过校验」开关。
//     接第三方必须走 https：同一个 `Authorization: Bearer …`，明文发到 443 就等于把 key 送出去。
use anyhow::{anyhow, Context, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::UnixTime;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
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

    /// 整段收进内存，带**硬上限**：给「必须全在手里才能下一步」的场合用（自更新下载
    /// 安装包就是这种 —— 它的 sha256 是同一条连接给的，摘要只有收完才能算）。
    ///
    /// 为什么非要一个上限：装的是**要以 root 跑的字节**，而对端可以吐一个无限流。超了就
    /// 直接断、不返回半截：半截文件的摘要对不上，那时报的是「sha 不符」，反而把真正发生的
    /// 事（流太大）盖掉了。
    pub async fn read_all_bytes(&mut self, max: usize) -> Result<Vec<u8>> {
        let mut out: Vec<u8> = Vec::new();
        if self.chunked {
            // 分帧的响应只能按 chunk 收：pending 里剩下多少就收多少，再要下一块。
            loop {
                while self.pos < self.pending.len() {
                    out.extend_from_slice(&self.pending[self.pos..]);
                    self.pos = self.pending.len();
                }
                if out.len() > max {
                    return Err(anyhow!(
                        "响应体超过 {max} 字节上限：中断读取，不收下这半截东西"
                    ));
                }
                if !self.fill_chunk().await? {
                    break;
                }
            }
            return Ok(out);
        }
        // 非分帧：只能读到 EOF（或对端关掉连接）为止，因此上限就是唯一的护栏。
        loop {
            let buf = self.reader.fill_buf().await.context("读响应流失败")?;
            if buf.is_empty() {
                break;
            }
            let take = std::cmp::min(buf.len(), max.saturating_sub(out.len()) + 1);
            out.extend_from_slice(&buf[..take]);
            self.reader.consume(take);
            if out.len() > max {
                return Err(anyhow!(
                    "响应体超过 {max} 字节上限：中断读取，不收下这半截东西"
                ));
            }
        }
        Ok(out)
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
    let blocks =
        crate::localapi::pem_blocks(&text).map_err(|e| format!("解析 {path} 失败：{e}"))?;
    let mut valid = 0usize;
    for (label, der) in &blocks {
        if label != "CERTIFICATE" {
            continue;
        }
        if roots.add(CertificateDer::from(der.clone())).is_ok() {
            valid += 1;
        }
    }
    Ok((blocks.len(), valid))
}

fn build_roots() -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    install_embedded_ca(&mut roots);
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

// ---------------------------------------------------------------------------
// 内置信任根（选项 A：CA 烧进二进制）与 SPKI 钉扎
// ---------------------------------------------------------------------------

/// 出厂内置的 satnet 卫星 CA（PEM）。**公开材料**：卫星在 19191 上做 TLS 握手时本来
/// 就把链发给每个连接者，它没有保密价值，只有分发价值。
///
/// 为什么烧进二进制而不是让 provider 配 `ca_file`：卫星用的是自建长期 CA，如果每台桩
/// 都要自己拿到那张 CA 并配对路径，"装完连不上"就成了默认体验；而配错的排查成本全在
/// 运维身上。代价要说清楚：**换这张 CA 是一次发版事件**，已装的桩必须重装（滚动窗口见
/// `assets/README.md`），所以 `ca.key` 的保管等级高于一切。
pub const EMBEDDED_CA_PEM: &[u8] = include_bytes!("../assets/satnet-ca.crt");

fn sha256(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().into()
}

fn hex_lower(b: &[u8; 32]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 内置 CA 的证书指纹（`sha256(整张证书 DER)`，hex）。两个不同版本的包可能版本号相同、
/// 信任根不同；现场必须能在 `--print-paths` 里一眼分清装的是哪一份。
pub fn embedded_ca_fingerprint() -> String {
    let text = match std::str::from_utf8(EMBEDDED_CA_PEM) {
        Ok(t) => t,
        Err(_) => return String::new(),
    };
    match crate::localapi::pem_blocks(text) {
        Ok(blocks) => blocks
            .iter()
            .find(|(label, _)| label == "CERTIFICATE")
            .map(|(_, der)| hex_lower(&sha256(der)))
            .unwrap_or_default(),
        Err(_) => String::new(),
    }
}

/// 把内置 CA 装进信任根。装不进去是**构建期事故**（资产被改坏/不是 PEM），必须打印出来：
/// 否则后面全是 UnknownIssuer，而没人会怀疑到编译进二进制的那张证书上。
fn install_embedded_ca(roots: &mut RootCertStore) {
    let text = match std::str::from_utf8(EMBEDDED_CA_PEM) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("[stubd] 内置 CA 不是 UTF-8 PEM：{e}（本次只有公共根）");
            return;
        }
    };
    let blocks = match crate::localapi::pem_blocks(text) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("[stubd] 内置 CA 解析失败：{e}（本次只有公共根）");
            return;
        }
    };
    let mut n = 0usize;
    for (label, der) in &blocks {
        if label != "CERTIFICATE" {
            continue;
        }
        if roots.add(CertificateDer::from(der.clone())).is_ok() {
            n += 1;
        }
    }
    if n == 0 {
        eprintln!("[stubd] 内置 CA 一条都没装进信任根（assets/satnet-ca.crt 里要有证书 PEM）");
    }
    EMBEDDED_N.set(n).ok();
}

/// 内置根实际装入条数（诊断用；`build_roots()` 第一次被调用时填上）。
static EMBEDDED_N: OnceLock<usize> = OnceLock::new();

/// DER 的一个 TLV：返回 `(元素起点, 内容起点, 元素终点)`，全部相对传入切片。
///
/// 只解析桩自己需要的那几种标签，长度字段超过 4 字节的直接拒（证书里不该出现）。
fn tlv(d: &[u8], at: usize) -> Result<(usize, usize, usize), String> {
    let first = *d.get(at).ok_or("DER 截断：读不到 tag")?;
    let l0 = *d.get(at + 1).ok_or("DER 截断：读不到长度")?;
    let (len, hdr) = if l0 < 0x80 {
        (l0 as usize, 2usize)
    } else {
        let n = (l0 & 0x7f) as usize;
        if n == 0 || n > 4 {
            return Err(format!("DER 长度字段不接受（长 {n} 字节）"));
        }
        let mut v = 0usize;
        for i in 0..n {
            let b = *d.get(at + 2 + i).ok_or("DER 截断：长长度不全")?;
            v = (v << 8) | b as usize;
        }
        (v, 2 + n)
    };
    let cs = at + hdr;
    let ce = cs.checked_add(len).ok_or("DER 长度溢出")?;
    if ce > d.len() {
        return Err("DER 截断：内容不够长".into());
    }
    let _ = first;
    Ok((at, cs, ce))
}

/// 从证书 DER 里取 `subjectPublicKeyInfo` 的**整段**（含自己的 TLV 头）。
///
/// 这一段才是 `openssl x509 -pubkey | openssl pkey -pubout -outform DER` 的输出，
/// 也就是 `gen-tls-cert.sh` 算 `spki_pin` 时哈希的东西 —— 少一个字节都对不上 pin。
/// 手写跳字段而不是引 x509 crate：桩的依赖面刻意保持小，这里只要走到 tbs 的第 7 个字段。
pub fn spki_der(cert_der: &[u8]) -> Result<Vec<u8>, String> {
    // Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm, signatureValue }
    let (_, cs, ce) = tlv(cert_der, 0)?;
    let body = &cert_der[cs..ce];
    // TBSCertificate ::= SEQUENCE { ... } —— 要走进它**里面**再按字段走；停在元素起点
    // 会把 signatureAlgorithm 当成第二个字段，整条链跳错。
    let (_, tcs, tce) = tlv(body, 0)?;
    let tbs = &body[tcs..tce];
    let mut p = 0usize;
    // [0] EXPLICIT version（构造类 0xA0）—— 老证书可能没有，按 tag 判断
    if let Some(&b) = tbs.get(p) {
        if b & 0xc0 == 0x80 && b & 0x1f == 0 {
            let (_, _, nx) = tlv(tbs, p)?;
            p = nx;
        }
    }
    // serialNumber, signature, issuer, validity, subject —— 各跳一个元素
    for _ in 0..5 {
        let (_, _, nx) = tlv(tbs, p)?;
        p = nx;
    }
    let (es, _, ee) = tlv(tbs, p)?;
    Ok(tbs[es..ee].to_vec())
}

/// 证书叶子的 SPKI pin：`base64(SHA-256(SPKI DER))`，与中心目录 `spki_sha256` 同一编码。
pub fn spki_sha256_b64(cert_der: &[u8]) -> Result<String, String> {
    use base64::Engine;
    let spki = spki_der(cert_der)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(sha256(&spki)))
}

/// pin 归一化成 32 字节：标准 base64 与 base64url、带不带 padding 都认
/// （中心与脚本给的是标准带 padding，但手抄/换行容易变成 url-safe）。
fn decode_pin(pin: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    let p = pin.trim();
    if p.is_empty() {
        return Err("pin 为空".into());
    }
    for eng in [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::URL_SAFE,
        base64::engine::general_purpose::STANDARD_NO_PAD,
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ] {
        if let Ok(v) = eng.decode(p) {
            if v.len() == 32 {
                return Ok(v);
            }
        }
    }
    Err(format!("{p} 不是 base64(SHA-256)"))
}

/// 链 + 主机名验证照旧，验完再比 SPKI pin：**pin 不符 = 握手失败**，不降级、不警告后放行。
///
/// 这一层存在的意义：`ca_file` / 内置根只回答"这张证书是谁签的"，回答不了"这台机器还是
/// 不是目录里那台"。换机器、换叶子、CA 私钥被复制，都只有 pin 拦得住。
#[derive(Clone)]
struct Pinned {
    inner: Arc<WebPkiServerVerifier>,
    want: String,
    want_bytes: Vec<u8>,
}

impl core::fmt::Debug for Pinned {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Pinned").field("want", &self.want).finish()
    }
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let ok = self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        let spki = match spki_der(end_entity.as_ref()) {
            Ok(v) => v,
            Err(e) => return Err(rustls::Error::General(format!("算 SPKI pin 失败：{e}"))),
        };
        let got = sha256(&spki);
        // 比字节而不是比字符串：目录里写标准 base64 还是 url-safe 都不影响判定。
        let same = got
            .iter()
            .zip(self.want_bytes.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b));
        if same == 0 && got.len() == self.want_bytes.len() {
            return Ok(ok);
        }
        Err(rustls::Error::General(format!(
            "卫星证书 SPKI pin 不符（期望 {}，实际 {}）：这台机器被换过、目录是旧的、\
             或有人在 19191 上顶替它 —— 桩不降级，这条直接判失败",
            self.want,
            spki_sha256_b64(end_entity.as_ref()).unwrap_or_default()
        )))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// 带钉扎的客户端配置：每个 pin 建一次，缓存复用（卫星数量本来就少）。
static PINNED_CONFIGS: OnceLock<
    std::sync::Mutex<std::collections::BTreeMap<String, Arc<ClientConfig>>>,
> = OnceLock::new();

///
/// `Err` = 装不出 verifier。**调用方必须让这次拨号失败**：退回不钉扎的配置等于把
/// pin 变成建议，而这正是我们要防的那件事。
pub fn tls_config_pinned(pin: &str) -> Result<Arc<ClientConfig>, String> {
    crate::tls::install_crypto_provider();
    let key = pin.trim().to_string();
    let map =
        PINNED_CONFIGS.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));
    if let Some(c) = map.lock().ok().and_then(|m| m.get(&key).cloned()) {
        return Ok(c);
    }
    let want_bytes = decode_pin(&key)?;
    let roots = Arc::new(build_roots());
    let inner = WebPkiServerVerifier::builder(roots)
        .build()
        .map_err(|e| format!("装 verifier 失败：{e}"))?;
    // 链 + 主机名验证由 inner 做，pin 由外层 Pinned 做：任何一层不过 = 握手失败。
    let arc = Arc::new(
        ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned {
                inner,
                want: key.clone(),
                want_bytes,
            }))
            .with_no_client_auth(),
    );
    if let Ok(mut m) = map.lock() {
        m.insert(key, arc.clone());
    }
    Ok(arc)
}

/// 内置根的条数（诊断）：`build_roots()` 跑过才有值，没跑过返回 0。
pub fn embedded_ca_count() -> usize {
    *EMBEDDED_N.get().unwrap_or(&0)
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
async fn connect(
    host: &str,
    port: u16,
    tls: bool,
    cfg: Arc<ClientConfig>,
) -> Result<(Reader, Writer)> {
    let sock = TcpStream::connect((host, port)).await.with_context(|| {
        format!("连接 {host}:{port} 失败（对端没起、地址或端口写错、或中间设备拦了，都走到这句）")
    })?;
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
    } else if s.contains("invalid peer certificate")
        || s.contains("UnknownIssuer")
        || s.contains("unknown issuer")
    {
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
    if api_key.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
        return Err(anyhow!(
            "api-key 含 CR/LF/NUL，拒绝发给引擎（会被当成 HTTP 头分隔符）"
        ));
    }
    let host = u
        .host_str()
        .ok_or_else(|| anyhow!("engine base 缺少 host: {base}"))?
        .to_string();
    let port = u
        .port_or_known_default()
        .unwrap_or(if tls { 443 } else { 80 });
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
            let _ =
                tokio::io::AsyncWriteExt::write_all(&mut sock, b"HTTP/1.1 400 Bad Request\r\n\r\n")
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
        assert!(
            msg.contains("反代") || msg.contains("公网可信 CA"),
            "没给出路：{msg}"
        );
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

    // ---- 内置卫星 CA（选项 A：信任根烧进二进制）与 SPKI 钉扎 --------------------
    //
    // 下面四个常量是用 openssl 独立算出来的（`x509 -pubkey | pkey -pubin -outform DER |
    // dgst -sha256 -binary | base64`），不是从 Rust 实现里抄的：换掉 assets/satnet-ca.crt
    // 或换掉测试证书而不改这里，测试必须失败。内置 CA 是"发版事件"级别的输入，不能被
    // 静默替换 —— 这正是把 CA 烧进二进制换来的那道门。
    const EMBEDDED_CA_FP: &str = "793a5cbe8acb9530c36ac4e096e85e5f4d7fc8b4499ddd3a80b07126b86fcf08";
    const EMBEDDED_CA_SPKI_PIN: &str = "twtiyJBUN0XjAve0UqL+LRTERtRz7euO603Wh1Ed/j4=";
    const ENGINE_LEAF_PIN: &str = "Z3P+LDoYnOjtV8DlYj5zZUqqhIgPz6LDO4tSs0KuJ3Q=";
    const EXTRA_CA_PIN: &str = "X1taT/MB2SrKbGolq0suRc5klqkKNX2HsGhcsuM2ndI=";
    const EXTRA_CA_PEM: &str = include_str!("../tests/fixtures/extra-ca-test.crt");

    fn der_of(pem: &str) -> Vec<u8> {
        rustls::pki_types::CertificateDer::pem_slice_iter(pem.as_bytes())
            .next()
            .expect("PEM 里得有证书")
            .expect("证书 PEM 解析")
            .to_vec()
    }

    /// 只信 `roots` 里那份证书、并额外要求叶子 SPKI 等于 `pin` 的 verifier。
    fn pinned_verifier(root_pem: &str, pin: &str) -> Pinned {
        crate::tls::install_crypto_provider();
        let mut roots = RootCertStore::empty();
        roots
            .add(
                rustls::pki_types::CertificateDer::pem_slice_iter(root_pem.as_bytes())
                    .next()
                    .expect("root PEM")
                    .expect("root 解析"),
            )
            .expect("root 进信任库");
        Pinned {
            inner: WebPkiServerVerifier::builder(Arc::new(roots))
                .build()
                .expect("verifier"),
            want: pin.to_string(),
            want_bytes: decode_pin(pin).expect("pin 解码"),
        }
    }

    fn check(v: &Pinned, leaf_pem: &str, name: &str) -> Result<(), rustls::Error> {
        let leaf = rustls::pki_types::CertificateDer::pem_slice_iter(leaf_pem.as_bytes())
            .next()
            .expect("leaf PEM")
            .expect("leaf 解析");
        let sn = rustls::pki_types::ServerName::try_from(name.to_string()).expect("ServerName");
        let now = rustls::pki_types::UnixTime::since_unix_epoch(std::time::Duration::from_secs(
            2_000_000_000,
        ));
        v.verify_server_cert(&leaf, &[], &sn, &[], now).map(|_| ())
    }

    #[test]
    fn embedded_ca_is_shipped_in_the_binary_and_identifiable() {
        // 指纹必须能打印出来（同一版本号可能带不同信任根，现场靠这个分辨装的是哪份）。
        assert_eq!(
            embedded_ca_fingerprint(),
            EMBEDDED_CA_FP,
            "内置 CA 变了：换信任根 = 发版事件，必须显式改这里并同步打包"
        );
        let pem = std::str::from_utf8(EMBEDDED_CA_PEM).expect("内置 CA 是 UTF-8 PEM");
        assert_eq!(
            spki_sha256_b64(&der_of(pem)).expect("内置 CA 的 SPKI"),
            EMBEDDED_CA_SPKI_PIN,
            "内置 CA 的公钥变了（同一指纹不同密钥也是这件事）"
        );
        // 装没装进信任根必须能查出来：装失败只剩公共根，后面全是 UnknownIssuer。
        let _ = build_roots();
        assert_eq!(embedded_ca_count(), 1, "内置 CA 必须实际装进信任根");
    }

    #[test]
    fn spki_pin_extraction_matches_openssl_on_real_certs() {
        // 手写 DER _walk 换依赖面最小，代价是必须拿真证书对着 openssl 的结果钉死。
        let pem = std::str::from_utf8(EMBEDDED_CA_PEM).expect("utf8");
        for (label, der, want) in [
            ("内置 CA", der_of(pem), EMBEDDED_CA_SPKI_PIN),
            ("测试叶子", der_of(TEST_ENGINE_CERT_PEM), ENGINE_LEAF_PIN),
            ("测试 CA", der_of(EXTRA_CA_PEM), EXTRA_CA_PIN),
        ] {
            assert_eq!(
                spki_sha256_b64(&der).expect(label),
                want,
                "{label} 的 pin 对不上"
            );
        }
    }

    #[test]
    fn spki_der_refuses_garbage_instead_of_panicking() {
        // 解析器不能 panic：拿到的证书是对端发的，畸形 DER 必须变成"握手失败"。
        for bad in [
            vec![],
            vec![0x30],
            vec![0x30, 0x00],
            vec![0x04, 0x82],
            b"not a certificate at all".to_vec(),
        ] {
            assert!(spki_der(&bad).is_err(), "畸形 DER {bad:?} 必须返回 Err");
        }
    }

    #[test]
    fn pinned_verifier_accepts_only_the_exact_pin() {
        let good = pinned_verifier(TEST_ENGINE_CERT_PEM, ENGINE_LEAF_PIN);
        check(&good, TEST_ENGINE_CERT_PEM, "localhost").expect("pin 相符必须放行");

        // 换个 pin（另一张证书的）就必须拦下，且报错说清楚是 pin 不符。
        let wrong = pinned_verifier(TEST_ENGINE_CERT_PEM, EXTRA_CA_PIN);
        let e = check(&wrong, TEST_ENGINE_CERT_PEM, "localhost")
            .err()
            .expect("pin 不符必须拒");
        assert!(
            e.to_string().contains("SPKI pin 不符"),
            "报错没点到 pin：{e}"
        );
    }

    #[test]
    fn a_matching_pin_does_not_excuse_an_untrusted_chain() {
        // pin 是第二道门，不是替代链验证：叶子不在信任根里，即使 pin 完全正确也拒。
        let v = pinned_verifier(TEST_ENGINE_CERT_PEM, EXTRA_CA_PIN);
        let e = check(&v, EXTRA_CA_PEM, "localhost")
            .err()
            .expect("不被信任的链必须拒（pin 相符也不行）");
        assert!(
            !e.to_string().contains("SPKI pin 不符"),
            "这里该报的是链不通过，而不是 pin：{e}"
        );
    }

    #[test]
    fn hostname_mismatch_is_still_rejected_with_a_matching_pin() {
        // 钉扎不放宽主机名核对：pin 相符而名字不对（打错 IP/串了机器）照样失败。
        let v = pinned_verifier(TEST_ENGINE_CERT_PEM, ENGINE_LEAF_PIN);
        assert!(check(&v, TEST_ENGINE_CERT_PEM, "other.example").is_err());
    }

    #[test]
    fn pin_forms_are_tolerant_but_garbage_fails_the_dial() {
        // 目录/脚本给的是标准 base64；手抄成 url-safe 也应该能用（比对走字节）。
        let url_safe = ENGINE_LEAF_PIN.replace('+', "-").replace('/', "_");
        assert!(
            tls_config_pinned(&url_safe).is_ok(),
            "url-safe 写法的 pin 必须能用"
        );
        // 但畸形的 pin 不能"降级成不钉扎"：调用方必须让这次拨号失败。
        let mut bad: Vec<String> = vec!["".into(), "not-base64!!".into(), "aGVsbG8=".into()];
        bad.push(ENGINE_LEAF_PIN.replace('=', "") + "xy");
        for b in &bad {
            assert!(tls_config_pinned(b).is_err(), "畸形 pin {b:?} 必须 Err");
        }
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
