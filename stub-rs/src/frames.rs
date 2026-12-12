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
    #[serde(default)]
    pub reason: Option<String>,

    // resp_* （桩只会收到 cancel/err/ping/hello_ack，这里保留全字段便于诊断）
    #[serde(default)]
    pub err_code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}
