// OpenAI 兼容协议适配：/models 列模型，/chat/completions 透传（含 SSE 逐块转发）。
// 透传策略：尽量不改写上游响应；只在流式请求缺少 stream_options.include_usage 时
// 补一个 include_usage=true，让上游给出 usage，从而让中心按真实用量计费。
use super::{estimate_tokens, Disclosure, ExecEvent, ExecOutcome, ExecRequest};
use crate::frames::{EngineModel, Usage};
use crate::httpclient::{get, post_json};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::time::Instant;
use tokio::sync::mpsc;

#[derive(Clone)]
pub struct OpenAI {
    pub base: String, // 需要含 /v1
    pub disclosure: Disclosure,
    /// 引擎密钥（llama-server / vLLM 开了 --api-key 时用）；空 = 不带鉴权头
    pub api_key: String,
}

impl OpenAI {
    pub async fn models(&self) -> Result<Vec<EngineModel>> {
        let mut resp = get(&self.base, "/models", &self.api_key).await?;
        if resp.status != 200 {
            return Err(anyhow!("/models -> HTTP {}", resp.status));
        }
        let text = resp.body.read_all_text().await?;
        let v: Value = serde_json::from_str(&text)?;

        // llama-server 的 /props 会告诉我们引擎是不是在「闲时睡眠」（模型已卸载）。
        // 这类实例靠卸载换显存来最大化共享，第一次用要等加载，属需要披露的正常状态。
        let sleeping =
            match crate::httpclient::get(&super::openai_root(&self.base), "/props", &self.api_key)
                .await
            {
                Ok(mut r) if r.status == 200 => {
                    let t = r.body.read_all_text().await.unwrap_or_default();
                    serde_json::from_str::<Value>(&t)
                        .ok()
                        .and_then(|p| p.get("is_sleeping").and_then(|x| x.as_bool()))
                        .unwrap_or(false)
                }
                _ => false,
            };

        let mut out = Vec::new();
        if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
            for m in arr {
                let id = m
                    .get("id")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                if id.is_empty() {
                    continue;
                }
                let status = m
                    .pointer("status/value")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let ctx = m
                    .get("context_length")
                    .and_then(|x| x.as_i64())
                    .or_else(|| m.pointer("meta/n_ctx").and_then(|x| x.as_i64()))
                    .unwrap_or(0);
                let quant = m
                    .get("quantization")
                    .and_then(|x| x.as_str())
                    .or_else(|| m.pointer("meta/size").and_then(|x| x.as_i64()).map(|_| ""))
                    .unwrap_or("")
                    .to_string();
                let modalities: Vec<String> = m
                    .pointer("architecture/input_modalities")
                    .and_then(|x| x.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                let state = if !status.is_empty() {
                    status.clone()
                } else if sleeping {
                    "sleeping".to_string()
                } else {
                    "loaded".to_string()
                };
                let loaded = state == "loaded" || state == "running";
                out.push(EngineModel {
                    channel: String::new(),
                    // 这一路的闸不在引擎自己这里定：进程内多渠道路由时由 `advertise`
                    // 按渠道 stamps 真值。这一栏留 0 = 「引擎本身不声明」，出进程模式（老写法、
                    // 中心只能按整机顶层 engine 猜）就照 0 不写，不假装知道。
                    max_concurrency: 0,
                    // 引擎类别由引擎自己说：中心按它把这一路建成 openai 类型（协议走
                    // /v1/chat/completions），不是按整机顶层 engine 猜
                    engine: "openai".into(),
                    name: id.clone(),
                    platform_model: id.clone(),
                    // 原生 ID 由 modelname::report_wire_names 在出线上报前填：
                    // 那里才知道「引擎原串」与「对外名字」是否不同。
                    native_id: String::new(),
                    context: ctx,
                    quant,
                    vram_mb: 0,
                    loaded,
                    state: state.clone(),
                    cold_start_ms: super::cold_budget_for_state(self.disclosure, loaded),
                    sla_ttft_ms: self.disclosure.sla_ttft_ms,
                    input_modalities: modalities,
                });
            }
        }
        Ok(out)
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
                    engine: "openai".into(),
                    error: Some(e.to_string()),
                }));
            }
        });
        rx
    }
}

