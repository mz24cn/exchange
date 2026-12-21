# 一套怎么跑起来测（0.1.11：中心 + 卫星在 x.ei.ac.cn，两份桩在**本地开发机**）

日期：2026-12-21。中心主机 `x.ei.ac.cn`（`iZ2ze7mhjzhpuldvp43qprZ`，内网 172.25.14.70）。
**`172.28.233.51` 已停用，本文之后出现的所有地址只写 `x.ei.ac.cn`。**

这份文档只做一件事：把「中心 + 一台卫星 + 两种桩」摆好，给你一条能反复测的路径，
并把测试时会撞到的坑提前写明（每个坑都有现象 / 根因 文件:行 / 绕法）。

**位置要说清（我此前说错过一次）：桩 = 本地开发机，不是服务器上。**
`x.ei.ac.cn` 上只有 `new-api`（中心）和 `satnetd`（卫星）两个常驻进程；
`stubd` 只是本地测试件，服务器上没有、也不该有（`ssh x.ei.ac.cn 'ps -C stubd'` 应当是空的）。
引擎（Ollama + GTX 1080）也在本地这台。

---

## 1. 版本一致性：首页上的 0.1.11 就是最新桩代码

| 检查 | 结果 |
|---|---|
| tag `v0.1.11` 指向 | `8bc0f7b feat(stub-rs)：桩侧消费中继（stub → 卫星 /v1/*），用中心登记的 apikey 付费` |
| `git log 8bc0f7b..HEAD -- stub-rs` | 只有 `f36cc74`（时序图文档），`stub-rs/` 下 **0 行代码改动** |
| `git diff --stat 8bc0f7b..HEAD -- stub-rs` | `stub-rs/packaging/CONSUMER-RELAY.md \| 12 ++++++++++++`（纯文档） |
| 中心清单 `https://x.ei.ac.cn/satnet-stub-manifest.json` | `version 0.1.11`，`download_base https://x.ei.ac.cn/satnet-stub-dist/` |
| 中心清单 linux-x86_64 | `stubd-0.1.11-linux-x86_64.tar.gz` sha256 `5dcde7a1…973946`，2 950 611 字节（整包重算比对通过） |
| 本机在跑的桩 | `stubd 0.1.11 (x86_64-unknown-linux-musl release 2026-12-20T13:35:38Z 8bc0f7b)` |

结论：**首页 0.1.11 == 最新桩代码**（同源 `8bc0f7b`），可以放心拿它测；桩代码在发版后没有再动过。

> 注意清单里那个 sha256 是 **tar.gz 整包**的哈希，不是解出来的 `bin/stubd` 的哈希，两者不该相等。

---

## 2. 摆好的东西（端口与文件）

**中心机 `x.ei.ac.cn`（只有这两个常驻进程）**

| 端口 | 谁 | 用途 | 配置/数据位置 |
|---|---|---|---|
| 3000 | new-api 容器（`satnet/new-api:v0.1.0-satnet-24`） | 中心 API、`/satnet/tunnel`、`/satnet/settle`、包分发 | `/opt/new-api/`，公网走 nginx `https://x.ei.ac.cn` |
| 19191 | satnetd（卫星 `sat-cn-main`） | **同一个口两面用**：`wss://…/satnet/tunnel` 供给隧道 + `https://…/v1/*` 消费入口 | `/etc/satnetd/config.toml`，账本 `/var/lib/satnetd/store/ledger.jsonl` |
| 19192 | satnetd | 诊断口（**仅环回**）：`/healthz` `/v1/models` `/metrics` | 同上 |

为什么 satnetd 要开两个口：19191 是**对外那一面**（隧道 + 消费入口，必须 TLS + pin）；
19192 是**只给自己看的另一面**（`/metrics` 会暴露模型名、路由与余额口径，绑到 0.0.0.0
就被 `problems()` 直接拒启动）。从公网打 19192 是 connection refused —— 这是设计，不是故障。
`/v1/models` 挂在 19191 上没问题：没有 `Authorization` 直接 401 `missing_credential`，
它不会把模型清单白送出去（诊断口上才有免鉴权的那份）。

**本地开发机（桩 + 引擎都在这台）**

