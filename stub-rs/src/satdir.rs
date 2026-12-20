//! satdir/1 —— 中心签名的**卫星目录**（需求 2 的实现面）。
//!
//! 需求原文要的是：桩不需要事先知道卫星地址，卫星列表从中心获取或本地缓存，
//! 桩自己选节点连上去，节点可动态漂移。这里落地的是「从中心取 + 本地缓存」那两半：
//!
//! * 取回来的是一份**中心签名**的目录（detached JWS，Ed25519）。桩这边只验签、只消费，
//!   永不签目录 —— 签目录的私钥只应在中心侧。
//! * 缓存到本地文件，中心不可达时旧目录在 `exp + stale_grace` 内继续可用（需求 6 的
//!   「缓存后持续连接」）；超过宽限就当「不认识现在的网络」，不猜。
//!
//! 为什么必须验签：桩一旦能从**任何地方**拿到「卫星名单」，就能被引到攻击者的机器上 ——
//! 那里它会交出 `link_secret`，并把本地引擎交给对方调度。所以四件事必须同时成立：
//!
//! 1. **载荷逐字保留**。签名覆盖的是发出来的那串字节，不是「重新序列化一遍」的结果；
//!    任何一边重新 `to_string` 都可能因为字段顺序/转义变化而验签失败。
//! 2. **kid 白名单**。只认配置里显式列出的公钥，不自动接受目录里「顺带」带来的任何密钥材料。
//! 3. **epoch 单调**。收到 `epoch <= 已接受的最大 epoch` 直接拒 —— 否则一份旧目录就能把桩
//!    退回早已撤销的卫星上（回放）。
//! 4. **过期 + 宽限**。`now > expires_at + grace` 拒。
//!
//! 这一份是**开源侧独立实现**：不依赖闭源 crate（satnet-trust），也不共享它的代码路径。
//! 两边靠同一组 golden 向量对齐（见 `tests/satdir_golden.rs`）。

use anyhow::{anyhow, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PROTOCOL: &str = "satdir/1";
pub const ISS: &str = "satnet-center";
pub const AUD_STUB: &str = "satnet-stub";
pub const JWS_ALG: &str = "EdDSA";
pub const JWS_TYP: &str = "satnet-dir";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwsHeader {
    #[serde(default)]
    pub alg: String,
    #[serde(default)]
    pub typ: String,
    pub kid: String,
    /// 「看不懂这个声明就别整段接受」。中心钉 `["exp","epoch"]`。
    #[serde(default)]
    pub crit: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SatelliteEntry {
    pub sat_id: String,
    /// `https://host:19191` 或 `wss://host:19191`。别的方案（含 `http://`）在选路时丢掉。
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default = "default_trust_tier")]
    pub trust_tier: String,
    /// 叶子证书 SPKI pin（base64(SHA-256)）。桩连 wss 时用它做可选钉扎。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spki_sha256: Option<String>,
    /// 中心为这台卫星签的传输凭证。v1 中心不签发（恒为 null），保留字段只为了线形稳定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_cert: Option<String>,
    #[serde(default)]
    pub weight: i64,
    #[serde(default)]
    pub routing_epoch: i64,
}

fn default_trust_tier() -> String {
    "official".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirPayload {
    #[serde(default)]
    pub iss: String,
    #[serde(default)]
    pub aud: String,
    pub epoch: i64,
    pub issued_at: i64,
    pub expires_at: i64,
    #[serde(default)]
    pub policy_epoch: i64,
    #[serde(default)]
    pub satellites: Vec<SatelliteEntry>,
}

/// 签名后的目录（detached JWS 形状）。`payload` 是**原文字符串**，不是对象。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedDir {
    pub header: JwsHeader,
    pub payload: String,
    pub sig: String,
}

/// 中心 `/satnet/directory` 的响应包装：目录本体 + 几个便利字段。
/// 便利字段（`protocol` / `entry_count` / `ttl_secs`）不参与签名，也不能用来代替验签。
#[derive(Debug, Clone, Deserialize)]
pub struct DirEnvelope {
    #[serde(default)]
    pub protocol: String,
    pub header: JwsHeader,
    pub payload: String,
    pub sig: String,
}

impl DirEnvelope {
    pub fn into_signed(self) -> Result<SignedDir> {
        // 协议标识不一致就当不认识：宁可不连，也不要把另一套线形当成目录。
        if !self.protocol.is_empty() && self.protocol != PROTOCOL {
            return Err(anyhow!(
                "目录协议不认识：{}/期望 {}",
                self.protocol,
                PROTOCOL
            ));
        }
        Ok(SignedDir {
            header: self.header,
            payload: self.payload,
            sig: self.sig,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirError {
    NotJws(String),
    UnknownKid {
        kid: String,
    },
    SignatureMismatch,
    BadSigEncoding(String),
    BadPayload(String),
    BadIss(String),
    BadAud {
        got: String,
        want: String,
    },
    EpochRollback {
        got: i64,
        have: i64,
    },
    Expired {
        now: i64,
        expires_at: i64,
        grace: i64,
    },
}

impl std::fmt::Display for DirError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DirError::NotJws(s) => write!(f, "不是合法的 JWS 形状：{s}"),
            DirError::UnknownKid { kid } => write!(f, "kid {kid} 不在信任白名单里"),
            DirError::SignatureMismatch => write!(f, "签名对不上（目录被改过，或中心密钥已换）"),
            DirError::BadSigEncoding(s) => write!(f, "sig 不是 base64url：{s}"),
            DirError::BadPayload(s) => write!(f, "载荷解析失败：{s}"),
            DirError::BadIss(s) => write!(f, "iss 不是 {ISS}：{s}"),
            DirError::BadAud { got, want } => {
                write!(f, "aud 是 {got}，这份目录不是发给桩的（要 {want}）")
            }
            DirError::EpochRollback { got, have } => {
                write!(f, "epoch {got} 不高于已接受的 {have}（旧目录回放）")
            }
            DirError::Expired {
                now,
                expires_at,
                grace,
            } => write!(
                f,
                "目录已过期：expires_at={expires_at} + 宽限 {grace} < now={now}"
            ),
        }
    }
}

/// 信任公钥（kid → Ed25519 raw 32B）。配置写法：`kid=base64url_pubkey`，逗号分隔。
#[derive(Debug, Default, Clone)]
pub struct TrustKeys {
    keys: BTreeMap<String, Vec<u8>>,
}

impl TrustKeys {
    pub fn parse(spec: &str) -> Result<Self> {
        let mut out = TrustKeys::default();
        for part in spec.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let (kid, b64) = part
                .split_once('=')
                .ok_or_else(|| anyhow!("信任公钥要写成 kid=base64url ：{part}"))?;
            let kid = kid.trim();
            if kid.is_empty() {
                return Err(anyhow!("信任公钥的 kid 为空：{part}"));
            }
            let raw = decode_b64_flex(b64.trim())?;
            if raw.len() != 32 {
                return Err(anyhow!(
                    "kid {kid} 的公钥是 {} 字节，Ed25519 要 32 字节",
                    raw.len()
                ));
            }
            out.keys.insert(kid.to_string(), raw);
        }
        if out.keys.is_empty() {
            return Err(anyhow!("信任公钥列表为空"));
        }
        Ok(out)
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn kids(&self) -> Vec<String> {
        self.keys.keys().cloned().collect()
    }

