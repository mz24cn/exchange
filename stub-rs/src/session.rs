// 一次 req 的生命周期：解码 → 校验 → 并发闸门 → 引擎执行 → resp_head/resp_body/resp_end。
// 所有出站帧投递到 writer 任务的 mpsc（单写者），seq 在每个会话内单调递增。
use crate::engine::{Engine, ExecEvent, ExecOutcome, ExecRequest};
use crate::enginepool::{self, Capacity, Pool, ScopeId};
use crate::frames::*;
use crate::modelname::{self, Policy};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

pub struct Sessions {
    engine: Engine,
    /// 这条隧道跑的是**哪一路**（桩侧渠道标签）。None = 这台桩不区分渠道（老写法）。
    /// 卫星带上 `channel` 后就靠它对号：标签不符**直接报错，绝不用别的引擎顶**——
    /// 顶上去这一单的钱会记到别的渠道上，那是错钱不是故障。
    channel: Option<String>,
    /// **引擎级**并发闸（进程内共享，按 scope 记账）：本地直连与所有卫星隧道
    /// 共用同一份名额。见 `enginepool` 模块头的说明。
    pool: Pool,
    scope: ScopeId,
    /// 这条连接的标识（`local` / `tunnel:<sat_id>`），出现在占用者列表里，
    /// 让「这一格被谁占着」在现场看得出来。
    source: String,
    chunk_limit: usize,
    ledger_path: String,
    engine_timeout_ms: u64,
    active: Arc<Mutex<HashMap<String, AbortHandle>>>,
    pub max_concurrency: usize,
    /// 模型 → 已披露的冷启动预算（ms）。冷启动不是故障：硬超时要在 engine_timeout_ms
    /// 之上再给这么多，否则「闲时卸载换显存」的节点第一次用就会被自己掐死。
    cold_ms: Arc<Mutex<HashMap<String, i64>>>,
    /// 目录策略（规范化 + allow/deny + alias）。放在这里是为了让**所有**对外报模型的
    /// 入口都走同一份逻辑：`models` 帧、隧道里的 `GET /v1/models`、`GET /api/tags`。
    naming: Policy,
}

/// 被中心 cancel（任务 abort）时，桩本地台账也必须留下「被中断的尝试」，
/// 否则 provider 侧事后无法与中心对账（中心侧有 usage event，桩侧却什么都没有）。
struct InterruptLedger {
    sid: String,
    model: String,
    engine: String,
    started: std::time::Instant,
    path: String,
    finished: Arc<AtomicBool>,
}

impl Drop for InterruptLedger {
    fn drop(&mut self) {
        if self.finished.load(Ordering::Relaxed) {
            return;
        }
        use std::io::Write;
        let line = json!({
            "sid": self.sid,
            "model": self.model,
            "engine": self.engine,
            "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
            "usage_source": "none",
            "finish_reason": "interrupted",
            "interrupted": true,
            "ttft_ms": -1,
            "duration_ms": self.started.elapsed().as_millis() as i64,
            "error": "interrupted_by_cancel",
            "ts": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        });
        let s = line.to_string();
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            Ok(mut f) => {
                let _ = f.write_all(s.as_bytes());
                let _ = f.write_all(b"\n");
            }
            Err(e) => eprintln!("[stubd] 写 ledger {} 失败: {e}", self.path),
        }
    }
}