| 端口 | 谁 | 用途 | 配置/数据位置 |
|---|---|---|---|
| 11434 | Ollama（GTX 1080 8 GiB） | 真跑模型的引擎（测的是 `qwen3:4b`，2.50 GB） | — |
| 19191 | 桩 B（**消费中继**） | 消费者侧入口 `http://127.0.0.1:19191`，往卫星付费转发 | `/root/satnet/stubd-consumer/config.toml` |
| 19291 | 桩 A（**供给侧**） | 把本机 GPU 挂成供给；本机入口 `http://127.0.0.1:19291` | `/root/satnet/stubd/config.toml` |

两个 19191 不打架：一个是**服务器上卫星的公网口**，一个是**本地环回的桩口**。
`19191` 恰好是 satnetd 和 stubd **共同的默认本地入口端口**（`stub-rs/src/config.rs`
`DEFAULT_LOCAL_LISTEN = 127.0.0.1:19191`，有测试 `local_entry_defaults_to_19191_and_is_overridable` 钉着），
所以「桩为什么不开 19191」的正常答案就是：**它默认就是 19191**。本轮之所以出现 19291/19292，
是我早先在这台机器上跑了一个开发用 `satnetd` 占了 19191、而两份桩又必须各占一个口 ——
那是当时的现场条件，不是设计。现在开发 `satnetd` 已经不在这台机器上，
消费中继桩已回到默认的 **127.0.0.1:19191**，供给桩留在 **19291**（两个进程不能共用同一个口）。

两份桩用的是**同一个二进制** `/root/satnet/stubd/bin/stubd`（0.1.11，从中心清单下载并核对过），
状态目录分开：`STUB_STATE_DIR=/root/.local/share/stubd`（A）与 `/root/.local/share/stubd-consumer`（B）。
桩 B 的付费凭据只从环境变量读：`SATNET_API_KEY=$(cat /root/satnet/relay-key.txt)`（中心 apikey，48 字节）。

启动脚本：`/root/satnet/stubd/start.sh`、`/root/satnet/stubd-consumer/start.sh`（各自写 pid）。

---

## 3. 三条可测路径（都实测过 200）

### 3.1 消费中继：桩 B → 卫星（这条是 0.1.11 的新东西）

```bash
KEY=$(cat /root/satnet/relay-key.txt)              # 中心签发的 apikey（48 字节）
curl -sS -m 120 http://127.0.0.1:19191/v1/chat/completions \
  -H "Authorization: Bearer $KEY" -H "Content-Type: application/json" \
  -d '{"model":"qwen3:4b","messages":[{"role":"user","content":"只回复 好"}],"max_tokens":16}'
```

判定是不是真走了卫星，看桩自己的计数（**不要只看 HTTP 200**——200 也可能是退回本机引擎）：

```bash
curl -sS -m 8 http://127.0.0.1:19191/healthz | python3 -m json.tool
#   "relay": {"mode":"auto","ok":3,"failed":0,"fallback_used":2,"sat_non2xx":2,
#             "targets":["sat-cn-main https://x.ei.ac.cn:19191 +pin"],
#             "token_env":"SATNET_API_KEY","token_set":true}
```

- `ok` 增加 = 这一发真在卫星上跑完；
- `fallback_used` 增加 = 这一发退回本机 Ollama（卫星那一路没成）；
- `sat_non2xx` 增加 = 拨通了但卫星回了非 2xx（401/403/404/413/429/503…），原因见桩日志 + 卫星日志。

卫星侧同刻应有一行（实测样例）：

```
[satnetd consumer] request_id=sat-cn-main-6b2897f8-3 account=satver-consumer end=StubEnd http=200
  usage_source=token:engine_claim prompt=20 completion=20 charge_micro=40 divergent=false
  body_bytes=252 ttft_ms=568 duration_ms=568
```

### 3.2 卫星直连：中心发的 apikey 直接打 19191

```bash
KEY=$(cat /root/satnet/relay-key.txt)
# 本机测（卫星叶子证书自建，需带 CA 或 -k）
curl -sS -m 120 -k -H "Authorization: Bearer $KEY" \
  https://x.ei.ac.cn:19191/v1/chat/completions -H "Content-Type: application/json" \
  -d '{"model":"qwen3:4b","messages":[{"role":"user","content":"只回复 好"}],"max_tokens":16}'
```

桩 B 不需要 `-k`：它内置卫星 CA（sha256 `793a5cbe…86fcf08`）并且照中心目录里的 SPKI pin 校叶子
（`sat-cn-main` 的 pin `22CSGP9xCxlv…`）。内置 CA 换了 = 发版事件，已装的桩必须重装。

