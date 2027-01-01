// STun v0：JSON over WebSocket 的隧道帧（与中心 satnet/frames.go 对应）。
// 入站用 Frame（全可选字段，宽松解码），出站用 json! 构造。
use serde::{Deserialize, Serialize};

pub const PROTO: &str = "stun/0";

pub const T_HELLO: &str = "hello";
pub const T_HELLO_ACK: &str = "hello_ack";
pub const T_PING: &str = "ping";
pub const T_PONG: &str = "pong";
pub const T_MODELS: &str = "models";
pub const T_CAPACITY: &str = "capacity";
pub const T_REQ: &str = "req";
pub const T_RESP_HEAD: &str = "resp_head";
pub const T_RESP_BODY: &str = "resp_body";
pub const T_RESP_END: &str = "resp_end";
pub const T_CANCEL: &str = "cancel";
pub const T_ERR: &str = "err";
/// 卫星/中心要退役这条隧道时发的帧（需求 4：排空要通知已连上的桩）。
/// 与 `satnet-rs/crates/satnet-stun/src/frames.rs` 的 `T_DRAIN` 同名同义。
pub const T_DRAIN: &str = "drain";
/// 中心要**这台桩自己升级自己**（2027-01-01 spec）。载荷走 body_len / body_sha256 / b64
/// 三个字段，与推理请求同一套体例；结果按 resp_head/resp_body/resp_end 回到同一个 sid。
/// 与 `satnet-rs/crates/satnet-stun/src/frames.rs` 的 `T_UPDATE` 同名同义。
pub const T_UPDATE: &str = "update";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: i64,
    #[serde(default)]
    pub completion_tokens: i64,
    #[serde(default)]
    pub total_tokens: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stub_estimated: bool,
}