    fn verify(&self, kid: &str, input: &[u8], sig: &[u8]) -> bool {
        let Some(raw) = self.keys.get(kid) else {
            return false;
        };
        // pub 的来源只有「运维手填 kid=pub」这一个动作。
        // ring 对 Ed25519 公钥长度是硬要求（必须正好 32B），长度/签名不对一律验不过。
        let pk = ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, raw.clone());
        pk.verify(input, sig).is_ok()
    }
}

/// base64：中心两边都用 url-safe 无填充，但运维手抄信任公钥时常粘成标准表
/// （`+` `/`，有时还带 `=`）。这里只放宽**编码**，不放宽**校验**：
/// 解出来的字节仍然要正好 32B，签名仍然要逐字节对上。
fn decode_b64_flex(s: &str) -> Result<Vec<u8>> {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
    for decoded in [
        STANDARD.decode(s),
        STANDARD_NO_PAD.decode(s),
        URL_SAFE_NO_PAD.decode(s),
    ] {
        if let Ok(v) = decoded {
            return Ok(v);
        }
    }
    Err(anyhow!(
        "base64 解不开（标准表带填充/不带填充、url-safe 无填充都试过）：{s}"
    ))
}

/// 见过的最大 epoch。放内存 + 落盘（`<cache>.epoch`），重启后不退回旧目录。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DirState {
    pub accepted_epoch: i64,
    pub accepted_at: i64,
}

fn signing_input(header: &JwsHeader, payload_bytes: &[u8]) -> Result<Vec<u8>> {
    // 头是**重新序列化**的（中心也是这么算的：头字段固定顺序、固定取值），
    // 载荷是**逐字**用的。所以两边头字段顺序漂了就会验签失败 —— golden 测试钉的就是这个。
    let h = serde_json::to_vec(header).map_err(|e| anyhow!("头序列化失败：{e}"))?;
    Ok(format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(&h),
        URL_SAFE_NO_PAD.encode(payload_bytes)
    )
    .into_bytes())
}

/// 目录进桩的唯一入口：五个条件全过才返回载荷。
pub fn verify_dir(
    signed: &SignedDir,
    keys: &TrustKeys,
    now: i64,
    stale_grace: i64,
    state: DirState,
) -> Result<(DirPayload, DirState), DirError> {
    if signed.header.alg != JWS_ALG {
        return Err(DirError::NotJws(format!("alg={}", signed.header.alg)));
    }
    if signed.header.typ != JWS_TYP {
        return Err(DirError::NotJws(format!("typ={}", signed.header.typ)));
    }
    if signed.payload.trim().is_empty() || signed.sig.trim().is_empty() {
        return Err(DirError::NotJws("payload/sig 为空".into()));
    }
    // crit：中心的目录把 exp/epoch 列为 critical。看不懂 critical 声明就整段拒，
    // 否则「加了个必须理解的字段」会被老桩静默忽略。
    for c in &signed.header.crit {
        if c != "exp" && c != "epoch" {
            return Err(DirError::NotJws(format!("crit 里有看不懂的声明：{c}")));
        }
    }
    if !keys.keys.contains_key(&signed.header.kid) {
        return Err(DirError::UnknownKid {
            kid: signed.header.kid.clone(),
        });
    }
    let input = signing_input(&signed.header, signed.payload.as_bytes())
        .map_err(|e| DirError::NotJws(e.to_string()))?;
    let sig = decode_b64_flex(&signed.sig).map_err(|e| DirError::BadSigEncoding(e.to_string()))?;
    if !keys.verify(&signed.header.kid, &input, &sig) {
        return Err(DirError::SignatureMismatch);
    }
    let payload: DirPayload =
        serde_json::from_str(&signed.payload).map_err(|e| DirError::BadPayload(e.to_string()))?;
    if payload.iss != ISS {
        return Err(DirError::BadIss(payload.iss.clone()));
    }
    if payload.aud != AUD_STUB {
        return Err(DirError::BadAud {
            got: payload.aud.clone(),
            want: AUD_STUB.to_string(),
        });
    }
    if state.accepted_epoch > 0 && payload.epoch <= state.accepted_epoch {
        // 水位只看 accepted_epoch：>0 才是「见过」。epoch 0 是回放哨兵，永远不会被接受，
        // 所以 0 就是「一份都没收过」，此时任何正 epoch 都是新的。
        // （不能用 accepted_at 判断：落盘的水位文件里只有 epoch，重启后 accepted_at 必为 0。）
        return Err(DirError::EpochRollback {
            got: payload.epoch,
            have: state.accepted_epoch,
        });
    }
    if payload.expires_at <= payload.issued_at {
        return Err(DirError::BadPayload(format!(
            "expires_at {} <= issued_at {}",
            payload.expires_at, payload.issued_at
        )));
    }
    if now > payload.expires_at + stale_grace {
        return Err(DirError::Expired {
            now,
            expires_at: payload.expires_at,
            grace: stale_grace,
        });
    }
    let next = DirState {
        accepted_epoch: payload.epoch,
        accepted_at: now,
    };
    Ok((payload, next))
}

