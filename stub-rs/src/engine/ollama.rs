// Ollama 原生协议适配：/api/tags 列模型，/api/chat 流式 NDJSON。
// 对中心只暴露 OpenAI 兼容 SSE（中心 relay 的 OpenAI 上游格式），并在最后一个
// NDJSON 行的 prompt_eval_count/eval_count 基础上补出 usage chunk，
// 让中心的计费口径与直连 Ollama 的 OpenAI 端点一致。
use super::{estimate_tokens, Disclosure, ExecEvent, ExecOutcome, ExecRequest};
use crate::frames::{EngineModel, Usage};
use crate::httpclient::{get, post_json, Body};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

#[derive(Clone)]
pub struct Ollama {
    pub base: String,
    pub disclosure: Disclosure,
    /// 引擎密钥：Ollama 自己不收密钥，但 provider 常把它挂在 Ollama 前面的反代/网关上，
    /// 所以这一跳照样带上（空 = 不带鉴权头）。
    pub api_key: String,
}

impl Ollama {
    pub async fn models(&self) -> Result<Vec<EngineModel>> {
        let mut resp = get(&self.base, "/api/tags", &self.api_key).await?;
        if resp.status != 200 {
            return Err(anyhow!("/api/tags -> HTTP {}", resp.status));
        }
        let text = resp.body.read_all_text().await?;
        let v: Value = serde_json::from_str(&text)?;
        let running = self.running_models().await;

        let mut out: Vec<EngineModel> = Vec::new();
        if let Some(arr) = v.get("models").and_then(|m| m.as_array()) {
            for m in arr {
                let name = m
                    .get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                if name.is_empty() {
                    continue;
                }
                let details = m.get("details").cloned().unwrap_or(json!({}));
                let quant = details
                    .get("quantization_level")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let size = m.get("size").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
                let context = details
                    .get("context_length")
                    .and_then(|x| x.as_i64())
                    .unwrap_or(0);
                let loaded = running.iter().any(|r| r.starts_with(&name));
                out.push(EngineModel {
                    vram_mb: size / (1024 * 1024),
                    name: name.clone(),
                    platform_model: name.clone(),
                    context,
                    quant,
                    loaded,
                    state: if loaded {
                        "loaded".into()
                    } else {
                        "unloaded".into()
                    },
                    // 不在显存里 = 首次调用要把模型读进显存，属已披露的慢
                    cold_start_ms: super::cold_budget_for_state(self.disclosure, loaded),
                    sla_ttft_ms: self.disclosure.sla_ttft_ms,
                    ..Default::default()
                });
            }
        }
        Ok(out)
    }