### 3.3 供给侧本机入口：桩 A（不经卫星、不花钱）

```bash
curl -sS -m 120 http://127.0.0.1:19291/v1/chat/completions \
  -H "Content-Type: application/json" \
  -d '{"model":"qwen3:4b","messages":[{"role":"user","content":"本机入口"}],"max_tokens":16}'
curl -sS -m 8 http://127.0.0.1:19291/v1/models        # 可服务模型：qwen3:4b
```

19291 环回口不设鉴权，且和供给隧道**共用同一个引擎并发闸**（`max_concurrency=2`）——
自己压测时别把两条路同时打满，会互相排队。

---

## 4. 看账的三个地方

```bash
# 卫星自己（19192 仅环回）
ssh x.ei.ac.cn 'curl -sS http://127.0.0.1:19192/healthz | python3 -m json.tool'
#   directory{epoch,accepted,rejected,trusted}  credentials{epoch,entries}
#   settlement{attached,ack_seq,ledger_rows,pending_rows,center_fail_streak,gate_closed}
#   tunnels models billing{balance_micro,spent_micro} mode=local-test

# 卫星为什么记/为什么没记
ssh x.ei.ac.cn 'journalctl -u satnetd --since "-10 min" --no-pager | grep -E "consumer|settle|lease|meter"'

# 中心收了什么（中心机环回，Bearer 用 SATNET_SETTLE_TOKEN）
ssh x.ei.ac.cn 'journalctl -u satnetd --since "-10 min" --no-pager | grep 批次已投递'
```

卫星本地账本：`/var/lib/satnetd/store/ledger.jsonl`（逐请求落、带 hash 链），
投递队列：`/var/lib/satnetd/store/settlement/outbox.jsonl`。中心的水位是 `accepted_through_seq`。

---

## 5. 当前闸门状态：**记证据，不落付费账**

| 开关（中心 options 表） | 现值 | 含义 |
|---|---|---|
| `satnet.directory_enabled` | `true` | 中心签目录（kid `satdir-cn-2026a`，ttl 86400，epoch 现为 **4**） |
| `satnet.credentials_enabled` | `true` | 中心发消费凭据快照（`satnet_credentials` 里 1 条：`sat-cn-main` × `satver-consumer`，quota_micro 500 000；快照 epoch 现为 **4**，TTL `credentials_ttl_secs` 默认 900 s） |
| `satnet.settle_token_enabled` | 未设 → **false** | 卫星的计量口径 `token_enabled=false` → 请求照做、账照记，但 `money_state=none`、`skip_reason=sat_declared_not_settleable` |
| `satnet.lease_max_quota_per_sat` | 未设 → **0** | 配额租赁闸门关着（`lease_gate_closed`），不给 lease 额度 |
| `satnet.clearing_enabled` | **false** | 不清算（中心收账但不结） |
| `satnet.meter_enforce_at_gateway` | `false` | 中心自己转发的代理路（渠道口径）不做执行前计量 |
| `satnet.settle_price_version` | `prices-2026-12` | 计价版本（卫星落账要带） |
| 卫星 `lease_enforce` | `false` | 卫星不因缺租约拒单 |
| 卫星 `lease_accounts` | 注释掉了 | 对触发条件**没有**影响：要照顾的账户还包括流量里学来的（见坑 3） |
| 卫星 `[center].retry_backoff_ms` | 1000（默认快节奏） | ts 封顶修好后就不靠它保命了；本轮故意留快节奏压这条路径 |

所以你现在测到的是：**推理能通、账能记、批次能投递并被中心收账**，
但**不会真扣中心账户额度、不会给供给侧入账**。要把钱那条路打开，需要
`settle_token_enabled` + `lease_max_quota_per_sat` + `clearing_enabled` 三个一起开——
这是动生产账户余额的操作，等你点头再开。

---

## 6. 本轮撞到的三个坑（现象 / 根因 / 绕法）

### 坑 1：桩重启后消费中继"没有候选卫星"，直到中心换 epoch

- 现象：`relay{targets:[]}`，日志 `当前候选卫星 0 台（目录还没给出候选）`，每发都 `fallback_used++`；
  可 `stubd --print-dir` 又说 `缓存目录可用：epoch=2 entries=1`，看着像有目录。
