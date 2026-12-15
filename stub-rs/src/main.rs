mod config;
mod engine;
mod frames;
mod httpclient;
mod modelname;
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

/// 引擎地址是不是 https。只服务于上面那条警告：https 出站走 TLS，密钥不算明文上网。
fn is_https_base(base: &str) -> bool {
    url::Url::parse(base)
        .map(|u| u.scheme() == "https")
        .unwrap_or(false)
}

/// 密钥会在网络上明文出现吗：有密钥、且出站既不是本机也不是 https。上面那条警告的全部判据。
fn should_warn_plaintext_key(api_key: &str, base: &str) -> bool {
    !api_key.is_empty() && !is_loopback_base(base) && !is_https_base(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine as _;
    use std::sync::Mutex;

    #[test]
    fn the_plaintext_key_warning_only_fires_when_all_three_hold() {
        // 三件凑齐才警告：有密钥、非本机、非 https。逐个拆开验，防止把该警告的那例改成不警告。
        assert!(should_warn_plaintext_key("sk-1", "http://192.168.1.20:11434"));
        assert!(should_warn_plaintext_key("sk-1", "http://api.vendor.example/v1"));
        // https：TLS 罩着，不该再吓人。
        assert!(!should_warn_plaintext_key("sk-1", "https://api.vendor.example/v1"));
        assert!(!should_warn_plaintext_key("sk-1", "https://10.0.0.9:8443/v1"));
        // 本机：不出网卡。
        assert!(!should_warn_plaintext_key("sk-1", "http://127.0.0.1:11434"));
        assert!(!should_warn_plaintext_key("sk-1", "http://localhost:8080/v1"));
        // 没配密钥：根本没东西可泄。
        assert!(!should_warn_plaintext_key("", "http://api.vendor.example/v1"));
    }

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

    // ---- 上报 / 目录 / 推理三条链路：真起一个假引擎，桩真的发 HTTP --------------
    //
    // 为什么要跑真网络：模型名字这条链路是「引擎 → 桩 → 中心 → 消费者 → 桩 → 引擎」。
    // 只测纯函数抓不到现场最难查的那几类回归：目录里一个名字、上报另一个名字；
    // 桩把规范名换回本地路径再发给引擎；引擎按路径报名时清单被清空。

    struct FakeEngine {
        base: String,
        hits: Arc<Mutex<Vec<(String, String)>>>,
    }

    async fn serve_once(
        sock: &mut tokio::net::TcpStream,
        routes: &[(&str, u16, &str)],
        hits: &Arc<Mutex<Vec<(String, String)>>>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut buf: Vec<u8> = Vec::new();
        let mut piece = [0u8; 4096];
        let mut head_end: Option<usize> = None;
        while head_end.is_none() {
            let n = match sock.read(&mut piece).await {
                Ok(n) if n > 0 => n,
                _ => break,
            };
            buf.extend_from_slice(&piece[..n]);
            head_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
        }
        let head_end = match head_end {
            Some(i) => i,
            None => return,
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
        let mut path = head
            .lines()
            .next()
            .unwrap_or("")
            .split_whitespace()
            .nth(1)
            .unwrap_or("")
            .to_string();
        if let Some(i) = path.find('?') {
            path.truncate(i);
        }
        let clen: usize = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("content-length") {
                    v.trim().parse().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        while buf.len() < head_end + 4 + clen {
            let n = match sock.read(&mut piece).await {
                Ok(n) if n > 0 => n,
                _ => break,
            };
            buf.extend_from_slice(&piece[..n]);
        }
        let body = String::from_utf8_lossy(&buf[(head_end + 4).min(buf.len())..]).into_owned();
        hits.lock().unwrap().push((path.clone(), body));

        let (_, status, resp) = routes
            .iter()
            .find(|(p, ..)| *p == path)
            .copied()
            .unwrap_or(("", 404, "{\"error\":{\"message\":\"no route\"}}"));
        let out = format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{resp}"
        );
        let _ = sock.write_all(out.as_bytes()).await;
        let _ = sock.shutdown().await;
    }

    impl FakeEngine {
        async fn start(routes: &[(&'static str, u16, &'static str)]) -> FakeEngine {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("假引擎绑定失败");
            let addr = listener.local_addr().expect("local_addr");
            let hits: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
            let routes: Vec<(&'static str, u16, &'static str)> = routes.to_vec();
            let sink = Arc::clone(&hits);
            tokio::spawn(async move {
                loop {
                    let (mut sock, _) = match listener.accept().await {
                        Ok(v) => v,
                        Err(_) => return,
                    };
                    let routes = routes.clone();
                    let sink = Arc::clone(&sink);
                    tokio::spawn(async move { serve_once(&mut sock, &routes, &sink).await });
                }
            });
            FakeEngine {
                base: format!("http://{addr}"),
                hits,
            }
        }

        fn bodies(&self, path: &str) -> Vec<String> {
            self.hits
                .lock()
                .unwrap()
                .iter()
                .filter(|(p, _)| p == path)
                .map(|(_, b)| b.clone())
                .collect()
        }
    }

    fn openai_engine(base: String) -> Engine {
        Engine::OpenAI(engine::openai::OpenAI {
            base,
            disclosure: Disclosure::default(),
            api_key: String::new(),
        })
    }

    fn sessions_for(engine: &Engine, naming: modelname::Policy) -> Arc<Sessions> {
        Arc::new(Sessions::new(
            engine.clone(),
            2,
            32 * 1024,
            "/tmp/stubd-modelname-test-ledger.jsonl".to_string(),
            20_000,
            naming,
        ))
    }

    /// 单条 req 的回程帧，收 resp_head/resp_body/resp_end。
    async fn drain(rx: &mut mpsc::UnboundedReceiver<Value>) -> Vec<Value> {
        let mut out = Vec::new();
        while let Some(v) = rx.recv().await {
            let done = v.get("t").and_then(|t| t.as_str()) == Some(T_RESP_END);
            out.push(v);
            if done {
                break;
            }
        }
        out
    }

    fn body_of(frames: &[Value]) -> Value {
        let raw = frames
            .iter()
            .find(|f| f["t"] == T_RESP_BODY)
            .and_then(|f| f["b64"].as_str())
            .expect("没有 resp_body 帧");
        let text = String::from_utf8_lossy(&B64.decode(raw).expect("b64")).into_owned();
        serde_json::from_str(&text).expect("resp_body 不是 JSON")
    }

    /// 用户实跑的那台机器：llama-server 用 `-m /root/models/UI-Venus-2-9B-Q6_K_L.gguf`
    /// 起，/v1/models 就把这条路径当 id 报上来。上报帧里**两处模型名称都是规范名**
    /// （中心把 name 写进 channel.Models 与定价 key，原样外发路径等于要求消费者照抄
    /// `/root/models/...` 才能请求）；引擎原串只以 `native_id` = sha256(原串) 的形式出现，
    /// 供中心把「我停过这个模型」那条按名字记的选择接上，不参与路由、也不出现在自助/消费侧。
    #[tokio::test]
    async fn reports_the_canonical_name_and_keeps_every_engine_name() {
        let fake = FakeEngine::start(&[(
            "/v1/models",
            200,
            r#"{"data":[
                 {"id":"/root/models/UI-Venus-2-9B-Q6_K_L.gguf","context_length":4096},
                 {"id":"/srv/models/sub/UI-Venus-2-9B-Q6_K_L.gguf"},
                 {"id":""}
               ]}"#,
        )])
        .await;
        let engine = openai_engine(format!("{}/v1", fake.base));
        let sessions = sessions_for(&engine, modelname::Policy::default());
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        assert!(advertise_models(&engine, &sessions, &tx).await);

        let frame = rx.recv().await.expect("应该有 models 帧");
        assert_eq!(frame["t"], T_MODELS);
        assert_eq!(frame["engine"], "openai");
        let models = frame["models"].as_array().expect("models 数组");
        // 空名收掉；两个目录里同一个文件名 = 两个模型共用一个对外名字，**两条都上报**：
        // 中心按 name→platform_model 这一对证据迁移供应选择，挤掉一条就把「本人停过那条」
        // 的证据丢了，停供就能被换目录/改名绕过。对外名字仍只有一个（中心按名字索引）。
        assert_eq!(models.len(), 2, "撞名的两条都该在帧里：{frame}");
        assert_eq!(models[0]["name"], "UI-Venus-2-9B-Q6_K_L");
        assert_eq!(models[0]["platform_model"], "UI-Venus-2-9B-Q6_K_L");
        assert_eq!(models[1]["name"], "UI-Venus-2-9B-Q6_K_L");
        assert_eq!(models[1]["platform_model"], "UI-Venus-2-9B-Q6_K_L");
        for raw in ["/root/models/UI-Venus-2-9B-Q6_K_L.gguf", "/srv/models/sub/"] {
            assert!(!frame.to_string().contains(raw), "上报帧里出现了本机路径 {raw}：{frame}");
        }
        // 撞名的两条靠 native_id 区分：sha256(引擎原串)，与中心 satnet/nodes.go::nativeModelID
        // 同一算法。中心只拿它对「上一次登记的原串」作匹配来接旧选择，不拿它路由。
        assert_eq!(
            models[0]["native_id"],
            "2fca38bb203d771d6dd2144c6924b8d94fe36ce53b48b0531a8a83a9081d0aad"
        );
        assert_eq!(
            models[1]["native_id"],
            "9a44e96caccd8a3a641967b31412b36da5f3680d7ee439fb0c62c5ad1b08e47f"
        );
        // 中心 platformModelName 读的是 platform_model，缺了才退回 name
        assert_eq!(frame["models"][0]["context"], 4096);
    }

    /// 引擎列出了条目却一个名字都取不出来：**必须**报空清单。留着旧清单等于照着
    /// 中心里那几个名字往下路由，而桩连名字都给不出（请求里对不上任何模型），用户拿到的
    /// 是失败请求。清空后这台机器暂时不可路由，等 provider 给模型一个稳定名字再恢复。
    #[tokio::test]
    async fn reports_an_empty_list_when_no_usable_name_can_be_derived() {
        let fake = FakeEngine::start(&[("/v1/models", 200, r#"{"data":[{"id":"/root/models/"}]}"#)]).await;
        let engine = openai_engine(format!("{}/v1", fake.base));
        let sessions = sessions_for(&engine, modelname::Policy::default());
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        assert!(advertise_models(&engine, &sessions, &tx).await);
        let frame = rx.recv().await.expect("空清单也要发帧，中心才撤得掉路由");
        assert_eq!(frame["t"], T_MODELS);
        assert_eq!(frame["models"].as_array().expect("数组").len(), 0);
    }

    /// 列模型失败（连不上引擎、401、500）：**不发帧**。引擎重启几十秒不该把这台机器的
    /// 供应整台清掉 —— 中心维持已登记的清单，等下一轮 advertise 自然补上。
    /// 这一条和上一条合起来才是「临时探测失败」与「有效空清单」的分工。
    #[tokio::test]
    async fn keeps_the_center_list_when_listing_the_engine_fails() {
        let fake = FakeEngine::start(&[("/v1/models", 500, "boom")]).await;
        let engine = openai_engine(format!("{}/v1", fake.base));
        let sessions = sessions_for(&engine, modelname::Policy::default());
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        assert!(!advertise_models(&engine, &sessions, &tx).await);
        assert!(
            rx.try_recv().is_err(),
            "列模型失败时不该发 models 帧（会把中心已登记的清单清掉）"
        );
    }

    /// 引擎确实一个模型都没有：这时必须报空清单，中心才能把已下架的模型摘掉。
    #[tokio::test]
    async fn reports_an_empty_list_when_the_engine_really_has_no_models() {
        let fake = FakeEngine::start(&[("/v1/models", 200, r#"{"data":[]}"#)]).await;
        let engine = openai_engine(format!("{}/v1", fake.base));
        let sessions = sessions_for(&engine, modelname::Policy::default());
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        assert!(advertise_models(&engine, &sessions, &tx).await);
        let frame = rx.recv().await.expect("应该有 models 帧");
        assert_eq!(frame["models"].as_array().expect("数组").len(), 0);
    }

    /// 隧道里的 GET /v1/models 与上报帧必须是同一套对外名字，否则「目录里有、
    /// 请求时说不认识」。目录里只有对外名字：引擎原生名（常常是本地路径）不再跟着发出去。
    #[tokio::test]
    async fn tunnel_directory_lists_the_same_names_it_reports() {
        let fake = FakeEngine::start(&[(
            "/v1/models",
            200,
            r#"{"data":[{"id":"D:\\models\\UI-Venus-2-9B-Q6_K_L.gguf"}]}"#,
        )])
        .await;
        let engine = openai_engine(format!("{}/v1", fake.base));
        let sessions = sessions_for(&engine, modelname::Policy::default());
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        sessions.start(
            tx.clone(),
            Frame {
                t: T_REQ.into(),
                sid: Some("sid-dir".into()),
                method: Some("GET".into()),
                path: Some("/n/key/v1/models".into()),
                ..Default::default()
            },
        );
        let frames = drain(&mut rx).await;
        assert_eq!(frames[0]["status"], 200, "{frames:?}");
        let dir = body_of(&frames);
        let data = dir["data"].as_array().expect("data 数组");
        assert_eq!(data.len(), 1);
        assert_eq!(data[0]["id"], "UI-Venus-2-9B-Q6_K_L");
        // 目录里**不再有 native_name**：引擎原生名常常是 /root/models/x.gguf 这种本地路径，
        // 多报一份就是往别人手里发 provider 机器上的目录结构（排障在桩本机 --self-check 看）。
        assert!(data[0].get("native_name").is_none(), "目录里不该再有 native_name：{}", data[0]);
        let flat: String = data[0]
            .as_object()
            .expect("对象")
            .values()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            !flat.contains('/') && !flat.contains('\\'),
            "目录字段里出现了本地路径：{flat}"
        );
    }

    /// 推理路径：中心把规范名发回来，桩原样转给引擎（桩不记「规范名 → 本地路径」）。
    /// llama-server 只按已加载的那一个模型回答，认不认 `model` 字段无所谓；
    /// 这一条断的是「桩私自改写请求名」这类会让严格校验引擎直接 404 的回归。
    #[tokio::test]
    async fn forwards_the_canonical_name_back_to_the_engine() {
        let fake = FakeEngine::start(&[
            (
                "/v1/models",
                200,
                r#"{"data":[{"id":"/root/models/UI-Venus-2-9B-Q6_K_L.gguf","loaded":true}]}"#,
            ),
            (
                "/v1/chat/completions",
                200,
                r#"{"choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}}"#,
            ),
        ])
        .await;
        let engine = openai_engine(format!("{}/v1", fake.base));
        let sessions = sessions_for(&engine, modelname::Policy::default());
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        // 先正常上报一轮：冷启动预算与目录都按规范名登记（advertise_models 内部会 note_models）
        assert!(advertise_models(&engine, &sessions, &tx).await);

        let body = serde_json::to_vec(&json!({
            "model": "UI-Venus-2-9B-Q6_K_L",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .expect("json");
        sessions.start(
            tx.clone(),
            Frame {
                t: T_REQ.into(),
                sid: Some("sid-infer".into()),
                method: Some("POST".into()),
                path: Some("/v1/chat/completions".into()),
                b64: Some(B64.encode(&body)),
                ..Default::default()
            },
        );
        let frames = drain(&mut rx).await;
        let sent = fake
            .bodies("/v1/chat/completions")
            .into_iter()
            .next()
            .expect("引擎没收到请求");
        let sent: Value = serde_json::from_str(&sent).expect("引擎收到的不是 JSON");
        assert_eq!(sent["model"], "UI-Venus-2-9B-Q6_K_L", "桩改了请求里的模型名：{sent}");

        let head = frames
            .iter()
            .find(|f| f["t"] == T_RESP_HEAD)
            .expect("没有 resp_head");
        assert_eq!(head["status"], 200);
        let end = frames
            .iter()
            .find(|f| f["t"] == T_RESP_END)
            .expect("没有 resp_end");
        assert_eq!(end["usage"]["total_tokens"], 5);
        assert_eq!(end["finish_reason"], "stop");
    }

    /// Ollama 侧不受影响：`ns/name:tag`、HF 的 `org/repo:tag` 一个字符都不动，
    /// /api/chat 原生语义里模型名照抄回引擎。
    #[tokio::test]
    async fn ollama_names_pass_through_in_both_directions() {
        let fake = FakeEngine::start(&[
            (
                "/api/tags",
                200,
                r#"{"models":[{"name":"qwen2.5:7b-instruct-q4_K_M"},{"name":"hf.co/bartowski/UI-Venus-2-9B-GGUF:Q4_K_M"}]}"#,
            ),
            ("/api/ps", 200, r#"{"running":[]}"#),
            (
                "/api/chat",
                200,
                r#"{"model":"qwen2.5:7b-instruct-q4_K_M","message":{"role":"assistant","content":"hi"},"done":true,"prompt_eval_count":4,"eval_count":2}"#,
            ),
        ])
        .await;
        let engine = Engine::Ollama(engine::ollama::Ollama {
            base: fake.base.clone(),
            disclosure: Disclosure::default(),
            api_key: String::new(),
        });
        let sessions = sessions_for(&engine, modelname::Policy::default());
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        assert!(advertise_models(&engine, &sessions, &tx).await);
        let frame = rx.recv().await.expect("models 帧");
        let names: Vec<&str> = frame["models"]
            .as_array()
            .expect("数组")
            .iter()
            .map(|m| m["platform_model"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(
            names,
            vec!["qwen2.5:7b-instruct-q4_K_M", "hf.co/bartowski/UI-Venus-2-9B-GGUF:Q4_K_M"],
            "Ollama / HF 风格的名字被改写了"
        );

        let body = serde_json::to_vec(&json!({
            "model": "qwen2.5:7b-instruct-q4_K_M",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .expect("json");
        sessions.start(
            tx.clone(),
            Frame {
                t: T_REQ.into(),
                sid: Some("sid-native".into()),
                method: Some("POST".into()),
                path: Some("/api/chat".into()),
                b64: Some(B64.encode(&body)),
                ..Default::default()
            },
        );
        let frames = drain(&mut rx).await;
        let sent: Value =
            serde_json::from_str(&fake.bodies("/api/chat").into_iter().next().expect("引擎没收到请求"))
                .expect("引擎收到的不是 JSON");
        assert_eq!(sent["model"], "qwen2.5:7b-instruct-q4_K_M");
        let end = frames
            .iter()
            .find(|f| f["t"] == T_RESP_END)
            .expect("没有 resp_end");
        assert_eq!(end["usage"]["total_tokens"], 6);
    }

    /// provider 用 --model-deny / --model-allow 收窄目录时，两种写法都要生效：
    /// 引擎里的路径，与他在面板上看得到的规范名。
    #[tokio::test]
    async fn policy_applies_to_the_reported_list_as_well() {
        let fake = FakeEngine::start(&[(
            "/v1/models",
            200,
            r#"{"data":[{"id":"/root/models/UI-Venus-2-9B-Q6_K_L.gguf"},{"id":"/root/models/private-7B.gguf"}]}"#,
        )])
        .await;
        let engine = openai_engine(format!("{}/v1", fake.base));
        let naming = modelname::Policy::new(
            vec![],
            vec!["private*".to_string()],
            vec![("UI-Venus-2-9B-Q6_K_L".to_string(), "ui-venus".to_string())],
        );
        let sessions = sessions_for(&engine, naming);
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        assert!(advertise_models(&engine, &sessions, &tx).await);
        let frame = rx.recv().await.expect("models 帧");
        let models = frame["models"].as_array().expect("数组");
        assert_eq!(models.len(), 1, "{frame}");
        assert_eq!(models[0]["platform_model"], "ui-venus");
        assert_eq!(models[0]["name"], "ui-venus", "上报帧里 name 也是对外规范名");
        assert_eq!(
            models[0]["native_id"],
            "2fca38bb203d771d6dd2144c6924b8d94fe36ce53b48b0531a8a83a9081d0aad",
            "改过名：带引擎原串的确定性摘要，中心靠它接上旧登记名字上的供应选择"
        );
    }
}

/// provider 侧的目录策略（`--model-allow` / `--model-deny` / `--model-alias`）。
///
/// 只有一份，所有上报入口共用：hello_ack 后的首次上报、`advertise_interval_secs`
/// 的周期复述、隧道里的 `GET /v1/models` 与 `GET /api/tags`、以及 `--self-check`。
/// 少接一处，就会出现「面板上的名字与消费者能请求的名字不一样」这类难查的分叉。
/// 名单是三层 AND（引擎级、节点级、中心供应页），这里算前两层。
///
/// 收窄只减不加：allow 取交集（两边都允许才播），deny 取并集（任一边禁就不播）。
/// 只按节点级那一份算的话，`[[engines]]` 里写的 `model_allow` 会静默失效 ——
/// 「第三方那一路只播两个模型」写下去却没生效，是这类改造最容易出现的错。
fn naming(cfg: &Config, e: &config::EngineSpec) -> modelname::Policy {
    let allow = match (cfg.model_allow.as_slice(), e.model_allow.as_slice()) {
        ([], b) => b.to_vec(),
        (a, []) => a.to_vec(),
        (a, b) => a.iter().filter(|m| b.contains(m)).cloned().collect(),
    };
    let mut deny = cfg.model_deny.clone();
    deny.extend(e.model_deny.iter().cloned());
    modelname::Policy::new(allow, deny, cfg.model_alias.clone())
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
    if cli.print_engines {
        // 离线摊开引擎列表：连不上中心时第一步要排的就是配置。这个开关不碰网络、不起引擎，
        // 配置完全起不来（没有可用引擎）时也能跑 —— 那正是需要它的时候。
        println!("{}", version::version_string());
        println!("config_loaded={}", cfg.config_path);
        println!("engines={}", cfg.engines.len());
        for e in &cfg.engines {
            println!("  {}", e.describe());
            if !e.model_allow.is_empty() || !e.model_deny.is_empty() {
                println!("      allow={:?} deny={:?}", e.model_allow, e.model_deny);
            }
            if !e.model_alias.is_empty() {
                println!("      alias={:?}", e.model_alias);
            }
        }
        // 节点级一层只收窄目录，引擎级各有一份，两层的交集在 session.rs 里算：这里把两份都摊开。
        println!("node_allow={:?} node_deny={:?}", cfg.model_allow, cfg.model_deny);
        println!("merged_alias={:?}", cfg.model_alias);
        if cfg.engines.len() > 1 {
            eprintln!(
                "[stubd] 提示：这一版只有排在最前那路（{}）接进隧道，其余是配好了等按模型分派。",
                cfg.engines[0].id
            );
        }
        return Ok(());
    }
    // 超时、并发、披露值都按「排在最前那一路」读：没写的那一路已在配置层继承过节点级标量。
    // cfg.engines 在正常启动路径上不会是空的 —— resolve 对「一个能用的引擎都没有」直接报错。
    let e0 = cfg
        .engines
        .first()
        .expect("Config::resolve 保证至少有一路可用引擎");
    let disclosure = Disclosure {
        cold_start_ms: e0.cold_start_ms,
        sla_ttft_ms: e0.sla_ttft_ms,
    };
    // 模型名字规范化只有一份实现（modelname）。接进来的四处：周期性 models 上报、
    // 隧道里的 GET /v1/models 与 /api/tags、--self-check。少接一处就会出现
    // 「中心登记的名字」和「消费者实际能请求的名字」不一致。
    let naming = naming(&cfg, e0);

    // 引擎密钥：只用于「桩 → 引擎」这一跳（httpclient 里拼 Authorization）。
    // 探测也带上：引擎开了 --api-key 时，不带密钥的 /api/tags 返回 401，
    // auto 就会把 Ollama 误判成 OpenAI 引擎，中心侧渠道类型跟着配错。
    let engine = match e0.kind.as_str() {
        "ollama" => Engine::Ollama(engine::ollama::Ollama {
            base: e0.base.clone(),
            disclosure,
            api_key: e0.api_key.clone(),
        }),
        "openai" => Engine::OpenAI(engine::openai::OpenAI {
            base: normalize_openai_base(&e0.base),
            disclosure,
            api_key: e0.api_key.clone(),
        }),
        _ => Engine::detect(&e0.base, disclosure, &e0.api_key).await,
    };
    // 逐路检查：多引擎里最常出的事是一路本机（明文无所谓）一路第三方（明文=送 key）。
    // 只看排在最前那一路的话，第二路的明文会被漏过去。
    for e in &cfg.engines {
        if should_warn_plaintext_key(&e.api_key, &e.base) {
            // 只有「密钥 + 明文 http + 非本机」这三件凑齐才警告：https 出站有 TLS 罩着
            // （见 httpclient.rs），再警告就是误报，接第三方 API 的人会一直被冤。
            eprintln!(
                "[stubd] 警告：引擎 {} 配了 api-key，但地址 {} 既不在 loopback 也不是 https —— 桩到引擎这一段是明文 http，密钥会在网络上明文出现。要么把地址写成 https://，要么在引擎那台机器上放一个反代由它做 TLS。",
                e.id, e.base
            );
        }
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
        // 自检先把解析出的各路引擎摊开再探：多引擎配置最常见的疑问是「这路到底配没配上、
        // 名单里有没有它」，只看排在最前那一路的探活结果答不了。
        println!("[stubd] 配置里的引擎：{} 路（本轮探活只探排在最前那一路）", cfg.engines.len());
        for e in &cfg.engines {
            println!("  {}", e.describe());
        }
        match engine.models().await {
            Ok(raw) => {
                let engine_len = raw.len();
                let (ms, notes) = naming.publish(raw);
                for n in notes {
                    println!("[stubd] 模型命名：{n}");
                }
                println!(
                    "[stubd] 引擎可用：引擎列出 {engine_len} 个条目，上报 {} 个（名字已规范化，与线上上报同一份逻辑）：",
                    ms.len()
                );
                for m in ms {
                    println!(
                        "  - 上报名={} 引擎名={} (ctx={} quant={} vram={}MB state={} cold_start_ms={} sla_ttft_ms={} in={:?})",
                        m.platform_model,
                        m.name,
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

    // 闸与超时按「这一路」取：第三方网关常按并发/RPM 限流，本机显卡不该跟它共用一个闸。
    let sessions = Arc::new(Sessions::new(
        engine.clone(),
        e0.max_concurrency,
        cfg.body_chunk_bytes,
        cfg.ledger_path.clone(),
        e0.timeout_ms,
        naming.clone(),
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

/// 上报入口：`hello_ack` 之后立刻一次，之后每 `advertise_interval_secs` 一次。
/// 模型清单与容量分开，是为了让「这一轮到底有没有报模型」可被单独断言
/// （见 tests::reports_the_canonical_name…）。
async fn advertise(cfg: &Config, engine: &Engine, sessions: &Arc<Sessions>, tx: &mpsc::UnboundedSender<Value>) {
    advertise_models(engine, sessions, tx).await;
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

/// 列模型 → 规范化/改名/过滤（与 `GET /v1/models`、`--self-check` 同一份逻辑）→ `models` 帧。
/// 返回这一轮是否真的发了清单帧。
///
/// 帧里 `name` 与 `platform_model` **都是对外规范名**：中心把 `name` 写进 `channel.Models`
/// 与定价 key，原样外发 `/root/models/x.gguf` 等于要求消费者照抄本机路径。改过名的条目带
/// `native_id` = sha256(引擎原串)，中心只拿它对上一轮登记的原串作匹配来接旧选择。
///
/// 「这一轮到底拿没拿到引擎的清单」只有一种情况可以不发帧：**列模型失败**
/// （连不上引擎、401、超时）。那种时候中心维持已登记的清单比当场断供安全 ——
/// 引擎重启几十秒，不该把整台机器的供应清掉。
///
/// 其余情况一律发帧，包括空数组和「列出了条目但一个名字都取不出来」：
/// 后者意味着这些模型对中心根本无法按名字寻址（请求里连名字都给不出），继续留着旧清单
/// 就是照着不存在的名字往下路由，用户拿到的是失败请求。中心收到空清单会把上报清单与
/// 渠道模型表一起清空（`satnet/nodes.go::clearReportedModels`），模型回来时再照旧恢复。
async fn advertise_models(
    engine: &Engine,
    sessions: &Arc<Sessions>,
    tx: &mpsc::UnboundedSender<Value>,
) -> bool {
    let raw = match engine.models().await {
        Ok(ms) => ms,
        Err(e) => {
            eprintln!("[stubd] 列模型失败: {e}（这一轮不发 models 帧，中心维持已登记的清单）");
            return false;
        }
    };
    let engine_len = raw.len();
    let ms = sessions.publish_report(raw);
    if ms.is_empty() && engine_len > 0 {
        eprintln!(
            "[stubd] 上报空模型清单：引擎列出 {engine_len} 个条目，但取不出任何可用名字（原因见上面的「模型命名」）。\
             中心会把这台机器的模型清单清空、不再往不存在的模型上路由；要让这台机器可路由，\
             请在引擎侧给模型一个稳定名字（llama-server -m 用文件名、vLLM 加 --served-model-name），\
             或用 --model-alias 引擎名=平台名 显式改名。"
        );
    }
    sessions.note_models(&ms);
    let _ = tx.send(json!({"t": T_MODELS, "engine": engine.name(), "models": ms}));
    true
}

