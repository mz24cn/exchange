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

    pub fn contains_kid(&self, kid: &str) -> bool {
        self.keys.contains_key(kid)
    }

    /// 宽松版解析：空串 = 空环，不是错误。
    ///
    /// 以前「没写 dir_trust_keys」就等于整个目录功能关掉（那份带外操作没人做，于是
    /// 目录一直没用起来）。现在空环是合法的起跑状态：桩会在已认证的隧道上收到中心
    /// 自报的公钥并按 TOFU 钉住（见 [`adopt_center_key`]），之后每一刷都用得着名单。
    /// 写坏了照样报错 —— 静默忽略一份「谁都验不过」的白名单是最难查的故障。
    pub fn parse_lenient(spec: &str) -> Result<Self> {
        if spec.trim().is_empty() {
            return Ok(Self::default());
        }
        Self::parse(spec)
    }

    /// 运行期并入一把公钥（TOFU 采信时调用）。**只加不删**：撤销一把 kid 靠改配置，
    /// 不靠来路上的某个帧说「这把不算了」。
    pub fn add(&mut self, kid: &str, raw: &[u8]) -> Result<()> {
        if kid.trim().is_empty() {
            return Err(anyhow!("公钥的 kid 为空"));
        }
        if raw.len() != 32 {
            return Err(anyhow!(
                "kid {kid} 的公钥是 {} 字节，Ed25519 要 32 字节",
                raw.len()
            ));
        }
        self.keys.insert(kid.to_string(), raw.to_vec());
        Ok(())
    }

    /// 配置白名单 + 钉住的那把 = 实际用于验签的环。
    ///
    /// 冲突时**配置赢**：运维显式写了这把可信，是比「某条信道上见过」更强的意图表达；
    /// 而且轮换期配置里并放两把、磁盘 pin 还是旧的，这种情况下不该把新 key 挤掉。
    pub fn with_pinned(&self, pinned: Option<&CenterKeyPin>) -> TrustKeys {
        let Some(p) = pinned else {
            return self.clone();
        };
        let mut out = self.clone();
        if out.contains_kid(&p.kid) {
            return out;
        }
        if let Ok(raw) = decode_b64_flex(&p.public_key_b64url) {
            if raw.len() == 32 {
                out.keys.insert(p.kid.clone(), raw);
            }
        }
        out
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

// ---------------------------------------------------------------------------
// 中心签名公钥的钉住（TOFU）：把「dir_trust_keys 要人工抄」这一环消掉
// ---------------------------------------------------------------------------

/// 钉在本地的中心目录签名公钥。写在 `<dir_cache>.key.json`，与目录缓存同一目录。
///
/// 为什么要有这份文件、而不是只在内存里记着：TOFU 的价值全在**第二次**——
/// 第一次见到谁就信谁，第二次换了 key 必须能报警。内存里的信任重启就没了，
/// 等于每次启动都重新「第一次」。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CenterKeyPin {
    pub kid: String,
    pub public_key_b64url: String,
    /// 公钥本身的 SHA-256（hex 小写）。中心在隧道上同时给这个指纹，两边对得上
    /// 才叫「同一把 key」；对不上就是有人在中间改字段。
    #[serde(default)]
    pub sha256: String,
    pub adopted_at: i64,
}