- 根因（两处叠加，都在 `stub-rs`）：
  1. 已接受 epoch 持久化在 `<dir_cache>.epoch` 水位文件里（`main.rs:1591-1595`），中心同一份目录
     再发一次就被判成回放：`satdir.rs:163` "epoch {got} 不高于已接受的 {have}（旧目录回放）"。
     中心不主动换 epoch（只有状态变化才 bump），所以重启后**最长一个 ttl（现在 24 h）之内**都拒。
  2. 中继候选只在"目录被接受"那条分支灌进去（`main.rs:1186-1188 r.set_targets(relay_targets(&a))`），
     缓存加载不灌。于是 epoch 被拒 = 中继候选为空。
- 现在的绕法（任选一）：
  - 中心 bump 目录 epoch：
    `docker exec postgres psql "$SQL_DSN" -c "update satnet_directory_state set epoch=epoch+1;"`
    桩下一轮（≤ `dir_refresh_secs`，现在 300 s）就接受并打 `目录 epoch=N（源 center）可拨 1 条`；
  - 或者删水位文件：`rm /root/.local/share/stubd-consumer/satdir.json*` 再起桩。
- 建议的修法（要不要做、什么时候发版你定）：同一 epoch 且未过期应视为"没变化"而不是回放
  （只有**更小** epoch 才拒），并且启动时把缓存目录灌一次中继候选。

### 坑 2：satnetd 重启后约 1 分钟内，付费请求被 503 挡在执行前

- 现象：刚重启的卫星，消费请求回 503（桩里 `卫星这一路回 503 且没有吐字节给调用方 → 退回本机引擎`）。
- 根因：重启后 satnetd 先用"上一轮恢复的能力口径"，日志写 `字段不齐：只作降级下限，扣费入口在执行前拒`；
  等中心的 `settle_hello_ack` 把口径声明回来（`[satnetd meter] 中心声明计量口径：proto=satset/2 token_enabled=…`）
  才放行。本轮实测这条声明在重启后约 85 s 到达。
- 绕法：`systemctl restart satnetd` 之后**等 1 分钟**再打付费流量；或看 `journalctl -u satnetd | grep 中心声明计量口径`
  出现了再测。

### 坑 3：lease 握手每秒重试会把卫星自己的结算握手一起搞死（本轮最疼的一个）

- 现象：`[satnetd lease] 预租/握手失败：中心拒绝凭据: auth_failed`，几百次之后
  `[satnetd settle] 停闸：中心拒绝结算凭据: auth_failed（不再投递，需人工对账）`，
  `center_fail_streak` 冲到十几万，投递全停。
- 根因：卫星的握手时间戳是**进程内单调递增**（`satnet-rs/crates/satnetd/src/center.rs:84-96`，
  `LAST_HELLO_TS`：`next = if now > cur { now } else { cur + 1 }`），**不封顶**。
  中心的新鲜度窗口是 300 s（`new-api/satnet/satset.go:319-345 noteHelloTs`，`SettleClockSkew` 默认 300）：
  ts 比中心时钟快过窗口 → 回执 **`auth_failed`**（不是可重试的 `hello_ts_replay`）。
- 触发条件（核对过代码，不是"重试太快"这么简单）：**队列空的时候结算循环也会跑一轮租约/握手**，
  节奏由 `poll_ms`（生产 500 ms）决定，`retry_backoff_ms` 管的是投批次那条路；
  要照顾的账户 = `[center] lease_accounts` ∪ **流量里学来的计费账户**
  （`state.rs:1257 lease_accounts()`），所以把 `lease_accounts` 注释掉**挡不住**——
  只要有一发付费请求进来，账户就进了集合，循环又开始每 500 ms 握手一次。
  中心在闸门关着时（`lease_gate_closed`）一律拒 → 每次 ts +1 → 约 150 秒就越窗 →
  连结算握手也被 `auth_failed` 挡掉，自己维持自己的故障（只有重启进程才复位）。
  本轮实测：11:09 重启，11:19 又停闸，`center_fail_streak` 364；早上那一轮冲到过十几万。
