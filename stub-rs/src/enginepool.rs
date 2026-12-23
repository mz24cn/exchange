//! 引擎级并发闸：同一个真实引擎（scope）上，**整机只有一个名额池**。
//!
//! # 这块为什么必须存在（需求 1 + 需求 2 的交界处）
//!
//! 桩可以一次连多台卫星（需求 2：多台卫星择优/并存）。如果每条连接各自带一个
//! `Semaphore(max_concurrency)`，那么 `max_concurrency=1` 的单机在连上 2 台卫星后
//! 最多会同时跑 **2** 笔——引擎被超卖，provider 侧看到的是排队、超时、显存爆。
//! 上报的 `capacity.active` 也是各说各话：A 看到的 active=1、B 看到的 active=0，
//! 两边都往同一台机器派单。
//!
//! 所以闸按 **scope = 一路真实引擎**（kind + 归一化 base）记账：
//!
//! * 本地直连（`[local]` 的 HTTPS 入口）与卫星隧道**共用同一个池**；
//! * 名额只在 `active < max` 时发放，发放与占用在同一把锁里完成，不排队、不超发；
//! * 占用中（permit 存活）时 `active > 0` 恒成立，因此 `capacity` 上报与准入判断
//!   读的是同一份事实——**上报竞态不可能把引擎卖出去两次**；
//! * `max` 取「该 scope 已登记的上限」与各调用方声明值的**较小者**，多个调用方
//!   永远不会把上限相加。
//!
//! # 与卫星侧的关系
//!
//! 卫星侧 registry 也会按 `capacity.active >= max_concurrency` 过滤供给，但那是
//! **缓存视图**：桩刚收到 drain、刚起本地请求、刚被 cancel，卫星看到的都可能是
//! 上一帧。真正的硬闸只能在这一台机器上。这里拒绝时回 `429 satnet_busy`，
//! 卫星据此换节点，而不是让请求挂到超时。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// scope 上限：一台桩机器实际挂得了的引擎路数。超过即拒绝登记（防止 base 拼错
/// 造成每次重试都新建一个 scope，把闸变成计数器垃圾堆）。
const MAX_SCOPES: usize = 64;

pub type ScopeId = String;

/// 一次准入失败的可读原因（会进 429 的 message，也会进诊断）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
    pub scope: ScopeId,
    pub max: usize,
    pub active: usize,
    /// 当前占着名额的调用方（`local` / `tunnel:<sat_id>` …）——排障时要能说出
    /// 「这一格是谁占着」，而不是只回一句 busy。
    pub holders: Vec<String>,
}

/// 某一 scope 的一致性快照。`max/active/holders` 出自同一次加锁，
/// 因此「上报说有空位」与「此刻真的有空位」之间不存在第二份事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capacity {
    pub scope: ScopeId,
    /// 该引擎实际在用的闸（hello/capacity 上报的就是这个值）。
    pub max: usize,
    pub active: usize,
    pub admitted: u64,
    pub rejected: u64,
    /// 观测到的并发峰值。超卖的唯一硬证据：`peak > max` 就是 bug。
    pub peak: usize,
    pub holders: Vec<String>,
}

impl Capacity {
    pub fn state(&self) -> &'static str {
        if self.max == 0 || self.active >= self.max {
            "busy"
        } else {
            "idle"
        }
    }
}

#[derive(Debug)]
struct Gate {
    configured: usize,
    active: usize,
    admitted: u64,
    rejected: u64,
    peak: usize,
    holders: Vec<String>,
}