/// 入站路径 → 引擎路径（base 已含 /v1）
fn upstream_path(p: &str) -> String {
    match p {
        "/v1/completions" | "/completions" => "/completions".into(),
        "/v1/embeddings" | "/embeddings" => "/embeddings".into(),
        "/v1/responses" | "/responses" => "/responses".into(),
        _ => "/chat/completions".into(),
    }
}

fn upstream_model(m: &str) -> String {
    match m.strip_prefix("openai/") {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => m.to_string(),
    }
}

fn rewrite_body(body: &Value) -> String {
    let mut b = body.clone();
    if let Some(obj) = b.as_object_mut() {
        if let Some(model) = obj
            .get("model")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
        {
            obj.insert("model".into(), json!(upstream_model(&model)));
        }
        let stream = obj.get("stream").and_then(|x| x.as_bool()).unwrap_or(false);
        if stream && obj.get("stream_options").is_none() {
            obj.insert("stream_options".into(), json!({"include_usage": true}));
        }
    }
    b.to_string()
}

async fn run(
    base: &str,
    api_key: &str,
    req: &ExecRequest,
    tx: &mpsc::UnboundedSender<ExecEvent>,
    start: Instant,
) -> Result<()> {
    if req.native {
        return Err(anyhow!(
            "这个节点是 OpenAI 兼容引擎（{}），不接 Ollama 原生 {path}；请在中心把该节点配成 OpenAI 类型渠道",
            base,
            path = if req.path.is_empty() { "/api/chat" } else { &req.path }
        ));
    }
    let payload = rewrite_body(&req.body);
    let stream_mode = req
        .body
        .get("stream")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);

    let mut resp = post_json(base, &upstream_path(&req.path), &payload, api_key).await?;
    if resp.status != 200 {
        // 上游给了一个非 200：这是**回答**，不是"没回答"。状态、正文、以及一条 Done 都得交上去。
        //
        // Done 尤其不能省。少了它，session 的收流循环看到的是"引擎通道关掉了但没有终局"，
        // 于是替上游编一条 504 / engine_timeout —— 上游刚说的 `insufficient balance`
        // （当日额度用尽）就被改写成"超时"。卫星那边 `fatal_kind` 对 5xx 一律豁免
        // （一张 nginx 502 页面里也写着 "403 Forbidden"，不能当路废的证据），于是这条
        // 已经烧穿额度的路既不计失败、也不进冷却，下一单继续投。对照
        // `/cc/agents/runtime/common.py`：措辞 `insufficient balance` 是直接命中的，
        // 命中就把这个模型钉 12 小时。差别只在于那边直接对上上游，措辞不会被转写。
        let text = resp.body.read_all_text().await.unwrap_or_default();
        let _ = tx.send(ExecEvent::Head {
            status: resp.status,
            content_type: "application/json".into(),
        });
        let _ = tx.send(ExecEvent::Chunk(text.into_bytes()));
        let _ = tx.send(ExecEvent::Done(ExecOutcome {
            usage: Usage::default(),
            usage_source: "none".into(),
            // error 只放机器读的码：正文里的措辞已经随 Chunk 上去了，卫星会把正文前
            // 4096 字节和这条拼在一起判性质（satnetd consumer.rs 的 fatal 那段）。
            // 上游正文里可能带用户写的内容，别把它抄进 err_code（那个会进运维日志）。
            error: Some(format!("upstream_http_{}", resp.status)),
            finish_reason: "error".into(),
            ttft_ms: -1,
            duration_ms: super::now_millis(start),
            engine: "openai".into(),
        }));
        return Ok(());
    }
    let _ = tx.send(ExecEvent::Head {
        status: 200,
        content_type: resp.content_type.clone(),
    });

    let mut body = resp.body;
    if !stream_mode {
        let text = body.read_all_text().await?;
        let _ = tx.send(ExecEvent::Chunk(text.clone().into_bytes()));
        let v: Value = serde_json::from_str(&text).unwrap_or(json!({}));
        let (pt, ct) = read_usage(&v);
        let finish = v
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("finish_reason"))
            .and_then(|f| f.as_str())
            .unwrap_or("stop")
            .to_string();
        let content = v
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();
        let (pt, ct, source) = if pt > 0 || ct > 0 {
            (pt, ct, "upstream".to_string())
        } else {
            let p = estimate_tokens(&prompt_text(&req.body));
            (p, estimate_tokens(&content), "estimate".to_string())
        };
        let _ = tx.send(ExecEvent::Done(ExecOutcome {
            usage: Usage {
                prompt_tokens: pt,
                completion_tokens: ct,
                total_tokens: pt + ct,
                stub_estimated: source == "estimate",
            },
            usage_source: source,
            finish_reason: finish,
            ttft_ms: super::now_millis(start),
            duration_ms: super::now_millis(start),
            engine: "openai".into(),
            error: None,
        }));
        return Ok(());
    }

    let mut pt = 0i64;
    let mut ct = 0i64;
    let mut finish = String::new();
    let mut ttft = -1i64;
    let mut content = String::new();

    while let Some(line) = body.read_line().await? {
        if line.is_empty() {
            continue;
        }
        if let Some(data) = line.strip_prefix("data:") {
            let data = data.trim();
            if data == "[DONE]" {
                let _ = tx.send(ExecEvent::Chunk("data: [DONE]\n\n".as_bytes().to_vec()));
                break;
            }
            if let Ok(v) = serde_json::from_str::<Value>(data) {
                let (u1, u2) = read_usage(&v);
                if u1 > 0 || u2 > 0 {
                    pt = u1;
                    ct = u2;
                }
                if let Some(ch) = v.get("choices").and_then(|c| c.as_array()) {
                    for c in ch {
                        if let Some(fr) = c.get("finish_reason").and_then(|f| f.as_str()) {
                            if !fr.is_empty() && fr != "null" {
                                finish = fr.to_string();
                            }
                        }
                        if let Some(d) = c.get("delta").and_then(|d| d.get("content")) {
                            if let Some(s) = d.as_str() {
                                if ttft < 0 && !s.is_empty() {
                                    ttft = super::now_millis(start);
                                }
                                content.push_str(s);
                            }
                        }
                    }
                }
            }
            let _ = tx.send(ExecEvent::Chunk(format!("data: {data}\n\n").into_bytes()));
        } else {
            let _ = tx.send(ExecEvent::Chunk(format!("{line}\n").into_bytes()));
        }
    }

    let source = if pt > 0 || ct > 0 {
        "upstream"
    } else {
        "estimate"
    };
    if source == "estimate" {
        pt = estimate_tokens(&prompt_text(&req.body));
        ct = estimate_tokens(&content);
    }
    let _ = tx.send(ExecEvent::Done(ExecOutcome {
        usage: Usage {
            prompt_tokens: pt,
            completion_tokens: ct,
            total_tokens: pt + ct,
            stub_estimated: source == "estimate",
        },
        usage_source: source.to_string(),
        finish_reason: if finish.is_empty() {
            "stop".into()
        } else {
            finish
        },
        ttft_ms: ttft,
        duration_ms: super::now_millis(start),
        engine: "openai".into(),
        error: None,
    }));
    Ok(())
}

fn read_usage(v: &Value) -> (i64, i64) {
    let u = match v.get("usage") {
        Some(u) => u,
        None => return (0, 0),
    };
    let pt = u
        .get("prompt_tokens")
        .or_else(|| u.get("input_tokens"))
        .and_then(|x| x.as_i64())
        .unwrap_or(0);
    let ct = u
        .get("completion_tokens")
        .or_else(|| u.get("output_tokens"))
        .and_then(|x| x.as_i64())
        .unwrap_or(0);
    (pt, ct)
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