- **已修（代码，不是配置）**：`satnet-rs/crates/satnetd/src/center.rs` 里
  `hello_ts()` 拆成 `next_hello_ts(now, cur)` 并加顶 `HELLO_TS_MAX_AHEAD_SECS = 60`：
  撞顶后重复的是同一个 ts（撞回**可自愈**的 `hello_ts_replay`），而不是永远越界的 ts
  （撞回**不可自愈**的 `auth_failed`）。为什么这样取舍：中心两种回执后果不对等 —
  `hello_ts_replay` 等一秒就好，`auth_failed` 是把注册侧记成凭据不对、本机再也进不去。
  新增三条测试（`ts_tests`）：一秒内连发要错得开、被中心连着拒时绝不越窗、墙钟追上来后 ts 贴回真实时钟。
- 部署与验证：`cargo build --release -p satnetd` 的新二进制已换到 `x.ei.ac.cn:/usr/local/bin/satnetd`
  （旧文件备份在 `/root/satnet-backup/satnetd.before-hello-ts-clamp.<时间戳>`）。
  换完后把 `retry_backoff_ms` 退回 **1000**（就是要压这个自愈路径），连打 6 发付费请求
  （让卫星学到计费账户、租约循环开始空转）：12 分钟窗口内 `auth_failed`/停闸 **0 条**，
  `attached=true gate_closed=false center_fail_streak=0`，批次照投（seq 追到 14）。
- 节奏这条**已修**（见坑 5）：中心持续拒约时按 `retry_backoff_ms → 30 s` 退避，
  纯刷快照的轮按凭据剩余寿命的一半定节奏，不再按 `poll_ms` 猛撞。

---


### 坑 4：租约轮不刷快照 → 凭据一过期，19191 全站 403，而且**不会自愈**

- 现象：`https://x.ei.ac.cn:19191/v1/models` 与推理都回 `403 expired_credential`
  （桩侧看到的是 `sat_403` → `fallback_used++`）。但卫星 `/healthz` 上
  `attached=true`、`center_fail_streak=0`，看上去一切正常；`credentials` 里
  `epoch=2`、`usable_until` 早已过、`stale_offline=true`。
- 根因：中心把凭据快照 epoch 从 2 顶到 3，但**卫星看不见**。空队列时结算循环只跑租约连接，
  而租约连接的 `settle_hello` 里 `wants_dir=false / wants_cred=false`
  （`satnet-rs/crates/satnetd/src/center.rs`，0.1.11 及之前）—— 中心只对显式声明的能力发帧，
  于是 `settle_cred_get` 永远不会发出。快照 TTL 900 s（中心 `satnet.credentials_ttl_secs`）
  + 离线宽限 ≤3600 s 一到，本机把**所有中心签发的消费 key** 判成过期。
- 为什么难查：这条路上**没有任何失败日志**。没去问 = 不会错，`center_fail_streak` 也不涨。
- **已修（代码）**：`lease_exchange` 现在也声明 `wants_dir/wants_cred`（配了中心公钥才 true），
  ack 之后走与结算连接**同一份** `pull_snapshots()`，不复制一遍语义。
  新增 `crates/satnetd/tests/cred_on_lease_round.rs` 钉住三件事：租约轮要取回快照、
  空账户那一轮也要取回快照、中心没开凭据就不白要一帧也不谎报 `wants_*`。
- 实测：换二进制后 **15 s** 内 `[satnetd cred] 已应用中心凭据快照 epoch=4 生效=1 摘除=1
  usable_until=+4500s fresh=true`，`credentials{epoch:4, center_epoch:4, center_authoritative:true}`，
  19191 直连与消费中继都回到 200。
- 另注意语义：**装载即换血**。中心这一版没给的 key 在这台机器上立刻失效
  （`摘除=1` 就是把本机 TOML 里那条 `consumer_token` 摘掉了）—— 开了中心凭据就别再指望本地手写 key。

### 坑 5：坑 3 的补丁带来第二个坑 —— 撞顶时重复发同一个 ts

- 现象：坑 3 修完（封顶 `now+60`）之后，journal 里出现每秒一条
  `[satnetd lease] 预租/握手失败：… hello_ts_replay: 握手 ts 已被使用过（重放）: ts=…`。