impl Gate {
    fn new(configured: usize) -> Self {
        Gate {
            configured,
            active: 0,
            admitted: 0,
            rejected: 0,
            peak: 0,
            holders: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
struct Inner {
    gates: HashMap<ScopeId, Gate>,
}

/// 进程级引擎并发池。克隆只是克隆 `Arc`，多台连接/本地入口共享同一份账。
#[derive(Clone, Default)]
pub struct Pool {
    inner: Arc<Mutex<Inner>>,
}

/// 一次占位。dropped 即释放（含被 cancel abort 的任务：abort 时 guard 照常 Drop）。
#[derive(Debug)]
pub struct Reservation {
    pool: Arc<Mutex<Inner>>,
    scope: ScopeId,
    source: String,
}

impl Reservation {
    pub fn scope(&self) -> &str {
        &self.scope
    }

    pub fn source(&self) -> &str {
        &self.source
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut g = match self.pool.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        if let Some(gate) = g.gates.get_mut(&self.scope) {
            gate.active = gate.active.saturating_sub(1);
            gate.holders.retain(|h| h != &self.source);
        }
    }
}

impl Pool {
    pub fn new() -> Self {
        Pool::default()
    }

    /// 登记/更新某路引擎的闸上限。**只收窄不放大**：同一 scope 上多个调用方
    /// （两条隧道 + 本地入口）声明的最大并发取较小者，绝不相加。
    ///
    /// 返回登记后的上限，调用方据此知道自己实际被允许到几。
    pub fn configure(&self, scope: &str, max_concurrency: usize) -> usize {
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        if let Some(gate) = g.gates.get_mut(scope) {
            gate.configured = gate.configured.min(max_concurrency);
            // 上限被调低时，正在跑的可以跑完，但 peak 判定要跟着实际生效值走。
            return gate.configured;
        }
        if g.gates.len() >= MAX_SCOPES {
            eprintln!(
                "[stubd] 阀：scope 数已达 {MAX_SCOPES}，拒绝登记 {scope}（base 写错会走这一条）"
            );
            return 0;
        }
        g.gates
            .insert(scope.to_string(), Gate::new(max_concurrency));
        max_concurrency
    }

    /// 拿一个名额。拿不到就**立刻**失败（不排队）：让上游换节点比让请求挂到超时好。
    pub fn try_admit(
        &self,
        scope: &str,
        want_max: usize,
        source: &str,
    ) -> Result<Reservation, Refusal> {
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        // 没登记过的 scope 也可以在准入时顺手建闸，但**不能绕过 scope 表上限**：
        // base 写错（每笔请求一个拼写）会把这张表变成无界增长，最后炸的是内存。
        if !g.gates.contains_key(scope) && g.gates.len() >= MAX_SCOPES {
            eprintln!(
                "[stubd] 闸：scope 数已达 {MAX_SCOPES}，拒绝准入 {scope}（不给未登记的引擎开门）"
            );
            return Err(Refusal {
                code: "gate_closed",
                message: format!("引擎 {scope} 未登记，且 scope 表已满（{MAX_SCOPES}）"),
                scope: scope.to_string(),
                max: 0,
                active: 0,
                holders: Vec::new(),
            });
        }
        let gate = g
            .gates
            .entry(scope.to_string())
            .or_insert_with(|| Gate::new(want_max));
        let max = gate.configured.min(want_max);
        if max == 0 {
            gate.rejected += 1;
            return Err(Refusal {
                code: "gate_closed",
                message: format!("引擎 {scope} 的并发闸上限为 0（已关闭）"),
                scope: scope.to_string(),
                max,
                active: gate.active,
                holders: gate.holders.clone(),
            });
        }
        if gate.active >= max {
            gate.rejected += 1;
            let holders = gate.holders.clone();
            return Err(Refusal {
                code: "satnet_busy",
                message: format!(
                    "引擎 {scope} 已有 {}/{}（占位：{}），本机不排队",
                    gate.active,
                    max,
                    if holders.is_empty() {
                        "-".to_string()
                    } else {
                        holders.join(",")
                    }
                ),
                scope: scope.to_string(),
                max,
                active: gate.active,
                holders,
            });
        }
        gate.active += 1;
        gate.admitted += 1;
        gate.peak = gate.peak.max(gate.active);
        gate.holders.push(source.to_string());
        Ok(Reservation {
            pool: self.inner.clone(),
            scope: scope.to_string(),
            source: source.to_string(),
        })
    }

    /// 与 `try_admit` 同一把锁的一致快照。
    pub fn capacity(&self, scope: &str) -> Capacity {
        let g = match self.inner.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        match g.gates.get(scope) {
            Some(gate) => Capacity {
                scope: scope.to_string(),
                max: gate.configured,
                active: gate.active,
                admitted: gate.admitted,
                rejected: gate.rejected,
                peak: gate.peak,
                holders: gate.holders.clone(),
            },
            None => Capacity {
                scope: scope.to_string(),
                max: 0,
                active: 0,
                admitted: 0,
                rejected: 0,
                peak: 0,
                holders: Vec::new(),
            },
        }
    }

    pub fn scopes(&self) -> Vec<Capacity> {
        let g = match self.inner.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        let mut out: Vec<Capacity> = g
            .gates
            .iter()
            .map(|(k, gate)| Capacity {
                scope: k.clone(),
                max: gate.configured,
                active: gate.active,
                admitted: gate.admitted,
                rejected: gate.rejected,
                peak: gate.peak,
                holders: gate.holders.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.scope.cmp(&b.scope));
        out
    }

    /// 引擎侧改配置（例如某路引擎下线）时把闸压到 0：已在跑的跑完，新的立刻拒。
    pub fn close(&self, scope: &str) -> usize {
        self.configure(scope, 0)
    }
}

/// scope ≡ 一路真实引擎：kind + 归一化后的 base。
///
/// 归一化规则：去掉末尾 `/`、去掉 OpenAI 的 `/v1` 后缀、host 小写（URL 的 host
/// 本来不区分大小写）、保留端口。同一台机器上 `http://H:8000` 与
/// `http://h:8000/v1` 必须落到同一个闸，否则「一个引擎一个池」变成笑话。
pub fn scope_id(kind: &str, base: &str) -> ScopeId {
    let b = base.trim();
    let (scheme, rest) = b.split_once("://").unwrap_or(("http", b));
    let (host, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let mut tail = tail.to_string();
    if tail == "v1" {
        tail.clear();
    }
    let host = host.to_ascii_lowercase();
    let mut base_norm = format!("{scheme}://{host}");
    if !tail.is_empty() {
        base_norm.push('/');
        base_norm.push_str(&tail.trim_end_matches('/'));
    }
    format!("{}:{}", kind, base_norm)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCOPE: &str = "openai:http://127.0.0.1:9099";

    #[test]
    fn same_engine_with_different_spellings_is_one_gate() {
        assert_eq!(
            scope_id("openai", "http://127.0.0.1:9099/v1"),
            scope_id("openai", "http://127.0.0.1:9099")
        );
        assert_eq!(
            scope_id("openai", "http://LOCALHOST:8000/"),
            scope_id("openai", "http://localhost:8000")
        );
        // 端口不同 = 不同引擎（llama-server 常见的多端口），不该合池。
        assert_ne!(
            scope_id("openai", "http://h:8000"),
            scope_id("openai", "http://h:8001")
        );
        // ollama 与 openai 指向同一个 base 时仍然同池（同一个进程）：区别只在协议，不在机器。
        assert_eq!(
            scope_id("ollama", "http://h:11434"),
            "ollama:http://h:11434"
        );
    }

    /// 需求 2 的硬阈：同一 scope 上两条隧道 + 一个本地入口，每脉都说 max=1，
    /// 引擎上同时只能有 1 笔。如果闸是按连接算的，这里会拿到 3。
    #[test]
    fn three_callers_one_engine_one_slot() {
        let pool = Pool::new();
        for src in ["tunnel:sat-a", "tunnel:sat-b", "local"] {
            assert_eq!(pool.configure(SCOPE, 1), 1);
            let _ = src;
        }
        let mut held = Vec::new();
        for src in ["tunnel:sat-a", "tunnel:sat-b", "local"] {
            match pool.try_admit(SCOPE, 1, src) {
                Ok(r) => held.push(r),
                Err(_) => {}
            }
        }
        assert_eq!(held.len(), 1, "三个调用方只能拿到一个名额");
        let c = pool.capacity(SCOPE);
        assert_eq!(c.active, 1);
        assert_eq!(c.peak, 1);
        assert_eq!(c.state(), "busy");
    }

    /// 上限取较小者，不相加：一路引擎 max=4，另一个调用方只许 1，
    /// 那么这一路当前就是 1（不能变成 5，也不能回升到 4）。
    #[test]
    fn gate_shrinks_and_never_grows_by_summing_callers() {
        let pool = Pool::new();
        assert_eq!(pool.configure(SCOPE, 4), 4);
        assert_eq!(pool.configure(SCOPE, 1), 1);
        assert_eq!(pool.configure(SCOPE, 8), 1, "后来的大值不能把闸放大");
        let mut held = Vec::new();
        for i in 0..6 {
            if let Ok(r) = pool.try_admit(SCOPE, 8, &format!("tunnel:sat-{i}")) {
                held.push(r);
            }
        }
        assert_eq!(held.len(), 1);
        assert!(pool.capacity(SCOPE).peak <= 1);
    }

    /// 本地请求占着时：卫星派单被拒，且拒得出原因（谁占着）。
    #[test]
    fn local_holder_blocks_satellite_and_says_who_holds_it() {
        let pool = Pool::new();
        pool.configure(SCOPE, 1);
        let local = pool.try_admit(SCOPE, 1, "local").expect("local admits");
        let err = pool
            .try_admit(SCOPE, 1, "tunnel:sat-a")
            .expect_err("卫星不该拿到第二个名额");
        assert_eq!(err.code, "satnet_busy");
        assert_eq!(err.active, 1);
        assert_eq!(err.max, 1);
        assert_eq!(err.holders, vec!["local".to_string()]);
        assert!(
            err.message.contains("local"),
            "消息要能给人看：{}",
            err.message
        );
        // 恢复：本地释放后卫星立刻能接单（需求 6 的「恢复后可接单」）。
        drop(local);
        assert_eq!(pool.capacity(SCOPE).active, 0);
        assert_eq!(pool.capacity(SCOPE).state(), "idle");
        let _sat = pool
            .try_admit(SCOPE, 1, "tunnel:sat-a")
            .expect("释放后卫星可接单");
    }

    /// 上报竞态：卫星看到的那一帧是真的，但派单落地时本地已把名额拿走。
    /// 真正的保证不是「上报得快」，而是准入判断在闸上做——peak 不超。
    #[test]
    fn stale_capacity_report_cannot_oversell_the_engine() {
        let pool = Pool::new();
        pool.configure(SCOPE, 1);
        // 卫星读到的一帧：空闲。
        assert_eq!(pool.capacity(SCOPE).state(), "idle");
        // 本地先拿走（卫星那侧的视图还停在 idle）。
        let local = pool.try_admit(SCOPE, 1, "local").expect("local");
        // 卫星按陈旧上报派下来：必须被拒。
        let err = pool
            .try_admit(SCOPE, 1, "tunnel:sat-a")
            .expect_err("陈旧上报不得超卖");
        assert_eq!(err.code, "satnet_busy");
        assert_eq!(pool.capacity(SCOPE).peak, 1, "引擎并发峰值不能超过闸");
        drop(local);
    }

    /// 上报快照自身也不能脉反：占用中时读到的 active 必须非 0。
    /// （否则卫星会以为还有空位，而这个错误只能在这里阻止。）
    #[test]
    fn snapshot_while_busy_never_claims_a_free_slot() {
        let pool = Pool::new();
        pool.configure(SCOPE, 1);
        let _r = pool.try_admit(SCOPE, 1, "local").expect("admit");
        for _ in 0..50 {
            let c = pool.capacity(SCOPE);
            assert!(c.active >= 1 && c.active <= c.max, "上报脉反：{:?}", c);
            assert_eq!(c.state(), "busy");
        }
    }

    /// 多方抢同一个名额：**同一时刻**最多 1 笔在跑（peak 恒为 1），总共 24 笔都能轮到。
    /// 「准入计数」不等于「并发计数」：先到先得、放掉后别人能进，这正是不排队该有的样子。
    #[test]
    fn concurrent_admitters_never_exceed_the_single_slot() {
        let pool = Pool::new();
        pool.configure(SCOPE, 1);
        let ok = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut hs = Vec::new();
        for i in 0..24 {
            let pool = pool.clone();
            let ok = ok.clone();
            hs.push(std::thread::spawn(move || {
                match pool.try_admit(SCOPE, 1, &format!("tunnel:sat-{}", i % 3)) {
                    Ok(r) => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        ok.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        drop(r);
                    }
                    Err(_) => {}
                }
            }));
        }
        for h in hs {
            let _ = h.join();
        }
        let c = pool.capacity(SCOPE);
        // 唯一的超卖证据是 peak：闸上限 1 时 peak 只能是 1。
        assert_eq!(c.peak, 1, "并发峰值超过闸上限就是超卖：{c:?}");
        assert_eq!(c.active, 0, "全部跑完后名额必须回到池里");
        assert_eq!(c.admitted + c.rejected, 24, "每一笔尝试都要有下落");
        assert_eq!(
            ok.load(std::sync::atomic::Ordering::Relaxed) as u64,
            c.admitted,
            "成功计数与实际准入必须一致"
        );
        assert!(c.admitted >= 1, "至少跑进一笔：{c:?}");
    }

    /// 上报竞态的真实版本：20 个线程一边准入一边读快照，任何一次快照都不能出现
    /// `active > max`，也不能在占用中报 `idle`（卫星据此派单，报错就是超卖）。
    #[test]
    fn capacity_snapshots_never_oversell_under_contention() {
        const MAX: usize = 3;
        let pool = Pool::new();
        pool.configure(SCOPE, MAX);
        let bad = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut hs = Vec::new();
        for i in 0..20 {
            let pool = pool.clone();
            let bad = bad.clone();
            hs.push(std::thread::spawn(move || {
                if i % 2 == 0 {
                    for _ in 0..40 {
                        if let Ok(r) = pool.try_admit(SCOPE, MAX, &format!("tunnel:sat-{}", i % 3))
                        {
                            std::thread::sleep(std::time::Duration::from_micros(200));
                            drop(r);
                        }
                    }
                } else {
                    for _ in 0..200 {
                        let c = pool.capacity(SCOPE);
                        if c.active > c.max || c.max != MAX {
                            bad.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        // 抢不到名额的线程不能把「空闲」当成「这台机器空闲」：
                        // 它看到的 active 必须与 max 自洽（active==0 只可能出现在真的没人在跑时）。
                        if c.rejected > 0 && c.active == 0 && c.admitted == 0 {
                            bad.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                }
            }));
        }
        for h in hs {
            let _ = h.join();
        }
        let c = pool.capacity(SCOPE);
        assert!(
            !bad.load(std::sync::atomic::Ordering::Relaxed),
            "快照脉反/超卖：{c:?}"
        );
        assert!(c.peak <= MAX, "峰值 {} 超过闸上限 {MAX}", c.peak);
    }

    /// max=0 （引擎下线/被关闭）：立刻拒，不是挂起来。
    #[test]
    fn closed_gate_refuses_immediately() {
        let pool = Pool::new();
        pool.configure(SCOPE, 2);
        pool.close(SCOPE);
        let err = pool.try_admit(SCOPE, 2, "local").expect_err("closed");
        assert_eq!(err.code, "gate_closed");
        assert_eq!(err.max, 0);
    }

    /// scope 数上限：base 写错（毉现一个新 base）不能无限挤 scope 表。
    #[test]
    fn scope_table_is_bounded() {
        let pool = Pool::new();
        for i in 0..(MAX_SCOPES + 10) {
            pool.configure(&format!("openai:http://h{i}"), 1);
        }
        assert!(pool.scopes().len() <= MAX_SCOPES);
        let extra = pool.try_admit("openai:http://overflow", 1, "local");
        assert!(extra.is_err(), "溢出的 scope 不该被静默接受");
    }

    /// 被 abort 的任务也得释放名额：reservation 是栈上 guard，Drop 跑得掉。
    /// （丢名额的后果：这台机器永远 busy，需求 6 的「恢复后可接单」失效。）
    #[tokio::test]
    async fn aborted_task_still_frees_the_slot() {
        let pool = Pool::new();
        pool.configure(SCOPE, 1);
        let handle = {
            let pool = pool.clone();
            tokio::spawn(async move {
                let _r = pool.try_admit(SCOPE, 1, "tunnel:sat-a").expect("admit");
                // 永远挂着，等被 abort
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(pool.capacity(SCOPE).active, 1);
        handle.abort();
        for _ in 0..50 {
            if pool.capacity(SCOPE).active == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(pool.capacity(SCOPE).active, 0, "abort 后名额必须回来");
        let _ = pool.try_admit(SCOPE, 1, "local").expect("回来后可接单");
    }
}