struct ActiveGuard {
    map: Arc<Mutex<HashMap<String, AbortHandle>>>,
    sid: String,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if let Ok(mut m) = self.map.lock() {
            m.remove(&self.sid);
        }
    }
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Sessions {
    pub fn new(
        engine: Engine,
        pool: Pool,
        max_concurrency: usize,
        chunk_limit: usize,
        ledger_path: String,
        engine_timeout_ms: u64,
        naming: Policy,
        source: &str,
    ) -> Self {
        let max = max_concurrency.max(1);
        let scope = enginepool::scope_id(engine.name(), engine.base());
        // 登记到引擎级闸：同一 scope 的多个调用方取较小者，不相加。
        let effective = pool.configure(&scope, max);
        Sessions {
            engine,
            channel: None,
            pool,
            scope,
            source: source.to_string(),
            chunk_limit: chunk_limit.clamp(1024, 64 * 1024),
            ledger_path,
            engine_timeout_ms: engine_timeout_ms.clamp(1_000, 3_600_000),
            active: Arc::new(Mutex::new(HashMap::new())),
            max_concurrency: effective,
            cold_ms: Arc::new(Mutex::new(HashMap::new())),
            naming,
        }
    }

    /// 对外报模型前的同一道工序：引擎原生名 → 规范名（`platform_model`）→ provider
    /// 改名 → allow/deny → 去重。调用方：`advertise_models`（`models` 帧）与
    /// `serve_models`（隧道里的 `GET /v1/models`、`GET /api/tags`）。
    pub fn publish(&self, ms: Vec<EngineModel>) -> Vec<EngineModel> {
        let (ms, notes) = self.naming.publish(ms);
        for n in notes {
            modelname::warn_once(&n);
        }
        ms
    }

    /// `models` 上报帧用的那份（撞名的条目留着，见 `Policy::publish_report`）。
    /// 隧道里的目录（`GET /v1/models` / `GET /api/tags`）用 `publish`：一个对外名字一条。
    pub fn publish_report(&self, ms: Vec<EngineModel>) -> Vec<EngineModel> {
        let (ms, notes) = self.naming.publish_report(ms);
        for n in notes {
            modelname::warn_once(&n);
        }
        ms
    }

    /// advertise 时刷新：哪些模型不在显存里、各需要多少冷启动预算
    pub fn note_models(&self, ms: &[EngineModel]) {
        if let Ok(mut m) = self.cold_ms.lock() {
            for e in ms {
                let v = if e.cold_start_ms > 0 {
                    e.cold_start_ms
                } else {
                    0
                };
                m.insert(e.name.clone(), v);
                if !e.platform_model.is_empty() {
                    m.insert(e.platform_model.clone(), v);
                }
                // 别名来源名也留一份：上报帧里两个名字字段都是规范名，本机原串不再外发，
                // 但中心在升级前后仍可能按 --model-alias 之前的旧登记名字回传请求。查不到
                // 冷启动预算 = 这一路按 engine_timeout_ms 硬超时，闲时卸载的模型第一次用就被掐死。
                for (from, to) in &self.naming.alias {
                    // 只补空位：真有另一个模型叫这个名字时，别拿别名把它顶掉。
                    if (to == &e.name || to == &e.platform_model) && !m.contains_key(from) {
                        m.insert(from.clone(), v);
                    }
                }
            }
        }
    }

    /// 中心回传的写法可能有四种：规范名（面板上那个）、引擎原生名（老渠道或手填的）、
    /// 带 `ollama/`/`openai/` 前缀的历史写法，以及别名后的平台名。逐个试一遍：
    /// 查不到就退化成「没有冷启动预算」，闲时卸载的模型会被 engine_timeout_ms 提前掐死。
    /// 告诉这条隧道它服务哪一路（`[[channels]]` 写法才有）。链式调用，不改既有构造签名，
    /// 本机直连入口（localapi）不设 = 它不参与渠道对号。
    pub fn with_channel(mut self, id: Option<String>) -> Self {
        self.channel = id.filter(|v| !v.trim().is_empty());
        self
    }

    /// 这一路是谁（上报帧里的 `channel` 就用它，卫星原样送回来时对得上号）。
    pub fn channel_label(&self) -> Option<&str> {
        self.channel.as_deref()
    }

    fn cold_ms_for(&self, model: &str) -> u64 {
        let guard = match self.cold_ms.lock() {
            Ok(m) => m,
            Err(_) => return 0,
        };
        modelname::lookup_keys(model)
            .iter()
            .filter_map(|k| guard.get(k).copied())
            .max()
            .unwrap_or(0)
            .max(0) as u64
    }

    /// 本机这一路引擎**当前在跑几笔**：跨所有卫星隧道 + 本地直连入口。
    /// 上报帧里的 active 必须来自这里，不能是「这条连接自己数到的」。
    pub fn active(&self) -> usize {
        self.capacity().active
    }

    /// 与准入判断同一把锁的容量快照：`max/active` 不可能互相矛盾。
    pub fn capacity(&self) -> Capacity {
        self.pool.capacity(&self.scope)
    }

    /// 并发闸的记账键（一路真实引擎一个）。
    pub fn scope(&self) -> &str {
        &self.scope
    }

    pub fn engine_name(&self) -> &'static str {
        self.engine.name()
    }

    fn frame(tx: &mpsc::UnboundedSender<Value>, v: Value) {
        let _ = tx.send(v);
    }

    pub fn start(self: &Arc<Self>, tx: mpsc::UnboundedSender<Value>, f: Frame) {
        let sid = f.sid.clone().unwrap_or_default();
        if sid.is_empty() {
            Self::frame(
                &tx,
                json!({"t": T_ERR, "err_code": "proto_mismatch", "message": "req without sid"}),
            );
            return;
        }
        let core = Arc::clone(self);
        let sid_for_task = sid.clone();
        let task = tokio::spawn(async move {
            core.run(sid_for_task, tx, f).await;
        });
        if let Ok(mut m) = self.active.lock() {
            m.insert(sid, task.abort_handle());
        }
    }

    /// 中心取消：中止引擎任务并回一条 resp_end（幂等：重复 cancel 只是再发一次 end）。
    pub fn cancel(&self, tx: &mpsc::UnboundedSender<Value>, sid: &str, reason: &str) {
        if let Ok(mut m) = self.active.lock() {
            if let Some(h) = m.remove(sid) {
                h.abort();
            }
        }
        Self::frame(
            tx,
            json!({
                "t": T_RESP_END, "sid": sid, "seq": 0,
                "client_cancel": true, "err_code": "client_cancel",
                "message": reason, "engine": self.engine.name()
            }),
        );
    }

    /// 连接结束：中止这条连接上仍在途的请求，名额当场回到引擎级池。
    ///
    /// 为什么必须做：隧道断了而生成还在跑，这一笔**已经没有接收方**，却仍然占着
    /// `max_concurrency` 的一格。后果不是浪费算力，而是这台机器对外一直 `busy`，
    /// 需求 6 的「恢复后可接单」变成「永远接不了单」。
    pub fn close_all(&self, reason: &str) -> usize {
        let tasks: Vec<AbortHandle> = match self.active.lock() {
            Ok(mut m) => m.drain().map(|(_, h)| h).collect(),
            Err(e) => e.into_inner().drain().map(|(_, h)| h).collect(),
        };
        let n = tasks.len();
        for h in tasks {
            h.abort();
        }
        if n > 0 {
            eprintln!(
                "[stubd] {}：中止 {n} 个在途请求（sid 在客户端已不可达，名额交回引擎池）",
                reason
            );
        }
        n
    }

    async fn run(self: Arc<Self>, sid: String, tx: mpsc::UnboundedSender<Value>, f: Frame) {
        // 渠道对号（放在拿并发额度**之前**）：挑错引擎的单子连额度都不该占。
        //   · 帧上没带 channel      = 老卫星，按这一路照跑；
        //   · 本机只有一路（None）  = 没有可对的信息，照跑；
        //   · 标签不符             = 停。宁可回错也不换引擎：换了引擎，这一单结算就落到
        //     别的渠道档案上，钱和 SLA 都记错人，那比一次 503 难查得多。
        if let Some(want) = f
            .channel
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty() && *v != "-")
        {
            if let Some(mine) = self.channel.as_deref() {
                if mine != want {
                    self.send_err(
                        &tx,
                        &sid,
                        503,
                        "channel_unavailable",
                        &format!(
                            "这一路接的是 channel={mine}，但这单被派到 channel={want} \u{2014}\u{2014} \
                             桩按标签选引擎：这一单要在 {want} 那条档案上结算，\n  \
                             拿 {mine} 去顶就是把钱和 SLA 记到另一条档案上，所以停。\n  \
                             核对：`stubd --print-channels` 看本机接了哪几路，\n  \
                             再到中心确认这个模型挂在 {want} 档案下、那一路在桩上确实开着。\n  \
                             桩只认标签：对不上就停，不猜、不换。"
                        ),
                    );
                    return;
                }
            }
        }
        let _guard = ActiveGuard {
            map: Arc::clone(&self.active),
            sid: sid.clone(),
        };

        let method = f.method.clone().unwrap_or_else(|| "POST".into());
        let path = f
            .path
            .clone()
            .unwrap_or_else(|| "/v1/chat/completions".into());

        // GET 类：目录与探针，由引擎直接回答（OpenAI 类型打 /v1/models，Ollama 类型打 /api/tags）
        if method == "GET" {
            if path.ends_with("/models") {
                self.serve_models(&sid, &tx, false).await;
            } else if path.ends_with("/api/tags") {
                self.serve_models(&sid, &tx, true).await;
            } else if path.ends_with("/api/version")
                || path.ends_with("/api/ps")
                || path.ends_with("/props")
                || path.ends_with("/health")
            {
                self.serve_probe(&sid, &tx, &path).await;
            } else {
                self.send_err(
                    &tx,
                    &sid,
                    404,
                    "not_found",
                    &format!("unsupported path {path}"),
                );
            }
            return;
        }

        // POST 类：OpenAI 兼容语义 or Ollama 原生语义（中心按渠道类型决定）
        let native = path == "/api/chat"
            || path == "/api/generate"
            || path == "/api/show"
            || path == "/api/embed";
        let chatlike = path.ends_with("/chat/completions")
            || path.ends_with("/completions")
            || path.ends_with("/embeddings")
            || path.ends_with("/responses");
        if !native && !chatlike {
            self.send_err(
                &tx,
                &sid,
                404,
                "not_found",
                &format!("unsupported path {path}"),
            );
            return;
        }

        let raw = match B64.decode(f.b64.clone().unwrap_or_default()) {
            Ok(b) => b,
            Err(e) => {
                self.send_err(&tx, &sid, 400, "body_base64", &e.to_string());
                return;
            }
        };
        if let Some(want) = f.body_sha256.as_deref() {
            let mut h = Sha256::new();
            h.update(&raw);
            let got = to_hex(&h.finalize());
            if !got.eq_ignore_ascii_case(want) {
                self.send_err(
                    &tx,
                    &sid,
                    400,
                    "body_digest_mismatch",
                    &format!("sha256 {got} != {want}"),
                );
                return;
            }
        }
        let body: Value = match serde_json::from_slice(&raw) {
            Ok(v) => v,
            Err(e) => {
                self.send_err(&tx, &sid, 400, "bad_json", &e.to_string());
                return;
            }
        };

        // 引擎级闸（进程内按 scope 记账）：本地直连与所有卫星隧道共用名额。
        // 拿不到就**当场**回 429 —— 让卫星换节点，而不是让请求挂到超时。
        let permit = match self
            .pool
            .try_admit(&self.scope, self.max_concurrency, &self.source)
        {
            Ok(p) => p,
            Err(r) => {
                self.send_err(&tx, &sid, 429, r.code, &r.message);
                return;
            }
        };

        let deadline_at = f.deadline_at.unwrap_or(0);
        let model = body
            .get("model")
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .to_string();

        // 硬超时预算 = 基础引擎超时 + 该模型已披露的冷启动预算；
        // 中心给的相对预算（X-Satnet-Timeout-Ms，不用绝对时间戳以免时钟偏移）更小则服从中心。
        let cold = self.cold_ms_for(&model);
        let mut budget_ms = self.engine_timeout_ms + cold;
        if let Some(hdrs) = f.headers.as_ref() {
            for (k, v) in hdrs.iter() {
                if k.eq_ignore_ascii_case("x-satnet-timeout-ms") {
                    if let Ok(v) = v.trim().parse::<u64>() {
                        if v > 0 {
                            budget_ms = budget_ms.min(v);
                        }
                    }
                }
            }
        }

        let mut rx = self.engine.execute(ExecRequest {
            sid: sid.clone(),
            model: model.clone(),
            body,
            deadline_at,
            path: path.clone(),
            native,
        });

        // 桩本地硬上限：允许接入任意模型（含引擎代跑的上游云 API）之后，
        // 挂起的上游会一直占着 max_concurrency 名额，必须由桩自己掐掉。
        let started = std::time::Instant::now();
        let finished = Arc::new(AtomicBool::new(false));
        let _ledger_guard = InterruptLedger {
            sid: sid.clone(),
            model: model.clone(),
            engine: self.engine.name().to_string(),
            started,
            path: self.ledger_path.clone(),
            finished: Arc::clone(&finished),
        };
        let hard_deadline =
            tokio::time::Instant::now() + std::time::Duration::from_millis(budget_ms);

        let mut seq: i64 = 0;
        let mut head_status = 200u16;
        let mut head_sent = false;
        let mut timed_out = false;
        let outcome = loop {
            let ev = match tokio::time::timeout_at(hard_deadline, rx.recv()).await {
                Err(_) => {
                    timed_out = true;
                    break None;
                }
                Ok(None) => break None,
                Ok(Some(ev)) => ev,
            };
            match ev {
                ExecEvent::Head {
                    status,
                    content_type,
                } => {
                    head_status = status;
                    head_sent = true;
                    Self::frame(
                        &tx,
                        json!({
                            "t": T_RESP_HEAD, "sid": sid, "seq": seq,
                            "status": status,
                            "headers": {"Content-Type": content_type},
                            "engine": self.engine.name()
                        }),
                    );
                    seq += 1;
                }
                ExecEvent::Chunk(bytes) => {
                    for piece in bytes.chunks(self.chunk_limit) {
                        Self::frame(
                            &tx,
                            json!({
                                "t": T_RESP_BODY, "sid": sid, "seq": seq,
                                "b64": B64.encode(piece)
                            }),
                        );
                        seq += 1;
                    }
                }
                ExecEvent::Done(o) => {
                    Self::frame(
                        &tx,
                        json!({
                            "t": T_RESP_END, "sid": sid, "seq": seq,
                            "channel": self.channel.clone(),
                            "status": head_status,
                            "duration_ms": o.duration_ms,
                            "ttft_ms": o.ttft_ms,
                            "usage_source": o.usage_source,
                            "usage": {
                                "prompt_tokens": o.usage.prompt_tokens,
                                "completion_tokens": o.usage.completion_tokens,
                                "total_tokens": o.usage.total_tokens
                            },
                            "finish_reason": o.finish_reason,
                            "err_code": o.error.clone().unwrap_or_default(),
                            "message": o.error.clone().unwrap_or_default(),
                            "engine": o.engine
                        }),
                    );
                    break Some(o);
                }
            }
        };
        drop(permit);

        if let Some(o) = outcome {
            finished.store(true, Ordering::Relaxed);
            self.ledger(&sid, &model, &o).await;
            return;
        }

        // 引擎在硬上限内没有给出 Done：回一条明确的错误并落台账。
        //
        // 两种"没有 Done"必须分开，且**都不许替上游改状态码**：
        //   * timed_out  —— 真的到点了，这条才是 504 / engine_timeout；
        //   * 没到点但流断了 —— 引擎自己没收尾（例如它已经把头 and 正文发上去了却忘了 Done）。
        //     这时头已经发过，状态是**上游给的那个**（401/429/…），把它改写成 504 就等于
        //     替上游编原因：卫星的 `fatal` 判据对 5xx 一律豁免，一次"额度用尽"就被洗成
        //     "超时"，路既不冷却也不计失败。所以这里保留 head_status，另给一个
        //     engine_incomplete 码，说明"是桩没收到终局，不是上游慢"。
        let code = if timed_out { "engine_timeout" } else { "engine_incomplete" };
        let msg = if timed_out {
            format!(
                "engine timeout after {} ms (cold_start_ms={})",
                budget_ms, cold
            )
        } else {
            "engine stream closed without final result".to_string()
        };
        let status: u16 = if timed_out {
            504
        } else if head_sent {
            head_status
        } else {
            502
        };
        if !head_sent {
            self.send_err(&tx, &sid, status, code, &msg);
        } else {
            Self::frame(
                &tx,
                json!({"t": T_RESP_END, "sid": sid, "seq": seq, "status": status,
                       "err_code": code, "message": msg, "usage_source": "none",
                       "finish_reason": "error", "engine": self.engine.name(),
                       "duration_ms": started.elapsed().as_millis() as i64}),
            );
        }
        let o = ExecOutcome {
            usage: crate::frames::Usage::default(),
            usage_source: "none".into(),
            finish_reason: "error".into(),
            ttft_ms: -1,
            duration_ms: started.elapsed().as_millis() as i64,
            engine: self.engine.name().to_string(),
            error: Some(msg),
        };
        finished.store(true, Ordering::Relaxed);
        self.ledger(&sid, &model, &o).await;
    }

    /// GET /v1/models（OpenAI 语义）或 GET /api/tags（Ollama 语义）：
    /// 两个格式都带上「模型参数集披露」字段，面板与中心都能读到冷启动/SLA 声明。
    ///
    /// 这里必须先过 `publish`：这条路径是消费者/中心**看目录**的入口，如果它显示引擎
    /// 原生名而 `models` 帧报的是规范名，就会出现「目录里有、请求时说不认识」。
    ///
    /// 对外只有规范名，**不再带 `native_name`**：引擎原生名往往是 `/root/models/x.gguf`
    /// 这样的本地路径，多报一份等于把 provider 机器上的目录结构发到别人手里（排障用不上，
    /// 路径改名还会让它立刻过期）。想看原始名字在桩本机上看：`stubd --self-check`、
    /// 上报时的「模型名 X 上报为 Y」日志，以及中心管理端 model_detail 里的 `name`。
    async fn serve_models(&self, sid: &str, tx: &mpsc::UnboundedSender<Value>, native_tags: bool) {
        let (status, payload) = match self.engine.models().await {
            Ok(raw) => {
                let ms = self.publish(raw);
                self.note_models(&ms);
                if native_tags {
                    let data: Vec<Value> = ms
                        .iter()
                        .map(|m| {
                            json!({
                                "name": modelname::visible_name(m),
                                "model": modelname::visible_name(m),
                                "size": m.vram_mb * 1024 * 1024,
                                "details": {
                                    "quantization_level": m.quant,
                                    "context_length": m.context
                                },
                                "state": m.state,
                                "cold_start_ms": m.cold_start_ms,
                                "sla_ttft_ms": m.sla_ttft_ms
                            })
                        })
                        .collect();
                    return self.respond_json(sid, tx, 200, &json!({"models": data}).to_string());
                }
                let data: Vec<Value> = ms
                    .iter()
                    .map(|m| {
                        json!({
                            "id": modelname::visible_name(m),
                            "object": "model",
                            "engine": self.engine.name(),
                            "owned_by": "stubd",
                            "context_length": m.context,
                            "quantization": m.quant,
                            "vram_mb": m.vram_mb,
                            "loaded": m.loaded,
                            "state": m.state,
                            "cold_start_ms": m.cold_start_ms,
                            "sla_ttft_ms": m.sla_ttft_ms,
                            "input_modalities": m.input_modalities
                        })
                    })
                    .collect();
                (200u16, json!({"object": "list", "data": data}).to_string())
            }
            Err(e) => (
                502u16,
                json!({"error": {"message": format!("engine models failed: {e}"), "type": "engine_error"}}).to_string(),
            ),
        };
        Self::frame(
            tx,
            json!({"t": T_RESP_HEAD, "sid": sid, "seq": 0, "status": status,
                   "headers": {"Content-Type": "application/json"}, "engine": self.engine.name()}),
        );
        Self::frame(
            tx,
            json!({"t": T_RESP_BODY, "sid": sid, "seq": 1, "b64": B64.encode(payload.as_bytes())}),
        );
        Self::frame(
            tx,
            json!({"t": T_RESP_END, "sid": sid, "seq": 2, "status": status,
                   "usage_source": "none", "finish_reason": "stop", "engine": self.engine.name()}),
        );
    }

    /// GET 探针（/props、/api/version、/api/ps、/health）：由引擎直接回答
    async fn serve_probe(&self, sid: &str, tx: &mpsc::UnboundedSender<Value>, path: &str) {
        let clean = path.strip_prefix("/n").unwrap_or(&path).to_string();
        let clean = clean
            .rsplit_once("/api/")
            .map(|(_, r)| format!("/api/{r}"))
            .unwrap_or(clean);
        let clean = if clean.contains("/props") {
            "/props".to_string()
        } else if clean.contains("/health") {
            "/health".to_string()
        } else {
            clean
        };
        let (status, body) = match self.engine.probe(&clean).await {
            Ok((st, _ct, body)) => (st, body),
            Err(e) => (
                502u16,
                json!({"error": {"message": format!("probe {clean} failed: {e}"), "type": "engine_error"}})
                    .to_string(),
            ),
        };
        self.respond_json(sid, tx, status, &body);
    }

    fn respond_json(&self, sid: &str, tx: &mpsc::UnboundedSender<Value>, status: u16, body: &str) {
        Self::frame(
            tx,
            json!({"t": T_RESP_HEAD, "sid": sid, "seq": 0, "status": status,
                   "headers": {"Content-Type": "application/json"}, "engine": self.engine.name()}),
        );
        Self::frame(
            tx,
            json!({"t": T_RESP_BODY, "sid": sid, "seq": 1, "b64": B64.encode(body.as_bytes())}),
        );
        Self::frame(
            tx,
            json!({"t": T_RESP_END, "sid": sid, "seq": 2, "status": status,
                   "usage_source": "none", "finish_reason": "stop", "engine": self.engine.name()}),
        );
    }

    fn send_err(
        &self,
        tx: &mpsc::UnboundedSender<Value>,
        sid: &str,
        status: u16,
        code: &str,
        msg: &str,
    ) {
        let body =
            json!({"error": {"message": msg, "type": "stub_error", "code": code}}).to_string();
        Self::frame(
            tx,
            json!({"t": T_RESP_HEAD, "sid": sid, "seq": 0, "status": status,
                   "headers": {"Content-Type": "application/json"}, "engine": self.engine.name()}),
        );
        Self::frame(
            tx,
            json!({"t": T_RESP_BODY, "sid": sid, "seq": 1, "b64": B64.encode(body.as_bytes())}),
        );
        Self::frame(
            tx,
            json!({"t": T_RESP_END, "sid": sid, "seq": 2, "status": status,
                   "err_code": code, "message": msg, "usage_source": "none",
                   "finish_reason": "error", "engine": self.engine.name(),
                   "channel": self.channel.clone()}),
        );
    }

    async fn ledger(&self, sid: &str, model: &str, o: &ExecOutcome) {
        let line = json!({
            "sid": sid,
            "model": model,
            "engine": o.engine,
            "channel": self.channel,
            "usage": o.usage,
            "usage_source": o.usage_source,
            "finish_reason": o.finish_reason,
            "ttft_ms": o.ttft_ms,
            "duration_ms": o.duration_ms,
            "error": o.error,
            "ts": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        });
        use tokio::io::AsyncWriteExt;
        let path = self.ledger_path.clone();
        tokio::spawn(async move {
            match tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path.clone())
                .await
            {
                Ok(mut fh) => {
                    let _ = fh.write_all(format!("{line}\n").as_bytes()).await;
                    let _ = fh.flush().await;
                }
                Err(e) => eprintln!("[stubd] 写 ledger {path} 失败: {e}"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Disclosure;

    fn sessions(naming: Policy) -> Sessions {
        sessions_with_pool(Pool::new(), naming)
    }

    /// **渠道标签对不上就停，绝不换个引擎顶。**
    ///
    /// 一台桩、一枚 `link_secret`、N 路引擎时，「用哪一路」只能由卫星定：中心那边一台节点挂
    /// N 条渠道，各自有模型表、供应开关、SLA、结算行。卫星把桩上报的标签（`models[].channel`）
    /// 原样附回 req 帧，桩只认自己上报时给的那个名字（桩不持中心 channel_id）。
    ///
    /// 为什么是停而不是换：换引擎这一单照样成功，但中心会把钱和 SLA 记到**另一条渠道档案**上 ——
    /// 错账比一次 503 难查得多，而且 provider 侧对不上账根本没人能发现。所以标签不符就明着回
    /// 503 `channel_unavailable`，让卫星去换节点。
    ///
    /// 底座故意指向 127.0.0.1:1（不可达）：门拦住了就不会碰它；碰了错误码就是引擎侧的
    /// `engine_unreachable` 之类，断言会失败 —— 这条测试同时证明「停」发生在拿并发额度、
    /// 打引擎之前。
    #[tokio::test]
    async fn a_channel_label_that_does_not_match_stops_instead_of_guessing() {
        let s = Arc::new(sessions(Policy::default()).with_channel(Some("local".to_string())));
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        let mut f = Frame {
            sid: Some("s1".into()),
            channel: Some("vendor".into()),
            method: Some("POST".into()),
            path: Some("/v1/chat/completions".into()),
            b64: Some(B64.encode(br#"{"model":"m","messages":[]}"#)),
            ..Default::default()
        };
        s.start(tx, f.clone());

        let mut code = String::new();
        while let Some(v) = rx.recv().await {
            if v["t"] == T_RESP_END {
                code = v["err_code"].as_str().unwrap_or_default().to_string();
                break;
            }
        }
        assert_eq!(
            code, "channel_unavailable",
            "这一路接的是 channel=local，单却被派到 channel=vendor —— 必须停下来让卫星换节点，\
             不能拿 local 去顶 vendor：{code}"
        );

        // 标签对上：放行（下面会打不可达底座，错误码变成引擎侧的）
        f.channel = Some("local".into());
        let (tx2, mut rx2) = mpsc::unbounded_channel::<Value>();
        s.start(tx2, f.clone());
        let mut code = String::new();
        while let Some(v) = rx2.recv().await {
            if v["t"] == T_RESP_END {
                code = v["err_code"].as_str().unwrap_or_default().to_string();
                break;
            }
        }
        assert_ne!(
            code, "channel_unavailable",
            "标签对上就不该被门拦下：{code}"
        );

        // 帧上不带标签 = 老卫星：这一路照跑，不按标签挑引擎
        f.channel = None;
        let (tx3, mut rx3) = mpsc::unbounded_channel::<Value>();
        s.start(tx3, f.clone());
        while let Some(v) = rx3.recv().await {
            if v["t"] == T_RESP_END {
                assert_ne!(
                    v["err_code"].as_str().unwrap_or_default(),
                    "channel_unavailable",
                    "老卫星不带 channel，桩必须按原来那样跑这一路"
                );
                break;
            }
        }

        // 中心用 '-' 占位补形状：等价于没带标签，不能因此拦下
        f.channel = Some("-".into());
        let (tx4, mut rx4) = mpsc::unbounded_channel::<Value>();
        s.start(tx4, f.clone());
        while let Some(v) = rx4.recv().await {
            if v["t"] == T_RESP_END {
                assert_ne!(
                    v["err_code"].as_str().unwrap_or_default(),
                    "channel_unavailable",
                    "'-' 是中心补的占位符，桩必须当它不存在"
                );
                break;
            }
        }
    }

    fn sessions_with_pool(pool: Pool, naming: Policy) -> Sessions {
        Sessions::new(
            Engine::OpenAI(crate::engine::openai::OpenAI {
                base: "http://127.0.0.1:1/v1".to_string(),
                disclosure: Disclosure::default(),
                api_key: String::new(),
            }),
            pool,
            1,
            4096,
            "/tmp/stubd-session-test-ledger.jsonl".to_string(),
            1_000,
            naming,
            "tunnel:sat-test",
        )
    }

    /// **上游说"这个账户没额度了"，桩不许把它转写成"超时"。**
    ///
    /// 现场形状（生产 sat-cn-main 的 `qwen-ada` / `qwen-modelscope` 两路，2026-12-29）：上游
    /// 回 `401 {"error":{"message":"insufficient balance"}}`，桩那边却上报 `504 engine_timeout`。
    /// 于是卫星把这一单记成 timeout：`fail_by` 里看不到措辞、`fatal_kind` 对 5xx 一律豁免，
    /// 一条已经烧穿当日额度的路既不计失败也不进冷却，下一单照样投它（现场：24 次尝试全超时、
    /// 零产出、`benched=false`）。对照 `/cc/agents/runtime/common.py` 的
    /// `FAIL_FAST_MODEL_ERROR_RES`：那边直接吃上游正文，`insufficient balance` 命中就把这个
    /// 模型钉 12 小时（`MODEL_CLUSTER_COOLDOWN=43200`）。差别只在**措辞有没有被中途改写**。
    #[tokio::test]
    async fn an_upstream_refusal_arrives_as_the_refusal_not_as_a_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind 假上游");
        let addr = listener.local_addr().expect("local_addr");
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 4096];
            let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await;
            let body = r#"{"error":{"message":"insufficient balance","type":"insufficient_quota"}}"#;
            let head = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            tokio::io::AsyncWriteExt::write_all(&mut sock, head.as_bytes())
                .await
                .expect("响应头");
            tokio::io::AsyncWriteExt::write_all(&mut sock, body.as_bytes())
                .await
                .expect("响应体");
            let _ = tokio::io::AsyncWriteExt::shutdown(&mut sock).await;
        });

        let s = Arc::new(Sessions::new(
            Engine::OpenAI(crate::engine::openai::OpenAI {
                base: format!("http://{addr}/v1"),
                disclosure: Disclosure::default(),
                api_key: "sk-test".into(),
            }),
            Pool::new(),
            1,
            4096,
            "/tmp/stubd-session-refusal-ledger.jsonl".to_string(),
            30_000,
            Policy::default(),
            "tunnel:sat-test",
        ));
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        s.start(
            tx,
            Frame {
                sid: Some("s-refusal".into()),
                method: Some("POST".into()),
                path: Some("/v1/chat/completions".into()),
                b64: Some(B64.encode(
                    br#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                )),
                ..Default::default()
            },
        );

        let mut head_status = 0u16;
        let mut end: Option<Value> = None;
        while let Some(v) = rx.recv().await {
            match v["t"].as_str().unwrap_or_default() {
                T_RESP_HEAD => head_status = v["status"].as_u64().unwrap_or(0) as u16,
                T_RESP_END => {
                    end = Some(v);
                    break;
                }
                _ => {}
            }
        }
        let end = end.expect("这一单必须有 resp_end 收尾");
        assert_eq!(head_status, 401, "上游的状态要原样上报，不是替它编一个");
        assert_eq!(
            end["status"].as_u64(),
            Some(401),
            "resp_end 里的状态必须是上游那个 401：把 4xx 改成 504，卫星的 fatal 判据\
             （5xx 一律豁免）就会放掉一条已经废掉的路。收到的是：{end}"
        );
        assert_eq!(
            end["err_code"].as_str(),
            Some("upstream_http_401"),
            "错误码要说清「上游拒绝、状态 401」，不能是 engine_timeout：{end}"
        );
        assert_eq!(
            end["finish_reason"].as_str(),
            Some("error"),
            "这一单没产出，必须按 error 收尾（卫星据此不计费、不签凭证）：{end}"
        );
    }

    /// 引擎按路径报名、中心按规范名回传：冷启动预算必须还能查到。
    /// 查不到 = 这一路按 engine_timeout_ms 硬超时，「闲时卸载换显存」的节点第一次用就被掐死。
    #[test]
    fn cold_budget_survives_the_name_change() {
        let s = sessions(Policy::default());
        let ms = vec![EngineModel {
            name: "/root/models/UI-Venus-2-9B-Q6_K_L.gguf".into(),
            platform_model: "UI-Venus-2-9B-Q6_K_L".into(),
            cold_start_ms: 60_000,
            ..Default::default()
        }];
        s.note_models(&ms);
        for came_back in [
            "UI-Venus-2-9B-Q6_K_L",                   // 中心/面板上的规范名
            "/root/models/UI-Venus-2-9B-Q6_K_L.gguf", // 老渠道里手填的引擎名
            "ollama/UI-Venus-2-9B-Q6_K_L",            // 历史前缀写法
        ] {
            assert_eq!(
                s.cold_ms_for(came_back),
                60_000,
                "`{came_back}` 查不到冷启动预算"
            );
        }
        assert_eq!(s.cold_ms_for("别的模型"), 0);
    }

    /// publish 是所有上报入口共用的那道工序：规范名进 platform_model、
    /// 撞名只留一条、丢弃的要能说出来。
    #[test]
    fn publish_is_the_one_gate_every_report_goes_through() {
        let s = sessions(Policy::default());
        let out = s.publish(vec![
            EngineModel {
                name: "/root/models/UI-Venus-2-9B-Q6_K_L.gguf".into(),
                ..Default::default()
            },
            EngineModel {
                name: "/srv/other/UI-Venus-2-9B-Q6_K_L.gguf".into(),
                ..Default::default()
            },
            EngineModel {
                name: "qwen2.5:7b-instruct-q4_K_M".into(),
                ..Default::default()
            },
        ]);
        let names: Vec<&str> = out.iter().map(modelname::visible_name).collect();
        assert_eq!(
            names,
            vec!["UI-Venus-2-9B-Q6_K_L", "qwen2.5:7b-instruct-q4_K_M"]
        );
        assert_eq!(out[0].name, "/root/models/UI-Venus-2-9B-Q6_K_L.gguf");
    }
}