    async fn running_models(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(mut resp) = get(&self.base, "/api/ps", &self.api_key).await {
            if resp.status == 200 {
                if let Ok(text) = resp.body.read_all_text().await {
                    if let Ok(v) = serde_json::from_str::<Value>(&text) {
                        if let Some(arr) = v.get("running").and_then(|m| m.as_array()) {
                            for r in arr {
                                if let Some(n) = r.get("name").and_then(|x| x.as_str()) {
                                    out.push(n.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
        out
    }

    pub fn execute(&self, req: ExecRequest) -> mpsc::UnboundedReceiver<ExecEvent> {
        let base = self.base.clone();
        let key = self.api_key.clone();
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let start = Instant::now();
            if let Err(e) = run(&base, &key, &req, &tx, start).await {
                let _ = tx.send(ExecEvent::Done(ExecOutcome {
                    usage: Usage::default(),
                    usage_source: "none".into(),
                    finish_reason: "error".into(),
                    ttft_ms: -1,
                    duration_ms: super::now_millis(start),
                    engine: "ollama".into(),
                    error: Some(e.to_string()),
                }));
            }
        });
        rx
    }
}

fn map_model(m: &str) -> String {
    match m.strip_prefix("ollama/") {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => m.to_string(),
    }
}

fn ollama_payload(body: &Value) -> Value {
    let model = body
        .get("model")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let messages = body.get("messages").cloned().unwrap_or_else(|| json!([]));
    let mut payload = json!({
        "model": map_model(&model),
        "messages": messages,
        "stream": true,
    });
    let mut options = json!({});
    if let Some(v) = body.get("max_tokens").and_then(|x| x.as_i64()) {
        options["num_predict"] = json!(v);
    } else if let Some(v) = body.get("max_completion_tokens").and_then(|x| x.as_i64()) {
        options["num_predict"] = json!(v);
    }
    for k in ["temperature", "top_p", "top_k", "seed"] {
        if let Some(v) = body.get(k) {
            options[k] = v.clone();
        }
    }
    if let Some(stop) = body.get("stop") {
        payload["stop"] = stop.clone();
    }
    if options.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
        payload["options"] = options;
    }
    payload
}

async fn run(
    base: &str,
    api_key: &str,
    req: &ExecRequest,
    tx: &mpsc::UnboundedSender<ExecEvent>,
    start: Instant,
) -> Result<()> {
    // OpenAI 兼容语义：请求体里没有 stream 字段 = 非流式。
    // 之前默认 true，导致消费者发非流式请求却收到 SSE 块。
    let stream_mode = req
        .body
        .get("stream")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let model = req
        .body
        .get("model")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if req.native {
        return run_native(base, api_key, req, tx, start).await;
    }
    let payload = ollama_payload(&req.body);
    let body_str = if stream_mode {
        serde_json::to_string(&payload)?
    } else {
        let mut p = payload.clone();
        p["stream"] = json!(false);
        serde_json::to_string(&p)?
    };

    let mut resp = post_json(base, "/api/chat", &body_str, api_key).await?;
    let ct = if stream_mode {
        "text/event-stream".to_string()
    } else {
        "application/json".to_string()
    };
    if resp.status != 200 {
        let text = resp.body.read_all_text().await.unwrap_or_default();
        let _ = tx.send(ExecEvent::Head {
            status: resp.status,
            content_type: "application/json".into(),
        });
        let err = json!({"error": {"message": format!("ollama /api/chat HTTP {}: {}", resp.status, trim(&text)), "type": "upstream_error", "code": resp.status}});
        let _ = tx.send(ExecEvent::Chunk(err.to_string().into_bytes()));
        return Ok(());
    }
    let _ = tx.send(ExecEvent::Head {
        status: 200,
        content_type: ct,
    });

    let id = format!("chatcmpl-{}", hex_sid(&req.sid));
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let mut body = resp.body;
    if !stream_mode {
        return passthrough_json(&mut body, tx, &model, start).await;
    }

    let mut prompt_tokens = 0i64;
    let mut completion_tokens = 0i64;
    let mut finish_reason = String::new();
    let mut first = true;
    let mut ttft = -1i64;
    let mut content_chars = String::new();
    let mut saw_counts = false;

    while let Some(line) = body.read_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let v: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                return Err(anyhow!("ollama NDJSON 解析失败: {e}: {}", trim(&line)));
            }
        };
        if let Some(err) = v.get("error").and_then(|x| x.as_str()) {
            return Err(anyhow!("ollama error: {err}"));
        }

        let content = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or("");

        if first {
            let chunk = json!({
                "id": id, "object": "chat.completion.chunk", "created": created, "model": model,
                "choices": [{"index":0, "delta": {"role":"assistant","content":""}, "finish_reason": null}]
            });
            emit(tx, sse(&chunk));
            first = false;
        }

        if !content.is_empty() {
            if ttft < 0 {
                ttft = super::now_millis(start);
            }
            content_chars.push_str(content);
            let chunk = json!({
                "id": id, "object": "chat.completion.chunk", "created": created, "model": model,
                "choices": [{"index":0, "delta": {"content": content}, "finish_reason": null}]
            });
            emit(tx, sse(&chunk));
        }

        if v.get("done").and_then(|x| x.as_bool()).unwrap_or(false) {
            prompt_tokens = v
                .get("prompt_eval_count")
                .and_then(|x| x.as_i64())
                .unwrap_or(0);
            completion_tokens = v.get("eval_count").and_then(|x| x.as_i64()).unwrap_or(0);
            saw_counts = prompt_tokens > 0 || completion_tokens > 0;
            finish_reason = v
                .get("done_reason")
                .and_then(|x| x.as_str())
                .unwrap_or("stop")
                .to_string();
        }
    }

    let fin = if finish_reason.is_empty() {
        "stop".to_string()
    } else {
        finish_reason.clone()
    };
    let chunk = json!({
        "id": id, "object": "chat.completion.chunk", "created": created, "model": model,
        "choices": [{"index":0, "delta": {}, "finish_reason": fin}]
    });
    emit(tx, sse(&chunk));

    let mut source = "engine".to_string();
    if !saw_counts {
        prompt_tokens = estimate_tokens(&prompt_text(&req.body));
        completion_tokens = estimate_tokens(&content_chars);
        source = "estimate".to_string();
    }
    let usage_chunk = json!({
        "id": id, "object": "chat.completion.chunk", "created": created, "model": model,
        "choices": [],
        "usage": {
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens + completion_tokens
        }
    });
    emit(tx, sse(&usage_chunk));
    let _ = tx.send(ExecEvent::Chunk("data: [DONE]\n\n".as_bytes().to_vec()));

    let _ = tx.send(ExecEvent::Done(ExecOutcome {
        usage: Usage {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens + completion_tokens,
            stub_estimated: source == "estimate",
        },
        usage_source: source,
        finish_reason: fin,
        ttft_ms: ttft,
        duration_ms: super::now_millis(start),
        engine: "ollama".into(),
        error: None,
    }));
    Ok(())
}

/// 原生语义透传：Ollama 类型渠道（New API channel type=4）会打 /api/chat、/api/generate，
/// 请求与响应都是 Ollama 原生格式（NDJSON / JSON），中心按 prompt_eval_count/eval_count 计费。
async fn run_native(
    base: &str,
    api_key: &str,
    req: &ExecRequest,
    tx: &mpsc::UnboundedSender<ExecEvent>,
    start: Instant,
) -> Result<()> {
    let path = if req.path.is_empty() {
        "/api/chat"
    } else {
        req.path.as_str()
    };
    let stream = req
        .body
        .get("stream")
        .and_then(|x| x.as_bool())
        .unwrap_or(path == "/api/chat" || path == "/api/generate");
    let mut payload = req.body.clone();
    if let Some(obj) = payload.as_object_mut() {
        if let Some(m) = obj
            .get("model")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
        {
            obj.insert("model".into(), json!(map_model(&m)));
        }
    }
    let mut resp = post_json(base, path, &payload.to_string(), api_key).await?;
    if resp.status != 200 {
        let text = resp.body.read_all_text().await.unwrap_or_default();
        let _ = tx.send(ExecEvent::Head {
            status: resp.status,
            content_type: "application/json".into(),
        });
        let _ = tx.send(ExecEvent::Chunk(text.into_bytes()));
        return Ok(());
    }
    let ct = if resp.content_type.is_empty() {
        if stream {
            "application/x-ndjson".to_string()
        } else {
            "application/json".to_string()
        }
    } else {
        resp.content_type.clone()
    };
    let _ = tx.send(ExecEvent::Head {
        status: 200,
        content_type: ct,
    });

    let mut body = resp.body;
    let mut pt = 0i64;
    let mut ctok = 0i64;
    let mut finish = "stop".to_string();

    if !stream {
        let text = body.read_all_text().await?;
        let v: Value = serde_json::from_str(&text).unwrap_or(json!({}));
        if let Some(e) = v.get("error").and_then(|x| x.as_str()) {
            return Err(anyhow!("ollama error: {e}"));
        }
        pt = v
            .get("prompt_eval_count")
            .and_then(|x| x.as_i64())
            .unwrap_or(0);
        ctok = v.get("eval_count").and_then(|x| x.as_i64()).unwrap_or(0);
        let _ = tx.send(ExecEvent::Chunk(text.into_bytes()));
    } else {
        let mut buf: Vec<u8> = Vec::new();
        while let Some(line) = body.read_line().await? {
            let _ = tx.send(ExecEvent::Chunk({
                let mut v = line.clone().into_bytes();
                v.push(b'\n');
                v
            }));
            let v: Value = serde_json::from_str(line.trim()).unwrap_or(json!({}));
            if let Some(e) = v.get("error").and_then(|x| x.as_str()) {
                return Err(anyhow!("ollama error: {e}"));
            }
            if v.get("done").and_then(|x| x.as_bool()).unwrap_or(false) {
                pt = v
                    .get("prompt_eval_count")
                    .and_then(|x| x.as_i64())
                    .unwrap_or(0);
                ctok = v.get("eval_count").and_then(|x| x.as_i64()).unwrap_or(0);
                finish = v
                    .get("done_reason")
                    .and_then(|x| x.as_str())
                    .unwrap_or("stop")
                    .to_string();
            } else if buf.len() < 4096 {
                buf.extend_from_slice(line.as_bytes());
            }
        }
    }
    let source = if pt > 0 || ctok > 0 {
        "engine"
    } else {
        "estimate"
    };
    if source == "estimate" {
        pt = estimate_tokens(&prompt_text(&req.body));
        if ctok == 0 {
            ctok = 1;
        }
    }
    let _ = tx.send(ExecEvent::Done(ExecOutcome {
        usage: Usage {
            prompt_tokens: pt,
            completion_tokens: ctok,
            total_tokens: pt + ctok,
            stub_estimated: source == "estimate",
        },
        usage_source: source.into(),
        finish_reason: finish,
        ttft_ms: super::now_millis(start),
        duration_ms: super::now_millis(start),
        engine: "ollama".into(),
        error: None,
    }));
    Ok(())
}

/// 非流式：把 Ollama 的原生 JSON 结果改写成 OpenAI 的 chat.completion。
async fn passthrough_json(
    body: &mut Body,
    tx: &mpsc::UnboundedSender<ExecEvent>,
    model: &str,
    start: Instant,
) -> Result<()> {
    let text = body.read_all_text().await?;
    let v: Value = serde_json::from_str(&text)?;
    let content = v
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    let pt = v
        .get("prompt_eval_count")
        .and_then(|x| x.as_i64())
        .unwrap_or(0);
    let ct = v.get("eval_count").and_then(|x| x.as_i64()).unwrap_or(0);
    let (pt, ct, source) = if pt > 0 || ct > 0 {
        (pt, ct, "engine".to_string())
    } else {
        (
            estimate_tokens(&content),
            estimate_tokens(&content),
            "estimate".to_string(),
        )
    };
    let resp = json!({
        "id": "chatcmpl-ollama",
        "object": "chat.completion",
        "created": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0),
        "model": model,
        "choices": [{"index":0,"message":{"role":"assistant","content":content},"finish_reason":"stop"}],
        "usage": {"prompt_tokens": pt, "completion_tokens": ct, "total_tokens": pt + ct}
    });
    let bytes = resp.to_string().into_bytes();
    let _ = tx.send(ExecEvent::Chunk(bytes));
    let _ = tx.send(ExecEvent::Done(ExecOutcome {
        usage: Usage {
            prompt_tokens: pt,
            completion_tokens: ct,
            total_tokens: pt + ct,
            stub_estimated: source == "estimate",
        },
        usage_source: source,
        finish_reason: "stop".into(),
        ttft_ms: super::now_millis(start),
        duration_ms: super::now_millis(start),
        engine: "ollama".into(),
        error: None,
    }));
    Ok(())
}

fn prompt_text(body: &Value) -> String {
    let mut acc = String::new();
    if let Some(arr) = body.get("messages").and_then(|m| m.as_array()) {
        for m in arr {
            if let Some(c) = m.get("content").and_then(|c| c.as_str()) {
                acc.push_str(c);
                acc.push('\n');
            }
        }
    }
    acc
}

fn emit(tx: &mpsc::UnboundedSender<ExecEvent>, s: String) {
    let _ = tx.send(ExecEvent::Chunk(s.into_bytes()));
}

fn sse(v: &Value) -> String {
    format!("data: {}\n\n", v)
}

fn hex_sid(sid: &str) -> String {
    sid.replace("stun-", "").chars().take(12).collect()
}

fn trim(s: &str) -> String {
    let s = s.trim();
    if s.len() > 240 {
        format!("{}…", &s[..240])
    } else {
        s.to_string()
    }
}