fn hex_lower(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

pub fn pin_path(cache: &str) -> String {
    format!("{cache}.key.json")
}

pub fn read_pin(cache: &str) -> Option<CenterKeyPin> {
    if cache.trim().is_empty() {
        return None;
    }
    let raw = std::fs::read_to_string(pin_path(cache)).ok()?;
    let pin: CenterKeyPin = serde_json::from_str(&raw).ok()?;
    if pin.kid.trim().is_empty() || pin.public_key_b64url.trim().is_empty() {
        return None;
    }
    Some(pin)
}

pub fn write_pin(cache: &str, pin: &CenterKeyPin) -> Result<()> {
    let body = serde_json::to_string_pretty(pin).map_err(|e| anyhow!("序列化中心公钥失败：{e}"))?;
    save_cache(&pin_path(cache), &body)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinOutcome {
    /// 本机此前无任何可信公钥：已采信并落盘。
    Adopted,
    /// 这把 kid 已在配置白名单里：什么都不用做（配置优先）。
    Configured,
    /// 钉过的就是这一把：已最新。
    Already,
    /// 钉过的是另一把：**拒绝覆盖**。
    Conflict { pinned: String, got: String },
    /// 没处落盘 / 公告本身不可用：不采信。
    Nothing,
}

/// 中心在**已经认证的隧道**上自报公钥时怎么处理。
///
/// 三条硬规矩：
/// 1. 公告必须自洽（base64url 解出来正好 32 字节；给了指纹就必须对得上）——
///    否则「公告」本身就是一个可被中间人改写的字段；
/// 2. 配置白名单里已有同一 kid → 配置优先，不动盘；
/// 3. 钉过别的 key → **拒绝覆盖**，把冲突大声报出来。
///    换 key 的代价应当是「运维看见一条停不掉的告警」，不是「静默接受新 key，
///    此后所有伪造的名单都验得过」。真轮换：在 `dir_trust_keys` 里并放新旧两把，
///    或删掉这个 pin 文件后重新钉。
pub fn adopt_center_key(
    cache: &str,
    cfg_keys: &TrustKeys,
    kid: &str,
    pubkey_b64url: &str,
    sha256_hex: &str,
    now: i64,
) -> (PinOutcome, String) {
    let kid = kid.trim();
    let pubb64 = pubkey_b64url.trim();
    if kid.is_empty() || pubb64.is_empty() {
        return (PinOutcome::Nothing, String::new());
    }
    if cfg_keys.contains_kid(kid) {
        return (PinOutcome::Configured, kid.to_string());
    }
    let raw = match decode_b64_flex(pubb64) {
        Ok(v) => v,
        Err(e) => {
            return (
                PinOutcome::Nothing,
                format!("中心公告的公钥不是可用的 Ed25519 公钥：{e}"),
            )
        }
    };
    if raw.len() != 32 {
        return (
            PinOutcome::Nothing,
            format!(
                "中心公告的公钥是 {} 字节，Ed25519 要 32 字节：不用",
                raw.len()
            ),
        );
    }
    let fp = sha256_hex.trim().to_ascii_lowercase();
    if !fp.is_empty() {
        use sha2::{Digest, Sha256};
        let got = hex_lower(&Sha256::digest(&raw));
        if got != fp {
            return (
                PinOutcome::Nothing,
                format!("中心公告的公钥与它自己给的指纹不符（算出 {got}，公告 {fp}）：不用"),
            );
        }
    }
    if let Some(pin) = read_pin(cache) {
        if pin.kid == kid && pin.public_key_b64url == pubb64 {
            return (PinOutcome::Already, kid.to_string());
        }
        return (
            PinOutcome::Conflict {
                pinned: pin.kid.clone(),
                got: kid.to_string(),
            },
            format!(
                "钉过的中心公钥是 kid={}（sha256={}），这次来的是 kid={}：**不覆盖**。\n  \
                 确实在换密钥就把新旧两把都写进 dir_trust_keys，或删掉 {} 后重启重新钉。",
                pin.kid,
                if pin.sha256.is_empty() {
                    "未知".to_string()
                } else {
                    pin.sha256.clone()
                },
                kid,
                pin_path(cache)
            ),
        );
    }
    if cache.trim().is_empty() {
        return (
            PinOutcome::Nothing,
            "没有 dir_cache 路径 = 中心公钥无处固定落盘（不采信：内存里的信任重启就没）"
                .to_string(),
        );
    }
    let pin = CenterKeyPin {
        kid: kid.to_string(),
        public_key_b64url: pubb64.to_string(),
        sha256: fp.clone(),
        adopted_at: now,
    };
    if let Err(e) = write_pin(cache, &pin) {
        return (PinOutcome::Nothing, format!("中心公钥落盘失败：{e}"));
    }
    (
        PinOutcome::Adopted,
        format!(
            "已 TOFU 固定中心目录公钥 kid={} sha256={} → {}；立刻刷一次目录",
            kid,
            if fp.is_empty() {
                "未给".to_string()
            } else {
                fp
            },
            pin_path(cache)
        ),
    )
}

/// 解一把 Ed25519 公钥：**放宽编码，不放宽长度**。
///
/// 编码放宽的理由同 `decode_b64_flex`（人抄来的东西可能是标准表带 `=`，也可能是
/// url-safe 无填充）。长度必须正好 32：ring 对 Ed25519 公钥是硬要求，收下一把
/// 31/33 字节的「公钥」只会让后面每次验签都失败，症状和「中心没签名」一模一样。
pub fn decode_pubkey(s: &str) -> Result<Vec<u8>> {
    let raw = decode_b64_flex(s.trim())?;
    if raw.len() != 32 {
        return Err(anyhow!("公钥是 {} 字节，Ed25519 要 32 字节", raw.len()));
    }
    Ok(raw)
}

/// 见过的最大 epoch。放内存 + 落盘（`<cache>.epoch`），重启后不退回旧目录。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DirState {
    pub accepted_epoch: i64,
    pub accepted_at: i64,
    /// 已接受那份目录的**路由指纹**（见 `routing_fp`）。
    ///
    /// 只有 epoch 相等时用它：那份名单内容一样、只是中心重新签了一次（续期）→ 放行；
    /// 内容不一样 → 照旧按回放拒。`None` = 不知道（旧的水位文件里没这一行），
    /// 此时同 epoch 一律拒——宁可拒，不猜。
    pub fp: Option<String>,
}

/// 指纹里参与计算的字段：一份目录里**影响怎么拨号**的那部分。
#[derive(Serialize)]
struct FpInput<'a> {
    iss: &'a str,
    aud: &'a str,
    epoch: i64,
    policy_epoch: i64,
    satellites: &'a [SatelliteEntry],
}

