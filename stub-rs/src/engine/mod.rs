pub mod ollama;
pub mod openai;

use crate::frames::{EngineModel, Usage};
use anyhow::Result;
use serde_json::Value;
use std::time::Instant;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub sid: String,
    pub model: String,
    pub body: Value,
    pub deadline_at: i64,
    /// 入站路径。中心按渠道类型发不同语义：
    /// OpenAI 类型渠道 → /v1/chat/completions；Ollama 类型渠道 → /api/chat（原生 NDJSON）。
    pub path: String,
    /// true = 请求/响应都按引擎原生语义透传，不做 OpenAI 改写
    pub native: bool,
}

#[derive(Debug)]
pub enum ExecEvent {
    Head { status: u16, content_type: String },
    Chunk(Vec<u8>),
    Done(ExecOutcome),
}

#[derive(Debug, Clone)]
pub struct ExecOutcome {
    pub usage: Usage,
    /// upstream = 引擎自身给出的 usage；engine = 由引擎的 eval 计数换算；
    /// estimate = 本地字符估算（只用于漂移监测）
    pub usage_source: String,
    pub finish_reason: String,
    pub ttft_ms: i64,
    pub duration_ms: i64,
    pub engine: String,
    pub error: Option<String>,
}

/// provider 声明的披露参数（中心把它写进节点档案，用于超时预算与 SLA 判断）
#[derive(Clone, Copy, Debug, Default)]
pub struct Disclosure {
    pub cold_start_ms: i64,
    pub sla_ttft_ms: i64,
}

#[derive(Clone)]
pub enum Engine {
    Ollama(ollama::Ollama),
    OpenAI(openai::OpenAI),
}

impl Engine {
    pub fn name(&self) -> &'static str {
        match self {
            Engine::Ollama(_) => "ollama",
            Engine::OpenAI(_) => "openai",
        }
    }

    /// 该引擎能否原生讲某种协议（决定中心 Ollama 类型渠道能否落到这个节点）
    pub fn speaks(&self, protocol: &str) -> bool {
        match (self, protocol) {
            (Engine::Ollama(_), "ollama") => true,
            (Engine::OpenAI(_), "openai") => true,
            (Engine::Ollama(_), "openai") => true, // Ollama 也有 /v1 兼容口
            _ => false,
        }
    }

    /// 出站用的引擎密钥（空 = 不带 Authorization）
    pub fn api_key(&self) -> &str {
        match self {
            Engine::Ollama(e) => &e.api_key,
            Engine::OpenAI(e) => &e.api_key,
        }
    }

    /// 这一路引擎的 base。scope（并发闸的记账键）与 self-check 展示都要用它。
    pub fn base(&self) -> &str {
        match self {
            Engine::Ollama(e) => &e.base,
            Engine::OpenAI(e) => &e.base,
        }
    }

    pub async fn models(&self) -> Result<Vec<EngineModel>> {
        match self {
            Engine::Ollama(e) => e.models().await,
            Engine::OpenAI(e) => e.models().await,
        }
    }

    pub fn execute(&self, req: ExecRequest) -> mpsc::UnboundedReceiver<ExecEvent> {
        match self {
            Engine::Ollama(e) => e.execute(req),
            Engine::OpenAI(e) => e.execute(req),
        }
    }

    /// auto 探测：先看 Ollama 原生 /api/tags，再看 OpenAI /models。
    /// 探测请求也带上密钥 —— 引擎开了 --api-key 时，不带密钥的 /api/tags 会 401，
    /// 于是「引擎明明活着却被认成 OpenAI」，渠道类型跟着配错。
    pub async fn detect(base: &str, d: Disclosure, api_key: &str) -> Engine {
        if let Ok(resp) = crate::httpclient::get(base, "/api/tags", api_key).await {
            if resp.status == 200 {
                return Engine::Ollama(ollama::Ollama {
                    base: base.to_string(),
                    disclosure: d,
                    api_key: api_key.to_string(),
                });
            }
        }
        Engine::OpenAI(openai::OpenAI {
            base: normalize_openai_base(base),
            disclosure: d,
            api_key: api_key.to_string(),
        })
    }

    /// 目录/能力探针：GET 类小端点，直接由引擎回答（不透传到消费端语义）
    pub async fn probe(&self, path: &str) -> Result<(u16, String, String)> {
        match self {
            Engine::Ollama(e) => match path {
                "/api/version" | "/api/ps" | "/api/tags" => {
                    let mut r = crate::httpclient::get(&e.base, path, &e.api_key).await?;
                    Ok((
                        r.status,
                        r.content_type,
                        r.body.read_all_text().await.unwrap_or_default(),
                    ))
                }
                _ => Err(anyhow::anyhow!("ollama engine: no such probe {path}")),
            },
            Engine::OpenAI(e) => {
                let root = openai_root(&e.base);
                let p = path.trim_start_matches("/v1");
                let p = if p.is_empty() { "/health" } else { p };
                let mut r = crate::httpclient::get(&root, p, &e.api_key).await?;
                Ok((
                    r.status,
                    r.content_type,
                    r.body.read_all_text().await.unwrap_or_default(),
                ))
            }
        }
    }
}

/// 冷启动预算：provider 声明优先，否则兜底 120s（闲时卸载再加载的典型量级）
pub fn cold_budget(d: Disclosure) -> i64 {
    if d.cold_start_ms > 0 {
        d.cold_start_ms
    } else {
        crate::config::DEFAULT_COLD_START_MS
    }
}

/// 冷启动预算取「provider 披露」与「引擎当前状态」的较大值。
/// 闲时卸载（llama-server --cache-type-k / ollama 自动卸载）是个人 provider 的常态：
/// 此刻显存里热着，不代表下一次请求也热——所以已加载不能抹掉披露值。
pub fn cold_budget_for_state(d: Disclosure, loaded: bool) -> i64 {
    let observed = if loaded {
        0
    } else {
        crate::config::DEFAULT_COLD_START_MS
    };
    d.cold_start_ms.max(observed)
}

/// 去掉 /v1 得到引擎根地址（llama-server 的 /props、/health 在根上）
pub fn openai_root(base: &str) -> String {
    base.trim_end()
        .trim_end_matches("/v1")
        .trim_end_matches('/')
        .to_string()
}

/// OpenAI 端点的 base 需要含 /v1（若用户没写，自动补上）。
pub fn normalize_openai_base(base: &str) -> String {
    let b = base.trim_end_matches('/');
    if b.ends_with("/v1") {
        b.to_string()
    } else {
        format!("{b}/v1")
    }
}

/// 粗粒度 token 估算（仅用于 usage 缺失时的漂移监测，不参与中心计费）。
pub fn estimate_tokens(text: &str) -> i64 {
    let mut ascii = 0i64;
    let mut wide = 0i64;
    for ch in text.chars() {
        if (ch as u32) < 128 {
            ascii += 1;
        } else {
            wide += 1;
        }
    }
    let est = ascii / 4 + wide;
    est.max(1)
}

pub fn now_millis(start: Instant) -> i64 {
    start.elapsed().as_millis() as i64
}
