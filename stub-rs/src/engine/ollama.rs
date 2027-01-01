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
                    channel: String::new(),
                    // 这一路是 Ollama 原生协议（/api/chat），中心据此把渠道建成 4 型
                    engine: "ollama".into(),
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

/// 调用方放在**顶层**、Ollama 也认的顶层字段：原样搬，不改名、不解释。
/// （`think` 是 qwen3 / deepseek-r / gemma3 这类思考模型的开关，之前被丢掉，
/// 于是「关掉思考」这条再普通不过的指令在这条路上根本传不到 Ollama ——
/// num_predict=64 的请求会全被 thinking 吃光，用户看到的是 content 为空。）
const OLLAMA_TOP_FIELDS: &[&str] = &[
    "think",
    "keep_alive",
    "format",
    "raw",
    "tools",
    "tool_choice",
    "template",
    "truncate",
];

/// 只有 OpenAI 一侧才有意义、不该混进 Ollama `options` 的字段：不转发。
/// 计费口径不靠它们（token 是中心自己数的），列出来只为了一句：
/// **没有**「上游参数太多不敢传」这回事 —— 除了这堆和上面我们自己要控的，
/// 其余一律透传。
const OPENAI_ONLY_FIELDS: &[&str] = &[
    "max_tokens",
    "max_completion_tokens",
    "stop",
    "response_format",
    "thinking",
    "chat_template_kwargs",
    "reasoning_effort",
    "n",
    "logprobs",
    "top_logprobs",
    "service_tier",
    "parallel_tool_calls",
    "stream_options",
    "user",
    "modalities",
    "audio",
    "web_search_options",
    "functions",
    "function_call",
    "prediction",
    "store",
    "metadata",
    "seed_from", // 上游自己生成 seed 的机制，与引擎无关
];

/// 把 OpenAI 侧「要不要思考」的几种写法折成 Ollama 的 `think`。
/// 顶层显式给了 `think` 的话以它为准（那是调用方自己写明白的）。
fn think_from_openai_shape(body: &Value) -> Option<bool> {
    // thinking: {"type": "disabled" | "enabled"}（OpenAI/Anthropic 风格）
    if let Some(t) = body
        .get("thinking")
        .and_then(|x| x.get("type"))
        .and_then(|x| x.as_str())
    {
        match t {
            "disabled" => return Some(false),
            "enabled" | "adaptive" => return Some(true),
            _ => {}
        }
    }
    // chat_template_kwargs: {"enable_thinking": false}（vLLM 侧常见写法）
    if let Some(v) = body
        .get("chat_template_kwargs")
        .and_then(|x| x.get("enable_thinking"))
        .and_then(|x| x.as_bool())
    {
        return Some(v);
    }
    // reasoning_effort: "none" / "minimal" = 不思考
    if let Some(v) = body.get("reasoning_effort").and_then(|x| x.as_str()) {
        if v == "none" || v == "minimal" {
            return Some(false);
        }
    }
    None
}