- 根因：封顶之后 `next_hello_ts` 返回 `min(cur+1, now+60)`，**已经顶住时两者相等** →
  同一秒内第二次握手拿到**同一个 ts**。中心的判据是
  `WHERE id=? AND (last_hello_ts <> ? OR last_hello_at < now-300)`
  （`new-api/satnet/satset.go:313-344 noteHelloTs`）：同一个注册 satellite 的同一个 ts 再用一次
  且上次握手还在新窗内 → `hello_ts_replay`。`poll_ms=500` 一秒两轮**必然**互撞。
  危害不是日志：握手拿不到 ack，就**拿不到 `cred_epoch`/`dir_epoch`**，快照与计量事实刷不回来
  → 正好把坑 4 钉死。
- **已修（代码）**：`next_hello_ts` 撞顶返回 `None`；`try_hello_ts() -> Option<String>`，
  `hello_ts_ready()` 等墙钟跨秒再取，**绝不重复 ts**。测试 `hammering_a_refusing_center_never_leaves_the_window`
  额外断言「撞顶后第二次必须 `None`」（旧写法会在这里放行重复 ts）。
- 顺带把节奏收住（坑 3 遗留）：中心持续拒约时 `idle_backoff` 指数退到 30 s；
  没有租约账户、只为刷快照的那一轮按**本机凭据剩余寿命的一半**定间隔（夹在 `poll_ms` 与 30 s）。
- 还有**没修**的：闸门被 `close_settlement_gate` 关掉时，那条 10 s 慢轮询不做快照刷新 ——
  即「结算凭据被拒」期间消费凭据也一起停止回血。要不要让停闸期间仍走一次控制面心跳，
  是个策略问题（停闸语义 = 等人工对账），先记下不动。

### 坑 6：`qwen3:4b` 这类带 thinking 的模型，经卫星会返回**空 content**

- 现象：三条路都 200，`usage.completion_tokens=300`，但 `choices[0].message.content=""`。
- 根因：Ollama 把思考放在 `message.thinking`（本地 `POST /api/chat` 直连同样如此），
  300 token 预算全花在 thinking 上就没正文了；而卫星的 OpenAI 兼容层**没有把 `thinking`
  映射成 `reasoning_content`**，客户端于是两头看不见。
- 结论：这不是链路故障，是**模型适配 + 计量口径**问题。给消费者之前要么映射 `thinking`，
  要么在计费/质量口径里把 thinking token 说清楚（现在它按 engine_claim 全额计费）。

## 6.5 本轮收口时这台机器上的数（12:5x–13:0x CST）

```
卫星 sat-cn-main（19192 环回 /healthz）
  dir      epoch=4 center_epoch=4 entries=1 trusted=true
  cred     epoch=4 center_epoch=4 entries=1 usable_until=+3702s center_authoritative=true
  settle   attached=true ack_seq=23 ledger_rows=23 pending_rows=0
           center_fail_streak=0 gate_closed=false metering_basis=evidence_only
  tunnels  2   models 1   mode=local-test
本地消费中继桩（127.0.0.1:19191 /healthz）
  relay    mode=auto ok=3 failed=0 fallback_used=0 sat_non2xx=3
           targets=['sat-cn-main https://x.ei.ac.cn:19191 +pin']
```

三条路同一时刻都是 HTTP 200：`x.ei.ac.cn:19191` 直连、`127.0.0.1:19191` 中继 → 卫星、
`127.0.0.1:19291` 供给桩本机入口。`sat_non2xx=3` 是坑 4 期间留下的（换二进制之前），
换完之后 `ok++` 且 `fallback_used` 不再动。

**手动改中心 DB 的那两处，记下来别当成正常运维路径**：本轮为了逼桩与卫星重新取一遍，
把 `satnet_directory_state.epoch` 顶到 4、`satnet_credential_state`(sat-cn-main) 的 epoch 顶到 3。
部署中的中心镜像（`v0.1.0-satnet-24`）**没有**暴露这两个 epoch 的管理接口
（`/api/satnet/admin/satdir/preview`、`/api/satnet/admin/credentials`、`/api/satnet/admin/nodes`
探测都是 Invalid URL），所以只能 psql。要长期这么干就先补管理口，别把 psql 当流程。

## 7. 重启顺序（照着做，少踩坑）

```bash
# 中心机
ssh x.ei.ac.cn 'systemctl restart satnetd'          # 然后等 60s（坑 2）
# 本地开发机两份桩（服务器上没有 stubd，别在服务器上 pkill）
pkill -f stubd; sleep 2
/root/satnet/stubd/start.sh
/root/satnet/stubd-consumer/start.sh                # 若中继 targets 为空 → 坑 1 的绕法
```