/// 能不能连：只有 https/wss，且权重 > 0（权重 0 = 中心让这台退役，不再发新流量）。
fn dialable(e: &SatelliteEntry) -> bool {
    e.weight > 0
        && !e.sat_id.trim().is_empty()
        && (e.endpoint.starts_with("https://") || e.endpoint.starts_with("wss://"))
}

/// 选路顺序：权重降序，同权重按 sat_id 升序（两边确定，不靠 HashMap 顺序）。
pub fn ranked(payload: &DirPayload) -> Vec<SatelliteEntry> {
    let mut v: Vec<SatelliteEntry> = payload
        .satellites
        .iter()
        .cloned()
        .filter(dialable)
        .collect();
    v.sort_by(|a, b| {
        b.weight
            .cmp(&a.weight)
            .then_with(|| a.sat_id.cmp(&b.sat_id))
    });
    v
}

/// 跳过的原因要说得出来，否则「目录里有三台，为什么一台都不连」查不到。
pub fn skipped(payload: &DirPayload) -> Vec<(String, String)> {
    payload
        .satellites
        .iter()
        .filter(|e| !dialable(e))
        .map(|e| {
            let why = if !(e.endpoint.starts_with("https://") || e.endpoint.starts_with("wss://")) {
                format!("endpoint 方案不是 https/wss：{}", e.endpoint)
            } else if e.weight <= 0 {
                format!("weight={}（中心让这台停止接新流量）", e.weight)
            } else {
                "sat_id 为空".to_string()
            };
            (e.sat_id.clone(), why)
        })
        .collect()
}

/// 落盘：先写临时文件再 rename。目录缓存是重启后继续用的东西，
/// 半截文件会让下一次启动「读不出来」而不是「读到旧的」。
pub fn save_cache(path: &str, raw: &str) -> Result<()> {
    let p = std::path::Path::new(path);
    if let Some(dir) = p.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir).map_err(|e| anyhow!("建目录缓存目录失败：{e}"))?;
        }
    }
    let tmp = format!("{path}.tmp");
    std::fs::write(&tmp, raw).map_err(|e| anyhow!("写目录缓存临时文件失败：{e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| anyhow!("替换目录缓存失败：{e}"))?;
    Ok(())
}

pub fn save_epoch(path: &str, st: DirState) -> Result<()> {
    if st.accepted_epoch <= 0 {
        return Ok(());
    }
    std::fs::write(format!("{path}.epoch"), format!("{}\n", st.accepted_epoch))
        .map_err(|e| anyhow!("写 epoch 水位失败：{e}"))?;
    Ok(())
}

pub fn load_epoch(path: &str) -> DirState {
    match std::fs::read_to_string(format!("{path}.epoch")) {
        Ok(s) => DirState {
            // 水位读不出来当 0（也就是「没见过」）：epoch 检查只会因此变松，不会误拒。
            accepted_epoch: s.trim().parse::<i64>().unwrap_or(0).max(0),
            accepted_at: 0,
        },
        Err(_) => DirState::default(),
    }
}

pub fn load_cache(path: &str) -> Result<Option<SignedDir>> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow!("读目录缓存失败：{e}")),
    };
    let env: DirEnvelope =
        serde_json::from_str(&raw).map_err(|e| anyhow!("目录缓存不是 JSON：{e}"))?;
    Ok(Some(env.into_signed()?))
}

/// 中心 REST 取目录。鉴权走隧道已有的 link_secret（中心把带 link_secret 的节点
/// 当作「已鉴权的接入节点」，否则 403）。
pub async fn fetch(center_base: &str, link_secret: &str) -> Result<String> {
    let mut resp = crate::httpclient::get(center_base, "/satnet/directory", link_secret).await?;
    let text = resp.body.read_all_text().await?;
    if resp.status < 200 || resp.status >= 300 {
        return Err(anyhow!(
            "取目录失败：HTTP {}{}",
            resp.status,
            if text.is_empty() {
                String::new()
            } else {
                format!(" body={}", truncate(&text))
            }
        ));
    }
    // 先确认这确实是一份可解析的目录信封，别让半截 JSON 进缓存：
    // 缓存是重启后继续用的东西，写进去一条坏记录比取不到更麻烦。
    let v: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| anyhow!("目录响应不是 JSON：{e}"))?;
    parse_envelope(&v)?;
    Ok(text)
}

fn truncate(s: &str) -> String {
    const MAX: usize = 200;
    if s.len() <= MAX {
        return s.to_string();
    }
    let mut cut = MAX;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s[..cut].to_string()
}

/// 中心 JSON → 可验签的目录对象。中心可能直接把 `SignedDirectory` 吐出来
/// （没有 `protocol` 字段），也可能带包装 —— 两种都接，但都**必须验签**。
pub fn parse_envelope(v: &serde_json::Value) -> Result<SignedDir> {
    let env: DirEnvelope =
        serde_json::from_value(v.clone()).map_err(|e| anyhow!("目录字段不认识：{e}"))?;
    env.into_signed()
}

/// 目录里的 endpoint 是 `https://host:19191`（卫星数据面入口），桩要的是可拨的 WS URL。
/// `https → wss`、`wss → wss`；其余（含 `http`）一律不给出 —— 拨明文隧道等于把
/// link_secret 发到网络上，宁可不连。
pub fn tunnel_url(endpoint: &str) -> Option<String> {
    let rest = if let Some(r) = endpoint.strip_prefix("https://") {
        r
    } else if let Some(r) = endpoint.strip_prefix("wss://") {
        r
    } else {
        return None;
    };
    if rest.is_empty() || rest.contains(char::is_whitespace) {
        return None;
    }
    let trimmed = rest.trim_end_matches('/');
    // 中心/卫星都收 /satnet/tunnel（卫星也收 /tunnel，见 satnetd ingress）。已经在路径里就不重复拼。
    if trimmed.ends_with("/satnet/tunnel") || trimmed.ends_with("/tunnel") {
        return Some(format!("wss://{trimmed}"));
    }
    Some(format!("wss://{trimmed}/satnet/tunnel"))
}

