mod config;
mod engine;
mod frames;
mod httpclient;
mod session;
mod tls;
mod version;

use anyhow::{anyhow, Result};
use clap::Parser;
use config::{Cli, Config, DEFAULT_COLD_START_MS};
use engine::{normalize_openai_base, Disclosure, Engine};
use frames::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use session::Sessions;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

/// 供给目录 = 引擎自己列出的模型，默认全部广播。
/// 平台不区分「本地权重」与「引擎代跑上游（云端/闭源/订阅转 API）」：
/// 那是定价、SLA、质量信号要去处理的事，不是接入层的准入条件。
/// provider 自己想收窄目录时用 --model-allow / --model-deny。
/// 引擎地址是否指向本机。只用来决定「明文 http 带密钥」要不要警告，
/// 不参与任何鉴权判断，所以认不准也不会有安全后果（认漏了才会）。
fn is_loopback_base(base: &str) -> bool {
    match url::Url::parse(base) {
        Ok(u) => match u.host_str() {
            Some(h) => {
                h == "localhost"
                    || h == "127.0.0.1"
                    || h.starts_with("127.")
                    || h == "::1"
                    || h == "[::1]"
                    || h == "0:0:0:0:0:0:0:1"
            }
            None => false,
        },
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::is_loopback_base;

    #[test]
    fn loopback_hosts_are_recognized() {
        for b in [
            "http://127.0.0.1:11434",
            "http://localhost:8080/v1",
            "http://127.0.0.1",
            "http://[::1]:11434",
        ] {
            assert!(is_loopback_base(b), "{b} 应该算本机");
        }
        for b in [
            "http://192.168.1.20:11434",
            "http://host.docker.internal:8000/v1",
            "https://api.example.com/v1",
            "不是个 url",
        ] {
            assert!(!is_loopback_base(b), "{b} 不该算本机");
        }
    }
}

fn pat_match(pat: &str, s: &str) -> bool {
    if pat == "*" || pat == s {
        return true;
    }
    let parts: Vec<&str> = pat.split('*').collect();
    if parts.len() == 1 {
        return false;
    }
    let mut rest = s;
    for (i, p) in parts.iter().copied().enumerate() {
        if p.is_empty() {
            continue;
        }
        match rest.find(p) {
            Some(idx) if (i > 0) || idx == 0 => rest = &rest[idx + p.len()..],
            _ => return false,
        }
    }
    true
}

/// 默认**模型名透传**：provider 接入只改 URL，不为平台改名。
/// 只有显式 --model-alias 引擎名=平台名 时才改名。
fn apply_alias(mut m: EngineModel, cfg: &Config) -> EngineModel {
    for (from, to) in &cfg.model_alias {
        if from == &m.name {
            m.platform_model = to.clone();
            break;
        }
    }
    m
}

fn filter_models(ms: Vec<EngineModel>, cfg: &Config) -> Vec<EngineModel> {
    ms.into_iter()
        .map(|m| apply_alias(m, cfg))
        .filter(|m| {
            let allow = cfg.model_allow.is_empty()
                || cfg.model_allow.iter().any(|p| pat_match(p, &m.name));
            let deny = cfg.model_deny.iter().any(|p| pat_match(p, &m.name));
            allow && !deny
        })
        .collect()
}

#[tokio::main]
async fn main() -> Result<()> {
    // TLS 后端必须在任何 wss 连接之前定下来：没有 provider 时 rustls 是 panic 而不是报错，
    // systemd 只会看到进程反复重启（见 tls.rs 里 0.1.0 的现场）。
    tls::install_crypto_provider();

    let cli = Cli::parse();
    let cfg = Config::resolve(&cli)?;
    let (cfg_dir, state_dir, dirs_src, dirs_fallback) = config::base_dirs();

    // 发布物身份必须先打印：多平台发布后，「装的是哪个包」不能靠猜。
    println!("{}", version::banner());
    if cli.print_paths {
        // 安装/升级自检：把解析结果摊开，避免「配置文件写错目录」这类静默失败。
        println!("{}", version::version_string());
        println!("config_loaded={}", cfg.config_path);
        println!("config_dir={} (source={})", cfg_dir.display(), dirs_src);
        println!(
            "state_dir={} (source={}, fallback={})",
            state_dir.display(),
            dirs_src,
            dirs_fallback
        );
        println!(
            "account={} (source={})",
            if cfg.account.is_empty() { "<未配置>" } else { &cfg.account },
            cfg.account_source
        );
        // 桩不再保存节点身份：身份 = link_secret + account，编号由中心给。
        println!(
            "node_id={} ({})",
            if cfg.node_id.is_empty() { "<由中心编号>" } else { &cfg.node_id },
            if cfg.node_id.is_empty() { "默认：桩不带 id，中心编号" } else { "兼容 override" }
        );
        println!("center={} engine={} base={}", cfg.center_url, cfg.engine, cfg.engine_base);
        // 密钥只报「设了没 / 多长 / 从哪来」，值本身不进这行 —— 这个输出会被贴进工单。
        println!(
            "api_key={} (source={})",
            config::mask_secret(&cfg.api_key),
            cfg.api_key_source
        );
        return Ok(());
    }
    let disclosure = Disclosure {
        cold_start_ms: cfg.cold_start_ms,
        sla_ttft_ms: cfg.sla_ttft_ms,
    };

    // 引擎密钥：只用于「桩 → 引擎」这一跳（httpclient 里拼 Authorization）。
    // 探测也带上：引擎开了 --api-key 时，不带密钥的 /api/tags 返回 401，
    // auto 就会把 Ollama 误判成 OpenAI 引擎，中心侧渠道类型跟着配错。
    let engine = match cfg.engine.as_str() {
        "ollama" => Engine::Ollama(engine::ollama::Ollama {
            base: cfg.engine_base.clone(),
            disclosure,
            api_key: cfg.api_key.clone(),
        }),
        "openai" => Engine::OpenAI(engine::openai::OpenAI {
            base: normalize_openai_base(&cfg.engine_base),
            disclosure,
            api_key: cfg.api_key.clone(),
        }),
        _ => Engine::detect(&cfg.engine_base, disclosure, &cfg.api_key).await,
    };
    if !cfg.api_key.is_empty() && !is_loopback_base(&cfg.engine_base) {
        // 出站到引擎这一段目前只有明文 http（见 httpclient.rs）。密钥不在本机 loopback
        // 上跑，就等于在网络上裸奔一次；这事必须说出来，不能等 provider 自己被偷了才想起。
        eprintln!(
            "[stubd] 警告：已配置 api-key，但引擎地址 {} 不在 loopback —— 桩到引擎这一段是明文 http，密钥会在网络上明文出现。引擎侧请只监听可信网络，或在本机放一个明文反代由它做 TLS。",
            cfg.engine_base
        );
    }
    // 引擎与渠道类型必须一致：Ollama 引擎 → 中心用内置 Ollama 类型（原生 /api/chat），
    // 只有真的会讲 OpenAI 语义的引擎才配 OpenAI 类型。
    println!(
        "[stubd] account={} node_id={} engine={} base={} api_key={} center={} group={} weight={} priority={} cold_start_ms={} sla_ttft_ms={}",
        cfg.account,
        cfg.node_id,
        engine.name(),
        cfg.engine_base,
        config::mask_secret(&cfg.api_key),
        cfg.center_url,
        cfg.group,
        cfg.weight,
        cfg.priority,
        if cfg.cold_start_ms > 0 { cfg.cold_start_ms } else { DEFAULT_COLD_START_MS },
        cfg.sla_ttft_ms
    );
    // 归属必须显式：account 决定这台机器的收益进哪个账号。
    if cfg.account.is_empty() {
        eprintln!(
            "[stubd] 警告：未配置 account（供应者账号名）。中心会把这台机器记到默认户头（SATNET_NODE_OWNER_USER_ID），收益可能进错账号。请在配置里写 account = \"<中心用户名>\" 或用 --account。"
        );
    }
    if !cfg.node_id.is_empty() {
        eprintln!(
            "[stubd] 提示：显式 node_id={} 只用于对接不认识 account 的老中心；正常留空，由中心编号。",
            cfg.node_id
        );
    }

    if cli.self_check {
        match engine.models().await {
            Ok(ms) => {
                let ms = filter_models(ms, &cfg);
                println!("[stubd] 引擎可用，广播模型 {} 个：", ms.len());
                for m in ms {
                    println!(
                        "  - {} (platform={} ctx={} quant={} vram={}MB state={} cold_start_ms={} sla_ttft_ms={} in={:?})",
                        m.name,
                        m.platform_model,
                        m.context,
                        m.quant,
                        m.vram_mb,
                        m.state,
                        m.cold_start_ms,
                        m.sla_ttft_ms,
                        m.input_modalities
                    );
                }
                Ok(())
            }
            Err(e) => Err(anyhow!("引擎不可用: {e}")),
        }?;
        return Ok(());
    }

    let sessions = Arc::new(Sessions::new(
        engine.clone(),
        cfg.max_concurrency,
        cfg.body_chunk_bytes,
        cfg.ledger_path.clone(),
        cfg.engine_timeout_ms,
    ));

    let mut backoff: u64 = 2;
    loop {
        match run_tunnel(&cfg, &engine, &sessions).await {
            Ok(()) => {
                eprintln!("[stubd] 隧道连接结束，准备重连");
                backoff = 2;
            }
            Err(e) => eprintln!("[stubd] 隧道错误: {e}"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(30);
    }
}

async fn run_tunnel(cfg: &Config, engine: &Engine, sessions: &Arc<Sessions>) -> Result<()> {
    let mut req = cfg
        .center_url
        .as_str()
        .into_client_request()
        .map_err(|e| anyhow!("bad center url {}: {e}", cfg.center_url))?;
    req.headers_mut().insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", cfg.link_secret))?,
    );

    let (ws, _resp) = connect_async(req)
        .await
        .map_err(|e| anyhow!("连接中心 {} 失败: {e}", cfg.center_url))?;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();

    let writer = tokio::spawn(async move {
        while let Some(v) = out_rx.recv().await {
            if ws_tx.send(Message::Text(v.to_string())).await.is_err() {
                break;
            }
        }
    });

    // hello = 注册报文：身份 + 引擎接线 + 路由提示 + 模型参数集披露。
    // 中心按 SATNET_ALLOW_NODE_ROUTE_HINTS 决定是否采信 group/weight/priority/tags，
    // 但 cold_start_ms / sla_ttft_ms 属披露，永远记录（用于超时预算与 SLA 免责）。
    let _ = out_tx.send(json!({
        "t": T_HELLO,
        "proto": PROTO,
        "account": cfg.account,
        "node_id": cfg.node_id,
        "name": cfg.name,
        "stub_version": version::release_tag(),
        "engine": engine.name(),
        "engine_base_url": cfg.engine_base,
        "max_concurrency": cfg.max_concurrency,
        "max_body_bytes": 4_i64 * 1024 * 1024,
        "group": cfg.group,
        "weight": cfg.weight,
        "priority": cfg.priority,
        "tags": cfg.tags,
        "device": cfg.device,
        "vram_mb": cfg.vram_mb,
        // 节点级冷启动预算只在 provider 显式声明时非 0；模型级的由 advertise 给出，
        // 免得把整台节点的失败判定都放宽（暖节点的挂起检测会变慢）。
        "cold_start_ms": cfg.cold_start_ms,
        "sla_ttft_ms": cfg.sla_ttft_ms,
    }));

    let mut acked = false;
    let mut last_rx = Instant::now();
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(
        cfg.advertise_interval_secs.max(5),
    ));

    let result: Result<()> = async {
        loop {
            tokio::select! {
                maybe = ws_rx.next() => {
                    let msg = match maybe {
                        Some(Ok(m)) => m,
                        Some(Err(e)) => return Err(anyhow!("ws: {e}")),
                        None => return Ok(()),
                    };
                    last_rx = Instant::now();
                    match msg {
                        Message::Text(text) => {
                            let f: Frame = match serde_json::from_str(text.as_str()) {
                                Ok(f) => f,
                                Err(e) => {
                                    eprintln!("[stubd] 无法解析帧: {e}");
                                    continue;
                                }
                            };
                            match f.t.as_str() {
                                T_HELLO_ACK => {
                                    acked = true;
                                    eprintln!(
                                        "[stubd] 已接入中心: node_id={} max_concurrency={} max_body={}",
                                        f.node_id.unwrap_or_default(),
                                        f.max_concurrency.unwrap_or_default(),
                                        f.max_body_bytes.unwrap_or_default()
                                    );
                                    advertise(cfg, engine, sessions, &out_tx).await;
                                }
                                T_PING => {
                                    let _ = out_tx.send(json!({"t": T_PONG, "seq": f.seq.unwrap_or(0)}));
                                }
                                T_REQ => sessions.start(out_tx.clone(), f),
                                T_CANCEL => sessions.cancel(
                                    &out_tx,
                                    f.sid.as_deref().unwrap_or(""),
                                    f.reason.as_deref().unwrap_or("cancelled"),
                                ),
                                T_ERR => eprintln!(
                                    "[stubd] 中心错误 sid={}: {} {}",
                                    f.sid.as_deref().unwrap_or(""),
                                    f.err_code.as_deref().unwrap_or(""),
                                    f.message.as_deref().unwrap_or("")
                                ),
                                _ => {}
                            }
                        }
                        Message::Close(_) => return Ok(()),
                        _ => {}
                    }
                }
                _ = ticker.tick() => {
                    if !acked {
                        eprintln!("[stubd] 尚未收到 hello_ack，继续等待");
                        continue;
                    }
                    if last_rx.elapsed() > std::time::Duration::from_secs(90) {
                        return Err(anyhow!("中心长时间无响应，主动断开重连"));
                    }
                    advertise(cfg, engine, sessions, &out_tx).await;
                }
            }
        }
    }
    .await;

    writer.abort();
    result
}

async fn advertise(cfg: &Config, engine: &Engine, sessions: &Arc<Sessions>, tx: &mpsc::UnboundedSender<Value>) {
    match engine.models().await {
        Ok(ms) => {
            let ms = filter_models(ms, &cfg);
            sessions.note_models(&ms);
            let _ = tx.send(json!({"t": T_MODELS, "engine": engine.name(), "models": ms}));
        }
        Err(e) => eprintln!("[stubd] 列模型失败: {e}"),
    }
    let active = sessions.active();
    let _ = tx.send(json!({
        "t": T_CAPACITY,
        "capacity": {
            "max_concurrency": cfg.max_concurrency,
            "active": active,
            "state": if active >= cfg.max_concurrency { "busy" } else { "idle" }
        }
    }));
}