两份桩的 `node_id` 由中心分配（不在桩配置里写），重启后可能换一个新 id，卫星上的隧道名也会变——
排查时以卫星日志里的 `已接入 …/node_id=auto-…` 为准。

---

## 8. 这张表里**还没有**的东西（别误判成"能上线"）

- 只有 1 台卫星、1 台供给桩：多卫星选择、份额、区域/时区定价都没被测到；
- 付费闸门（第 5 节）没开：账只是证据账，跨账户守恒还没跑到；
- 卫星仍是 `mode = local-test`（配置里有本地 `consumer_token`）；
- 自消费拦截：这台机器**既是供给又是消费**，自路由/自消费的拦截行为值得单独测一轮；
- 凭据快照开着的时候，卫星**必须**能连上中心：连不上 = 快照过期 = 消费者全 403（坑 4）。
  这条在纯 P2P 口径下是「降级继续跑」，在中心签发凭据口径下是**硬依赖**；两者不能混着说。
- `qwen3:4b` 这类 thinking 模型经卫星会返回空 content（坑 6）：能通、能计费，但不好用；
- 模型命名：`[[engines]]` 必须给出稳定名字（Ollama 的 `qwen3:4b` 可以；llama-server 用文件名、
  vLLM 用 `--served-model-name`）。桩日志里"上报空模型清单"就是名字取不出来，中心会把这台机器的清单清空不再路由。

---

## 9. 开发机这边：`ar`/`nm` 段错误，release 构建靠 `scripts/pyar.py` 绕

改完 satnetd 要能编出来才算修好。这台开发机（WSL2，内核 6.18.58.1-microsoft-standard）现在是这样：

| 命令 | 结果 |
|---|---|
| `nm <任意 .o>`、`ar cq`、`ar cqD`、`ar s`、`ar rc` | **SIGSEGV** |
| `ar rcS`（不建索引那条路） | 正常 |
| `readelf -sW`、`objdump -t/-h`、`ld -r`、`strip`、`gcc` | 正常 |
| 重装 binutils（2.42-4ubuntu2.11 → .12）、`llvm-ar-18`、`x86_64-w64-mingw32-ar`、`aarch64-linux-gnu-ar` | 一样崩 |

结论：**不是某个包的文件坏了**（`dpkg -V binutils libbinutils` 都校验通过），是这台机器上
「读符号 / 建归档索引」这条路径整体在段错误。表现就是 `cargo build --release` 卡在 ring 的 C 汇编归档：

```
error occurred in cc-rs: command did not execute successfully (signal 11 (core dumped)):
  "ar" "cq" ".../build/ring/.../libring_core_0_17_14_.a" <29 个 .o>
```

`cargo test` / debug 构建看起来没事，是因为 12 月 19 日那次成功构建的 debug 缓存还在
（缓存里的 `.a` 是当年真 `ar` 写的）；一旦要重编 ring，release 就死。

绕法：`scripts/pyar.py`（本仓库内，纯 python、不额外装东西）。要点是 cc-rs 归档只有两步
（cc-1.14.0/src/lib.rs:4363 附近）：先试 `ar cqD <dst> <objs…>`，再 `ar sD <dst>` 建索引 ——
所以 pyar 只要把 GNU 归档格式和 `/` 符号索引写对就行。本机验证过：pyar 建的归档
能被 `ld` 接受并链接运行（`ar cq` 不带索引时 `ld` 会直接报错
"archive has no index; run ranlib to add one"，所以索引必须自己写）。用法：

```bash
cd satnet-rs
export PATH="$HOME/.cargo/bin:$PATH" CARGO_TARGET_DIR=/tmp/satnetrs-target   # ext4，别在 drvfs 上编
export AR=/cc/exchange/scripts/pyar.py AR_x86_64_unknown_linux_gnu=/cc/exchange/scripts/pyar.py
cargo build --release -p satnetd      # 49 秒过
```

pyar 的边界写在文件头部注释里：只认 ELF 成员、不写 BSD `__.SYMDEF`、索引是 32 位偏移格式、
同名符号只记第一次。**它是本机联调工具，不是 binutils 的替代品，也不进任何发布产物**。
下次这台机器的 binutils 修好了，把 `AR=` 撤掉即可（撤之前先跑一遍不带 `AR` 的构建确认）。