/// OpenAI 兼容请求体 → Ollama `/api/chat` 载荷。
///
/// 只有三样东西是**桩说了算**的：`model`（要映射掉前缀）、`messages`、`stream`
/// （流式与否由会话决定）。其余参数属于调用方与引擎之间的事，桩不做筛选：
///   * Ollama 认的顶层字段（[OLLAMA_TOP_FIELDS]）原样搬到顶层；
///   * 调用方直接给的 `options` 对象整份搬进 options —— **它优先**，
///     因为「显式 options」比「顶层的 OpenAI 别名」更具体；
///   * OpenAI 侧的同名/近似名（temperature、top_p、num_ctx、mirostat、
///     repeat_penalty…）补进 options 里没被显式占掉的空位；
///   * [OPENAI_ONLY_FIELDS] 里那些只有上游一侧意义的字段不混进 options；
///   * 剩下我们不认识的字段一律透传：认不认识它们是 Ollama 的事，
///     不是桩的事。之前是白名单（只搬 4 个 sampling 参数），于是
///     `think:false`、`num_ctx`、`keep_alive`、`format` 到了桩这儿就没了。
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
    let mut options: serde_json::Map<String, Value> = serde_json::Map::new();

    // 显式 options 先占位：后面所有「补空位」都不覆盖它。
    if let Some(obj) = body.get("options").and_then(|x| x.as_object()) {
        for (k, v) in obj {
            options.insert(k.clone(), v.clone());
        }
    }

    // max_tokens / max_completion_tokens → num_predict（OpenAI 的别名）。
    let limit = body
        .get("max_tokens")
        .and_then(|x| x.as_i64())
        .or_else(|| body.get("max_completion_tokens").and_then(|x| x.as_i64()));
    if let Some(v) = limit {
        options.entry("num_predict").or_insert(json!(v));
    }
    // stop：Ollama 只认 options.stop —— 之前挂在顶层，Ollama 直接看不见。
    if let Some(stop) = body.get("stop") {
        options.entry("stop").or_insert(stop.clone());
    }
    // response_format → Ollama 的 format（"json" 或 json_schema 整份）。
    if let Some(rf) = body.get("response_format") {
        match rf.get("type").and_then(|x| x.as_str()) {
            Some("json_object") | Some("json") => payload["format"] = json!("json"),
            Some("json_schema") => payload["format"] = rf.clone(),
            _ => {}
        }
    }
    // 思考开关：显式 think > OpenAI 形状的几种写法。
    match body.get("think") {
        Some(v) => payload["think"] = v.clone(),
        None => {
            if let Some(t) = think_from_openai_shape(body) {
                payload["think"] = json!(t);
            }
        }
    }

    for k in OLLAMA_TOP_FIELDS {
        if let Some(v) = body.get(k) {
            payload[k] = v.clone();
        }
    }
    // 其余（含我们不认识的）：进 options，别丢。
    if let Some(obj) = body.as_object() {
        for (k, v) in obj {
            if matches!(k.as_str(), "model" | "messages" | "stream" | "options")
                || OPENAI_ONLY_FIELDS.contains(&k.as_str())
                || OLLAMA_TOP_FIELDS.contains(&k.as_str())
            {
                continue;
            }
            options.entry(k.as_str()).or_insert(v.clone());
        }
    }
    if !options.is_empty() {
        payload["options"] = Value::Object(options);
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
        // 与 openai.rs 同一条规矩：非 200 也要收尾。少了 Done，session 会把上游这句
        // "HTTP 401: insufficient balance" 改写成 504 / engine_timeout（见 openai.rs 那段注释）。
        let _ = tx.send(ExecEvent::Done(ExecOutcome {
            usage: Usage::default(),
            usage_source: "none".into(),
            error: Some(format!("upstream_http_{}", resp.status)),
            finish_reason: "error".into(),
            ttft_ms: -1,
            duration_ms: super::now_millis(start),
            engine: "ollama".into(),
        }));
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
        return passthrough_json(&mut body, tx, &model, &req, start).await;
    }

    let mut prompt_tokens = 0i64;
    let mut completion_tokens = 0i64;
    let mut finish_reason = String::new();
    let mut first = true;
    let mut ttft = -1i64;
    let mut content_chars = String::new();
    // 思考正文（qwen3 的 `message.thinking`）。它和 content 一样是生成出来的字，
    // 只在「引擎没给 eval_count」的兜底估算里参与计数 —— 引擎给了就按引擎的算（已经含思考）。
    let mut thinking_chars = String::new();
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
        // qwen3 / deepseek-r 这类思考模型把推理写在 `message.thinking` 里，`content` 可能
        // 一路是空串。以前这里只取 content ⇒ 两件事同时发生：消费者拿到空回答（现场踩过），
        // 而**思考那部分算力没人计量** —— 卫星看到的是空响应，按字符计费就变成 0。
        // 思考是真实生成的 token，必须照常计：把它按 OpenAI 风格的 `reasoning_content`
        // 原样转出去（Ollama 自己的 /v1/chat/completions 也是这么放的），下游按正常输出计。
        let thinking = v
            .get("message")
            .and_then(|m| m.get("thinking"))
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

        if !thinking.is_empty() {
            // 第一个可见 token 可能就是思考 —— SLA 的 TTFT 按它算，不当成「还没开始出字」。
            if ttft < 0 {
                ttft = super::now_millis(start);
            }
            thinking_chars.push_str(thinking);
            let chunk = json!({
                "id": id, "object": "chat.completion.chunk", "created": created, "model": model,
                "choices": [{"index":0, "delta": {"reasoning_content": thinking}, "finish_reason": null}]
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
        // 思考按正常 token 计：兜底估算里必须把 thinking 的字算进输出，否则思考越多越便宜。
        completion_tokens = estimate_tokens(&content_chars) + estimate_tokens(&thinking_chars);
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
    req: &ExecRequest,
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
    // 思考正文同样按正常输出转出去（OpenAI 风格 reasoning_content）：qwen3 这类模型
    // content 可能为空，不转就既看不见也没人计量。
    let thinking = v
        .get("message")
        .and_then(|m| m.get("thinking"))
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
        // 兜底估算：prompt 数**按请求正文**估（以前误按回答正文估，答案越短 prompt 数越假），
        // 输出数 = 回答 + 思考（思考是真实生成的字，不计就是把思考当免费）。
        (
            estimate_tokens(&prompt_text(&req.body)),
            estimate_tokens(&content) + estimate_tokens(&thinking),
            "estimate".to_string(),
        )
    };
    // done_reason 原样照抄，**别写死 "stop"**。Ollama 把预算花完时说的是 length；写死就是把
    // 「max_tokens 太小、正文还没开口就被截断」报成「正常说完」。代价不止在客户端看见的那一眼：
    // 账本里的 finish_reason 也来自这里，中心侧按它记账/评分，一条空正文的截断回答会被当成
    // 一次成功服务（qwen3 这类开着思考的模型最常踩：200 个 token 全花在 thinking 上）。
    // 只有引擎没给这个字段时才退回 stop。
    let fin = match v.get("done_reason").and_then(|x| x.as_str()) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => "stop".to_string(),
    };
    let resp = json!({
        "id": "chatcmpl-ollama",
        "object": "chat.completion",
        "created": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0),
        "model": model,
        "choices": [{"index":0,"message":{"role":"assistant","content":content,"reasoning_content":thinking},"finish_reason": fin}],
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
        finish_reason: fin,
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

#[cfg(test)]
mod passthrough_tests {
    use super::*;

    // 桩不是参数过滤器。唯一由桩说了算的是 model / messages / stream；
    // 其余参数属于调用方与引擎之间的事，桩不认识也不丢。
    // 这一组测试钉的是 0.1.24 之前那次真实的漏：`think:false` 到了桩这儿就没了，
    // Ollama 把整个 max_tokens 预算花在思考上，用户看到一条空回复。

    #[test]
    fn top_level_think_passes_through() {
        let p = ollama_payload(&json!({
            "model": "qwen3:4b",
            "messages": [{"role": "user", "content": "hi"}],
            "think": false,
            "options": {"num_predict": 40}
        }));
        assert_eq!(p["think"], json!(false), "think 是 Ollama 的顶层字段");
        assert_eq!(p["options"]["num_predict"], json!(40));
    }

    #[test]
    fn openai_thinking_shapes_map_to_think() {
        for (body, want) in [
            (json!({"thinking": {"type": "disabled"}}), json!(false)),
            (json!({"thinking": {"type": "enabled"}}), json!(true)),
            (
                json!({"chat_template_kwargs": {"enable_thinking": false}}),
                json!(false),
            ),
            (json!({"reasoning_effort": "none"}), json!(false)),
        ] {
            let mut b = body.clone();
            b["model"] = json!("qwen3:4b");
            b["messages"] = json!([{"role": "user", "content": "hi"}]);
            let p = ollama_payload(&b);
            assert_eq!(p["think"], want, "{body} 应折成 think={want}");
        }
        // 显式 think 优先于 OpenAI 形状的写法。
        let p = ollama_payload(&json!({
            "model": "qwen3:4b",
            "messages": [],
            "think": true,
            "thinking": {"type": "disabled"}
        }));
        assert_eq!(p["think"], json!(true));
    }

    #[test]
    fn other_ollama_top_level_fields_pass_through() {
        let p = ollama_payload(&json!({
            "model": "qwen3:4b",
            "messages": [],
            "keep_alive": "30s",
            "raw": true,
            "truncate": false,
            "template": "{{ .Prompt }}"
        }));
        assert_eq!(p["keep_alive"], json!("30s"));
        assert_eq!(p["raw"], json!(true));
        assert_eq!(p["truncate"], json!(false));
        assert_eq!(p["template"], json!("{{ .Prompt }}"));
    }

    #[test]
    fn response_format_becomes_ollama_format() {
        let p = ollama_payload(&json!({
            "model": "qwen3:4b",
            "messages": [],
            "response_format": {"type": "json_object"}
        }));
        assert_eq!(p["format"], json!("json"));
        let p = ollama_payload(&json!({
            "model": "qwen3:4b",
            "messages": [],
            "response_format": {"type": "json_schema", "json_schema": {"name": "x"}}
        }));
        assert_eq!(p["format"]["type"], json!("json_schema"));
    }

    #[test]
    fn openai_aliases_land_in_options() {
        let p = ollama_payload(&json!({
            "model": "qwen3:4b",
            "messages": [],
            "max_tokens": 64,
            "temperature": 0.7,
            "top_p": 0.9,
            "top_k": 20,
            "seed": 7,
            "stop": ["END"]
        }));
        assert_eq!(
            p["options"]["num_predict"],
            json!(64),
            "max_tokens 的 Ollama 别名"
        );
        assert_eq!(p["options"]["temperature"], json!(0.7));
        assert_eq!(p["options"]["top_p"], json!(0.9));
        assert_eq!(p["options"]["top_k"], json!(20));
        assert_eq!(p["options"]["seed"], json!(7));
        assert_eq!(
            p["options"]["stop"],
            json!(["END"]),
            "stop 必须在 options 里"
        );
    }

    #[test]
    fn explicit_options_win_over_top_level_aliases() {
        let p = ollama_payload(&json!({
            "model": "qwen3:4b",
            "messages": [],
            "temperature": 0.9,
            "options": {"temperature": 0.1, "num_ctx": 8192}
        }));
        assert_eq!(p["options"]["temperature"], json!(0.1));
        assert_eq!(p["options"]["num_ctx"], json!(8192));
    }

    #[test]
    fn unknown_fields_are_forwarded_not_dropped() {
        // 桩不认识 mirostat / num_ctx / llm_kv_cache 不要紧，Ollama 认识。
        let p = ollama_payload(&json!({
            "model": "qwen3:4b",
            "messages": [],
            "num_ctx": 8192,
            "mirostat": 2,
            "faux_field_for_a_fake_engine": {"a": 1}
        }));
        assert_eq!(p["options"]["num_ctx"], json!(8192));
        assert_eq!(p["options"]["mirostat"], json!(2));
        assert_eq!(
            p["options"]["faux_field_for_a_fake_engine"],
            json!({"a": 1})
        );
    }

    #[test]
    fn openai_only_fields_do_not_pollute_options() {
        let p = ollama_payload(&json!({
            "model": "qwen3:4b",
            "messages": [],
            "max_tokens": 32,
            "reasoning_effort": "low",
            "stream_options": {"include_usage": true},
            "parallel_tool_calls": false,
            "service_tier": "auto",
            "user": "u-1",
            "metadata": {"x": 1}
        }));
        let opts = p["options"].as_object().expect("options 应存在");
        for k in [
            "reasoning_effort",
            "stream_options",
            "parallel_tool_calls",
            "service_tier",
            "user",
            "metadata",
            "max_tokens",
        ] {
            assert!(
                !opts.contains_key(k),
                "{k} 是 OpenAI 一侧的字段，不该混进 options"
            );
        }
        assert_eq!(opts["num_predict"], json!(32));
    }

    #[test]
    fn stub_owned_fields_win() {
        // model 去前缀映射、messages 原样、stream 由会话决定 —— 这三样桩说了算。
        let p = ollama_payload(&json!({
            "model": "satnet:qwen3:4b",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": false
        }));
        assert_eq!(p["model"], json!(map_model("satnet:qwen3:4b")));
        assert_eq!(p["stream"], json!(true));
        assert_eq!(p["messages"][0]["content"], json!("hi"));
    }
}