/// 供给目录条目，同时也是**模型参数集披露**的载体。
/// state / cold_start_ms / sla_ttft_ms 让「闲时把模型卸载换显存、第一次用要等几分钟」
/// 成为可路由、可定价、可免责的已披露属性，而不是故障。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EngineModel {
    pub name: String,
    /// 这一条模型是从哪一路上游列出来的 = 桩侧渠道标签。
    /// 只有 `[[channels]]` 写法才带：中心要靠它在**同一条节点档案**下把模型分到各自渠道，
    /// 卫星再把它原样附在请求帧上送回来（见 `Frame::channel`）。老中心/老卫星忽略这个字段。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub channel: String,
    /// 这一条由**哪一类引擎**对外对话（ollama / openai）。中心按它决定这一路的渠道类型
    /// = 拿哪种协议打这一路（Ollama 原生 `/api/chat` 还是 OpenAI `/v1/chat/completions`）。
    /// 桩 0.1.29 起按条带；不带时中心只能退回档案顶层 engine（整机一个口径），一台机器
    /// 混引擎时就会把 OpenAI 那一路建成 Ollama 类型 —— 那是实测过的线上故障形状，
    /// 不是假想（中心 docs/07 §23）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub engine: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub platform_model: String,
    /// 引擎原串的确定性摘要（对**确切原串**作 sha256，小写 hex）。0.1.9 起上报帧里
    /// `name` 与 `platform_model` 都是对外规范名，中心要靠这一个字段把「我停过这个模型」
    /// 的供应选择从**上一次登记**的名字接到新名字上（它对旧登记的原串作同样的摘要）。
    /// 它不是名字：不参与路由、不进目录、消费者与自助页看不到，只在中心管理端的
    /// model_detail 诊断里露一面。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub native_id: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub context: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub quant: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub vram_mb: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub loaded: bool,
    /// loaded | unloaded | sleeping | unknown
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub state: String,
    /// 从「不在显存」到吐第一个 token 的最坏时间（ms）；0 = 不适用（已在显存）
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cold_start_ms: i64,
    /// 热态 TTFT 承诺（ms）；0 = 不声明。中心据此做 SLA 评分，未到阈值不摘模型
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sla_ttft_ms: i64,
    /// **这一路真实生效的并发闸**（引擎级池 `max` 的原样数字，不是节点级合计）。
    ///
    /// 为什么按**路**报（2027-01-02）：节点级那个标量是把各路闸**相加**给出去的
    /// （`local` 2 + `amd` 1 + 两条 modelscope 各 1 + `axforge` 1 = 6），可卫星把它当成
    /// 「这台机器还能接 6 单」挂到这台桩的**每一条**渠道上排队。实测 `amd` 那一路的闸是 1，
    /// 卫星却在同一秒往它身上压了 3 单（决策日志里 `candidate_free=6`），上游回 429。
    /// 闸本来就是路的属性，合计只是「这台机器总共有几格」的另一种口径。
    ///
    /// 0 = 不上报（老中心/老桩都按节点级那个标量走，行为不变）。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_concurrency: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_modalities: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Capacity {
    pub max_concurrency: i64,
    pub active: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub free_vram_mb: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub state: String,
    /// 一路真实引擎一个 scope（与 `satnet-stun::Capacity::scope_id` 同名同义）。
    /// 桩在一台机器上接多颗卫星时，同一个 scope 的 `active` 是**整机**在途，
    /// 不是每颗卫星各算各的——否则并发 1 的引擎会被各卫星各自超卖。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scope_id: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Frame {
    #[serde(rename = "t", default)]
    pub t: String,
    #[serde(default)]
    pub seq: Option<i64>,
    #[serde(default)]
    pub sid: Option<String>,

    // hello_ack
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub max_body_bytes: Option<i64>,
    #[serde(default)]
    pub max_concurrency: Option<i64>,
    #[serde(default)]
    pub max_frame_bytes: Option<i64>,
    #[serde(default)]
    pub server_time: Option<i64>,

    // req
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub headers: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    pub body_len: Option<i64>,
    #[serde(default)]
    pub body_sha256: Option<String>,
    #[serde(default)]
    pub b64: Option<String>,
    #[serde(default)]
    pub deadline_at: Option<i64>,
    #[serde(default)]
    pub request_id: Option<String>,
    /// **渠道标签**（satnet/1 增字段，2026-12-26）。`link_secret` 认的是**桩**，
    /// 一台桩可以在中心挂多条渠道；卫星把「这一单是按哪条渠道准入的」原样带下来，
    /// 桩照它挑引擎。缺省 = 老卫星 = 这台桩只有一路（或不区分）。
    /// 值来自桩自己上报的 `models[].channel`，中心只是把它送回来：桩报的标签与
    /// 收回的标签不一致时中心按 `channel_mismatch` 拒结算，桩不能自己挑渠道。
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,

    // resp_* （桩只会收到 cancel/err/ping/hello_ack，这里保留全字段便于诊断）
    #[serde(default)]
    pub err_code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,

    // hello_ack（卫星上多出来的两个字段，中心不发也没关系）
    #[serde(default)]
    pub sat_id: Option<String>,
    #[serde(default)]
    pub dir_epoch: Option<i64>,
    // hello_ack（中心直接隧道专用，字段名与 satnet/frames.go 的 Outbound 一致）：
    // 中心自报「谁给它的内容签名」+ 「这条隧道只做建档、推理不会走这里」。
    // 桩把前者 TOFU 钉住（satdir::adopt_center_key），看到后者就把话讲明白，
    // 两者都是为了让桩装好就位、无需人工带外配置。
    #[serde(default)]
    pub dir_kid: Option<String>,
    #[serde(default)]
    pub dir_pubkey_b64url: Option<String>,
    #[serde(default)]
    pub dir_fingerprint_sha256: Option<String>,
    /// 缺省 = 旧中心 = 直通仍开；`Some(true)` = 中心明确关闭了直通。
    #[serde(default)]
    pub direct_tunnel_off: Option<bool>,

    // drain：对端要退役这条隧道。grace_ms = 允许把在途请求跑完的窗口。
    #[serde(default)]
    pub grace_ms: Option<i64>,
    /// 对端顺手给的候选列表。**只当提示**：拨号依据只能是中心签名的目录，
    /// 否则一颗被攻陷的卫星就能把所有桩引到攻击者的机器上。
    #[serde(default)]
    pub candidates: Option<Vec<SatCandidate>>,
}

/// `drain.candidates` 里的一条（与 `satnet-stun` 的 `SatCandidate` 同形）。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SatCandidate {
    #[serde(default)]
    pub sat_id: String,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub weight: i64,
    #[serde(default)]
    pub expires_at: i64,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}