/// 一份**已验签**的目录 + 它的来源。运行期只允许通过 `Dir::accept` 构造，
/// 所以这个结构存在就等于「签名、iss、aud、epoch、exp 全都过过」。
/// 一次拨号的目标：地址 + 该卫星叶子的 SPKI pin（中心目录给的）。
///
/// pin 为什么必须一路带到拨号这一层：内置 CA / `ca_file` 只回答"这张证书是谁签的"，
/// 回答不了"19191 上这台机器还是不是目录里那台"。地址、证书、机器是三件各自会变的东西。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialTarget {
    pub sat_id: String,
    pub url: String,
    /// 目录给的叶子 SPKI pin（`base64(SHA-256(SPKI DER))`）。有就必须匹配（不符 = 拨号失败，
    /// 不降级）；没有（center 兜底，或目录条目没填）则只做链 + 主机名验证。
    pub spki_sha256: Option<String>,
}

impl DialTarget {
    /// 配置里 `center_url` 的兜底目标：没有 pin 可钉（中心那条靠内置根/`ca_file` 验链）。
    pub fn center(url: &str) -> Self {
        DialTarget {
            sat_id: "center".to_string(),
            url: url.to_string(),
            spki_sha256: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Accepted {
    pub payload: DirPayload,
    pub source: &'static str, // "center" | "cache"
    pub seen_at: i64,
}

impl Accepted {
    /// 拨号顺序：目录里的卫星优先（这就是需求 2 的「卫星可动态漂移」），
    /// 中心地址兜底 —— 目录可能整份都是不可达节点，而隧道连中心这条路是通的。
    pub fn dial_urls(&self, center_fallback: &str) -> Vec<DialTarget> {
        let mut out: Vec<DialTarget> = ranked(&self.payload)
            .into_iter()
            .filter_map(|e| {
                tunnel_url(&e.endpoint).map(|u| DialTarget {
                    sat_id: e.sat_id,
                    url: u,
                    spki_sha256: e.spki_sha256,
                })
            })
            .collect();
        if !center_fallback.trim().is_empty()
            && !out.iter().any(|t| same_target(&t.url, center_fallback))
        {
            out.push(DialTarget::center(center_fallback));
        }
        out
    }
}

/// 判「同一个拨号目标」= **scheme** + host + port（路径不参与：隧道路径由协议固定，
/// 同一台机器换路径不算换节点）。scheme 必须参与：目录里那台拨出来是 `wss://h:19191/…`，
/// 而 center_url 可能是同 host:port 的 `ws://…` —— 把它当重复丢掉，桩就只剩一条永远握手
/// 失败的路（对端只认明文、或证书不可用时直接卡死）。冒烟里正是这样暴露的。
fn same_target(a: &str, b: &str) -> bool {
    fn norm(u: &str) -> Option<String> {
        let s = url::Url::parse(u).ok()?;
        let port = s.port_or_known_default()?;
        Some(format!("{}://{}:{}", s.scheme(), s.host_str()?, port))
    }
    match (norm(a), norm(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// 验签 + 落盘 + 抬水位，一步做完。调用方拿到 Err 时**不要**写任何文件：
/// 未验签的目录落到磁盘上，就成了下次启动时的攻击面。
///
/// `source` 只用于诊断展示（`center` / `cache`）；判定不靠它，靠签名。
pub fn accept(
    raw: &str,
    keys: &TrustKeys,
    cache_path: &str,
    now: i64,
    grace: i64,
    floor: DirState,
    source: &'static str,
) -> Result<Accepted, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("目录不是 JSON：{e}"))?;
    let signed = parse_envelope(&v).map_err(|e| format!("{e}"))?;
    let (payload, next) =
        verify_dir(&signed, keys, now, grace, floor).map_err(|e| format!("{e}"))?;
    // 缓存里存的是**中心原样发来的那段 JSON**：重启读回来时验的还是同一串字节，
    // 不需要「重新序列化一遍再祈祷签名还对」。
    save_cache(cache_path, raw).map_err(|e| format!("{e}"))?;
    save_epoch(cache_path, next).map_err(|e| format!("{e}"))?;
    Ok(Accepted {
        payload,
        source,
        seen_at: now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, ep: &str, w: i64) -> SatelliteEntry {
        SatelliteEntry {
            sat_id: id.into(),
            endpoint: ep.into(),
            region: None,
            trust_tier: "official".into(),
            spki_sha256: None,
            bearer_cert: None,
            weight: w,
            routing_epoch: 0,
        }
    }

    #[test]
    fn ranked_puts_weight_first_and_sat_id_second() {
        let p = DirPayload {
            iss: ISS.into(),
            aud: AUD_STUB.into(),
            epoch: 1,
            issued_at: 100,
            expires_at: 200,
            policy_epoch: 0,
            satellites: vec![
                entry("b", "https://b:19191", 1),
                entry("a", "wss://a:19191", 5),
                entry("c", "https://c:19191", 5),
                entry("d", "http://d:19191", 9),
                entry("e", "https://e:19191", 0),
            ],
        };
        let got: Vec<String> = ranked(&p).into_iter().map(|e| e.sat_id).collect();
        assert_eq!(got, vec!["a", "c", "b"], "明文和退役节点都不该出现在选路里");
        let skip = skipped(&p);
        assert_eq!(skip.len(), 2);
        assert!(skip
            .iter()
            .any(|(id, why)| id == "d" && why.contains("http")));
        assert!(skip
            .iter()
            .any(|(id, why)| id == "e" && why.contains("weight=0")));
    }

    #[test]
    fn plaintext_center_url_survives_a_wss_entry_on_the_same_host_port() {
        // 目录里那台是 https（拨号会变成 wss），center_url 是同 host:port 的 ws：
        // 这两个是**不同拨号目标**。若按 host:port 去重，兜底被吞掉，桩就只剩一条
        // 握不上手的路（对端只认明文时必然卡死）—— 冒烟里就是这么暴露的。
        let a = Accepted {
            payload: DirPayload {
                iss: ISS.into(),
                aud: AUD_STUB.into(),
                epoch: 1,
                issued_at: 100,
                expires_at: 200,
                policy_epoch: 0,
                satellites: vec![entry("sat-a", "https://127.0.0.1:19191", 5)],
            },
            source: "cache",
            seen_at: 100,
        };
        let got: Vec<DialTarget> = a.dial_urls("ws://127.0.0.1:19191/satnet/tunnel");
        assert_eq!(
            got.iter().map(|t| t.sat_id.as_str()).collect::<Vec<_>>(),
            vec!["sat-a", "center"],
            "目录优先 + center 兜底都要在，去重不能跨 scheme"
        );
        assert_eq!(got[0].url, "wss://127.0.0.1:19191/satnet/tunnel");
        assert_eq!(got[1].url, "ws://127.0.0.1:19191/satnet/tunnel");
        assert_eq!(got[1].spki_sha256, None, "center 兜底不带 pin");
        // 真正同一目标（连 scheme 都一样）才只留一条。
        let same = a.dial_urls("wss://127.0.0.1:19191/satnet/tunnel");
        assert_eq!(same.len(), 1, "同一个拨号目标不该连两次");
    }

    #[test]
    fn trust_key_specs_are_strict_but_encoding_is_forgiving() {
        let kid = "satdir-sign-1";
        let pubb64 = "A6EHv_POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg";
        let k = TrustKeys::parse(&format!("{kid} = {pubb64} ")).expect("能解析");
        assert_eq!(k.kids(), vec![kid.to_string()]);
        // 标准表也能解（运维手抄常粘成标准表）：url-safe 的 - _ 对应标准表的 + /
        let std_variant = pubb64.replace('-', "+").replace('_', "/");
        assert!(
            TrustKeys::parse(&format!("{kid}={std_variant}")).is_ok(),
            "标准表（无填充）该收：{std_variant}"
        );
        // 带填充也收
        assert!(TrustKeys::parse(&format!("{kid}={std_variant}=")).is_ok());
        // 换表之后解出来的必须是同一把钥匙（只放宽编码，不放宽校验）
        let a = TrustKeys::parse(&format!("{kid}={pubb64}")).unwrap();
        let b = TrustKeys::parse(&format!("{kid}={std_variant}")).unwrap();
        assert_eq!(a.kids(), b.kids());
        assert!(TrustKeys::parse("kid=not base64!!").is_err());
        assert!(TrustKeys::parse("kid= shorter ").is_err());
        assert!(TrustKeys::parse("").is_err());
        assert!(TrustKeys::parse("no-equals-sign").is_err());
    }

    #[test]
    fn cache_roundtrip_keeps_payload_verbatim() {
        let dir = std::env::temp_dir().join(format!("satdir-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("d.json").to_string_lossy().to_string();
        let raw = r#"{"protocol":"satdir/1","header":{"alg":"EdDSA","typ":"satnet-dir","kid":"k","crit":["exp","epoch"]},"payload":"{\"iss\":\"satnet-center\"}","sig":"AA"}"#;
        save_cache(&path, raw).unwrap();
        let got = load_cache(&path).unwrap().unwrap();
        assert_eq!(got.payload, "{\"iss\":\"satnet-center\"}");
        save_epoch(
            &path,
            DirState {
                accepted_epoch: 7,
                accepted_at: 1,
            },
        )
        .unwrap();
        assert_eq!(load_epoch(&path).accepted_epoch, 7);
        // 水位读不出来时当 0，不误拒也不误放行了别的检查
        std::fs::write(format!("{path}.epoch"), "nonsense").unwrap();
        assert_eq!(load_epoch(&path).accepted_epoch, 0);
        std::fs::remove_dir_all(&dir).ok();
    }
}

// ---- 契约：中心签的那份目录，必须就是桩这边验的那份 ----
//
// 语料不是桩自己编的：全部由中心 satnet/directory_test.go 用真实签名器签出来
// （SATNET_DIR_CORPUS=1 go test ./satnet -run TestDirectoryCorpusForStub -v）。
// 桩这边只有验签、没有签名能力，所以「签名有效但不该收」那几类（旧 epoch 回放、
// 已过期、发错受众、明文端点）只能拿中心的真产物来测。把 fixture 换成自造帧，
// 就只剩「自己验自己」，测不到跨语言字节一致性。
#[cfg(test)]
mod center_corpus {
    use super::*;

    const CORPUS: &str = r#"{"artifacts":{"expired_stub_epoch4":{"header":{"alg":"EdDSA","crit":["exp","epoch"],"kid":"satdir-sign-1","typ":"satnet-dir"},"payload":"{\"iss\":\"satnet-center\",\"aud\":\"satnet-stub\",\"epoch\":4,\"issued_at\":1717171717,\"expires_at\":1717175317,\"policy_epoch\":7,\"satellites\":[{\"sat_id\":\"sat-berlin-1\",\"endpoint\":\"https://198.51.100.7:19191\",\"region\":\"eu-central\",\"trust_tier\":\"official\",\"spki_sha256\":\"3q2+7w==\",\"weight\":5,\"routing_epoch\":1717171000},{\"sat_id\":\"sat-tokyo-2\",\"endpoint\":\"wss://203.0.113.9:19191\",\"trust_tier\":\"third_party\",\"weight\":0,\"routing_epoch\":1717170000},{\"sat_id\":\"sat-<odd>&id\",\"endpoint\":\"https://intranet.example:19191\",\"region\":\"cn-<北>&东\",\"trust_tier\":\"official\",\"weight\":2,\"routing_epoch\":1717170500}]}","protocol":"satdir/1","sig":"BXZ-N2DlYAb0Ljeo78GcCKmPOXoHIH_1nmCL0V8UqlUxh7OW0SnAYFk74kds02p0CYs2GY_ZQ9zAbwsfm03WBg"},"http_entry_epoch12":{"header":{"alg":"EdDSA","crit":["exp","epoch"],"kid":"satdir-sign-1","typ":"satnet-dir"},"payload":"{\"iss\":\"satnet-center\",\"aud\":\"satnet-stub\",\"epoch\":12,\"issued_at\":1717171717,\"expires_at\":1717175317,\"policy_epoch\":12,\"satellites\":[{\"sat_id\":\"sat-plain\",\"endpoint\":\"http://198.51.100.7:19191\",\"trust_tier\":\"official\",\"weight\":3,\"routing_epoch\":1717171000},{\"sat_id\":\"sat-drain\",\"endpoint\":\"https://203.0.113.9:19191\",\"trust_tier\":\"official\",\"weight\":-1,\"routing_epoch\":1717171000},{\"sat_id\":\"sat-good\",\"endpoint\":\"wss://198.51.100.7:19191\",\"trust_tier\":\"official\",\"weight\":4,\"routing_epoch\":1717171000}]}","protocol":"satdir/1","sig":"jskiSF2kS5u_F8kD_FsSmchyqHKf9h52Rw0Li7U66wbp54OVLwUZ6be8HLEPTB2_Aod6tK90Nd8gluy2FfSxBw"},"ok_stub_epoch3":{"header":{"alg":"EdDSA","crit":["exp","epoch"],"kid":"satdir-sign-1","typ":"satnet-dir"},"payload":"{\"iss\":\"satnet-center\",\"aud\":\"satnet-stub\",\"epoch\":3,\"issued_at\":1717171717,\"expires_at\":1717175317,\"policy_epoch\":7,\"satellites\":[{\"sat_id\":\"sat-berlin-1\",\"endpoint\":\"https://198.51.100.7:19191\",\"region\":\"eu-central\",\"trust_tier\":\"official\",\"spki_sha256\":\"3q2+7w==\",\"weight\":5,\"routing_epoch\":1717171000},{\"sat_id\":\"sat-tokyo-2\",\"endpoint\":\"wss://203.0.113.9:19191\",\"trust_tier\":\"third_party\",\"weight\":0,\"routing_epoch\":1717170000},{\"sat_id\":\"sat-<odd>&id\",\"endpoint\":\"https://intranet.example:19191\",\"region\":\"cn-<北>&东\",\"trust_tier\":\"official\",\"weight\":2,\"routing_epoch\":1717170500}]}","protocol":"satdir/1","sig":"4pj9Nq8J24GD5GZt_0wzs1dR1WvUqe6nKmzgmj6UW_StVnmrPMwj8oFyasJIItmS4c9M_OotfwnFLWDgnyv1Bw"},"older_stub_epoch2":{"header":{"alg":"EdDSA","crit":["exp","epoch"],"kid":"satdir-sign-1","typ":"satnet-dir"},"payload":"{\"iss\":\"satnet-center\",\"aud\":\"satnet-stub\",\"epoch\":2,\"issued_at\":1717171727,\"expires_at\":1717175327,\"policy_epoch\":7,\"satellites\":[{\"sat_id\":\"sat-berlin-1\",\"endpoint\":\"https://198.51.100.7:19191\",\"region\":\"eu-central\",\"trust_tier\":\"official\",\"spki_sha256\":\"3q2+7w==\",\"weight\":5,\"routing_epoch\":1717171000},{\"sat_id\":\"sat-tokyo-2\",\"endpoint\":\"wss://203.0.113.9:19191\",\"trust_tier\":\"third_party\",\"weight\":0,\"routing_epoch\":1717170000},{\"sat_id\":\"sat-<odd>&id\",\"endpoint\":\"https://intranet.example:19191\",\"region\":\"cn-<北>&东\",\"trust_tier\":\"official\",\"weight\":2,\"routing_epoch\":1717170500}]}","protocol":"satdir/1","sig":"5y9Kw-7DCzYEd1NgQdNVu5dnJZSTx7OBHvJR7agfnfNy1fvaO0h7R1mivtDlgFE0JIblMKh_V0t_7u2GG_ZIAA"},"sat_aud_epoch9":{"header":{"alg":"EdDSA","crit":["exp","epoch"],"kid":"satdir-sign-1","typ":"satnet-dir"},"payload":"{\"iss\":\"satnet-center\",\"aud\":\"satnet-satellite\",\"epoch\":9,\"issued_at\":1717171717,\"expires_at\":1717175317,\"policy_epoch\":7,\"satellites\":[{\"sat_id\":\"sat-berlin-1\",\"endpoint\":\"https://198.51.100.7:19191\",\"region\":\"eu-central\",\"trust_tier\":\"official\",\"spki_sha256\":\"3q2+7w==\",\"weight\":5,\"routing_epoch\":1717171000},{\"sat_id\":\"sat-tokyo-2\",\"endpoint\":\"wss://203.0.113.9:19191\",\"trust_tier\":\"third_party\",\"weight\":0,\"routing_epoch\":1717170000},{\"sat_id\":\"sat-<odd>&id\",\"endpoint\":\"https://intranet.example:19191\",\"region\":\"cn-<北>&东\",\"trust_tier\":\"official\",\"weight\":2,\"routing_epoch\":1717170500}]}","protocol":"satdir/1","sig":"eob32Q0WOoj5CZyoruwDQtDBklEoSXDyhX3bQJ__5VmyMl3QiTNl-Ww8nFBORPNsKSyCE3wCHKwql0sQu4JaCg"}},"kid":"satdir-sign-1","pub":"A6EHv_POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg"}"#;

    fn corpus() -> serde_json::Value {
        serde_json::from_str(CORPUS).expect("语料本身得是 JSON")
    }

    fn artifact(name: &str) -> SignedDir {
        let c = corpus();
        let v = &c["artifacts"][name];
        parse_envelope(v).unwrap_or_else(|e| panic!("语料 {name} 解析失败: {e}"))
    }

    fn keys() -> TrustKeys {
        let c = corpus();
        let pub64 = c["pub"].as_str().expect("语料里没有公钥");
        let kid = c["kid"].as_str().expect("语料里没有 kid");
        TrustKeys::parse(&format!("{kid}={pub64}")).expect("信任公钥解析")
    }

    // golden 的时间锚点（中心 fixture 固定）：issued_at .. expires_at
    const ISSUED: i64 = 1717171717;
    const EXPIRES: i64 = 1717175317;

    #[test]
    fn center_signed_stub_directory_is_accepted() {
        let signed = artifact("ok_stub_epoch3");
        let (payload, next) = verify_dir(&signed, &keys(), ISSUED + 60, 300, DirState::default())
            .expect("中心签给桩的目录必须验得过");
        assert_eq!(payload.iss, ISS);
        assert_eq!(payload.aud, AUD_STUB);
        assert_eq!(payload.epoch, 3);
        assert_eq!(payload.policy_epoch, 7);
        assert_eq!(next.accepted_epoch, 3);
        assert_eq!(next.accepted_at, ISSUED + 60);

        // 选路顺序：权重降序，同权重按 sat_id；权重 0 的退役节点不进选路。
        let ranked: Vec<String> = ranked(&payload).into_iter().map(|e| e.sat_id).collect();
        assert_eq!(ranked, vec!["sat-berlin-1", "sat-<odd>&id"]);
        let skip = skipped(&payload);
        assert_eq!(skip.len(), 1);
        assert!(skip[0].0 == "sat-tokyo-2" && skip[0].1.contains("weight=0"));
    }

    #[test]
    fn dial_urls_are_wss_only_and_center_is_the_fallback() {
        let signed = artifact("ok_stub_epoch3");
        let (payload, _) = verify_dir(&signed, &keys(), ISSUED + 60, 300, DirState::default())
            .expect("中心签给桩的目录必须验得过");
        let acc = Accepted {
            payload,
            source: "center",
            seen_at: ISSUED + 60,
        };
        let urls = acc.dial_urls("wss://center.example:19191/satnet/tunnel");
        let got: Vec<&str> = urls.iter().map(|t| t.url.as_str()).collect();
        assert_eq!(
            got,
            vec![
                "wss://198.51.100.7:19191/satnet/tunnel",
                "wss://intranet.example:19191/satnet/tunnel",
                "wss://center.example:19191/satnet/tunnel",
            ],
            "目录里的卫星要排在前面，center_url 只在后面兜底"
        );
        // 目录给的 SPKI pin 必须跟到拨号目标上：地址 + pin 是一套，漏了 pin 就等于
        // "连哪台机器按目录、验不验证书按运气"。
        assert_eq!(
            urls[0].spki_sha256.as_deref(),
            Some("3q2+7w=="),
            "目录条目里的 spki_sha256 必须带到拨号目标（sat-berlin-1）"
        );
        assert_eq!(
            urls[1].spki_sha256, None,
            "目录没填 pin 的条目就是 None（不编造 pin）"
        );
        assert_eq!(
            urls[2].spki_sha256, None,
            "center 兜底不带目录 pin：那条路径由内置根/ca_file 验链"
        );
        // 同址不同路径不该被当成两个节点重复连
        let dup = acc.dial_urls("wss://198.51.100.7:19191/other/path");
        assert_eq!(dup.len(), 2, "同一台机器不该出现两次");
    }

    #[test]
    fn rolled_back_directory_is_refused_even_with_a_valid_signature() {
        let older = artifact("older_stub_epoch2");
        // 空水位时它本身是合法的（epoch 2 > 0）：说明拦它的不是签名，是水位。
        let (p, _) = verify_dir(&older, &keys(), ISSUED + 60, 300, DirState::default())
            .expect("没有水位时 epoch 2 本身合法");
        assert_eq!(p.epoch, 2);

        let have = DirState {
            accepted_epoch: 3,
            accepted_at: ISSUED + 30,
        };
        match verify_dir(&older, &keys(), ISSUED + 60, 300, have) {
            Err(DirError::EpochRollback { got, have }) => assert_eq!((got, have), (2, 3)),
            other => panic!("旧目录回放必须被拒，得到 {other:?}"),
        }
        // 同 epoch 也不算「更新」
        let same = artifact("ok_stub_epoch3");
        assert!(matches!(
            verify_dir(&same, &keys(), ISSUED + 90, 300, have),
            Err(DirError::EpochRollback { .. })
        ));
    }

    #[test]
    fn expired_directory_breaches_the_grace_window() {
        let expired = artifact("expired_stub_epoch4");
        // 宽限内还能用（时钟漂一点、中心刷新慢一点都不该直接断流）
        assert!(
            verify_dir(
                &expired,
                &keys(),
                EXPIRES + 100,
                300,
                DirState {
                    accepted_epoch: 3,
                    accepted_at: ISSUED
                }
            )
            .is_ok(),
            "宽限窗口内必须还能用"
        );
        match verify_dir(
            &expired,
            &keys(),
            EXPIRES + 301,
            300,
            DirState {
                accepted_epoch: 3,
                accepted_at: ISSUED,
            },
        ) {
            Err(DirError::Expired {
                expires_at, grace, ..
            }) => {
                assert_eq!(expires_at, EXPIRES);
                assert_eq!(grace, 300);
            }
            other => panic!("过期超宽限必须被拒，得到 {other:?}"),
        }
    }

    #[test]
    fn a_directory_signed_for_satellites_is_not_for_the_stub() {
        let sat = artifact("sat_aud_epoch9");
        match verify_dir(&sat, &keys(), ISSUED + 60, 300, DirState::default()) {
            Err(DirError::BadAud { got, want }) => {
                assert_eq!(got, "satnet-satellite");
                assert_eq!(want, AUD_STUB);
            }
            other => panic!("发给卫星的目录不能当桩的目录用，得到 {other:?}"),
        }
    }

    #[test]
    fn plaintext_endpoint_in_a_signed_directory_is_never_dialed() {
        // 中心登记了一条 http 端点：签名有效，但拨它等于把 link_secret 发到网上。
        let signed = artifact("http_entry_epoch12");
        let (payload, _) = verify_dir(&signed, &keys(), ISSUED + 60, 300, DirState::default())
            .expect("目录本身合法");
        let ranked: Vec<String> = ranked(&payload).into_iter().map(|e| e.sat_id).collect();
        assert_eq!(ranked, vec!["sat-good"], "明文端点和退役节点都不进选路");
        let skip = skipped(&payload);
        assert!(skip
            .iter()
            .any(|(id, why)| id == "sat-plain" && why.contains("http")));
        assert!(skip
            .iter()
            .any(|(id, why)| id == "sat-drain" && why.contains("weight=-1")));
        let acc = Accepted {
            payload,
            source: "center",
            seen_at: ISSUED + 60,
        };
        for t in acc.dial_urls("wss://center.example:19191/satnet/tunnel") {
            assert!(
                t.url.starts_with("wss://"),
                "拨出去的一律得是 wss：{}",
                t.url
            );
        }
        assert!(tunnel_url("http://198.51.100.7:19191").is_none());
    }

    #[test]
    fn every_receiver_shortcut_is_refused() {
        let k = keys();

        // 白名单外的 kid
        let mut unknown_kid = artifact("ok_stub_epoch3");
        unknown_kid.header.kid = "satdir-sign-9".into();
        assert!(matches!(
            verify_dir(&unknown_kid, &k, ISSUED + 60, 300, DirState::default()),
            Err(DirError::UnknownKid { .. })
        ));

        // 载荷被改过一个字节（签名仍来自中心，但签的不再是这份载荷）
        let mut tampered = artifact("ok_stub_epoch3");
        tampered.payload = tampered.payload.replace("\"epoch\":3", "\"epoch\":99");
        assert!(matches!(
            verify_dir(&tampered, &k, ISSUED + 60, 300, DirState::default()),
            Err(DirError::SignatureMismatch)
        ));

        // 换成 HS256：验签算法不能被载荷自己挑
        let mut hs = artifact("ok_stub_epoch3");
        hs.header.alg = "HS256".into();
        assert!(matches!(
            verify_dir(&hs, &k, ISSUED + 60, 300, DirState::default()),
            Err(DirError::NotJws(_))
        ));

        // crit 里出现看不懂的声明：整段拒，不能静默忽略
        let mut crit = artifact("ok_stub_epoch3");
        crit.header.crit.push("routing_hint".into());
        assert!(matches!(
            verify_dir(&crit, &k, ISSUED + 60, 300, DirState::default()),
            Err(DirError::NotJws(_))
        ));

        // iss 不是中心
        let mut iss = artifact("ok_stub_epoch3");
        iss.payload = iss.payload.replace("satnet-center", "someone-else");
        // 载荷换了 → 先撞签名；这是刻意的顺序：不先看内容再决定要不要验签
        assert!(matches!(
            verify_dir(&iss, &k, ISSUED + 60, 300, DirState::default()),
            Err(DirError::SignatureMismatch)
        ));

        // sig 不是 base64url
        let mut sig = artifact("ok_stub_epoch3");
        sig.sig = "not base64!!".into();
        assert!(matches!(
            verify_dir(&sig, &k, ISSUED + 60, 300, DirState::default()),
            Err(DirError::BadSigEncoding(_))
        ));

        // 协议标识不是 satdir/1（中心响应里的便利字段）
        let mut env: serde_json::Value = corpus()["artifacts"]["ok_stub_epoch3"].clone();
        env["protocol"] = serde_json::Value::String("satdir/2".into());
        assert!(parse_envelope(&env).is_err());
    }

    #[test]
    fn accepted_directory_is_persisted_verbatim_and_the_floor_blocks_rollback() {
        let dir =
            std::env::temp_dir().join(format!("satdir-golden-{}-{}", std::process::id(), line!()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dir.json").to_string_lossy().to_string();
        let k = keys();

        let raw_ok = corpus()["artifacts"]["ok_stub_epoch3"].to_string();
        let acc = accept(
            &raw_ok,
            &k,
            &path,
            ISSUED + 60,
            300,
            DirState::default(),
            "center",
        )
        .expect("中心目录应落盘");
        assert_eq!(acc.payload.epoch, 3);
        assert_eq!(load_epoch(&path).accepted_epoch, 3);

        // 落盘的是中心原样的那段 JSON：重启读回来验的还是同一串字节
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert_eq!(on_disk, raw_ok, "缓存必须逐字节保住中心发来的那段");
        let cached = load_cache(&path).unwrap().expect("缓存应读得回来");
        assert_eq!(cached.payload, artifact("ok_stub_epoch3").payload);

        // 旧目录想在重启后把水位拉回去：验签有效也会被水位拦下，
        // 且**失败不落盘** —— 未验过/回放的目录写进缓存就是下次启动的攻击面。
        let raw_old = corpus()["artifacts"]["older_stub_epoch2"].to_string();
        let floor = load_epoch(&path);
        assert!(accept(&raw_old, &k, &path, ISSUED + 120, 300, floor, "center").is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            raw_ok,
            "被拒的目录不能覆盖缓存"
        );
        assert_eq!(load_epoch(&path).accepted_epoch, 3);

        // 更新的一份（epoch 12）正常接手，水位随之前进
        let raw_new = corpus()["artifacts"]["http_entry_epoch12"].to_string();
        let acc = accept(
            &raw_new,
            &k,
            &path,
            ISSUED + 180,
            300,
            load_epoch(&path),
            "center",
        )
        .expect("更新的目录应接手");
        assert_eq!(acc.payload.epoch, 12);
        assert_eq!(load_epoch(&path).accepted_epoch, 12);
        std::fs::remove_dir_all(&dir).ok();
    }
}
