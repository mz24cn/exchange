mod config;
mod engine;
mod enginepool;
mod enroll;
mod frames;
mod httpclient;
mod localapi;
mod modelname;
mod relay;
mod satdir;
mod session;
mod tls;
mod update;
mod version;

use anyhow::{anyhow, Result};
use clap::Parser;
use config::{Cli, Config, DEFAULT_COLD_START_MS};
use engine::{normalize_openai_base, Disclosure, Engine};
use enginepool::Pool;
use frames::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use session::Sessions;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;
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
        assert!(should_warn_plaintext_key(
            "sk-1",
            "http://192.168.1.20:11434"
        ));
        assert!(should_warn_plaintext_key(
            "sk-1",
            "http://api.vendor.example/v1"
        ));
        // https：TLS 罩着，不该再吓人。
        assert!(!should_warn_plaintext_key(
            "sk-1",
            "https://api.vendor.example/v1"
        ));
        assert!(!should_warn_plaintext_key(
            "sk-1",
            "https://10.0.0.9:8443/v1"
        ));
        // 本机：不出网卡。
        assert!(!should_warn_plaintext_key("sk-1", "http://127.0.0.1:11434"));
        assert!(!should_warn_plaintext_key(
            "sk-1",
            "http://localhost:8080/v1"
        ));
        // 没配密钥：根本没东西可泄。
        assert!(!should_warn_plaintext_key(
            "",
            "http://api.vendor.example/v1"
        ));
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
            fake_engine(routes, 0).await
        }

        /// 慢引擎：回答前先睡 `delay_ms`。用来把「引擎真的在跑」这件事钉在测试里——
        /// 不然「本机占位时卫星被拒」会变成拼手速的 flaky 测试。
        async fn start_slow(
            routes: &[(&'static str, u16, &'static str)],
            delay_ms: u64,
        ) -> FakeEngine {
            fake_engine(routes, delay_ms).await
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

    async fn fake_engine(
        routes: &[(&'static str, u16, &'static str)],
        delay_ms: u64,
    ) -> FakeEngine {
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
                tokio::spawn(async move {
                    if delay_ms > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    }
                    serve_once(&mut sock, &routes, &sink).await
                });
            }
        });
        FakeEngine {
            base: format!("http://{addr}"),
            hits,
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
        sessions_with(engine, naming, Pool::default(), "test", 2)
    }

    /// 一条隧道里的一路（测试用）。
    fn pipe(engine: &Engine, sessions: &Arc<Sessions>) -> ChanPipe {
        ChanPipe {
            label: None,
            engine: engine.clone(),
            sessions: sessions.clone(),
        }
    }

    fn pipe_named(label: &str, engine: &Engine, sessions: &Arc<Sessions>) -> ChanPipe {
        ChanPipe {
            label: Some(label.to_string()),
            engine: engine.clone(),
            sessions: sessions.clone(),
        }
    }

    /// 带渠道标签的一份 Sessions（台账落在测试专用的另一个文件里，跟别的测试不打架）。
    fn labeled_sessions(engine: &Engine, label: &str) -> Arc<Sessions> {
        Arc::new(
            Sessions::new(
                engine.clone(),
                Pool::default(),
                2,
                32 * 1024,
                format!("/tmp/stubd-chan-{label}-ledger.jsonl"),
                20_000,
                modelname::Policy::default(),
                "test",
            )
            .with_channel(Some(label.to_string())),
        )
    }

    /// 两路渠道拼成**一帧**上报，各自带自己的 channel；容量按各路名额相加、scope 逗号拼。
    /// 中心与卫星的「节点档案 ↔ 隧道」是一一对应的，帧级清单只能有一份 —— 渠道的区分点
    /// 在条目上。这条测试钉的就是「上报的形状」与「卫星能按标签把单子送回来」这两件事。
    #[tokio::test]
    async fn two_channels_report_one_frame_each_row_tagged() {
        let a = FakeEngine::start(&[(
            "/v1/models",
            200,
            r#"{"data":[{"id":"alpha-model","context_length":2048}]}"#,
        )])
        .await;
        let b =
            FakeEngine::start(&[("/v1/models", 200, r#"{"data":[{"id":"beta-model"}]}"#)]).await;
        let ea = openai_engine(format!("{}/v1", a.base));
        let eb = openai_engine(format!("{}/v1", b.base));
        let sa = labeled_sessions(&ea, "local");
        let sb = labeled_sessions(&eb, "vendor");
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        assert!(
            advertise(
                &[
                    pipe_named("local", &ea, &sa),
                    pipe_named("vendor", &eb, &sb)
                ],
                &tx
            )
            .await
        );

        let frame = rx.recv().await.expect("应该有 models 帧");
        assert_eq!(frame["t"], T_MODELS);
        let ms = frame["models"].as_array().expect("数组").clone();
        assert_eq!(ms.len(), 2, "两路各自的模型拼成一帧：{frame}");
        assert_eq!(ms[0]["channel"], "local");
        assert_eq!(ms[0]["name"], "alpha-model");
        assert_eq!(ms[1]["channel"], "vendor");
        assert_eq!(ms[1]["name"], "beta-model");
        // **每条模型条目带自己那一路的闸**：中心把它写进 provider_node_channels.max_concurrency，
        // 卫星按 (节点, 渠道) 排队。节点级那个标量只回答「这台机器总共有几格」。
        assert_eq!(ms[0]["max_concurrency"], 2, "这一路的闸");
        assert_eq!(ms[1]["max_concurrency"], 2, "这一路的闸");

        let cap = rx.recv().await.expect("容量帧");
        assert_eq!(cap["t"], T_CAPACITY);
        assert_eq!(cap["capacity"]["max_concurrency"], 4, "两路各 2 格名额相加");
        assert_eq!(cap["capacity"]["active"], 0);
        // 每路各自的闸与在途：卫星只按这个排队，不再拿合计当每路的额度
        let paths = cap["capacity"]["paths"]
            .as_array()
            .expect("每路各自的闸与在途")
            .clone();
        assert_eq!(paths.len(), 2, "{cap}");
        assert_eq!(paths[0]["channel"], "local");
        assert_eq!(paths[0]["max_concurrency"], 2);
        assert_eq!(paths[0]["active"], 0);
        assert_eq!(paths[1]["channel"], "vendor");
        assert_eq!(paths[1]["max_concurrency"], 2);
        assert_ne!(paths[0]["scope"], paths[1]["scope"], "两个上游 = 两个闸");
        let scope = cap["capacity"]["scope_id"]
            .as_str()
            .unwrap_or("")
            .to_string();
        assert!(scope.contains(','), "两路各一个闸：{scope}");
        assert_eq!(
            sa.scope(),
            scope.split(',').next().unwrap(),
            "第一路 = 主渠道"
        );
    }

    /// 同一个上游网关两条密钥（`qwen-ada` / `qwen-modelscope` 那种），两边 `model_allow`
    /// 写的是**同一个名字**：一帧里必须是两条条目，各自带自己的 channel 与 engine。
    ///
    /// 这里钉的是线上那次的形状：判重只看名字 → 后声明那一路整个不上报 → 中心连「有这条路」
    /// 都看不见，自助页里那一格不存在，第二把密钥等于白配。
    #[tokio::test]
    async fn two_keys_on_one_gateway_both_report_the_same_name() {
        let same = r#"{"data":[{"id":"Qwen/Qwen3.8-Flash-Next"}]}"#;
        let a = FakeEngine::start(&[("/v1/models", 200, same)]).await;
        let b = FakeEngine::start(&[("/v1/models", 200, same)]).await;
        let ea = openai_engine(format!("{}/v1", a.base));
        let eb = openai_engine(format!("{}/v1", b.base));
        let sa = labeled_sessions(&ea, "qwen-ada");
        let sb = labeled_sessions(&eb, "qwen-modelscope");
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        assert!(
            advertise(
                &[
                    pipe_named("qwen-ada", &ea, &sa),
                    pipe_named("qwen-modelscope", &eb, &sb)
                ],
                &tx
            )
            .await
        );

        let frame = rx.recv().await.expect("应该有 models 帧");
        let ms = frame["models"].as_array().expect("数组").clone();
        assert_eq!(ms.len(), 2, "同一个名字来自两条路 = 两条都上报：{frame}");
        assert_eq!(ms[0]["name"], ms[1]["name"], "名字本来就相同");
        assert_eq!(ms[0]["channel"], "qwen-ada");
        assert_eq!(ms[1]["channel"], "qwen-modelscope");
        // 渠道类型靠这一栏定：不带 = 中心只能按整机顶层 engine 猜（混引擎机器必错）
        assert_eq!(ms[0]["engine"], "openai");
        assert_eq!(ms[1]["engine"], "openai");
    }

    /// 同一个上游网关两把钥匙（cc-gtx1080 上 `modelscope-ada` / `modelscope-mike519` 那种）：
    /// 两条渠道共用**同一个闸**（scope = kind + 归一化 base）。节点级合计按 pipes 求和会把
    /// 这一个闸数**报两次** —— 2027-01-01 现场 cc 上报 `max_concurrency=6`，真实格子只有 5。
    /// 卫星拿这个数排队就是凭空多卖一格，配上「合计当每路额度」的旧口径，同一条渠道一次压
    /// 进 3 单，上游回 429。
    #[tokio::test]
    async fn one_shared_gate_is_counted_once_in_the_node_total() {
        let same = r#"{"data":[{"id":"Qwen/Qwen3.8-Flash-Next"}]}"#;
        let a = FakeEngine::start(&[("/v1/models", 200, same)]).await;
        let base = format!("{}/v1", a.base);
        let pool = Pool::default();
        let ea = openai_engine(base.clone());
        let eb = openai_engine(base);
        let sa = Arc::new(
            Sessions::new(
                ea.clone(),
                pool.clone(),
                1,
                32 * 1024,
                "/tmp/stubd-chan-modelscope-ada-ledger.jsonl".to_string(),
                20_000,
                modelname::Policy::default(),
                "test",
            )
            .with_channel(Some("modelscope-ada".to_string())),
        );
        let sb = Arc::new(
            Sessions::new(
                eb.clone(),
                pool,
                1,
                32 * 1024,
                "/tmp/stubd-chan-modelscope-mike519-ledger.jsonl".to_string(),
                20_000,
                modelname::Policy::default(),
                "test",
            )
            .with_channel(Some("modelscope-mike519".to_string())),
        );
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        assert!(
            advertise(
                &[
                    pipe_named("modelscope-ada", &ea, &sa),
                    pipe_named("modelscope-mike519", &eb, &sb)
                ],
                &tx
            )
            .await
        );
        let _ = rx.recv().await.expect("models 帧");
        let cap = rx.recv().await.expect("容量帧");
        assert_eq!(
            cap["capacity"]["max_concurrency"], 1,
            "两条渠道共用一个闸：合计不能再把这个闸数相加：{cap}"
        );
        let paths = cap["capacity"]["paths"].as_array().expect("每路").clone();
        assert_eq!(paths.len(), 2, "{cap}");
        assert_eq!(paths[0]["scope"], paths[1]["scope"], "同一个上游同一个闸");
        assert_eq!(paths[0]["max_concurrency"], 1);
        assert_eq!(paths[1]["max_concurrency"], 1);
    }

    /// 一路引擎连不上：只丢那一路的条目，另一路照报 —— 整机不断供。
    #[tokio::test]
    async fn a_down_channel_only_drops_its_own_rows() {
        let a =
            FakeEngine::start(&[("/v1/models", 200, r#"{"data":[{"id":"alpha-model"}]}"#)]).await;
        let ea = openai_engine(format!("{}/v1", a.base));
        // 端口 1：连不上的那一路（跟 session.rs 里「不可达引擎」同一写法）
        let eb = openai_engine("http://127.0.0.1:1/v1".to_string());
        let sa = labeled_sessions(&ea, "local");
        let sb = labeled_sessions(&eb, "vendor");
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        assert!(
            advertise(
                &[
                    pipe_named("local", &ea, &sa),
                    pipe_named("vendor", &eb, &sb)
                ],
                &tx
            )
            .await,
            "一路坏了不算这一轮没报"
        );
        let frame = rx.recv().await.expect("models 帧");
        let ms = frame["models"].as_array().expect("数组").clone();
        assert_eq!(ms.len(), 1, "坏的那一路这轮缺席：{frame}");
        assert_eq!(ms[0]["channel"], "local");
    }

    /// 渠道对号：帧上带的标签决定走哪一路。**对不上号不能退回主渠道** ——
    /// 那一单会结算到别的渠道档案上，钱和 SLA 都记错人。
    #[test]
    fn the_channel_on_the_frame_picks_the_engine_and_never_guesses() {
        let mut by_label: HashMap<String, usize> = HashMap::new();
        by_label.insert("local".to_string(), 0);
        by_label.insert("vendor".to_string(), 1);

        // 不带标签 = 老卫星/老中心，按主渠道走（今天的行为）
        assert_eq!(pick_channel(&by_label, None), Some(0));
        assert_eq!(pick_channel(&by_label, Some("")), Some(0));
        assert_eq!(pick_channel(&by_label, Some("  ")), Some(0));
        assert_eq!(pick_channel(&by_label, Some("-")), Some(0));
        assert_eq!(pick_channel(&by_label, Some(" vendor ")), Some(1));
        // 对不上号 = 由调用方回 503，不会挑一路顶上去
        assert_eq!(pick_channel(&by_label, Some("nope")), None);
        // 只有一路且不带标签（顶层老键写法）：没有可对的信息，照走
        assert_eq!(pick_channel(&HashMap::new(), None), Some(0));
        assert_eq!(pick_channel(&HashMap::new(), Some("vendor")), None);
    }

    /// 同一个引擎、同一个池、不同 caller：这正是「本机直连口 + 卫星隧道共用一道闸」的骨架。
    fn sessions_with(
        engine: &Engine,
        naming: modelname::Policy,
        pool: Pool,
        source: &str,
        max: usize,
    ) -> Arc<Sessions> {
        Arc::new(Sessions::new(
            engine.clone(),
            pool,
            max,
            32 * 1024,
            "/tmp/stubd-modelname-test-ledger.jsonl".to_string(),
            20_000,
            naming,
            source,
        ))
    }

    /// 一条最简 POST req 帧（引擎侧只要求 model/messages 能过校验）。
    fn req(sid: &str) -> Frame {
        Frame {
            t: T_REQ.to_string(),
            sid: Some(sid.to_string()),
            method: Some("POST".to_string()),
            path: Some("/v1/chat/completions".to_string()),
            b64: Some(B64.encode(br#"{"model":"m","messages":[{"role":"user","content":"x"}]}"#)),
            ..Frame::default()
        }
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

    /// 正文较长时 resp_body 会切成多帧（隧道上本来就分帧），这里按帧拼回完整正文再解析。
    /// 只用第一帧的 `body_of` 对短正文够用，对「思考很长、正文为空」这种就只捞到半截。
    fn whole_body_of(frames: &[Value]) -> Value {
        let mut text = String::new();
        for f in frames.iter().filter(|f| f["t"] == T_RESP_BODY) {
            let raw = f["b64"].as_str().expect("resp_body 帧没有 b64");
            text.push_str(&String::from_utf8_lossy(&B64.decode(raw).expect("b64")));
        }
        serde_json::from_str(&text).expect("resp_body 不是完整 JSON")
    }

    /// 需求 1 + 需求 2 的交界，用假引擎（capacity=1）钉死：
    /// **本机直连口在跑的时候，已经连上的卫星隧道一律派不进来**，
    /// 而且拒得说出原因（谁占着这一格）。本机跑完后卫星立刻能接单。
    #[tokio::test]
    async fn a_running_local_request_blocks_every_connected_satellite() {
        let fake =
            FakeEngine::start_slow(&[("/v1/chat/completions", 200, r#"{"choices":[]}"#)], 250)
                .await;
        let engine = openai_engine(format!("{}/v1", fake.base));
        let pool = Pool::default();
        let local = sessions_with(
            &engine,
            modelname::Policy::default(),
            pool.clone(),
            "local",
            1,
        );
        let sat_a = sessions_with(
            &engine,
            modelname::Policy::default(),
            pool.clone(),
            "tunnel:sat-a",
            1,
        );
        let sat_b = sessions_with(
            &engine,
            modelname::Policy::default(),
            pool.clone(),
            "tunnel:sat-b",
            1,
        );
        // 三条连接说的是同一个引擎：scope 必须同一个，否则「共用名额」是假话
        assert_eq!(local.scope(), sat_a.scope());
        assert_eq!(local.scope(), sat_b.scope());

        let (ltx, mut lrx) = mpsc::unbounded_channel::<Value>();
        local.start(ltx.clone(), req("local-1"));
        let mut holding = false;
        for _ in 0..200 {
            if local.active() == 1 {
                holding = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(holding, "本机这一笔没占上引擎名额（后面全部断言无意义）");

        for (sat, name) in [(&sat_a, "sat-a"), (&sat_b, "sat-b")] {
            let (stx, mut srx) = mpsc::unbounded_channel::<Value>();
            sat.start(stx.clone(), req(&format!("{name}-1")));
            let frames = drain(&mut srx).await;
            assert_eq!(
                frames[0]["status"], 429,
                "{name} 在本机占用期间拿到了派发：{frames:?}"
            );
            assert_eq!(frames[0]["t"], T_RESP_HEAD);
            let end = frames.last().expect("要有 resp_end");
            assert_eq!(end["err_code"], "satnet_busy", "{name}：{frames:?}");
        }
        assert!(
            pool.capacity(local.scope()).peak <= 1,
            "引擎被超卖了：{:?}",
            pool.capacity(local.scope())
        );
        let gate = pool.capacity(local.scope());
        assert_eq!(gate.admitted, 1, "只有本机那一笔过了闸：{gate:?}");
        assert_eq!(gate.rejected, 2, "两条隧道的两笔都得被拒：{gate:?}");

        // 恢复：本机跑完，名额回到池里，卫星马上能接单（需求 6「恢复后可接单」）
        let local_frames = drain(&mut lrx).await;
        assert_eq!(
            local_frames[0]["status"], 200,
            "本机这一笔本身要成：{local_frames:?}"
        );
        // 引擎侧真的只接到了本机那一笔：卫星那两笔被拒在闸上，压根没落到引擎
        assert_eq!(fake.bodies("/v1/chat/completions").len(), 1);
        let (stx, mut srx) = mpsc::unbounded_channel::<Value>();
        sat_a.start(stx.clone(), req("sat-a-after"));
        let frames = drain(&mut srx).await;
        assert_eq!(frames[0]["status"], 200, "恢复后卫星仍被拒：{frames:?}");
        assert_eq!(fake.bodies("/v1/chat/completions").len(), 2);
        assert!(pool.capacity(local.scope()).peak <= 1);
    }

    /// 状态上报竞态的桩侧版本：本机 + 两条隧道同时开火，max=1。
    /// 结论只看两件事——引擎侧同时在跑的那笔不超过 1，且每一笔都有下落。
    #[tokio::test]
    async fn racing_callers_never_oversell_a_capacity_one_engine() {
        let fake =
            FakeEngine::start_slow(&[("/v1/chat/completions", 200, r#"{"choices":[]}"#)], 120)
                .await;
        let engine = openai_engine(format!("{}/v1", fake.base));
        let pool = Pool::default();
        let local = sessions_with(
            &engine,
            modelname::Policy::default(),
            pool.clone(),
            "local",
            1,
        );
        let sat_a = sessions_with(
            &engine,
            modelname::Policy::default(),
            pool.clone(),
            "tunnel:sat-a",
            1,
        );
        let sat_b = sessions_with(
            &engine,
            modelname::Policy::default(),
            pool.clone(),
            "tunnel:sat-b",
            1,
        );

        // 同一瞬间 9 笔：3 个 caller 各 3 笔
        let mut rxs = Vec::new();
        for (n, sessions) in [(0usize, &local), (1, &sat_a), (2, &sat_b)] {
            for k in 0..3 {
                let (tx, rx) = mpsc::unbounded_channel::<Value>();
                sessions.start(tx, req(&format!("race-{n}-{k}")));
                rxs.push(rx);
            }
        }
        let mut ok = 0usize;
        let mut busy = 0usize;
        for mut rx in rxs {
            let frames = drain(&mut rx).await;
            match frames.last().and_then(|f| f["err_code"].as_str()) {
                Some("satnet_busy") => busy += 1,
                _ => ok += 1,
            }
        }
        let c = pool.capacity(local.scope());
        assert_eq!(ok + busy, 9, "每一笔都要有下落：{c:?}");
        assert!(c.peak <= 1, "capacity=1 的引擎峰值到了 {}：超卖", c.peak);
        assert_eq!(c.active, 0, "跑完后名额必须全部归还");
        assert_eq!(ok as u64, c.admitted, "成功笔数与池的准入计数必须一致");
        assert_eq!(c.admitted + c.rejected, 9);
    }

    /// 隧道断了：在途请求没有接收方，名额必须当场回到池里，
    /// 否则这台机器对外永远 busy（需求 6 的「恢复后可接单」变成永远接不了单）。
    #[tokio::test]
    async fn tunnel_close_returns_in_flight_permits_to_the_pool() {
        let fake =
            FakeEngine::start_slow(&[("/v1/chat/completions", 200, r#"{"choices":[]}"#)], 600)
                .await;
        let engine = openai_engine(format!("{}/v1", fake.base));
        let pool = Pool::default();
        let sat = sessions_with(
            &engine,
            modelname::Policy::default(),
            pool.clone(),
            "tunnel:sat-a",
            1,
        );

        let (tx, _rx) = mpsc::unbounded_channel::<Value>();
        sat.start(tx.clone(), req("in-flight-1"));
        let mut holding = false;
        for _ in 0..200 {
            if sat.active() == 1 {
                holding = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(holding, "在途请求没占上位");

        assert_eq!(sat.close_all("tunnel_closed"), 1, "在途那一笔必须被中止");
        // 名额当场可用（不等引擎那侧的 600ms 跑完）
        let local = sessions_with(
            &engine,
            modelname::Policy::default(),
            pool.clone(),
            "local",
            1,
        );
        let (ltx, mut lrx) = mpsc::unbounded_channel::<Value>();
        local.start(ltx.clone(), req("local-after"));
        let frames = drain(&mut lrx).await;
        assert_eq!(
            frames[0]["status"], 200,
            "隧道断开后名额没还回来：{frames:?}"
        );
        assert!(pool.capacity(local.scope()).peak <= 1);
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

        assert!(advertise(&[pipe(&engine, &sessions)], &tx).await);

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
            assert!(
                !frame.to_string().contains(raw),
                "上报帧里出现了本机路径 {raw}：{frame}"
            );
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
        let fake =
            FakeEngine::start(&[("/v1/models", 200, r#"{"data":[{"id":"/root/models/"}]}"#)]).await;
        let engine = openai_engine(format!("{}/v1", fake.base));
        let sessions = sessions_for(&engine, modelname::Policy::default());
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

        assert!(advertise(&[pipe(&engine, &sessions)], &tx).await);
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

        assert!(
            !advertise(&[pipe(&engine, &sessions)], &tx).await,
            "列不出模型，这一轮就不该报清单"
        );
        // 但**容量帧照发**：列不出模型不等于没有容量。停下来不报容量，中心那边
        // 只会看到这台机器「不说话了」，比看到一份过期清单更难判断该不该派单。
        let cap = rx.recv().await.expect("容量帧照发");
        assert_eq!(cap["t"], T_CAPACITY);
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

        assert!(advertise(&[pipe(&engine, &sessions)], &tx).await);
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
        assert!(
            data[0].get("native_name").is_none(),
            "目录里不该再有 native_name：{}",
            data[0]
        );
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
        assert!(advertise(&[pipe(&engine, &sessions)], &tx).await);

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
        assert_eq!(
            sent["model"], "UI-Venus-2-9B-Q6_K_L",
            "桩改了请求里的模型名：{sent}"
        );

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

        assert!(advertise(&[pipe(&engine, &sessions)], &tx).await);
        let frame = rx.recv().await.expect("models 帧");
        let names: Vec<&str> = frame["models"]
            .as_array()
            .expect("数组")
            .iter()
            .map(|m| m["platform_model"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(
            names,
            vec![
                "qwen2.5:7b-instruct-q4_K_M",
                "hf.co/bartowski/UI-Venus-2-9B-GGUF:Q4_K_M"
            ],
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
        let sent: Value = serde_json::from_str(
            &fake
                .bodies("/api/chat")
                .into_iter()
                .next()
                .expect("引擎没收到请求"),
        )
        .expect("引擎收到的不是 JSON");
        assert_eq!(sent["model"], "qwen2.5:7b-instruct-q4_K_M");
        let end = frames
            .iter()
            .find(|f| f["t"] == T_RESP_END)
            .expect("没有 resp_end");
        assert_eq!(end["usage"]["total_tokens"], 6);
    }

    /// 截断必须说成截断。Ollama 非流式响应里的 `done_reason` 原样进客户端的 `finish_reason`，
    /// 也原样进账本（resp_end）——这里曾写死 `"stop"`，于是「max_tokens 太小、正文还没开口
    /// 就被掐断」在两边都长得像一次正常完成的服务：中心侧按 finish_reason 记账与评分，
    /// 那条 200 token 全花在思考上、正文为空的回答会被当成成功供应（qwen3 这类默认开思考的
    /// 模型最常踩）。
    #[tokio::test]
    async fn a_truncated_ollama_answer_says_length_not_stop() {
        let fake = FakeEngine::start(&[
            ("/api/tags", 200, r#"{"models":[{"name":"qwen3:4b"}]}"#),
            ("/api/ps", 200, r#"{"running":[]}"#),
            (
                "/api/chat",
                200,
                r#"{"model":"qwen3:4b","message":{"role":"assistant","content":"","thinking":"用户要求只回两个字母……"},
                   "done":true,"done_reason":"length","prompt_eval_count":17,"eval_count":200}"#,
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

        assert!(advertise(&[pipe(&engine, &sessions)], &tx).await);
        let _ = rx.recv().await.expect("models 帧");

        let body = serde_json::to_vec(&json!({
            "model": "qwen3:4b",
            "messages": [{"role": "user", "content": "只回两个字母：PONG"}],
            "max_tokens": 200
        }))
        .expect("json");
        sessions.start(
            tx.clone(),
            Frame {
                t: T_REQ.into(),
                sid: Some("sid-cut".into()),
                method: Some("POST".into()),
                // 消费端走的是 OpenAI 兼容路径（桩在这里把 Ollama 原生 JSON 改写成 chat.completion）；
                // 走 /api/chat 是原生语义，引擎说什么就转什么，改写路径上的撒谎在这儿看不见。
                path: Some("/v1/chat/completions".into()),
                b64: Some(B64.encode(&body)),
                ..Default::default()
            },
        );
        let frames = drain(&mut rx).await;
        let out = whole_body_of(&frames);
        assert_eq!(
            out["choices"][0]["finish_reason"], "length",
            "客户端看到的结束原因被改写了：{out}"
        );
        assert_eq!(
            out["choices"][0]["message"]["content"], "",
            "正文确实为空（预算全花在思考上）——正因为空，结束原因更不能撒谎"
        );
        assert_eq!(
            out["choices"][0]["message"]["reasoning_content"], "用户要求只回两个字母……",
            "思考正文不该被丢"
        );
        assert_eq!(out["usage"]["completion_tokens"], 200);

        let end = frames
            .iter()
            .find(|f| f["t"] == T_RESP_END)
            .expect("没有 resp_end");
        assert_eq!(
            end["finish_reason"], "length",
            "账本里的 finish_reason 还写着 stop：{end}"
        );
    }

    /// 退回路径也得站稳：引擎没给 `done_reason` 时按 stop 报，别凭空造一个 length 出来。
    #[tokio::test]
    async fn an_ollama_answer_without_done_reason_still_says_stop() {
        let fake = FakeEngine::start(&[
            ("/api/tags", 200, r#"{"models":[{"name":"qwen2.5:7b"}]}"#),
            ("/api/ps", 200, r#"{"running":[]}"#),
            (
                "/api/chat",
                200,
                r#"{"model":"qwen2.5:7b","message":{"role":"assistant","content":"PONG"},"done":true,"prompt_eval_count":4,"eval_count":3}"#,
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

        assert!(advertise(&[pipe(&engine, &sessions)], &tx).await);
        let _ = rx.recv().await.expect("models 帧");

        let body = serde_json::to_vec(&json!({
            "model": "qwen2.5:7b",
            "messages": [{"role": "user", "content": "ping"}]
        }))
        .expect("json");
        sessions.start(
            tx.clone(),
            Frame {
                t: T_REQ.into(),
                sid: Some("sid-nodone".into()),
                method: Some("POST".into()),
                path: Some("/v1/chat/completions".into()),
                b64: Some(B64.encode(&body)),
                ..Default::default()
            },
        );
        let frames = drain(&mut rx).await;
        let out = whole_body_of(&frames);
        assert_eq!(out["choices"][0]["finish_reason"], "stop");
        let end = frames
            .iter()
            .find(|f| f["t"] == T_RESP_END)
            .expect("没有 resp_end");
        assert_eq!(end["finish_reason"], "stop");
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

        assert!(advertise(&[pipe(&engine, &sessions)], &tx).await);
        let frame = rx.recv().await.expect("models 帧");
        let models = frame["models"].as_array().expect("数组");
        assert_eq!(models.len(), 1, "{frame}");
        assert_eq!(models[0]["platform_model"], "ui-venus");
        assert_eq!(
            models[0]["name"], "ui-venus",
            "上报帧里 name 也是对外规范名"
        );
        assert_eq!(
            models[0]["native_id"],
            "2fca38bb203d771d6dd2144c6924b8d94fe36ce53b48b0531a8a83a9081d0aad",
            "改过名：带引擎原串的确定性摘要，中心靠它接上旧登记名字上的供应选择"
        );
    }

    /// 需求 6 的调度层版本：**排空迁移期间必须先有 B 再关 A**。
    /// 桩只有 `sat_max_connections` 个槽位，A 排空时还占着一个（在途要跑完）；
    /// 如果不给迁移让出临时名额，B 只能等 A 关掉才建得起来 —— 那几秒消费端拿到的是失败。
    /// 宽限期到点时，「有没有在途」决定关不关；轮次上限决定能延几次。
    #[test]
    fn drain_grace_extends_only_while_requests_are_in_flight() {
        let now = Instant::now();
        let due = now; // 正好到点
        assert!(
            matches!(drain_step(now, due, 3, 0), DrainStep::Hold { round: 1 }),
            "还有 3 个在途就必须再等一轮，不能直接关"
        );
        // 延长到上限为止。
        assert!(matches!(
            drain_step(now, due, 1, 1),
            DrainStep::Hold { round: 2 }
        ));
        assert!(
            matches!(drain_step(now, due, 1, 2), DrainStep::Close),
            "延长到上限后必须关，否则一个卡死的请求就能把隧道永远占着"
        );
        // 没有在途就立刻关：B 已经建好了，A 多留一秒只是让中心误判它还在服务。
        assert!(matches!(drain_step(now, due, 0, 0), DrainStep::Close));
        // 还没到点：不许提前关，也不许白烧一轮。
        assert!(
            matches!(
                drain_step(now, now + std::time::Duration::from_secs(5), 2, 2),
                DrainStep::Hold { round: 2 }
            ),
            "宽限期没到就不该消耗轮次"
        );
    }

    /// 拨号目标（pin 给不给都要能构造：选路测试不关心 pin，钉扎测试关心）。
    fn tgt(id: &str, url: &str, pin: Option<&str>) -> satdir::DialTarget {
        satdir::DialTarget {
            sat_id: id.into(),
            url: url.into(),
            spki_sha256: pin.map(|p| p.into()),
        }
    }

    #[test]
    fn a_draining_tunnel_leaves_its_slot_for_the_replacement() {
        let targets: Vec<satdir::DialTarget> = vec![
            tgt("sat-a", "wss://127.0.0.1:1/satnet/tunnel", None),
            tgt("sat-b", "wss://127.0.0.1:2/satnet/tunnel", Some("22CSGP9x")),
        ];
        let now = Instant::now();
        let retry: HashMap<String, Instant> = HashMap::new();
        // A 还在（排空窗口里刻意不断开），want=1：不放宽就没有 B 的位置
        let mut live: HashMap<String, Instant> = HashMap::new();
        live.insert("sat-a".into(), now);
        assert!(
            tunnel_slots(&targets, &live, &retry, 1, 0, now).is_empty(),
            "满槽时不该再拨 —— 否则 sat_max_connections 就是个装饰"
        );
        let picked = tunnel_slots(&targets, &live, &retry, 1, 1, now);
        assert_eq!(picked.len(), 1, "迁移期必须补出一条：{picked:?}");
        assert_eq!(picked[0].sat_id, "sat-b");
    }

    /// 同一条规则的边界：临时名额只给「正在迁移」的那些，不能变成无限扇出。
    #[test]
    fn migration_headroom_does_not_become_a_dial_flood() {
        let targets: Vec<satdir::DialTarget> = (1..=6)
            .map(|i| {
                tgt(
                    &format!("sat-{i}"),
                    &format!("wss://127.0.0.1:{i}/satnet/tunnel"),
                    None,
                )
            })
            .collect();
        let now = Instant::now();
        let retry: HashMap<String, Instant> = HashMap::new();
        let mut live: HashMap<String, Instant> = HashMap::new();
        live.insert("sat-1".into(), now); // 正在排空的那条
        let picked = tunnel_slots(&targets, &live, &retry, 2, 1, now);
        assert_eq!(
            picked.len(),
            2,
            "want=2 + 迁移 1 = 上限 3，已占 1：{picked:?}"
        );
        // 已经在连的不会被重复拨
        assert!(!picked.iter().any(|t| t.sat_id == "sat-1"), "{picked:?}");

        // 没有迁移时，同一个集合只能拨到 want 条
        let plain = tunnel_slots(&targets, &live, &retry, 2, 0, now);
        assert_eq!(plain.len(), 1, "不迁移就该只补到 want：{plain:?}");
    }

    /// 反复连不上的候选要退避，不能把 supervisor 拖成忙等；
    /// 但退避不能挡住「目录刚换上来的一台」——那条路径靠的是下一轮 targets。
    #[test]
    fn a_backing_off_candidate_is_skipped_not_removed() {
        let targets: Vec<satdir::DialTarget> = vec![
            tgt("bad", "wss://127.0.0.1:1/satnet/tunnel", None),
            tgt("good", "wss://127.0.0.1:2/satnet/tunnel", Some("22CSGP9x")),
        ];
        let now = Instant::now();
        let live: HashMap<String, Instant> = HashMap::new();
        let mut retry: HashMap<String, Instant> = HashMap::new();
        retry.insert("bad".into(), now + std::time::Duration::from_secs(9));
        let picked = tunnel_slots(&targets, &live, &retry, 2, 0, now);
        assert_eq!(picked.len(), 1, "{picked:?}");
        assert_eq!(picked[0].sat_id, "good");

        // 退避到期后同一台又能被拨：不能把它永久拉黑
        let later = now + std::time::Duration::from_secs(10);
        let picked2 = tunnel_slots(&targets, &live, &retry, 2, 0, later);
        assert!(picked2.iter().any(|t| t.sat_id == "bad"), "{picked2:?}");
    }

    /// 退避递增但封顶：坏候选不能把重试间隔推到没人愿意等的长度。
    /// 卫星 TLS 失败时给运维的两条出路完全不同，报错必须分清：有 pin 时报的是"目录里的
    /// pin 旧了 / 这台机器不是目录里那台"，没 pin 时报的才是 CA 与链，并且要说明信任根
    /// 来自二进制而不是 ca_file。
    #[test]
    fn satellite_tls_failure_distinguishes_pinned_and_unpinned_dials() {
        let with = pin_help(Some("22CSGP9xCxlvCDXhxUsvpngLfDZrbDENAXZMn9X6jM8="));
        assert!(
            with.contains("SPKI pin") && with.contains("healthz"),
            "{with}"
        );
        assert!(with.contains("spki_sha256"), "{with}");
        assert!(
            !with.contains("内置卫星 CA sha256="),
            "有 pin 的分支不该去讲 CA：{with}"
        );
        let without = pin_help(None);
        assert!(without.contains("没有 pin"), "{without}");
        assert!(without.contains("链 + 主机名"), "{without}");
        assert!(
            without.contains("内置卫星 CA sha256="),
            "无 pin 时要说明信任根在二进制里：{without}"
        );
    }

    #[test]
    fn retry_backoff_grows_but_stays_bounded() {
        let mut retry: HashMap<String, Instant> = HashMap::new();
        let mut prev = 0;
        for round in 0..8 {
            let step = backoff_for(&mut retry, "sat-bad");
            assert!(step >= 2, "第 {round} 轮退避 {step}：太短就是在忙等");
            assert!(
                step <= 30,
                "第 {round} 轮退避 {step}：超过 30s 会错过目录换新的卫星"
            );
            assert!(step >= prev, "退避必须单调不减：{prev} -> {step}");
            prev = step;
        }
    }

    /// 两份卫星名单，够检验「卫星在列表里、中心在不在」这件事。
    fn dir_payload_with_two() -> satdir::DirPayload {
        satdir::DirPayload {
            iss: "center".into(),
            aud: "satnet-satellite-dir".into(),
            epoch: 7,
            issued_at: 100,
            expires_at: 200,
            policy_epoch: 1,
            satellites: vec![
                satdir::SatelliteEntry {
                    sat_id: "sat-a".into(),
                    endpoint: "https://127.0.0.1:19191".into(),
                    region: None,
                    trust_tier: "official".into(),
                    spki_sha256: None,
                    bearer_cert: None,
                    weight: 100,
                    routing_epoch: 1,
                },
                satdir::SatelliteEntry {
                    sat_id: "sat-b".into(),
                    endpoint: "wss://127.0.0.1:19192".into(),
                    region: None,
                    trust_tier: "official".into(),
                    spki_sha256: None,
                    bearer_cert: None,
                    weight: 50,
                    routing_epoch: 1,
                },
            ],
        }
    }

    /// 0.1.23：链路 A（桩直连中心）默认**不进拨号列表**。
    ///
    /// 为什么要有这条测试而不是只改一行：中心早就把 `direct_tunnel_disabled` 写在握手响应里，
    /// 但桩仍按 30s 一轮去撞 —— 每台关闭了直连的桩都刷一堵 503 墙，把「已接入哪颗卫星」
    /// 那行盖掉。现在默认压根不拨，只有自建中心/本机联调显式 `center_tunnel = "on"` 才拨。
    #[test]
    fn center_is_not_a_tunnel_target_by_default() {
        let c = "wss://x.ei.ac.cn/satnet/tunnel";
        assert!(
            dial_targets_for(false, c, None).is_empty(),
            "没有名单时也不许偷偷去拨中心"
        );
        // 有名单也一样：center_url 不再作为兜底挂在尾巴上
        let a = satdir::Accepted {
            payload: dir_payload_with_two(),
            source: "center",
            seen_at: 1,
        };
        let got = dial_targets_for(false, c, Some(&a));
        assert!(
            !got.iter().any(|t| t.sat_id == "center"),
            "名单之外不许再塞中心这一条：{:?}",
            got.iter().map(|t| &t.sat_id).collect::<Vec<_>>()
        );
        assert!(!got.is_empty(), "卫星本身还是要拨的");
    }

    /// 自建中心 / 本机联调：显式打开才恢复那条兜底，且打开后行为和 0.1.22 一致。
    #[test]
    fn an_explicit_center_tunnel_still_dials_the_center() {
        let c = "ws://127.0.0.1:3000/satnet/tunnel";
        let got = dial_targets_for(true, c, None);
        assert_eq!(got.len(), 1, "打开后 center_url 回到列表里");
        assert_eq!(got[0].sat_id, "center");
        let a = satdir::Accepted {
            payload: dir_payload_with_two(),
            source: "center",
            seen_at: 1,
        };
        let got = dial_targets_for(true, c, Some(&a));
        assert!(got.iter().any(|t| t.sat_id == "center"));
    }

    /// 中心拒绝接入时把「为什么 + 改哪行」写在响应体里。桩必须把那句话带到日志，
    /// 否则运维只看到 `503 Service Unavailable`，然后开始猜是不是证书或路径错了。
    #[test]
    fn a_rejected_handshake_carries_the_servers_explanation() {
        use tokio_tungstenite::tungstenite::http::Response;
        use tokio_tungstenite::tungstenite::Error as WsError;
        let resp = Response::builder()
            .status(503)
            .body(Some(
                b"direct tunnel is closed on this center (satnet.direct_tunnel_enabled=false); \
                  pair via a satellite in the center-signed directory"
                    .to_vec(),
            ))
            .unwrap();
        let msg = dial_error(WsError::Http(resp), "wss://x.ei.ac.cn/satnet/tunnel").to_string();
        assert!(msg.contains("503"), "{msg}");
        assert!(msg.contains("direct tunnel is closed"), "{msg}");
        assert!(msg.contains("satnet/tunnel"), "{msg}");
    }

    /// 对端不给 body 时不许编造：仍然报清状态码，但不假装知道原因。
    #[test]
    fn a_rejected_handshake_with_no_body_only_names_the_status() {
        use tokio_tungstenite::tungstenite::http::Response;
        use tokio_tungstenite::tungstenite::Error as WsError;
        let resp = Response::builder().status(403).body(None).unwrap();
        let msg = dial_error(WsError::Http(resp), "wss://x.ei.ac.cn/satnet/tunnel").to_string();
        assert!(msg.contains("403"), "{msg}");
        assert!(!msg.contains("服务端说"), "{msg}");
    }
}

/// 按配置造一路引擎（`auto` 会先探一次协议）。
///
/// 装机登记要在**拨隧道之前**就报出模型清单，那里造的引擎必须与运行期这一个是同一口径
/// （同一个 kind 判定、同一个 base 规范化、同一把 api_key）—— 两处各写一遍 match，
/// 迟早出现「登记时报的清单」与「运行期上报的清单」来自两个世界。
pub(crate) async fn engine_from_spec(e: &config::EngineSpec, disclosure: Disclosure) -> Engine {
    match e.kind.as_str() {
        "ollama" => Engine::Ollama(engine::ollama::Ollama {
            base: e.base.clone(),
            disclosure,
            api_key: e.api_key.clone(),
        }),
        "openai" => Engine::OpenAI(engine::openai::OpenAI {
            base: normalize_openai_base(&e.base),
            disclosure,
            api_key: e.api_key.clone(),
        }),
        _ => Engine::detect(&e.base, disclosure, &e.api_key).await,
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
pub(crate) fn naming(cfg: &Config, e: &config::EngineSpec) -> modelname::Policy {
    let allow = match (cfg.model_allow.as_slice(), e.model_allow.as_slice()) {
        ([], b) => b.to_vec(),
        (a, []) => a.to_vec(),
        (a, b) => a.iter().filter(|m| b.contains(m)).cloned().collect(),
    };
    let mut deny = cfg.model_deny.clone();
    deny.extend(e.model_deny.iter().cloned());
    modelname::Policy::new(allow, deny, cfg.model_alias.clone())
}

// ---- 中心签名目录：运行期视图 + 刷新循环（需求 2「卫星列表从中心取或本地缓存」）----

/// 只装**已经验签通过**的目录。`satdir::Accepted` 只能由 `satdir::accept` 产出，
/// 所以「这个槽里有东西」本身就等价于「签名/iss/aud/epoch/exp 全过过」。
#[derive(Default)]
struct DirSlot {
    cur: std::sync::RwLock<Option<satdir::Accepted>>,
    last_error: std::sync::Mutex<String>,
    /// 验签用的公钥环：**配置白名单 + TOFU 钉住的那把**。
    ///
    /// 放在槽里而不是当参数传来传去，是因为它会在运行期变（第一次连上中心时并入一把），
    /// 而读它的有三处：后台刷新、拨号前的自检、hello_ack 里并入新 key。
    /// 运行期只会**并入**，撤销一把永远靠改配置。
    trust: std::sync::RwLock<satdir::TrustKeys>,
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl DirSlot {
    /// 起跑时的信任环 = 配置里写的 + 上次钉下来的（`<dir_cache>.key.json`）。
    ///
    /// 这两份并起来而不是「配置覆盖了钉住的」：配置是人的显式意图（撤销/轮换都靠它），
    /// pin 是「本机已经认过谁」的事实。配置里出现同一 kid 时以配置为准（见 `with_pinned`）。
    fn new(cfg: &Config) -> Self {
        let base = match satdir::TrustKeys::parse_lenient(&cfg.dir_trust_keys) {
            Ok(k) => k,
            Err(e) => {
                // resolve 已经解过一次；走到这里只会是运行期把配置改坏了。
                // 报出来并按「只认钉住的那把」跑，比带着解不开的白名单「谁都连不上」好查。
                eprintln!("[stubd] 目录信任公钥不可用，本次只认已钉住的那把：{e}");
                satdir::TrustKeys::default()
            }
        };
        let pinned = satdir::read_pin(&cfg.dir_cache);
        let merged = base.with_pinned(pinned.as_ref());
        if merged.is_empty() {
            eprintln!(
                "[stubd] 目录：本机还没有任何可信的中心公钥（配置为空、也没有 pin）——\n  \
                 会先向中心 {}/satnet/directory/keys 取一次并 TOFU 钉住；拨通卫星后卫星也会\n  \
                 在 hello_ack 里公告同一把（两条通道给同一串字节才算数）。想跳过这一等就把\n  \
                 中心的 kid=base64url 公钥写进 dir_trust_keys；要彻底关掉目录就写 dir_cache = \"\"。",
                cfg.dir_center_base.trim_end_matches('/')
            );
        } else {
            eprintln!("[stubd] 目录验签公钥：{}", merged.kids().join(", "));
        }
        Self {
            cur: std::sync::RwLock::new(None),
            last_error: std::sync::Mutex::new(String::new()),
            trust: std::sync::RwLock::new(merged),
        }
    }

    fn keys(&self) -> satdir::TrustKeys {
        self.trust.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 对端（中心）在**已认证的隧道**上自报签名公钥时并入。返回「信任环是否因此变大」——
    /// 为真时必须立刻刷一次目录，否则这一轮还是一份名单都没有。
    fn adopt_center_key(&self, cache: &str, kid: &str, pubkey: &str, sha: &str) -> bool {
        let (outcome, msg) =
            satdir::adopt_center_key(cache, &self.keys(), kid, pubkey, sha, unix_now());
        match outcome {
            satdir::PinOutcome::Adopted => {
                eprintln!("[stubd] {msg}");
                match satdir::decode_pubkey(pubkey) {
                    Ok(raw) => {
                        let mut w = self.trust.write().unwrap_or_else(|e| e.into_inner());
                        // add 失败只可能是 kid 空/长度不对，而 adopt 已经校过：不静默，但也不崩
                        if let Err(e) = w.add(kid, &raw) {
                            eprintln!("[stubd] 目录公钥并入失败：{e}");
                            return false;
                        }
                    }
                    Err(e) => {
                        eprintln!("[stubd] {e}");
                        return false;
                    }
                }
                true
            }
            // 配置里已有 / 钉过的就是这把：什么都不做
            satdir::PinOutcome::Configured | satdir::PinOutcome::Already => false,
            // 这条不能压掉：它意味着「要么此后所有名单都验不过，要么有人在中间换 key」。
            // 运维会同时看见「拿不到名单」+ 这条冲突说明，处置办法写在消息里。
            satdir::PinOutcome::Conflict { .. } => {
                eprintln!("[stubd] 目录公钥冲突：\n  {msg}");
                false
            }
            satdir::PinOutcome::Nothing => {
                if !msg.is_empty() {
                    eprintln!("[stubd] 目录公钥公告未采信：{msg}");
                }
                false
            }
        }
    }

    fn snapshot(&self) -> Option<satdir::Accepted> {
        // 中毒（某个 panic 持有过写锁）不该让桩失去选路依据：把内容取回来继续判断。
        self.cur.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, a: satdir::Accepted) {
        let epoch = a.payload.epoch;
        let mut w = self.cur.write().unwrap_or_else(|e| e.into_inner());
        let prev = w.as_ref().map(|p| p.payload.epoch).unwrap_or(0);
        *w = Some(a);
        if prev != epoch {
            drop(w);
            eprintln!("[stubd] 目录更新：epoch {prev} → {epoch}");
        }
    }

    /// 当前内存里那份目录是否已经过期到不能用。**过期必须丢**：
    /// 中心早就可能把某台撤销了，拿一份过期名单继续交 link_secret 比不看名单更危险。
    fn expire_if_stale(&self, now: i64, grace: i64) -> bool {
        let stale = {
            let r = self.cur.read().unwrap_or_else(|e| e.into_inner());
            match r.as_ref() {
                None => false,
                Some(a) => now > a.payload.expires_at + grace,
            }
        };
        if stale {
            *self.cur.write().unwrap_or_else(|e| e.into_inner()) = None;
        }
        stale
    }

    fn epoch(&self) -> i64 {
        self.snapshot().map(|a| a.payload.epoch).unwrap_or(0)
    }

    /// 内存里那份名单的路由指纹：下一轮判断「同 epoch 是不是续期」要用它。
    fn fp(&self) -> Option<String> {
        self.snapshot().map(|a| satdir::routing_fp(&a.payload))
    }

    fn note_error(&self, e: &str) {
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = e.to_string();
    }

    fn last_error(&self) -> String {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// 一轮刷新：先问中心，中心不可达再退到本地缓存（缓存同样必须验签 + 过 epoch/exp）。
/// 失败时只可能**丢掉过期视图**，绝不会写入未验签的内容。
async fn dir_refresh_once(cfg: &Config, slot: &DirSlot) -> Result<satdir::Accepted, String> {
    let now = unix_now();
    // 信任环每轮现取：TOFU 钉住中心公钥之后（第一次连上中心的那一瞬间），
    // 下一轮就用得上它，无需等重启。
    let mut keys = slot.keys();
    // 一台「配置没写 + 本机没钉过」的新桩：中心 direct 已关，原本唯一的学 key 路径
    // （中心握手里的 hello_ack）不存在了；而拨卫星要先有一份验签通过的目录，验目录
    // 又需要这把 key —— 环闭死，新桩永远起不来。这里开一个口：向中心要公钥，
    // 走的是与取目录同一条 TLS，返回的只有公开材料。
    //
    // **只在本机一把可信 key 都没有时才走这条路**：已经有 pin 的情况下再接受
    // 「另一条通道送来的 key」，等于把「换 key」变成日常可发生的事。
    if keys.is_empty() {
        match satdir::fetch_keys(&cfg.dir_center_base, &cfg.link_secret).await {
            Ok(list) => {
                for k in list {
                    if slot.adopt_center_key(
                        &cfg.dir_cache,
                        &k.kid,
                        &k.pubkey_b64url,
                        &k.fingerprint_sha256,
                    ) {
                        break; // 钉住一把就够：下一轮验签立刻用得上
                    }
                }
            }
            Err(e) => {
                // 取不到不许静默：这是新桩起不来的第一现场，日志必须说清是哪一步。
                slot.note_error(&format!("引导取中心公钥失败：{e}"));
            }
        }
        keys = slot.keys();
    }
    let keys = &keys;
    // epoch 水位取「磁盘」与「内存」的较大者：文件被回滚（或者换了台机器 copy 缓存）
    // 都不该让桩重新接受一份旧目录。
    let disk = satdir::load_epoch(&cfg.dir_cache);
    // 内存里那份比磁盘上的新时，水位和指纹都以内存为准（缓存文件可能被回滚过）。
    let mem_newer = slot.epoch() > disk.accepted_epoch;
    let mut floor = satdir::DirState {
        accepted_epoch: disk.accepted_epoch.max(slot.epoch()),
        accepted_at: 1,
        fp: if mem_newer {
            slot.fp()
        } else {
            disk.fp.clone()
        },
    };
    // 老版本升级上来的桩：水位文件里没有指纹那一行。从本地缓存补一份，
    // 否则它永远接不进「同 epoch 的续期」，TTL 过完就没有名单可路由了。
    if floor.accepted_epoch > 0 && floor.fp.is_none() {
        floor.fp = satdir::cached_routing_fp(&cfg.dir_cache);
    }
    match satdir::fetch(&cfg.dir_center_base, &cfg.link_secret).await {
        Ok(raw) => match satdir::accept(
            &raw,
            keys,
            &cfg.dir_cache,
            now,
            cfg.dir_stale_grace_secs,
            floor,
            "center",
        ) {
            Ok(a) => {
                slot.note_error("");
                slot.set(a.clone());
                Ok(a)
            }
            // 拒 = 不写盘、不改视图：一份「解得开但签名不对」的东西落到缓存里，
            // 就成了下次启动时的攻击面。
            Err(e) => {
                let msg = format!("中心发来的目录被拒：{e}");
                slot.note_error(&msg);
                Err(msg)
            }
        },
        Err(e) => {
            // 中心不可达：退到缓存 —— 这就是需求 6「拿到列表后缓存并持续连接」那一半。
            let raw = match std::fs::read_to_string(&cfg.dir_cache) {
                Ok(s) => s,
                Err(_) => {
                    let msg = format!("取目录失败（{e}），也没有本地缓存：只按 center_url 连");
                    slot.note_error(&msg);
                    return Err(msg);
                }
            };
            match satdir::accept(
                &raw,
                keys,
                &cfg.dir_cache,
                now,
                cfg.dir_stale_grace_secs,
                floor,
                "cache",
            ) {
                Ok(a) => {
                    let msg = format!("中心不可达（{e}），改用缓存目录 epoch={}", a.payload.epoch);
                    slot.note_error(&msg);
                    slot.set(a.clone());
                    Err(msg)
                }
                Err(e2) => {
                    let msg = format!("取目录失败（{e}），本地缓存也不被接受（{e2}）");
                    slot.note_error(&msg);
                    Err(msg)
                }
            }
        }
    }
}

/// 后台刷新。`force` 用于「刚收到 drain，立刻要一份新名单」——不等下一个周期。
/// 信任环从 `slot` 里现取：TOFU 钉住中心公钥后，第一刷就可能用得上。
async fn dir_refresh_loop(
    cfg: Arc<Config>,
    slot: Arc<DirSlot>,
    mut force: mpsc::UnboundedReceiver<()>,
    consumer: Option<Arc<relay::Relay>>,
) {
    let period = std::time::Duration::from_secs(cfg.dir_refresh_secs.max(10));
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let before = slot.epoch();
        match dir_refresh_once(&cfg, &slot).await {
            Ok(a) => {
                // 只在**换了名单**时大声说一次（每 10s 刷一屏没人看）。
                // 这行必须存在：否则运维只能从「已接入 xx」猜桩到底是照中心签的
                // 名单拨号，还是退回 center_url 死连一台。
                if before != a.payload.epoch {
                    log_dir_view(&a);
                } else if a.source == "center" {
                    // 同 epoch = 中心把**同一份名单**重新签了一次（续期）。这行必须打：
                    // 之前这里静默，于是「epoch 只在卫星增减时 bump」这类问题在现场的
                    // 表现是「过一会儿没有可拨目标」，而日志里一个字都没有。
                    println!(
                        "[stubd] 目录续期：epoch {}（同一份名单重新签）可拨 {} 条，水位不变",
                        a.payload.epoch,
                        satdir::ranked(&a.payload).len()
                    );
                }
                // 消费中继换候选：目录是**全集**语义，这一版没出现的卫星就是已被撤销，
                // 中继那边也必须同时撤掉（留着旧候选 = 撤销链上最大的洞）。
                if let Some(r) = &consumer {
                    r.set_targets(relay_targets(&a));
                }
            }
            Err(e) => eprintln!("[stubd] 目录刷新：{e}"),
        }
        if slot.expire_if_stale(unix_now(), cfg.dir_stale_grace_secs) {
            eprintln!(
                "[stubd] 目录过期（宽限 {}s 已过）且没拿到新的：清掉选路依据，这一轮没有可拨端点",
                cfg.dir_stale_grace_secs
            );
            // 同一句话也要落到中继：拿一份过期名单去替用户花那张 apikey，比不消费更危险。
            if let Some(r) = &consumer {
                r.set_targets(Vec::new());
            }
        }
        tokio::select! {
            _ = tick.tick() => {}
            Some(()) = force.recv() => {}
        }
    }
}

/// 把「这份名单会变成哪些拨号目标」摊开打出来。拨号列表里只会出现 https/wss 端点，
/// 权重 <=0（中心让这台停止接新流量）的会被点名跳过 —— 少拨一台时必须能查出原因。
fn log_dir_view(a: &satdir::Accepted) {
    let urls: Vec<String> = satdir::ranked(&a.payload)
        .into_iter()
        .filter_map(|e| {
            satdir::tunnel_url(&e.endpoint)
                .map(|u| format!("{} {} (weight={})", e.sat_id, u, e.weight))
        })
        .collect();
    eprintln!(
        "[stubd] 目录 epoch={}（源 {}）可拨 {} 条：{}",
        a.payload.epoch,
        a.source,
        urls.len(),
        if urls.is_empty() {
            "（名单里没有可拨端点；桩不直连中心）".to_string()
        } else {
            urls.join(" | ")
        }
    );
    for (id, why) in satdir::skipped(&a.payload) {
        eprintln!("[stubd] 目录跳过 {id}：{why}");
    }
}

/// 同一份目录给消费中继的候选：`https://host:19191` 与 `wss://host:19191` 在这里归成同一个
/// host:port（卫星的 19191 是一个端口两套表面），pin 照带 —— 有 pin 就必须匹配，不降级。
fn relay_targets(a: &satdir::Accepted) -> Vec<relay::Target> {
    satdir::ranked(&a.payload)
        .into_iter()
        .filter_map(|e| relay::Target::from_endpoint(&e.sat_id, &e.endpoint, e.spki_sha256))
        .collect()
}

/// 一次拨号的**握手上限**：目录里的候选可能已换 IP、只开明文端口、或被中间设备静默
/// 丢包。没有这个上限，桩会卡在第一台（TCP 连上了但没人回握手），同一轮里后面的候选
/// 永远轮不到 —— 「按中心签的名单换节点」就退化成「死等一台」。
const DIAL_TIMEOUT_SECS: u64 = 10;

/// 连上了但对端不回 `hello_ack` 的上限：这台可能根本不认识我们（目录里的地址换过服务、
/// 或对端不是 satnet），不能把桩钉死在这里。
const HELLO_ACK_TIMEOUT_SECS: u64 = 20;

/// 这一轮要拨的地址：**只有目录里的卫星**（0.1.23 起默认如此）。
///
/// `center_url` 不再自动进拨号列表：公开中心没有推理由口（握手回 `direct_tunnel_disabled`），
/// 留着只会每轮换一次 503，把「已接入哪颗卫星」那行盖掉。它仍然负责登记（/satnet/enroll）、
/// 取名单（/satnet/directory）、取引导公钥（/satnet/directory/keys）—— 这三件都走 http(s)。
/// 自建中心 / 本机联调要恢复这条兜底：配置里写 `center_tunnel = "on"`。
fn dial_targets(cfg: &Config, slot: &DirSlot) -> Vec<satdir::DialTarget> {
    dial_targets_for(cfg.center_tunnel, &cfg.center_url, slot.snapshot().as_ref())
}

/// `dial_targets` 的纯函数内核（不必造一份 Config 就能测「默认不拨中心」这条新规矩）。
fn dial_targets_for(
    center_tunnel: bool,
    center_url: &str,
    snapshot: Option<&satdir::Accepted>,
) -> Vec<satdir::DialTarget> {
    match snapshot {
        Some(a) => a.dial_urls(if center_tunnel { center_url } else { "" }),
        None if center_tunnel => vec![satdir::DialTarget::center(center_url)],
        // 一份名单都没有 + 不拨中心 = 这一轮没处可去。空列表不是错误：目录刷新一轮
        // （默认 10s）就可能有了，比闷头拨一台已知关着的端口诚实。
        None => Vec::new(),
    }
}

/// 拨一条隧道。TLS **自己握**（`tokio-rustls` + `httpclient::tls_config()`），
/// 不交给 tokio-tungstenite 的默认 connector：那份只认 webpki 内置根，自建 CA
/// （长期证书路线，需求 8）就连不上，而 0.24 里自定义 connector 还不是公开 API。
///
/// 这里没有任何「跳过校验」的口子：验链 + 验主机名（SNI），失败就把 rustls 的原因
/// 原样抛出去（`tls_help` 只加解释，不放宽任何一步）。`ws://` 只可能来自配置里的
/// `center_url`（本机/内网调试），目录里下发的明文端点在 `satdir` 那侧就被拒了。
/// 卫星 TLS 失败时的处置说明（按这次有没有 pin 分两种）。
///
/// 分成两种是因为这两类故障的出路完全不同：有 pin 时报错多半是**目录里的 pin 旧了**
/// 或**这台机器不是目录里那台**；没 pin 时报错才是 CA/叶子本身的问题，并且要提醒运维
/// "现在只有链验证这一层"。
fn pin_help(pin: Option<&str>) -> String {
    match pin {
        Some(p) => format!(
            "这条按中心目录给的 SPKI pin 钉扎（pin={}…）。报 \"SPKI pin 不符\" 时不要动证书
  \
             猜着试：先在卫星上 `curl -fsS https://<卫星>/healthz` 看 tls.leaf_pin，
  \
             与目录里的 spki_sha256 对不上就让中心重签目录（satdirctl）；对得上而仍失败，
  \
             说明 19191 上这台机器不是目录里那台。桩不会为连上而放宽 pin。",
            &p[..p.len().min(12)]
        ),
        None => format!(
            "这次没有 pin（目录条目没填 spki_sha256，或走的是配置里的 center_url）：
  \
             只有链 + 主机名验证这一层。生产应让目录带上 pin，桩才有第二道防线。
  \
             内置卫星 CA sha256={}（信任根烧在二进制里，不是 ca_file 配的）。",
            {
                let fp = httpclient::embedded_ca_fingerprint();
                if fp.is_empty() {
                    "<读不出来>".into()
                } else {
                    fp
                }
            }
        ),
    }
}

async fn ws_dial(
    url: &str,
    req: tokio_tungstenite::tungstenite::http::Request<()>,
    pin: Option<&str>,
) -> Result<(
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    tokio_tungstenite::tungstenite::handshake::client::Response,
)> {
    use tokio_tungstenite::MaybeTlsStream;
    let parsed = url::Url::parse(url).map_err(|e| anyhow!("bad tunnel url {url}: {e}"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("隧道 url 没有主机名: {url}"))?;
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if parsed.scheme() == "wss" { 443 } else { 80 });
    let stream = match parsed.scheme() {
        "wss" => {
            let tcp = tokio::net::TcpStream::connect((host, port))
                .await
                .map_err(|e| anyhow!("连 {host}:{port} 失败: {e}"))?;
            // 主机名不合法（例如裸 IP 想走 SNI）时直接失败：那是证书该带 IP SAN 的
            // 问题，不是「跳过主机名校验」的理由。
            let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|_| {
                anyhow!(
                    "隧道主机名 `{host}` 不能做 SNI：\
                     对端证书要用 IP 访问就得带 IP SAN（见 scripts/gen-satellite-cert.sh）"
                )
            })?;
            // pin 装不出来就判这次拨号失败：绝不退回"不钉扎也能连"，那样 pin 就成了建议。
            let tls_cfg = match pin {
                None => httpclient::tls_config(),
                Some(p) => httpclient::tls_config_pinned(p)
                    .map_err(|e| anyhow!("卫星 {host} 配了 SPKI pin 但钉扎配置建不起来：{e}"))?,
            };
            let tls = tokio_rustls::TlsConnector::from(tls_cfg)
                .connect(name, tcp)
                .await
                .map_err(|e| {
                    anyhow!(
                        "与 {host}:{port} 建立 TLS 失败：{e}\n  {}\n  {}",
                        httpclient::tls_help(&e),
                        pin_help(pin)
                    )
                })?;
            MaybeTlsStream::Rustls(tls)
        }
        "ws" => {
            let tcp = tokio::net::TcpStream::connect((host, port))
                .await
                .map_err(|e| anyhow!("连 {host}:{port} 失败: {e}"))?;
            MaybeTlsStream::Plain(tcp)
        }
        other => {
            return Err(anyhow!(
                "隧道 scheme `{other}` 不支持：只拨 ws/wss\
                 （目录里的明文端点在验签那步就该被拒）"
            ))
        }
    };
    // 读限写明白，别靠默认值。默认是「单帧 16 MiB / 整条消息 64 MiB」，而 32 MiB 的请求体
    // 在隧道里是**一帧 base64**（≈44 MiB，请求体不分片）：卫星（tungstenite）写侧会自动按
    // 16 MiB 切片，中心（gorilla）不切片、整条帧甩过来。所以帧上限给到 48 MiB（两种来源都
    // 装得下），消息上限点明就是 64 MiB —— 体超过约 48 MiB 就不是调数字能解决的了，
    // 得给请求体也做分片。
    let ws_cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
        max_message_size: Some(64 << 20),
        max_frame_size: Some(48 << 20),
        ..Default::default()
    };
    tokio_tungstenite::client_async_with_config(req, stream, Some(ws_cfg))
        .await
        .map_err(|e| dial_error(e, url))
}

/// 握手被拒时，把对端**写在响应体里的解释**一起报出来。
///
/// 中心和卫星拒绝接入时，「为什么 + 下一步做什么」放在 body 里（401/403/503 都是），
/// 状态码本身不说明任何事。只打状态码的日志会把人送去翻文档，看到 body 就知道改哪行配置。
/// 0.1.15 起因：中心把 direct 隧道关成 503，桩只报 `503 Service Unavailable`，
/// 运维对着日志猜了半天。
fn dial_error(e: tokio_tungstenite::tungstenite::Error, url: &str) -> anyhow::Error {
    use tokio_tungstenite::tungstenite::Error as WsError;
    if let WsError::Http(resp) = &e {
        let body = String::from_utf8_lossy(resp.body().as_deref().unwrap_or(&[]));
        let body: String = body.trim().chars().take(500).collect();
        if !body.is_empty() {
            return anyhow::anyhow!(
                "与隧道 {url} 完成 WS 握手失败: {} — 服务端说：{body}",
                resp.status()
            );
        }
    }
    anyhow::anyhow!("与隧道 {url} 完成 WS 握手失败: {e}")
}

/// 打一份已验签目录的选路视图。卫星地址不是秘密（它就是给别人连的），
/// 但 link_secret 一个字都不出现在这里。
/// 自检展示用的「中心是否算一条隧道」——与 `dial_targets` 同一个判断，别两处各写一遍。
fn dial_center_for_display(cfg: &Config) -> &str {
    if cfg.center_tunnel {
        cfg.center_url.as_str()
    } else {
        ""
    }
}

fn print_accepted(a: &satdir::Accepted, center_fallback: &str) {
    println!(
        "目录（来源={}）：epoch={} policy_epoch={} issued_at={} expires_at={} entries={}",
        a.source,
        a.payload.epoch,
        a.payload.policy_epoch,
        a.payload.issued_at,
        a.payload.expires_at,
        a.payload.satellites.len()
    );
    for t in a.dial_urls(center_fallback) {
        let pin = match t.spki_sha256.as_deref() {
            Some(p) => &p[..p.len().min(12)],
            None => "-",
        };
        println!("  dial {} {} pin={}", t.sat_id, t.url, pin);
    }
    for (id, why) in satdir::skipped(&a.payload) {
        println!("  skip {id}: {why}");
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // TLS 后端必须在任何 wss 连接之前定下来：没有 provider 时 rustls 是 panic 而不是报错，
    // systemd 只会看到进程反复重启（见 tls.rs 里 0.1.0 的现场）。
    tls::install_crypto_provider();

    let cli = Cli::parse();
    let mut cfg = Config::resolve(&cli)?;
    let (cfg_dir, state_dir, dirs_src, dirs_fallback) = config::base_dirs();

    // 需求 8（长期证书 / 自建 CA 路线）：把私有 CA 根**追加**进进程级信任集。
    // 必须在任何 TLS 之前注册：httpclient 的 ClientConfig 是 OnceLock，谁先用谁定死，
    // 之后再 register 就来不及了（那种「时好时坏」最难查）。
    // 注意这里只加根：链校验、主机名校验照旧，没有任何「跳过校验」的口子。
    // 内置卫星 CA 是编译进二进制的信任根（选项 A）：provider 不需要配 ca_file。
    // 指纹必须打印 —— 同一版本号可能带着不同的信任根，出问题时这是唯一的分辨手段。
    eprintln!(
        "[stubd] 内置卫星 CA sha256={}（换这张 CA = 发版事件：已装的桩必须重装）",
        {
            let fp = httpclient::embedded_ca_fingerprint();
            if fp.is_empty() {
                "读不出来（assets/satnet-ca.crt 有问题）".to_string()
            } else {
                fp
            }
        }
    );
    httpclient::trust_root_count();
    if let Some(p) = &cfg.ca_file {
        httpclient::register_extra_ca(&p.display().to_string());
        eprintln!(
            "[stubd] 已追加信任根 {}（当前可信根共 {} 个，webpki 根仍在；\
             卫星/中心/引擎的证书仍按链 + 主机名严格校验）",
            p.display(),
            httpclient::trust_root_count()
        );
    }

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
            if cfg.account.is_empty() {
                "<未配置>"
            } else {
                &cfg.account
            },
            cfg.account_source
        );
        // 桩不再保存节点身份：身份 = link_secret + account，编号由中心给。
        println!(
            "node_id={} ({})",
            if cfg.node_id.is_empty() {
                "<由中心编号>"
            } else {
                &cfg.node_id
            },
            if cfg.node_id.is_empty() {
                "默认：桩不带 id，中心编号"
            } else {
                "兼容 override"
            }
        );
        println!(
            "center={} engine={} base={}",
            cfg.center_url, cfg.engine, cfg.engine_base
        );
        // 信任根必须出现在自检里：内置 CA 是哪一份、有没有再追加 ca_file、合计几条。
        println!(
            "built_in_ca_sha256={} built_in_ca_roots={} ca_file={} trust_roots={}",
            {
                let fp = httpclient::embedded_ca_fingerprint();
                if fp.is_empty() {
                    "<读不出来>".to_string()
                } else {
                    fp
                }
            },
            httpclient::embedded_ca_count(),
            cfg.ca_file
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<未配>".into()),
            httpclient::trust_root_count()
        );
        // 目录这条路是不是真配上了：--print-paths 是安装/升级自检的一等入口，
        // 「配了公钥但没配缓存」这类事要在这一行看出来，而不是等运行时日志。
        println!(
            "dir_enabled={} dir_center_base={} dir_cache={} dir_refresh_secs={} dir_stale_grace_secs={}",
            cfg.dir_enabled,
            cfg.dir_center_base,
            cfg.dir_cache,
            cfg.dir_refresh_secs,
            cfg.dir_stale_grace_secs
        );
        // 本机直连入口（需求 1/9）：端口/证书/令牌状态要在自检里一眼看到。
        // 令牌**只报状态不报值** —— 这个输出会被贴进工单。
        println!(
            "local_enabled={} local_listen={} local_cert={} local_key={} local_token={} local_warn_days={}",
            cfg.local_enabled,
            cfg.local_listen,
            cfg.local_cert,
            cfg.local_key,
            if cfg.local_token.is_empty() { "unset" } else { "set" },
            cfg.local_warn_days
        );
        // 隧道数与追加信任根（需求 2/8）：自建 CA 没配上了还是配错了，这里就该看见。
        println!(
            "sat_max_connections={} ca_file={}",
            cfg.sat_max_connections,
            cfg.ca_file
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(
                    || "<未配（逃生口）：默认信任根 = webpki 公共根 + 内置卫星 CA>".to_string()
                )
        );
        // 密钥只报「设了没 / 多长 / 从哪来」，值本身不进这行 —— 这个输出会被贴进工单。
        println!(
            "api_key={} (source={})",
            config::mask_secret(&cfg.api_key),
            cfg.api_key_source
        );
        // 消费中继是不是真配上了：这里只报开关、凭据变量名、以及那个变量**有没有值**。
        // 明文 key 永远不出现在自检输出里 —— --print-paths 会被贴进工单和聊天记录。
        println!(
            "relay={} relay_token_env={} relay_token={} relay_fallback={} relay_timeout_ms={}",
            cfg.relay,
            cfg.relay_token_env,
            if cfg.relay_token.is_empty() {
                "<未读到值>"
            } else {
                "已读到（值不外泄）"
            },
            if cfg.relay_fallback_engine {
                "auto"
            } else {
                "off"
            },
            cfg.relay_timeout_ms
        );
        return Ok(());
    }
    if cli.print_channels {
        // 离线摊开引擎列表：连不上中心时第一步要排的就是配置。这个开关不碰网络、不起引擎，
        // 配置完全起不来（没有可用引擎）时也能跑 —— 那正是需要它的时候。
        println!("{}", version::version_string());
        println!("config_loaded={}", cfg.config_path);
        println!("channels={}", cfg.channels.len());
        // **一台桩一份身份**：link_secret 认的是这台机器/这条隧道，不是渠道。
        // 多写一段不会多一个身份，只是这条身份下多一条渠道（渠道靠请求帧上的标签对上号）。
        println!(
            "identity=stub({} 路渠道, {} 枚 link_secret)",
            cfg.channels.len(),
            1
        );
        println!(
            "channels_form={}",
            "所有引擎均作为渠道，按请求帧上的 channel 选择引擎"
        );
        for ch in &cfg.channels {
            // 一行一条渠道：只报身份的**来源与落点**，永不报值（这份输出会被贴进工单）
            println!("  {}", ch.describe());
            println!("      ledger={}", cfg.ledger_path_for(ch));
            let e = &ch.engine;
            if !e.model_allow.is_empty() || !e.model_deny.is_empty() {
                println!("      allow={:?} deny={:?}", e.model_allow, e.model_deny);
            }
            if !e.model_alias.is_empty() {
                println!("      alias={:?}", e.model_alias);
            }
        }
        // 节点级一层只收窄目录，引擎级各有一份，两层的交集在 session.rs 里算：这里把两份都摊开。
        println!(
            "node_allow={:?} node_deny={:?}",
            cfg.model_allow, cfg.model_deny
        );
        println!("merged_alias={:?}", cfg.model_alias);
        if cfg.channels.len() > 1 {
            eprintln!(
                "[stubd] 提示：这一版只有主渠道（{}）接进隧道；其余各路已分到身份但**不注册也不接**\n  \
                 （在线却接不上会让中心把它挂进候选池挨 429）。按模型分派是下一版的事。",
                cfg.channels[0].id
            );
        }
        return Ok(());
    }
    if cli.print_dir {
        // 离线诊断：目录这条路走不走得通，第一次跑就该看得见 —— 而不是等「卫星名单一条都拿不到」
        // 时去猜是 kid 写错、中心密钥换了没同步、还是中心根本没开目录签名。
        println!("{}", version::version_string());
        println!("config_loaded={}", cfg.config_path);
        println!(
            "center={} dir_center_base={}",
            cfg.center_url, cfg.dir_center_base
        );
        println!(
            "dir_enabled={} dir_cache={} dir_stale_grace_secs={} dir_refresh_secs={}",
            cfg.dir_enabled, cfg.dir_cache, cfg.dir_stale_grace_secs, cfg.dir_refresh_secs
        );
        if !cfg.dir_enabled {
            println!("（dir_cache=\"\"：桩不看任何名单，只连 center_url）");
            return Ok(());
        }
        // 自检用的是**运行期同一份信任环**：配置 + 已钉住的中心公钥。
        // 只报配置里那几把的话，「配置为空但已经钉过 key、目录正常在用」这种健康状态
        // 会被读成「没配 key = 目录没启用」，白查一轮。
        let cfg_keys = satdir::TrustKeys::parse_lenient(&cfg.dir_trust_keys)?;
        let pin = satdir::read_pin(&cfg.dir_cache);
        let keys = cfg_keys.with_pinned(pin.as_ref());
        println!("dir_trust_kids={:?}", keys.kids());
        match &pin {
            Some(p) => println!(
                "dir_center_key=pin kid={} sha256={} adopted_at={} ({})",
                p.kid,
                p.sha256,
                p.adopted_at,
                satdir::pin_path(&cfg.dir_cache)
            ),
            None => {
                println!("dir_center_key=未钉住（连上中心后按 hello_ack 自报的公钥 TOFU 钉住）")
            }
        }
        let floor = satdir::load_epoch(&cfg.dir_cache);
        println!(
            "dir_epoch_floor={} (水位文件 {})",
            floor.accepted_epoch,
            format!("{}.epoch", cfg.dir_cache)
        );
        let now = unix_now();
        match satdir::fetch(&cfg.dir_center_base, &cfg.link_secret).await {
            Ok(raw) => {
                match satdir::accept(
                    &raw,
                    &keys,
                    &cfg.dir_cache,
                    now,
                    cfg.dir_stale_grace_secs,
                    floor,
                    "center",
                ) {
                    Ok(a) => print_accepted(&a, dial_center_for_display(&cfg)),
                    // 「中心 200 + 我这侧拒收」是最难查的一种，必须原样说出理由。
                    Err(e) => println!("中心发来的目录**不被接受**：{e}"),
                }
            }
            Err(e) => println!("取不到目录：{e}"),
        }
        match satdir::load_cache(&cfg.dir_cache) {
            Ok(Some(signed)) => {
                // 这里刻意用 epoch 地板 0：诊断要回答的是「这份缓存本身还有效吗」，
                // 不是「比我现在内存里那份新吗」。
                let st = satdir::DirState::default();
                match satdir::verify_dir(&signed, &keys, now, cfg.dir_stale_grace_secs, st) {
                    Ok((p, _)) => {
                        println!(
                            "缓存目录可用：epoch={} entries={} expires_at={}",
                            p.epoch,
                            p.satellites.len(),
                            p.expires_at
                        );
                        // 缓存视图也要把拨号目标列出来：中心不可达时桩就是照这份拨的，
                        // 运维查「为什么连到了这台/为什么没连那台」要看的是这里。
                        print_accepted(
                            &satdir::Accepted {
                                payload: p,
                                source: "cache",
                                seen_at: now,
                            },
                            dial_center_for_display(&cfg),
                        );
                    }
                    Err(e) => println!("缓存目录不可用：{e}"),
                }
            }
            Ok(None) => println!("缓存目录：还没有（{} 不存在）", cfg.dir_cache),
            Err(e) => println!("缓存目录读不出来：{e}"),
        }
        return Ok(());
    }
    // ---- 渠道运行期（[[channels]] 的每一路 = 一条引擎链路 + 一份命名策略 + 一个标签）----
    // 超时、并发、披露值按「这一路」取：没写的那一路已在配置层继承过节点级标量。
    // 至少有一路是 resolve 保证的（一个能用的 base 都没有就直接报错）。
    let chans: Arc<Vec<ChanRuntime>> = Arc::new(build_chan_runtimes(&cfg).await);
    // 模型名字规范化只有一份实现（modelname）。接进来的四处：周期性 models 上报、
    // 隧道里的 GET /v1/models 与 /api/tags、--self-check、本机直连口。少接一处就会出现
    // 「中心登记的名字」和「消费者实际能请求的名字」不一致 —— 每一路各有一份 Policy，
    // 因为 allow/deny/alias 是按路写的。
    // 引擎密钥：只用于「桩 → 引擎」这一跳（httpclient 里拼 Authorization）。
    // 探测也带上：引擎开了 --api-key 时，不带密钥的 /api/tags 返回 401，
    // auto 就会把 Ollama 误判成 OpenAI 引擎，中心侧渠道类型跟着配错。
    // 逐路检查：多路里最常出的事是一路本机（明文无所谓）一路第三方（明文=送 key）。
    for e in cfg.channels.iter().map(|c| &c.engine) {
        if should_warn_plaintext_key(&e.api_key, &e.base) {
            // 只有「密钥 + 明文 http + 非本机」这三件凑齐才警告：https 出站有 TLS 罩着
            // （见 httpclient.rs），再警告就是误报，接第三方 API 的人会一直被冤。
            eprintln!(
                "[stubd] 警告：渠道 {} 配了 api-key，但地址 {} 既不在 loopback 也不是 https —— 桩到引擎这一段是明文 http，密钥会在网络上明文出现。要么把地址写成 https://，要么在引擎那台机器上放一个反代由它做 TLS。",
                e.id, e.base
            );
        }
    }
    if chans.len() > 1 {
        eprintln!(
            "[stubd] 渠道：{} 路接进每一条隧道（{}）。一条卫星连接上按请求帧里的 channel 分派；\n  \
             中心看到的是一台机器（一条节点档案）挂 {} 条渠道，名额与连接条数都不按渠道翻倍。",
            chans.len(),
            chans.iter().map(|c| c.label.clone().unwrap_or_else(|| "-".into())).collect::<Vec<_>>().join(" / "),
            chans.len()
        );
    }
    // 引擎与渠道类型必须一致：Ollama 引擎 → 中心用内置 Ollama 类型（原生 /api/chat），
    // 只有真的会讲 OpenAI 语义的引擎才配 OpenAI 类型。
    println!(
        "[stubd] setup_key={} node_id={} engine={} base={} api_key={} center={} group={} weight={} priority={} cold_start_ms={} sla_ttft_ms={}",
        // 只报「有没有读到、从哪读到」，值本身不进这行 —— 这个输出会被贴进工单。
        if cfg.setup_key.is_empty() {
            "unset".to_string()
        } else {
            format!("set(source={})", cfg.setup_key_source)
        },
        cfg.node_id,
        chans[0].engine.name(),
        cfg.engine_base,
        config::mask_secret(&cfg.api_key),
        cfg.center_url,
        cfg.group,
        cfg.weight,
        cfg.priority,
        if cfg.cold_start_ms > 0 { cfg.cold_start_ms } else { DEFAULT_COLD_START_MS },
        cfg.sla_ttft_ms
    );
    // 归属由中心按 setup-key（用户的 web API key）定，桩这边不再要求 account。
    // 老配置里还留着 account 的会在读配置时看到一条废弃提示（config.rs），这里不再重复唠叨。
    //
    // 装机登记：桩这辈子第一次联系中心走的是 HTTP（POST /satnet/enroll），不是隧道 ——
    // 中心对没有档案的 link_secret 是拒拨的（direct 关着时连 Upgrade 都不做），
    // 而卫星名单又要先有档案才取得到，所以必须先把档案落到中心。
    // 装了 setup_key 就顺手登记一次（成功即焚），省掉「先 --enroll 再启动」这一步。
    if cli.enroll {
        enroll::enroll(&mut cfg).await?;
        return Ok(());
    }
    if !cfg.setup_key.is_empty() {
        if enroll::already_enrolled(&cfg) {
            // 档案早就落成了（状态目录里有 enroll.ok），配置里这行 setup_key 就只是上一版
            // 安装器留下的尾巴：别再拿它打中心，当场烧掉。
            enroll::drop_leftover_setup_key(&mut cfg);
        } else {
            // 登记失败就直接让启动失败：档案没落成而继续跑，现象会是「桩一直在重连、
            // 名单里始终没有本机」——那种状态最难排查。中心此刻已给了明确 reason。
            // 登记成功后这一行就被删掉了，之后每次启动都不会再走这条路（只有一次副作用）。
            enroll::ensure_enrolled(&mut cfg).await?;
        }
    }
    // 没有 setup_key 是常态（安装器只在装机那一次拿它换档案，不写进配置）：这时不试登记，
    // 直接拨隧道。中心不认这枚 link_secret 时会走 identity_rejected_hint 那条路，话里已经
    // 写清「带 --setup-key 重跑一次」。
    if !cfg.node_id.is_empty() {
        eprintln!(
            "[stubd] 提示：显式 node_id={} 只在对接不认识 setup-key 的老中心时才需要；正常留空，由中心编号。",
            cfg.node_id
        );
    }

    if cli.self_check {
        // 自检先把解析出的各路渠道摊开再探：多路配置最常见的疑问是「这一路到底配没配上、
        // 名单里有没有它」，只看主渠道那一路的探活结果答不了。
        println!(
            "[stubd] 配置里的渠道：{} 路（一段 = 一路引擎；身份仍是顶层那一枚 link_secret）",
            cfg.channels.len()
        );
        for ch in &cfg.channels {
            println!("  {}", ch.describe());
            println!("      ledger={}", cfg.ledger_path_for(ch));
            if !ch.engine.model_allow.is_empty() || !ch.engine.model_deny.is_empty() {
                println!(
                    "      allow={:?} deny={:?}",
                    ch.engine.model_allow, ch.engine.model_deny
                );
            }
        }
        // 逐路探活：每条渠道分别报告结果。
        for ch in &cfg.channels {
            let eng = engine_from_spec(
                &ch.engine,
                Disclosure {
                    cold_start_ms: ch.engine.cold_start_ms,
                    sla_ttft_ms: ch.engine.sla_ttft_ms,
                },
            )
            .await;
            // 局部变量 `naming` 已经把这个名字占住了（主渠道那份 Policy），这里显式指函数
            let pol = crate::naming(&cfg, &ch.engine);
            match eng.models().await {
                Ok(raw) => {
                    let engine_len = raw.len();
                    let (ms, notes) = pol.publish(raw);
                    for n in notes {
                        println!("[stubd] 模型命名（渠道 {}）：{n}", ch.id);
                    }
                    println!(
                        "[stubd] 渠道 {} 引擎可用：引擎列出 {engine_len} 个条目，上报 {} 个（名字已规范化，与线上上报同一份逻辑）：",
                        ch.id,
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
                }
                Err(e) => {
                    eprintln!(
                        "[stubd] 警告：渠道 {} 引擎不可用：{e} —— 这一路已接进隧道，但列不出模型，\n  \
                         中心会把这一路的清单留空（不影响其它路）；按配错处理（地址/密钥/引擎没起）。",
                        ch.id
                    );
                }
            }
        }
        return Ok(());
    }

    // ---- 消费侧中继（桩 → 卫星 /v1/*，出示中心记录的 apikey）----
    // 配错了就**当场停**：这是显式打开的功能，静默退回「只有本机引擎」会让调用方以为
    // 平台通了，而实际上没有任何一单走到卫星、也没有一分钱走到 provider。
    let consumer = match relay::Relay::from_config(&cfg) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[stubd] 消费中继配置不成：{e}");
            return Err(anyhow::anyhow!("消费中继配置不成（见上面那段处置）"));
        }
    };

    // ---- 中心签名目录：后台刷新 ----
    // 信任环 = 配置 + pin（DirSlot::new 里合并）。起不来不影响启动：那时选路列表
    // 只有 center_url，桩照旧连中心建档，只是不会自己换卫星。
    let dir_slot = Arc::new(DirSlot::new(&cfg));
    let (dir_force_tx, dir_force_rx) = mpsc::unbounded_channel::<()>();
    if cfg.dir_enabled {
        let cfg2 = Arc::new(cfg.clone());
        let slot2 = dir_slot.clone();
        let consumer_for_dir = consumer.clone();
        tokio::spawn(async move {
            dir_refresh_loop(cfg2, slot2, dir_force_rx, consumer_for_dir).await;
        });
        eprintln!(
            "[stubd] 目录：中心={} 缓存={} 刷新={}s 过期宽限={}s（只按验签通过的名单连节点）",
            cfg.dir_center_base, cfg.dir_cache, cfg.dir_refresh_secs, cfg.dir_stale_grace_secs
        );
    } else {
        eprintln!(
            "[stubd] 目录：未启用（dir_cache=\"\"）：桩没有可拨的隧道端点（0.1.23 起不直连中心）。\n  \
             要这台机器被拨到，要么开目录（默认就是开的），要么自己把卫星地址写进 center_url 并 center_tunnel = \"on\"。"
        );
    }

    // ---- 引擎级并发闸（需求 1 与需求 2 的交界处）----
    // 一路真实引擎一个池：**本机直连口 + 每一条卫星隧道**都从同一个池领名额。
    // 每台隧道自己有一份 Sessions（各自的 sid→task 取消表），但名额是同一份。
    let pool = Pool::default();

    // ---- 本机直连入口（需求 1）：https://127.0.0.1:19191 ----
    // 起不来的处理：报错但**不拖垮供给**——卫星隧道是本节点的主业，本机入口是它
    // 自己机器上的便利与兜底。原因（端口被占/证书过期/密钥不匹配）会原样打出来。
    let local = localapi::start(
        Arc::new(cfg.clone()),
        chans.clone(),
        pool.clone(),
        consumer.clone(),
    )
    .await;
    if let Err(e) = local {
        eprintln!(
            "[stubd] 本机直连入口起不来：{e}\n  \
             （卫星隧道照常：这一条只影响本机应用直连与「全部卫星不可用」时的兜底）"
        );
    }

    // ---- 多卫星并存 + 排空迁移（需求 2 / 6 / 8）----
    // 一次最多连 `sat_max_connections` 条隧道，全部按**中心签名目录**选：
    // 桩侧没有任何硬编码卫星地址，目录里没这台就拨不到这台。
    //
    // 为什么要同时连多条：需求 6 的排空要「先把 B 建起来再关 A」。单连接的桩只能
    // 先断 A 再找 B，中间那几秒这台机器在网络上不存在，消费端拿到的是失败。
    let want = cfg.sat_max_connections;
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<TunnelEnd>();
    let (drain_tx, mut drain_rx) = mpsc::unbounded_channel::<String>();
    // ---- 自更新（2027-01-01 spec）：帧由隧道读循环塞进来，活儿在这条任务里跑 ----
    // 为什么单独一条任务：一次 update 是「核销 → 下载十几 MB → 跑安装器 → 安排重启」，
    // 几十秒量级；在读循环里做会把 ping/cancel/后续请求全堵住，卫星那边只会看到超时。
    let (upd_tx, upd_rx) = mpsc::unbounded_channel::<update::Msg>();
    if cfg.link_secret.trim().is_empty() {
        eprintln!("[stubd] 没有 link_secret：自更新无法向中心证明身份，这条隧道不会接受 update 帧");
    }
    // **这台实际在跑的那条可执行文件**：升级时要换回这一条，不是安装器的标准落点。
    // 机器上可能有别的方式按原路径把桩拉起来（run.sh、容器 CMD、看门狗、cron），
    // 换了位置 = 那些方式第二天拉起的还是旧文件。拿不到就留空，让安装器退回标准落点
    // 并在回话里说明「路径可能变」。
    let upd_exe = update::running_exe();
    if upd_exe.is_none() {
        eprintln!(
            "[stubd] 认不出自己的可执行文件路径（被删掉/权限）：自更新会退回安装器的标准落点"
        );
    }
    // 上一次升级留下的东西（旧二进制的 `.old`、下载来的安装器）由**活下来的这个进程**扫：
    // 它能确认新版本真的跑起来了，而旧进程当时可能还拿着那个 inode。
    update::sweep_update_leftovers(upd_exe.as_deref(), std::path::Path::new(&cfg.state_dir));
    tokio::spawn(update::supervisor(
        upd_rx,
        update::OwnedCtx {
            center_base: config::enroll_http_base(&cfg.center_url),
            link_secret: cfg.link_secret.clone(),
            state_dir: std::path::PathBuf::from(&cfg.state_dir),
            restart: cfg.self_update_restart,
            allow: cfg.allow_self_update,
            exe: upd_exe.unwrap_or_default(),
            config_path: std::path::PathBuf::from(&cfg.config_path),
        },
    ));
    // label -> 连接建立时间（日志/诊断用）
    let mut live: HashMap<String, Instant> = HashMap::new();
    // 每台候选的下一次可重试时间：坏候选不该把 supervisor 拖成忙等
    let mut retry_at: HashMap<String, Instant> = HashMap::new();
    // 排空中：A 还连着、B 正在建——此时允许临时多占一个槽位（先建后关）
    let mut migrating = 0usize;
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(2));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let targets = dial_targets(&cfg, &dir_slot);
        for t in tunnel_slots(&targets, &live, &retry_at, want, migrating, Instant::now()) {
            let label = t.sat_id.clone();
            let url = t.url.clone();
            let pin = t.spki_sha256.clone();
            live.insert(label.clone(), Instant::now());
            let cfg = cfg.clone();
            let chans = chans.clone();
            let pool = pool.clone();
            let dir = dir_slot.clone();
            let force = dir_force_tx.clone();
            let done = done_tx.clone();
            let drain = drain_tx.clone();
            let upd = upd_tx.clone();
            let label = label.clone();
            let url = url.clone();
            tokio::spawn(async move {
                let err = run_tunnel(
                    &cfg,
                    &chans,
                    pool,
                    &label,
                    &url,
                    pin.as_deref(),
                    &dir,
                    &force,
                    &drain,
                    &upd,
                )
                .await;
                let _ = done.send(TunnelEnd {
                    label,
                    why: err
                        .as_ref()
                        .err()
                        .map(|e| e.to_string())
                        .unwrap_or_default(),
                    ok: err.is_ok(),
                });
            });
        }

        tokio::select! {
            Some(end) = done_rx.recv() => {
                let since = live
                    .remove(&end.label)
                    .map(|t| t.elapsed().as_secs())
                    .unwrap_or(0);
                if end.ok {
                    // 措辞被冒烟脚本探针依赖（satnet-rs/scripts/loopback-smoke.sh 认
                    // 「隧道 … 结束」/「隧道 … 失败」）：改词请同时改探针，别留假故障。
                    eprintln!("[stubd] 隧道 {} 结束（连了 {since}s，排空/对端关闭）", end.label);
                    // 排空结束：B 已经建起来的话，这里就是「先建后关」里的那个「后关」
                    migrating = migrating.saturating_sub(1);
                    retry_at.insert(end.label.clone(), Instant::now() + std::time::Duration::from_secs(5));
                } else {
                    eprintln!("[stubd] 隧道 {} 失败：{}", end.label, end.why);
                    // 被挡在门外且话术指向身份：中心那边没有本机这枚 link_secret 的档案。
                    // 有凭据就当场复查一次（判作废会就地换身份，见 enroll_reply），没凭据就把
                    // 「重跑安装器并再给凭据」这句话打到人眼前——否则现场只剩一串 401，
                    // 谁能想到出路是删配置文件？
                    let mut re_enrolled = false;
                    if enroll::looks_like_identity_rejection(&end.why) {
                        eprintln!("[stubd] {}", enroll::identity_rejected_hint(!cfg.setup_key.trim().is_empty()));
                        if !cfg.setup_key.trim().is_empty() {
                            match enroll::ensure_enrolled(&mut cfg).await {
                                Ok(()) => re_enrolled = true,
                                Err(e) => eprintln!("[stubd] 向中心复查身份没成：{e}"),
                            }
                        }
                    }
                    let back = if re_enrolled {
                        // 刚落地的新身份要等的是「卫星下一次取名册」（分钟级窗口），不是网络抖动：
                        // 按旧退避干等会让人以为没救。10s 一探，取名册一到就进得来。
                        retry_at.insert(end.label.clone(), Instant::now() + std::time::Duration::from_secs(10));
                        10
                    } else {
                        backoff_for(&mut retry_at, &end.label)
                    };
                    // 0.1.23 起不再为「中心明确关闭直连」单开 900s 一档：默认压根不拨中心
                    // （center_tunnel = off），这条退避只剩卫星，退避就是退避。
                    eprintln!("[stubd] {}{back}s 后重试 {}", label_wait_note(&end.label), end.label);
                }
            }
            Some(label) = drain_rx.recv() => {
                // A 说要退役：立刻去建 B，A 留着把在途跑完（需求 6/8）。
                migrating += 1;
                eprintln!(
                    "[stubd] 排空迁移：{label} 仍持有在途请求，先按目录补连候选（当前 {}/{})",
                    live.len(),
                    want + migrating
                );
            }
            _ = ticker.tick() => {}
        }
    }
}

/// 这一轮该拨哪几条隧道。抽成纯函数是因为「先建 B 再关 A」这条全靠这里：
/// 排空中的那条**还占着槽位**（在途请求要跑完），此时必须允许临时多占一个名额，
/// 否则 B 要等 A 关掉才建得起来 —— 那中间几秒这台机器在网络上不存在。
///
/// `migrating` = 当前正在「等 A 关、先建 B」的数量，它只加宽上限，不占 live。
fn tunnel_slots(
    targets: &[satdir::DialTarget],
    live: &HashMap<String, Instant>,
    retry_at: &HashMap<String, Instant>,
    want: usize,
    migrating: usize,
    now: Instant,
) -> Vec<satdir::DialTarget> {
    let headroom = want + migrating;
    let mut out = Vec::new();
    for t in targets {
        if live.contains_key(&t.sat_id) {
            continue;
        }
        if live.len() + out.len() >= headroom {
            break;
        }
        if let Some(at) = retry_at.get(&t.sat_id) {
            if now < *at {
                continue;
            }
        }
        out.push(t.clone());
    }
    out
}

/// 排空宽限期到点后的决定：在途还没跑完就**再等一轮**，但有上限。
///
/// 上限是必须的。没有上限，一个卡死的引擎请求就能让这条隧道永远开着：
/// 中心以为它还在服务、桩以为自己在排空，而 A 其实早就该关了（需求 6 的
/// 「先建 B 再关 A」会变成「A 永远不关」）。超出上限就切断 —— 被切断的在途
/// 请求由客户端重试兜底，而不是靠无限延长一台机器的寿命。
enum DrainStep {
    /// 再给一轮宽限（返回新的轮次编号）。
    Hold { round: usize },
    /// 关闭这条隧道。
    Close,
}

/// 最多额外延长几轮宽限（不含最初那一轮）。
const DRAIN_EXTRA_ROUNDS: usize = 2;

fn drain_step(now: Instant, deadline: Instant, active: usize, extra_used: usize) -> DrainStep {
    if now < deadline {
        // 还没到点：什么都不做，等价于「再等到同一个时刻」。
        return DrainStep::Hold { round: extra_used };
    }
    if active > 0 && extra_used < DRAIN_EXTRA_ROUNDS {
        return DrainStep::Hold {
            round: extra_used + 1,
        };
    }
    DrainStep::Close
}

/// 隧道结束的备注前缀（日志里要说清「为什么等这么久」）。
fn label_wait_note(label: &str) -> String {
    format!("{label}: ")
}

/// 失败重试的退避：越连不上越慢，但别超过 30s（目录随时可能换一台，等太久就错过它）。
fn backoff_for(retry_at: &mut HashMap<String, Instant>, label: &str) -> u64 {
    let now = Instant::now();
    let prev = retry_at.get(label).copied();
    // 上一次设定的等待窗口拿来估算第几次失败：简单按 2/4/8/16/30 递增。
    let step = match prev {
        Some(at) if at > now => {
            let wait = (at - now).as_secs();
            (wait * 2).max(2)
        }
        _ => 2,
    }
    .min(30);
    retry_at.insert(
        label.to_string(),
        now + std::time::Duration::from_secs(step),
    );
    step
}

/// 一路渠道在运行期的样子：引擎实例、这一路的命名策略、帧上带的渠道标签。
///
/// 每条渠道都有标签；顶层兼容配置作为 `default` 渠道上报。
pub(crate) struct ChanRuntime {
    pub(crate) spec: config::ChannelSpec,
    pub(crate) engine: Engine,
    pub(crate) naming: modelname::Policy,
    pub(crate) label: Option<String>,
}

/// 把配置里的每一路配成运行期三件套。**串行**构造：数量是个位数，而本地引擎的
/// 子进程按可执行路径共享（同一个 llama-server 不会被起两次），并行没有意义。
pub(crate) async fn build_chan_runtimes(cfg: &Config) -> Vec<ChanRuntime> {
    let mut out = Vec::with_capacity(cfg.channels.len());
    for ch in &cfg.channels {
        let engine = engine_from_spec(
            &ch.engine,
            Disclosure {
                cold_start_ms: ch.engine.cold_start_ms,
                sla_ttft_ms: ch.engine.sla_ttft_ms,
            },
        )
        .await;
        out.push(ChanRuntime {
            spec: ch.clone(),
            naming: naming(cfg, &ch.engine),
            engine,
            label: Some(ch.id.clone()),
        });
    }
    out
}

/// 一条隧道里的一路：Sessions（各自的 sid→取消表、各自的台账）+ 列模型用的引擎句柄。
pub(crate) struct ChanPipe {
    pub(crate) label: Option<String>,
    pub(crate) engine: Engine,
    pub(crate) sessions: Arc<Sessions>,
}

/// 请求帧上的 `channel` → 这一路的下标。
///
/// * 帧上没有 channel：兼容旧请求 → 走 default（旧配置时为第一路）。
/// * 有标签且对上号：走那一路。
/// * 有标签但对不上号：`None` → 由调用方回 503 `channel_unavailable`。
///   **不能**退到主渠道：那样这一单会结算到别的渠道档案上，钱和 SLA 都记错人。
fn pick_channel(by_label: &HashMap<String, usize>, want: Option<&str>) -> Option<usize> {
    match want.map(str::trim).filter(|v| !v.is_empty() && *v != "-") {
        None => by_label.get("default").copied().or(Some(0)),
        Some(w) => by_label.get(w).copied(),
    }
}

/// 一条隧道结束的事实：`ok=true` 表示对端礼貌关闭（含排空跑完），否则是故障。
struct TunnelEnd {
    label: String,
    why: String,
    ok: bool,
}

/// `label`/`url` 由外层按目录给出（`center` 或某个 `sat_id`）。身份仍然是 `link_secret`：
/// 换节点不改身份，中心/卫星都按 link_secret 认这台机器归属哪个账号。
///
/// 每台隧道一份 `Sessions`（各自的 sid→取消表、各自的出站 tx），但 `Pool` 是**同一个**：
/// 引擎级名额由本机统一裁决，A 上的在途会当场占掉 B 也想用的那一格。
async fn run_tunnel(
    cfg: &Config,
    // 这台桩配的全部渠道（顺序 = 声明顺序，第一路 = 主渠道）。
    run: &[ChanRuntime],
    pool: Pool,
    label: &str,
    url: &str,
    // 目录给的叶子 SPKI pin：有就必须匹配才发 Bearer（见 `ws_dial`）
    pin: Option<&str>,
    dir: &DirSlot,
    force: &mpsc::UnboundedSender<()>,
    drain_tx: &mpsc::UnboundedSender<String>,
    // 自更新帧的出口（见 update::supervisor）：读循环只转帧，不在这里下载/安装。
    upd_tx: &mpsc::UnboundedSender<update::Msg>,
) -> Result<()> {
    // 一条卫星连接上挂**全部**渠道：每路一份 Sessions（各自的 sid→取消表、各自的台账文件），
    // 请求帧按 `channel` 分到对应那一份。闸仍是引擎级那一份 Pool（本机直连口 + 每条隧道
    // 同抢一个闸，互不叠加），`sat_max_connections` 数的也还是卫星连接条数 —— 都没变。
    // 闸与超时按「这一路」取：第三方网关常按并发/RPM 限流，本机显卡不该跟它共用一个闸。
    let mut pipes: Vec<ChanPipe> = Vec::with_capacity(run.len());
    let mut by_label: HashMap<String, usize> = HashMap::new();
    for (i, c) in run.iter().enumerate() {
        let e = &c.spec.engine;
        let sessions: Arc<Sessions> = Sessions::new(
            c.engine.clone(),
            pool.clone(),
            e.max_concurrency,
            cfg.body_chunk_bytes,
            cfg.ledger_path_for(&c.spec),
            e.timeout_ms,
            c.naming.clone(),
            &format!("tunnel:{label}"),
        )
        .with_channel(c.label.clone())
        .into();
        if let Some(l) = c.label.as_ref().filter(|v| !v.trim().is_empty()) {
            by_label.insert(l.clone(), i);
        }
        pipes.push(ChanPipe {
            label: c.label.clone(),
            engine: c.engine.clone(),
            sessions,
        });
    }
    let sessions = pipes[0].sessions.clone();
    let mut req = url
        .into_client_request()
        .map_err(|e| anyhow!("bad tunnel url {url}: {e}"))?;
    req.headers_mut().insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", cfg.link_secret))?,
    );

    // 一次拨号的**握手上限**。目录里的候选可能已经换 IP、只开着明文端口、或被中间设备
    // 静默丢包：没有这个上限，桩会卡在第一台（TCP 连上了但没人回握手），同一轮里后面的
    // 候选永远轮不到 —— 「按中心签的名单换节点」就退化成「死等一台」。
    let (ws, _resp) = match tokio::time::timeout(
        std::time::Duration::from_secs(DIAL_TIMEOUT_SECS),
        // 拨号自己握 TLS（见 ws_dial）：信任根与引擎 / 目录 HTTPS 同一套
        // （webpki + `ca_file` 追加的私有 CA），链与主机名照旧严格校验。
        ws_dial(url, req, pin),
    )
    .await
    {
        Ok(r) => r.map_err(|e| anyhow!("连 {label} ({url}) 失败: {e}"))?,
        Err(_) => Err(anyhow!(
            "连 {label} ({url}) 超时：{}s 内没完成握手（这台先跳过，换下一个候选；\
             目录端点是 https/wss 但对端只认明文时会走这句）",
            DIAL_TIMEOUT_SECS
        ))?,
    };
    eprintln!("[stubd] 已连上 {label} ({url})，发 hello");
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
        "engine": pipes[0].engine.name(),
        "engine_base_url": cfg.engine_base,
        // 报的是**闸实际允许的值**（引擎级池里这一路的有效上限），不是配置字面值：
        // 卫星按它做过滤，桩按同一份账准入，两边说的是同一个数才不会超卖。
        "max_concurrency": sessions.max_concurrency,
        "max_body_bytes": 32_i64 * 1024 * 1024,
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
    // 对端不回 hello_ack 的截止点：不认我们的服务（目录里的地址换过、或对端不是 satnet）
    // 不能让桩一直挂着 —— 到点断开，外层按名单换下一台。
    let ack_deadline = Instant::now() + std::time::Duration::from_secs(HELLO_ACK_TIMEOUT_SECS);
    // 排空窗口（需求 4：退役要通知已连上的桩）：(到点, 一轮 grace)。
    // 收到 drain 后不再接新请求，把在途的跑完再按新目录换节点。
    let mut drain: Option<(Instant, std::time::Duration)> = None;
    let mut drain_extra: usize = 0;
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
                                    let peer_epoch = f.dir_epoch.unwrap_or(0);
                                    // 中心在这一帧里告诉我们「它是按哪个编号认的这台机器」。
                                    // 自更新要用它去核销令牌：载荷里写的 node_id 必须与它一致，
                                    // 否则就是有人把别的节点的指令塞进了这条隧道。
                                    if let Some(nid) = f.node_id.as_deref() {
                                        if !nid.trim().is_empty() {
                                            let _ = upd_tx.send(update::Msg::Ack(nid.to_string()));
                                        }
                                    }
                                    eprintln!(
                                        "[stubd] 已接入 {label}: node_id={} max_concurrency={} max_body={} sat_id={} 对端目录epoch={}",
                                        f.node_id.clone().unwrap_or_default(),
                                        f.max_concurrency.unwrap_or_default(),
                                        f.max_body_bytes.unwrap_or_default(),
                                        f.sat_id.clone().unwrap_or_else(|| "-".to_string()),
                                        peer_epoch
                                    );
                                    // 中心把「谁给它的内容签名」也一并说了（tunnel.go 的 SigningKeyAnnounce）。
                                    // 桩以前必须有 `dir_trust_keys` 才能消费目录，而那串 kid=公钥没有任何
                                    // 安装脚本会写、运维也没处抄，于是目录形同虚设、桩只能走已废弃的直通链路 A。
                                    // 这条连接已经用 link_secret 认过身份，公钥又是公开材料 —— 在这里第一次
                                    // 看见并钉住（TOFU），此后每次比对；换了 key 就大声报错停下。
                                    if cfg.dir_enabled {
                                        if let (Some(kid), Some(pubkey)) =
                                            (f.dir_kid.as_deref(), f.dir_pubkey_b64url.as_deref())
                                        {
                                            if dir.adopt_center_key(
                                                &cfg.dir_cache,
                                                kid,
                                                pubkey,
                                                f.dir_fingerprint_sha256.as_deref().unwrap_or_default(),
                                            ) {
                                                // 刚钉上一把新 key = 第一份名单终于可能验得过，别等下一个周期。
                                                let _ = force.send(());
                                            }
                                        }
                                    }
                                    // 直通已关：这条隧道只做建档与可见性。不关掉连接，但要说清楚，
                                    // 否则运维只看到「连上了却没活」，只能猜。
                                    if f.direct_tunnel_off == Some(true) {
                                        eprintln!(
                                            "[stubd] {label} 明确告知：该中心已关闭中心直通（satnet.direct_tunnel_enabled=false），\n  \
                                             这条隧道只做建档/可见性，推理不会走这里。要让这台桩有活，\n  \
                                             把它要连的卫星放进中心签名目录（桩会按目录拨卫星）。"
                                        );
                                    }
                                    // 对端那份目录比我新：我这侧可能漏掉了刚被撤销的卫星，立刻刷一次。
                                    if peer_epoch > dir.epoch() {
                                        let _ = force.send(());
                                    }
                                    advertise(&pipes, &out_tx).await;
                                }
                                T_PING => {
                                    let _ = out_tx.send(json!({"t": T_PONG, "seq": f.seq.unwrap_or(0)}));
                                }
                                T_REQ => {
                                    if drain.is_some() {
                                        // 排空中的隧道不接新活：让对端换个节点，而不是在我这里排到超时。
                                        let _ = out_tx.send(json!({
                                            "t": T_ERR,
                                            "sid": f.sid.clone().unwrap_or_default(),
                                            "err_code": "draining",
                                            "message": "stub 正在排空换节点，请重连"
                                        }));
                                        continue;
                                    }
                                    // 渠道对号：帧上的 channel 决定走哪一路。这一行就是
                                    // 「单桩多渠道多引擎」落地的那一处 —— 不是按模型名猜引擎。
                                    match pick_channel(&by_label, f.channel.as_deref()) {
                                        Some(i) => pipes[i].sessions.start(out_tx.clone(), f),
                                        None => {
                                            let have = pipes
                                                .iter()
                                                .filter_map(|p| p.label.as_deref())
                                                .collect::<Vec<_>>()
                                                .join(", ");
                                            let _ = out_tx.send(json!({
                                                "t": T_ERR,
                                                "sid": f.sid.clone().unwrap_or_default(),
                                                "err_code": "channel_unavailable",
                                                "message": format!(
                                                    "这一桩接的渠道是 [{have}]，没有 channel={}；\n  \
                                                     不会换一路去顶：那一单会结算到别的渠道档案上。",
                                                    f.channel.as_deref().unwrap_or("")
                                                )
                                            }));
                                        }
                                    }
                                }
                                T_UPDATE => {
                                    // 只转手，不就地执行：见 update::supervisor 的理由。
                                    let _ = upd_tx.send(update::Msg::Frame(f, out_tx.clone()));
                                }
                                T_CANCEL => {
                                    // sid 落在哪一路只有各路自己知道；逐个转一圈，认不出的一路
                                    // 回一条 resp_end（重复的 end 对端是幂等处理的）。
                                    let sid = f.sid.as_deref().unwrap_or("");
                                    for p in pipes.iter() {
                                        p.sessions.cancel(
                                            &out_tx,
                                            sid,
                                            f.reason.as_deref().unwrap_or("cancelled"),
                                        );
                                    }
                                }
                                T_ERR => eprintln!(
                                    "[stubd] {label} 错误 sid={}: {} {}",
                                    f.sid.as_deref().unwrap_or(""),
                                    f.err_code.as_deref().unwrap_or(""),
                                    f.message.as_deref().unwrap_or("")
                                ),
                                T_DRAIN => {
                                    let grace = f.grace_ms.unwrap_or(0).max(0);
                                    let cands = f
                                        .candidates
                                        .as_ref()
                                        .map(|c| c.len())
                                        .unwrap_or(0);
                                    eprintln!(
                                        "[stubd] 收到 drain（{label}）：reason={} grace_ms={grace} 候选={cands} 条。\
                                         候选只当提示：拨号依据仍是中心签名目录。",
                                        f.reason.as_deref().unwrap_or("")
                                    );
                                    // 立刻要一份新目录：换节点不能等下一个刷新周期。
                                    let _ = force.send(());
                                    // 通知 supervisor：**先按新目录把 B 连起来**，A 这条留着
                                    // 把在途跑完（需求 6/8「先建新隧道再关旧的」）。
                                    let _ = drain_tx.send(label.to_string());
                                    let d = std::time::Duration::from_millis(grace as u64);
                                    drain = Some((Instant::now() + d, d));
                                }
                                _ => {}
                            }
                        }
                        Message::Close(_) => return Ok(()),
                        _ => {}
                    }
                }
                // 还没 ack 就到截止点：这一台不认我们，断开换名单里的下一台。
                _ = tokio::time::sleep_until(ack_deadline.into()), if !acked => {
                    return Err(anyhow!(
                        "连上 {label} 但 {HELLO_ACK_TIMEOUT_SECS}s 内没有 hello_ack：换下一个候选"
                    ));
                }
                _ = ticker.tick() => {
                    if !acked {
                        eprintln!("[stubd] 尚未收到 hello_ack，继续等待");
                        continue;
                    }
                    if last_rx.elapsed() > std::time::Duration::from_secs(90) {
                        return Err(anyhow!("中心长时间无响应，主动断开重连"));
                    }
                    if let Some((at, grace)) = drain {
                        match drain_step(
                            Instant::now(),
                            at,
                            pipes.iter().map(|p| p.sessions.active()).sum(),
                            drain_extra,
                        ) {
                            DrainStep::Hold { round } => {
                                drain_extra = round;
                                eprintln!(
                                    "[stubd] 排空中：{label} 还有 {} 个在途请求，再给一轮 grace（{round}/{}）",
                                    pipes.iter().map(|p| p.sessions.active()).sum::<usize>(),
                                    DRAIN_EXTRA_ROUNDS
                                );
                                drain = Some((Instant::now() + grace, grace));
                            }
                            DrainStep::Close => {
                                eprintln!(
                                    "[stubd] 排空完成（或被 grace 截断），关闭 {label} 这条隧道；\
                                     新隧道应按目录建好"
                                );
                                return Ok(());
                            }
                        }
                    }
                    // 排空中的隧道不再复述 capacity：让对端尽早把这台的权重降下去，
                    // 也避免「本机还有空位」的错觉把新单派到一条即将关闭的隧道上。
                    if drain.is_none() {
                        advertise(&pipes, &out_tx).await;
                    }
                }
            }
        }
    }
    .await;

    // 隧道没了：这条连接上仍在途的请求**没有接收方**，继续跑只会白占引擎名额。
    // 名额必须当场回到引擎级池里，否则「恢复后可接单」会变成「永远 busy」。
    for p in pipes.iter() {
        p.sessions.close_all("tunnel_closed");
    }
    writer.abort();
    result
}

/// 上报入口：`hello_ack` 之后立刻一次，之后每 `advertise_interval_secs` 一次。
/// 模型清单与容量分开两帧，是为了让「这一轮到底有没有报模型」可被单独断言
/// （见 tests::reports_the_canonical_name…、tests::keeps_the_center_list…）。
///
/// **每路渠道各自列模型、各自做名字规范化/过滤，拼成一帧 `models`**，每条条目带自己的
/// `channel` 标签。为什么是一帧而不是每路一帧：中心与卫星的「节点档案 ↔ 隧道」是一一对应
/// 的，`models` 帧后到覆盖前到，两帧等于第二帧把第一帧的清单抹掉。渠道的区分点在**条目**上，
/// 不在帧上 —— 这正是「一条节点档案挂多条渠道记录」的形状。
///
/// `capacity` 按各路名额相加，`scope_id` 用逗号拼起来（卫星按逗号拆开、隧道断开时逐个释放）。
/// 取的是**引擎级池**的快照：桩连多台卫星时每台看到的都是同一份整机在途（含本机直连口
/// 那一笔），不是「这条连接自己数到的」。
///
/// 帧里 `name` 与 `platform_model` **都是对外规范名**：中心把 `name` 写进 `channel.Models`
/// 与定价 key，原样外发 `/root/models/x.gguf` 等于要求消费者照抄本机路径。改过名的条目带
/// `native_id` = sha256(引擎原串)，中心只拿它对上一轮登记的原串作匹配来接旧选择，不参与路由。
///
/// 「这一轮不发 models 帧」只有一种情况：**所有**渠道都列不出模型（连不上、401、超时）。
/// 那种时候中心维持已登记的清单比当场把整机断供安全 —— 引擎重启几十秒，不该把整台机器的
/// 供应清掉。某一路坏了只丢那一路（它的条目这轮缺席，其它照报）。
/// 其余情况一律发帧，包括空数组和「列出了条目但一个名字都取不出来」：后者意味着这些模型对
/// 中心根本无法按名字寻址，继续留着旧清单就是照着不存在的名字往下路由，用户拿到的是失败请求。
/// 中心收到空清单会把上报清单与渠道模型表一起清空（`satnet/nodes.go::clearReportedModels`），
/// 模型回来时再照旧恢复。
///
/// 返回这一轮是否真的发了清单帧（容量帧**总是**发：列不出模型不等于没有容量）。
async fn advertise(pipes: &[ChanPipe], tx: &mpsc::UnboundedSender<Value>) -> bool {
    let mut merged: Vec<EngineModel> = Vec::new();
    let mut listed = 0usize;
    let mut failed = 0usize;
    for p in pipes {
        match p.engine.models().await {
            Ok(raw) => {
                listed += raw.len();
                let mut ms = p.sessions.publish_report(raw);
                // 渠道标签 + 这一路的引擎类别。标签让中心在**同一条节点档案**下把模型
                // 分到各条渠道；引擎让中心把这一路建成对的类型（ollama=4 / openai=1）。
                // 只带标签不带引擎 = 中心只能按整机顶层 engine 建类型，混引擎机器上
                // OpenAI 那一路会被建成 Ollama 类型，请求发的是 `/api/chat`。
                let kind = p.engine.name();
                let label = p.sessions.channel_label();
                // **这一路的闸**，不是整机合计：卫星要按路排队，中心要把它存进
                // provider_node_channels.max_concurrency。取的是引擎级池的真实 max
                // （两条渠道共用同一个 scope 时，这个数就是那一个闸的数）。
                let gate = p.sessions.capacity().max as i64;
                for m in ms.iter_mut() {
                    m.engine = kind.to_string();
                    m.max_concurrency = gate;
                    if let Some(c) = &label {
                        m.channel = c.to_string();
                    }
                }
                p.sessions.note_models(&ms);
                merged.extend(ms);
            }
            Err(e) => {
                failed += 1;
                eprintln!(
                    "[stubd] 列模型失败（渠道 {}）：{e}（这一轮这一路不上报，中心维持已登记的清单）",
                    p.label.as_deref().unwrap_or("-")
                );
            }
        }
    }
    let sent = failed < pipes.len();
    if sent {
        if merged.is_empty() && listed > 0 {
            eprintln!(
                "[stubd] 上报空模型清单：引擎列出 {listed} 个条目，但取不出任何可用名字（原因见上面的「模型命名」）。\
                 中心会把这台机器的模型清单清空、不再往不存在的模型上路由；要让这台机器可路由，\
                 请在引擎侧给模型一个稳定名字（llama-server -m 用文件名、vLLM 加 --served-model-name），\
                 或用 --model-alias 引擎名=平台名 显式改名。"
            );
        }
        let _ = tx.send(json!({
            "t": T_MODELS,
            // 帧级 engine = 主渠道那一路（中心据此定渠道类型）。一路 Ollama 一路 OpenAI 兼容
            // 混在一条隧道里时，中心那边仍按主渠道类型记账，见设计文档「混引擎的边界」。
            "engine": pipes[0].engine.name(),
            "models": merged
        }));
    }
    let caps: Vec<enginepool::Capacity> = pipes.iter().map(|p| p.sessions.capacity()).collect();
    // **节点级合计按 scope 去重再相加**（2027-01-02）。以前直接对 `pipes` 求和，
    // 两条渠道指向同一个上游 base（modelscope-ada / modelscope-mike519 同一个
    // `api-inference.modelscope.cn`）就共用同一个闸，却把这个闸数**报了两次**：
    // cc-gtx1080 于是上报 max_concurrency=6，而这台机器真实格子是 5
    // （local 2 + amd 1 + modelscope 共用 1 + axforge 1）。卫星拿这个数排队 = 凭空多卖一格。
    let mut uniq: std::collections::BTreeMap<&str, &enginepool::Capacity> = Default::default();
    for c in caps.iter() {
        uniq.entry(c.scope.as_str()).or_insert(c);
    }
    let max: usize = uniq.values().map(|c| c.max).sum();
    let active: usize = uniq.values().map(|c| c.active).sum();
    // **每路各自的闸与在途**（`paths`，2027-01-02 新增）。节点级那个标量的用途已经变了：
    // 它只回答「这台机器总共有几格」，**不能**再当成「这台机器的每条渠道还能接几单」。
    // 卫星按 (node, channel) 排队时读这里；不带 `paths` = 老桩，卫星退回节点级口径。
    // 只在**带标签**的多路配置下发（老形状不变）。
    let paths: Vec<Value> = pipes
        .iter()
        .zip(caps.iter())
        .filter(|(p, _)| p.label.is_some() || p.sessions.channel_label().is_some())
        .map(|(p, c)| {
            let label = p
                .label
                .clone()
                .or_else(|| p.sessions.channel_label().map(str::to_string))
                .unwrap_or_default();
            json!({
                "channel": label,
                "scope": c.scope.clone(),
                "max_concurrency": c.max as i64,
                "active": c.active as i64,
                "state": c.state(),
            })
        })
        .collect();
    let _ = tx.send(json!({
        "t": T_CAPACITY,
        "capacity": {
            "max_concurrency": max,
            "active": active,
            "state": if max == 0 || active >= max { "busy" } else { "idle" },
            "paths": paths,
            "scope_id": caps
                .iter()
                .map(|c| c.scope.clone())
                .collect::<Vec<_>>()
                .join(",")
        }
    }));
    sent
}