/// 「路由指纹」：sha256(规范化 JSON(iss,aud,epoch,policy_epoch,satellites))。
///
/// 为什么要把 issued_at/expires_at 排除在外：中心的目录 epoch **只在卫星登记变化时**
/// bump（见中心 `model/satnet_directory.go` 的 Upsert/Delete），而目录本身每 ttl 秒重签一次，
/// 每 ttl 里只有 issued_at/expires_at 在动。不认这份「内容相同」，桩就会把**同一份名单的
/// 续期**当成旧目录回放拒掉，等 expires_at+宽限过完手里就没有可用名单了
/// （现场实测过：epoch 9 第二次下发被拒）。
pub fn routing_fp(p: &DirPayload) -> String {
    use sha2::{Digest as _, Sha256};
    let canon = serde_json::to_string(&FpInput {
        iss: &p.iss,
        aud: &p.aud,
        epoch: p.epoch,
        policy_epoch: p.policy_epoch,
        satellites: &p.satellites,
    })
    .unwrap_or_default();
    let mut h = Sha256::new();
    h.update(canon.as_bytes());
    URL_SAFE_NO_PAD.encode(h.finalize())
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
    // 水位只看 accepted_epoch：>0 才是「见过」。epoch 0 是回放哨兵，永远不会被接受，
    // 所以 0 就是「一份都没收过」，此时任何正 epoch 都是新的。
    // （不能用 accepted_at 判断：落盘的水位文件里只有 epoch，重启后 accepted_at 必为 0。）
    if state.accepted_epoch > 0 && payload.epoch < state.accepted_epoch {
        return Err(DirError::EpochRollback {
            got: payload.epoch,
            have: state.accepted_epoch,
        });
    }
    if state.accepted_epoch > 0 && payload.epoch == state.accepted_epoch {
        // 同 epoch 只有一种情况放行：**同一份名单重新签了一次**（续期）。
        // 判据是路由指纹相等；指纹不知道（旧水位文件、或刚换过 cache 目录）就照旧拒。
        // 这样既不会让「内容变了但 epoch 没动」这种中心 bug 蒙混过关，也不会
        // 因为「epoch 只在卫星增减时 bump」而把名单饿死到过期。
        let fp = routing_fp(&payload);
        match state.fp.as_deref() {
            Some(have) if have == fp => {}
            _ => {
                return Err(DirError::EpochRollback {
                    got: payload.epoch,
                    have: state.accepted_epoch,
                })
            }
        }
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
        fp: Some(routing_fp(&payload)),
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
    // 两行：epoch + 那份名单的路由指纹。老格式（只有一行 epoch）照样能读，
    // 只是 second 行为空 → fp=None → 同 epoch 不放行（退回修 D2 之前的行为）。
    let body = format!(
        "{}\n{}
",
        st.accepted_epoch,
        st.fp.clone().unwrap_or_default()
    );
    std::fs::write(format!("{path}.epoch"), body).map_err(|e| anyhow!("写 epoch 水位失败：{e}"))?;
    Ok(())
}

/// 从**已验证过的本地缓存**里补出路由指纹。
///
/// 0.1.12 及更早的水位文件里只有一行 epoch、没有指纹。那些桩升到 0.1.13 后，
/// 「同 epoch 续期」会因为没有指纹而一直放不进来，等 TTL+宽限过完就没有名单可用了。
/// 缓存里存的是上次验签通过的原样 JSON，从它算一份指纹就能接上。
pub fn cached_routing_fp(path: &str) -> Option<String> {
    let v = load_cache(path).ok()??;
    let payload: DirPayload = serde_json::from_str(&v.payload).ok()?;
    Some(routing_fp(&payload))
}

pub fn load_epoch(path: &str) -> DirState {
    match std::fs::read_to_string(format!("{path}.epoch")) {
        Ok(s) => {
            let mut it = s.lines();
            let head = it.next().unwrap_or("").trim();
            DirState {
                // 水位读不出来当 0（也就是「没见过」）：epoch 检查只会因此变松，不会误拒。
                accepted_epoch: head.parse::<i64>().unwrap_or(0).max(0),
                accepted_at: 0,
                fp: it
                    .next()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty()),
            }
        }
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

/// 中心公告的一把目录签名公钥（字段名与中心 `DirKeyInfo`、卫星 `HelloAckOut` 一致）。
#[derive(Debug, Clone)]
pub struct AnnouncedKey {
    pub kid: String,
    pub pubkey_b64url: String,
    pub fingerprint_sha256: String,
}

/// 中心 REST 取「目录签名公钥」（satdirkeys/1）。
///
/// **用途只有一个：引导** —— 本机一张可信 key 都没有（配置为空、也没有 pin）时。
/// 为什么需要这一步：中心把 direct 隧道接入关掉之后，桩原本唯一的学 key 路径是
/// 「连上中心、在 hello_ack 里第一次看见公钥」。可拨卫星得先有一份验签通过的目录，
/// 验目录又需要这把 key —— 于是环闭死了。现场表现：新桩一边刷「kid 不在信任白名单里」，
/// 一边对中心吃 503，永远起不来（本机实测过）。
///
/// 信任边界不变：仍然 TOFU 钉住第一次见到的那把，之后换 key 必须显式配置，
/// 否则任何一条中间路径都会变成「换 key 也可发生」。
pub async fn fetch_keys(center_base: &str, link_secret: &str) -> Result<Vec<AnnouncedKey>> {
    let mut resp =
        crate::httpclient::get(center_base, "/satnet/directory/keys", link_secret).await?;
    let text = resp.body.read_all_text().await?;
    if resp.status < 200 || resp.status >= 300 {
        return Err(anyhow!(
            "取目录签名公钥失败：HTTP {}{}",
            resp.status,
            if text.is_empty() {
                String::new()
            } else {
                format!(" body={}", truncate(&text))
            }
        ));
    }
    let v: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| anyhow!("目录公钥响应不是 JSON：{e}"))?;
    parse_keys(&v)
}

/// 单独拆出来是为了可测：这条响应是**引导入口**，解析错了会让一台新桩永远起不来，
/// 而那台机器的日志里只有一串「不在白名单」。
pub fn parse_keys(v: &serde_json::Value) -> Result<Vec<AnnouncedKey>> {
    let arr = v
        .get("keys")
        .and_then(|k| k.as_array())
        .ok_or_else(|| anyhow!("响应里没有 keys 数组（中心版本太老？期望 satdirkeys/1）"))?;
    let mut out: Vec<AnnouncedKey> = Vec::new();
    for k in arr {
        let kid = k.get("kid").and_then(|x| x.as_str()).unwrap_or("").trim();
        let pubk = k
            .get("pubkey_b64url")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim();
        let fp = k
            .get("fingerprint_sha256")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim();
        if kid.is_empty() || pubk.is_empty() {
            // 半条记录不许凑数：kid 空 = 钉不住，pubkey 空 = 验不了。
            continue;
        }
        out.push(AnnouncedKey {
            kid: kid.to_string(),
            pubkey_b64url: pubk.to_string(),
            fingerprint_sha256: fp.to_string(),
        });
    }
    if out.is_empty() {
        return Err(anyhow!("响应里没有一把可用的 key（kid/公钥都得有）"));
    }
    Ok(out)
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

    /// 引导入口（satdirkeys/1）的解析：半条记录不许凑数。
    /// kid 空 = 钉不住，公钥空 = 验不了；凑进去的结果是一台新桩永远起不来，
    /// 而日志里只有一句「不在白名单」。
    #[test]
    fn bootstrap_key_envelope_skips_half_records_and_keeps_the_good_one() {
        let v = serde_json::json!({
            "protocol": "satdirkeys/1",
            "keys": [
                {"kid": "", "pubkey_b64url": "AAA", "fingerprint_sha256": ""},
                {"kid": "satdir-cn-2026a",
                 "pubkey_b64url": "bUB9zKLm5kbCsMeaR3_tHOsJqAjFlrqnbBtqV-oOOwU",
                 "fingerprint_sha256": "81d8db190fba2a24"},
                {"kid": "no-pubkey", "pubkey_b64url": "   "}
            ]
        });
        let got = parse_keys(&v).expect("应当留下一把完整的");
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].kid, "satdir-cn-2026a");
        assert_eq!(got[0].fingerprint_sha256, "81d8db190fba2a24");
    }

    /// 中心太老、或返回一把都没有：必须是错误，不许「什么都不做然后继续被白名单拒」。
    /// 那种静默是新桩起不来时最难归因的一种现场。
    #[test]
    fn bootstrap_key_envelope_without_usable_keys_is_an_error() {
        let missing = serde_json::json!({"protocol": "satdirkeys/1"});
        assert!(parse_keys(&missing).is_err());
        let empty = serde_json::json!({"keys": []});
        assert!(parse_keys(&empty).is_err());
        let half = serde_json::json!({"keys": [{"kid": "k", "pubkey_b64url": ""}]});
        assert!(parse_keys(&half).is_err());
    }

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
                fp: None,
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
            fp: None,
        };
        match verify_dir(&older, &keys(), ISSUED + 60, 300, have.clone()) {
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
    fn a_renewed_signature_of_the_same_roster_is_accepted_at_the_same_epoch() {
        // D2 的正面半：中心的目录 epoch **只在卫星登记变化时** bump，而目录本身每 ttl 秒
        // 重签一次。桩必须认「同一份名单的续期」，否则到 expires_at+宽限后手里就没有名单了
        // （现场实测：epoch 9 第二次下发被拒，名单过期后路由清空）。
        let base = artifact("ok_stub_epoch3");
        let (p, st) = verify_dir(&base, &keys(), ISSUED + 30, 300, DirState::default()).unwrap();
        assert_eq!(st.accepted_epoch, 3);
        let fp = st.fp.clone().expect("接受之后必须带出路由指纹");

        // 同一份名单、epoch 不变：接受，且水位指纹不变
        let (p2, st2) = verify_dir(&base, &keys(), ISSUED + 330, 300, st.clone()).unwrap();
        assert_eq!(p2.epoch, 3, "同 epoch 的续期应当被接受");
        assert_eq!(
            st2.fp.as_deref(),
            Some(fp.as_str()),
            "指纹不该因为重新签而改变"
        );
        assert_eq!(routing_fp(&p), routing_fp(&p2));
    }

    #[test]
    fn the_same_epoch_with_different_routing_is_still_refused() {
        // 修 D2 不能顺手把回放保护放宽：同 epoch 只认「指纹一致」那份。
        let base = artifact("ok_stub_epoch3");
        let (p, st) = verify_dir(&base, &keys(), ISSUED + 30, 300, DirState::default()).unwrap();
        assert_eq!(st.accepted_epoch, 3);

        // 水位里的指纹和这份名单不一致（内容被换过、或中心 bug 让 epoch 没动而内容动了）→ 拒。
        let shifted = DirState {
            accepted_epoch: st.accepted_epoch,
            accepted_at: st.accepted_at,
            fp: Some("not-the-same-roster".into()),
        };
        match verify_dir(&base, &keys(), ISSUED + 90, 300, shifted) {
            Err(DirError::EpochRollback { got, have }) => assert_eq!((got, have), (3, 3)),
            other => panic!("同 epoch 但指纹不符必须被拒，得到 {other:?}"),
        }

        // 指纹只该看「怎么拨号」的那部分：换卫星会变，换 issued_at/expires_at 不变。
        let mut moved = p.clone();
        moved.issued_at += 300;
        moved.expires_at += 300;
        assert_eq!(routing_fp(&p), routing_fp(&moved), "时间字段不该进指纹");

        let mut changed = p.clone();
        if let Some(e) = changed.satellites.first_mut() {
            e.endpoint = "wss://evil.example:19191".into();
        } else {
            changed.satellites.push(SatelliteEntry {
                sat_id: "evil".into(),
                endpoint: "wss://evil.example:19191".into(),
                region: None,
                trust_tier: "official".into(),
                spki_sha256: None,
                bearer_cert: None,
                weight: 1,
                routing_epoch: 0,
            });
        }
        assert_ne!(
            routing_fp(&p),
            routing_fp(&changed),
            "卫星/端点变了必须改变指纹"
        );
    }

    #[test]
    fn an_upgraded_stub_recovers_the_fingerprint_from_its_cache() {
        // 0.1.12 及更早的水位文件只有一行 epoch，没有指纹那一行。升级后如果接不出指纹，
        // 「同 epoch 的续期」就永远进不来，TTL+宽限过完手里没有名单可路由——所以从
        // **上次验签通过的缓存**里补一份指纹。
        let path = tmp_tag("upgraded-epoch")
            .join("d.json")
            .to_string_lossy()
            .to_string();
        let art = artifact("ok_stub_epoch3");
        save_cache(&path, &serde_json::to_string(&art).unwrap()).unwrap();
        std::fs::write(format!("{path}.epoch"), "3\n").unwrap(); // 老格式：只有一行

        let mut st = load_epoch(&path);
        assert_eq!(st.accepted_epoch, 3);
        assert!(st.fp.is_none(), "老格式本就没有指纹");
        st.fp = Some(cached_routing_fp(&path).expect("缓存里应当能补出指纹"));

        verify_dir(&art, &keys(), ISSUED + 90, 300, st)
            .expect("升级后的桩必须能接进同 epoch 的续期");
        // 缓存里没有可信内容时不能凭空放行
        let empty = tmp_tag("no-cache")
            .join("d.json")
            .to_string_lossy()
            .to_string();
        assert!(cached_routing_fp(&empty).is_none());
    }

    #[test]
    fn an_unknown_fingerprint_never_loosens_the_same_epoch_rule() {
        // 从老的水位文件（只有一行 epoch、没有指纹）恢复时，同 epoch 仍然被拒。
        let have = DirState {
            accepted_epoch: 3,
            accepted_at: 0,
            fp: None,
        };
        assert!(matches!(
            verify_dir(&artifact("ok_stub_epoch3"), &keys(), ISSUED + 90, 300, have),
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
                    accepted_at: ISSUED,
                    fp: None,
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
                fp: None,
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

    // ================= 中心签名公钥的 TOFU 钉住 =================
    // 这一组钉的是「桩装好就位」这条链上最容易退回人工的一步：以前必须先有人把
    // `dir_trust_keys = kid=公钥` 抄进配置，桩才可能验得过目录；而那串东西没有任何
    // 安装脚本会写、运维也没地方抄，于是目录长期形同虚设。现在公钥由中心在已认证的
    // 隧道上自报，桩钉住即用。钉住的意义全在第二次：换了 key 必须停，不能悄悄换。

    fn tmp_tag(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "stubd-pin-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|x| x.subsec_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("建临时目录");
        d
    }

    fn corpus_key() -> (String, String, String) {
        let c = corpus();
        let kid = c["kid"].as_str().expect("语料里没有 kid").to_string();
        let pub64 = c["pub"].as_str().expect("语料里没有公钥").to_string();
        let raw = decode_b64_flex(&pub64).expect("语料公钥解不开");
        use sha2::{Digest, Sha256};
        let sha = hex_lower(&Sha256::digest(&raw));
        (kid, pub64, sha)
    }

    #[test]
    fn a_stub_that_configured_nothing_still_verifies_after_tofu() {
        let dir = tmp_tag("tofu");
        let cache = dir.join("satdir.json").to_string_lossy().to_string();
        let signed = artifact("ok_stub_epoch3");

        // 起跑时什么都没有：目录确实验不过，而且失败原因点名是「kid 不认识」。
        let empty = TrustKeys::default();
        let e = verify_dir(&signed, &empty, ISSUED + 60, 300, DirState::default())
            .expect_err("一把公钥都没有时不能验过");
        assert!(
            matches!(e, DirError::UnknownKid { .. }),
            "必须点名是 kid 不认识，拿到的是 {e:?}"
        );

        // 中心在已认证隧道上自报公钥 → 钉住 → 立刻就能用这份名单。
        let (kid, pub64, sha) = corpus_key();
        let (outcome, msg) = adopt_center_key(&cache, &empty, &kid, &pub64, &sha, ISSUED);
        assert_eq!(outcome, PinOutcome::Adopted, "第一次公告必须采信：{msg}");
        assert!(!msg.is_empty(), "采信要说清楚钉到哪了");
        assert!(
            std::path::Path::new(&pin_path(&cache)).exists(),
            "pin 必须落盘，否则重启等于每次都是「第一次」"
        );

        let ring = empty.with_pinned(read_pin(&cache).as_ref());
        let (payload, _) = verify_dir(&signed, &ring, ISSUED + 60, 300, DirState::default())
            .expect("钉住之后同一份目录必须验得过");
        assert_eq!(payload.epoch, 3);

        // 重启（内存里那份信任没了）之后，光靠 pin 也还能验。
        let ring2 = TrustKeys::default().with_pinned(read_pin(&cache).as_ref());
        assert!(
            verify_dir(&signed, &ring2, ISSUED + 60, 300, DirState::default()).is_ok(),
            "重启后只读 pin 也要能继续验，否则「自动就位」只活一次运行期"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_swapped_center_key_is_refused_and_the_pin_stays() {
        let dir = tmp_tag("rotate");
        let cache = dir.join("satdir.json").to_string_lossy().to_string();
        let (kid, pub64, sha) = corpus_key();
        let empty = TrustKeys::default();
        assert_eq!(
            adopt_center_key(&cache, &empty, &kid, &pub64, &sha, ISSUED).0,
            PinOutcome::Adopted
        );
        let before = std::fs::read_to_string(pin_path(&cache)).expect("pin 应存在");

        // 有人（或一次没沟通好的轮换）报了另一把 key：拒绝覆盖，盘上那份原封不动。
        let fake = URL_SAFE_NO_PAD.encode([7u8; 32]);
        let (outcome, msg) =
            adopt_center_key(&cache, &empty, "satdir-sign-2", &fake, "", ISSUED + 10);
        assert_eq!(
            outcome,
            PinOutcome::Conflict {
                pinned: kid.clone(),
                got: "satdir-sign-2".to_string()
            },
            "换了 key 必须是冲突，拿到的是 {outcome:?}"
        );
        assert!(msg.contains("不覆盖"), "要说清处置办法，拿到的是：{msg}");
        assert_eq!(
            std::fs::read_to_string(pin_path(&cache)).expect("pin 应还在"),
            before,
            "冲突时不能动盘"
        );
        // 内存环里也没混进那把伪造 key：只有钉住的那把能用。
        let ring = empty.with_pinned(read_pin(&cache).as_ref());
        assert_eq!(ring.kids(), vec![kid.clone()], "信任环只能有钉住的那把");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_key_already_in_the_config_wins_and_no_pin_file_appears() {
        let dir = tmp_tag("cfgwins");
        let cache = dir.join("satdir.json").to_string_lossy().to_string();
        let (kid, pub64, sha) = corpus_key();
        let cfgk = TrustKeys::parse(&format!("{kid}={pub64}")).expect("配置公钥");
        let (outcome, _) = adopt_center_key(&cache, &cfgk, &kid, &pub64, &sha, ISSUED);
        assert_eq!(outcome, PinOutcome::Configured, "配置里已有就不必钉");
        assert!(read_pin(&cache).is_none(), "配置优先时不该留下第二份真相");
        assert!(
            !std::path::Path::new(&pin_path(&cache)).exists(),
            "pin 文件不应被创建"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_announcement_that_is_not_self_consistent_is_never_adopted() {
        let dir = tmp_tag("selfcheck");
        let cache = dir.join("satdir.json").to_string_lossy().to_string();
        let (kid, pub64, sha) = corpus_key();
        let empty = TrustKeys::default();

        // 指纹对不上：公告这个字段本身可被中间人改写，自洽是采信的最低门槛。
        let mut bad_sha = sha.clone();
        bad_sha.pop();
        bad_sha.push(if sha.ends_with('0') { '1' } else { '0' });
        let (o, msg) = adopt_center_key(&cache, &empty, &kid, &pub64, &bad_sha, ISSUED);
        assert_eq!(o, PinOutcome::Nothing, "指纹不符不能采信");
        assert!(msg.contains("不符"), "要说明为什么，拿到的是：{msg}");

        // 长度不对的「公钥」：收下了只会让后面每次验签都失败。
        let short = URL_SAFE_NO_PAD.encode([9u8; 31]);
        let (o2, msg2) = adopt_center_key(&cache, &empty, &kid, &short, "", ISSUED);
        assert_eq!(o2, PinOutcome::Nothing, "31 字节不是 Ed25519 公钥");
        assert!(msg2.contains("32"), "要报出期望长度，拿到的是：{msg2}");

        assert!(read_pin(&cache).is_none(), "两次都没采信，就不该有 pin");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pin_and_config_coexist_and_config_is_never_shrunk() {
        // 轮换窗口里配置并放两把、盘上还钉着旧的那把：三把都可用，谁都不被挤掉。
        let old = CenterKeyPin {
            kid: "old-kid".into(),
            public_key_b64url: URL_SAFE_NO_PAD.encode([1u8; 32]),
            sha256: String::new(),
            adopted_at: ISSUED,
        };
        let cfgk = TrustKeys::parse(&format!("new-kid={}", URL_SAFE_NO_PAD.encode([2u8; 32])))
            .expect("配置公钥");
        let ring = cfgk.with_pinned(Some(&old));
        let mut kids = ring.kids();
        kids.sort();
        assert_eq!(kids, vec!["new-kid".to_string(), "old-kid".to_string()]);
        // 同一 kid 时配置赢（配置是显式意图）
        let same = CenterKeyPin {
            kid: "new-kid".into(),
            public_key_b64url: URL_SAFE_NO_PAD.encode([3u8; 32]),
            sha256: String::new(),
            adopted_at: ISSUED,
        };
        let ring2 = cfgk.clone().with_pinned(Some(&same));
        assert_eq!(
            ring2.kids(),
            vec!["new-kid".to_string()],
            "同一 kid 不新增条目"
        );
    }
}
