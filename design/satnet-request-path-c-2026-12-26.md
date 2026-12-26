# SatNet：一次 `POST https://x.ei.ac.cn/v1/chat/completions` 的完整链路（2026-12-26 实况）

> 触发问题：「我现在请求的是 https://x.ei.ac.cn/v1，用 qwen3.8-flash-next 能正常推理。
> 它的请求链路是如何的？从 443 然后内部走到卫星，再走到桩、引擎？」
>
> 这份文档只描述**当前生产真正在跑的那条路**（中心 → 卫星 → 桩 → 引擎，代号「路径 C」）。
> `design/satnet-inference-execution-sequence.md`（0.1.11）写的是链路 A（中心直拨桩隧道）
> 和桩侧本机消费中继，那两条**现在都不承载线上流量**——第 6 节说怎么确认这一点。

---

## 0. 七个参与者，各自攥着什么

| # | 参与者 | 位置 / 端口 | 攥着什么 | 代码 |
|---|---|---|---|---|
| 1 | 客户端 | 公网 | 用户自己的 api-key（`sk-…`） | — |
| 2 | nginx | `x.ei.ac.cn` 443（TLS1.2/1.3, http2） | 通配证书、600s 读写超时、256m body、WS upgrade 变量 | `/etc/nginx/conf.d/x_ei_newapi.conf` |
| 3 | 中心 relay | 容器内 `127.0.0.1:3000`（**只有入回环**） | 用户鉴权、余额/quota、渠道与 abilities 选择、计费 | new-api `router/relay-router.go` → `relay/` |
| 4 | 中心 satnet 内部代理 | 容器内 `:3101`，路径 `/n/<url_key>/v1/...` | 渠道 key 复核、**供应闸门**、satmeter 前置闸门、出站身份、独立重算 | `satnet/proxy.go:158` `satnet/satforward.go` |
| 5 | 卫星 satnetd | 宿主机 `0.0.0.0:19191`（自签 TLS） | satcred/1 凭证快照、satnodes/1 准入名册（含供应闸）、账本、计价口径、租约 | `crates/satnetd/src/consumer.rs` `ingress.rs` |
| 6 | 桩 stubd | 各家 GPU 机器（0.1.25，musl） | link_secret、本机引擎地址、模型清单、并发数 | `stub-rs/src/relay.rs` `session.rs` |
| 7 | 引擎 | 每台 `localhost:11434`（Ollama）/ `localhost:18080`（OpenAI 兼容） | 真正的 token | — |

线上四台桩（`provider_nodes`）：

```
node-56c5abeeaf02  cc-gtx1080   ch70  ollama  localhost:11434  models: qwen3:4b
node-9ef31b440a5e  116-rtx5090  ch71  openai  localhost:18080  models: qwen3.8-flash-next-iq3_s
node-ab4f98f0a7e1  112-rtx4090  ch72  openai  localhost:18080  models: qwen3.8-flash-next-iq3_s
node-308b6c9f4f6e  27-4U        ch73  openai  localhost:18080  models: qwen3.8-flash-next-iq3_s
```

卫星只有一颗：`sat-cn-main`，登记端点 `wss://x.ei.ac.cn:19191`，`trust_tier=verified`、
SPKI pin 已登记、`weight=100`（`satellite_endpoints`）。

---

## 1. 主时序（成功路径，流式）

```
客户端          nginx:443      中心 relay:3000     内部代理:3101      satnetd:19191        stubd         引擎
   │                │                 │                  │                 │                │             │
   │ POST /v1/chat/completions        │                  │                 │                │             │
   │ Authorization: Bearer sk-…       │                  │                 │                │             │
   ├───────────────►│ TLS 终止、H2 转 1.1                │                 │                │             │
   │                ├────────────────►│                  │                 │                │             │
   │                │   X-Forwarded-* / Host 透传        │                 │                │             │
   │                │                 │ ① TokenAuth：认 sk-…、查余额/分组  │                │             │
   │                │                 │ ② abilities(model,group) → 渠道   │                │             │
   │                │                 │    channel 72 base_url=http://127.0.0.1:3101/n/d634…  │            │
   │                │                 ├─────────────────►│ ③ 渠道 key 复核 │                │             │
   │                │                 │  X-Satnet-User-Token-Id: <token id>                  │             │
   │                │                 │                  │ ④ hub.byUrlKey → nil（链路 A 已关）│            │
   │                │                 │                  │    ⇒ 走 roundtripSatellite         │             │
   │                │                 │                  │ ⑤ satForwardRoute：                │             │
   │                │                 │                  │    LiveSatelliteForNode(node-ab4…) │             │
   │                │                 │                  │    PickSatelliteEndpoint → wss→https            │
   │                │                 │                  │ ⑥ 供应闸第二道：model 被明确停过 → 404 │        │
   │                │                 │                  │ ⑦ satMeterRelayPre：satmeter 口径 + 证据行 │        │
   │                │                 │                  │    （生产 meter_enforce_at_gateway=false：
   │                │                 │                  │     口径不符也放行，只落一行 meter_reject；
   │                │                 │                  │     它拦的是 satset 清算，拦不住 relay 付款）
   │                │                 │                  │ ⑧ 出站身份 = **请求者本人的 key**（从库里取明文）  │
   │                │                 │                  ├────────────────►│ POST https://x.ei.ac.cn:19191/v1/chat/completions
   │                │                 │                  │  SPKI pin 校验（不认 CA）│  Authorization: Bearer sk-…（同一个）
   │                │                 │                  │  X-Satnet-Request-Id: satfwd-…     │             │
   │                │                 │                  │  X-Satnet-Timeout-Ms: <exec 预算>  │             │
   │                │                 │                  │                 │ ⑨ authenticate：satcred/1 里的 key 摘要 │
   │                │                 │                  │                 │ ⑩ draining / 结算卡住 / 租约 / 计量口径 四道闸 │
   │                │                 │                  │                 │ ⑪ 幂等键 claim（重复 → 409）    │
   │                │                 │                  │                 │ ⑫ 本地额度 reserve             │
   │                │                 │                  │                 │ ⑬ pick_supply：registry.candidates(model, account) │
   │                │                 │                  │                     过滤 NoModel/SupplyOff/Draining/Busy/ScopeLeased │
   │                │                 │                  │                     排序 weight↓ → free↓，取第一个能 claim_slot 的 │
   │                │                 │                  │                 ├────────────────►│ stun/0 文本帧 req│
   │                │                 │                  │                 │   method/path/headers/body_sha256/deadline/sid │
   │                │                 │                  │                 │                 │ ⑭ path_allowed │
   │                │                 │                  │                 │                 ├───────────────►│ /v1/chat/completions
   │                │                 │                  │                 │                 │                │ stream=true
   │                │                 │                  │                 │◄────────────────┤ resp_head + resp_body×N + resp_end(usage)
   │                │                 │                  │◄────────────────┤ SSE 原样透传（chunk 立即可得）    │             │
   │                │                 │◄─────────────────┤ ⑮ pumpSatResponse：逐 chunk flush + 喂 CompletionMeter │            │
   │                │                 │                  │ ⑯ satMeterRelayPost：中心**自己**再数一遍 completion │            │
   │                │                 │ ⑰ relay 层照常计费（service.SettleBilling）→ logs type=2、扣 quota      │            │
   │◄───────────────┤ SSE done        │                  │                 │                │             │
   │                │                 │                  │                 │ ⑱ 账本行落盘 → satset/2 批量上报中心 │            │
   │                │                 │                  │                 │    ws://127.0.0.1:3000/satnet/settle │            │
```

同一条链路的 mermaid 版（贴进任何 mermaid 渲染器可用）：

```mermaid
sequenceDiagram
    autonumber
    participant C as 客户端
    participant N as nginx 443
    participant R as 中心 relay 3000
    participant P as 内部代理 3101 /n/&lt;url_key&gt;
    participant S as 卫星 satnetd 19191
    participant D as 桩 stubd
    participant E as 引擎 18080/11434

    C->>N: POST /v1/chat/completions (Bearer sk-…)
    N->>R: HTTP/1.1 + X-Forwarded-*
    R->>R: TokenAuth + abilities(model,group) → channel 72
    R->>P: 同一路径，Authorization=渠道key，X-Satnet-User-Token-Id
    P->>P: hub.byUrlKey=nil ⇒ 走路径C（中心→卫星）
    P->>P: satForwardRoute: 可见性 + satellite_endpoints(wss→https)
    P->>P: 供应闸（明确停过→404）+ satMeterRelayPre（口径不符→400）
    P->>S: POST https://x.ei.ac.cn:19191/… Bearer=**请求者本人的key**，SPKI pin
    S->>S: authenticate(satcred/1) → 四道闸 → 幂等 → reserve → pick_supply
    S->>D: stun/0 req 帧（走桩主动建立的 /satnet/tunnel WSS）
    D->>E: POST /v1/chat/completions (stream)
    E-->>D: SSE chunks
    D-->>S: resp_head / resp_body×N / resp_end(usage)
    S-->>P: SSE 透传（TTFT 真测）
    P->>P: pumpSatResponse + satMeterRelayPost（中心独立重算）
    P-->>R: 响应体 + usage 证据行
    R->>R: SettleBilling 扣 quota，写 logs
    R-->>C: SSE done
    S->>R: satset/2 批量上报（凭证+账本）→ 结算/铸币判决
```

---

## 2. 每一跳的代码位置（要改就改这里）

| 步骤 | 代码 | 一句话 |
|---|---|---|
| ①② 鉴权+选渠道 | `router/relay-router.go` → `middleware/auth.go` → `relay/relay_adaptor.go` | 标准 new-api 路径，satnet 不参与选路 |
| 渠道 base_url 识别 | `satnet/config.go IsRelayProxyBaseURL()` | 只要 base_url 是 `http://127.0.0.1:3101/n/…` 就认定是 satnet 渠道 |
| 递 token id | `relay/channel/api_request.go:65-81` | 只递 `X-Satnet-User-Token-Id`（**不递明文 key**，明文由代理从库里取） |
| ③④⑤ 分叉 | `satnet/proxy.go:158-246` | 隧道在→链路 A；隧道不在且路径 C 可用→`roundtripSatellite`；都不行→503 带 reason |
| ⑥ 供应闸 | `satnet/proxy.go:61 supplyBlocked` + `satforward.go:291` | 两条路都要过，换路绕不过去 |
| ⑦ 计量闸门 | `satnet/satmeter_relay.go:49` | 执行前 400，落 `sat_meter_evidence`（含被拒的） |
| ⑧ 出站身份/预算 | `satforward.go:345-380` | 身份=本人 key；预算 head/exec 分开，来自节点披露的 cold/sla |
| ⑨⑩⑪⑫⑬ 卫星准入与选路 | `satnetd/src/consumer.rs:1523 inference()` 起 | 四道闸全在**执行前**；选路在 `pick_supply` → `satnet-core/src/registry.rs:408 candidates` |
| 隧道建立（桩→卫星） | `satnetd/src/ingress.rs`、`stub-rs/src/session.rs` | 19191 上 `/satnet/tunnel` WSS upgrade，`Bearer <link_secret>` ≥16 字符 + 首帧 `hello{proto: stun/0}` |
| ⑭ 桩派发到引擎 | `stub-rs/src/relay.rs:156 path_allowed` `189 build_request` | 白名单路径；一条请求一条连接（`connection: close`），不带本机 token |
| ⑮⑯ 回程与独立重算 | `satforward.go:503 pumpSatResponse` `satmeter_relay.go:111` | 逐 chunk flush（TTFT 是真测的）；中心自己数 prompt/completion，桩自报只作对照 |
| ⑱ 结算 | `satnet/satset*.go` ↔ `satnetd/src/center.rs settle` 帧 | 卫星账本上行，中心判决（凭证/租约/价格版本下行同一条 WS） |

---

## 3. 时间预算与线上生效开关（`options` 表实测）

```
satnet.sat_forward_enabled        = true    ← 路径 C 的开（代码默认 false，靠运营显式打开）
satnet.sat_forward_view_fresh_secs= 600     ← 「谁看着这台节点」的水位（默认内置 180）
satnet.direct_tunnel_enabled      = false   ← 链路 A 的闸门：中心不再接受桩直连
satnet.meter_enforce_at_gateway   = false   ← 见下方「注意」
satnet.settle_token_enabled       = true    price_version = prices-2026-12
satnet.meter_spec_digest          = 6e2422542507ea99…
未登记的项走内置默认：head 120s / exec 900s / in-flight 256

nginx  proxy_read_timeout 600s / proxy_send_timeout 600s   ← 最外层，比中心 exec 短
中心    head 预算  = 首字节预算，取「内置 120s」与节点披露 sla_ttft_ms/cold_start_ms 的最大
                    （cc-gtx1080 报 cold_start_ms=120000，其余三台 0）
中心    exec 预算  = 900s，head 超过它时抬到 head+2s，经 X-Satnet-Timeout-Ms 传给卫星
中心    请求体     = Cfg().MaxBodyBytes（超 → 413）
卫星    call head / total_timeout_secs = 600（背压 8s，出队超时 → 503 tunnel_queue_full）
卫星    隧道出站队列 4096 帧 / 32 MiB（满 → 丢，别堆）
桩      engine_timeout_ms（打到本机引擎的读超时）
```

**注意 `meter_enforce_at_gateway=false`**：第⑦步在生产上**不是硬拦**——口径覆盖不到的请求
仍然放行，只是那一行证据带 `meter_reject`、永不参与结钱（`satmeter_relay.go:65`）。
图上画成「400 拦下」是代码的默认形态，不是当前生产形态。

超时的**语义差别**要记住：中心 head 超时 → `504 ErrTimeout` 且**已花的算力没人赔**
（`recordUsageEvent` 记 timeout 行）；卫星 total 超时 → 仍是**一行已计量账**；
桩那边引擎 4xx/5xx → 卫星按 upstream 错误透传，不重试。

---

## 4. 端口实况（`ss -ltnp` + `ss -tnp`，2026-12-26 12:3x）

```
中心容器   127.0.0.1:3000   只有回环，公网打不进来
内部代理   容器内 :3101      只监听容器网段，渠道 key 仍要验（防本机其它进程白嫖）
卫星数据   0.0.0.0:19191    TLS 自签 leaf（tls_served=17），消费入口 + 桩隧道入口同一个端口
卫星诊断   127.0.0.1:19192   /healthz /status /metrics，不对外
桩 → 卫星   ESTABLISHED ×4    来自 223.166.135.136 / 116.235.226.203(×2) / 140.206.123.146
中心 → 卫星  hairpin          拨的是登记名 https://x.ei.ac.cn:19191（绕 nginx，走 SPKI pin）
                              实测：中心机本机内网地址:随机源端口 → x.ei.ac.cn:19191（A 记录会随迁移变，别抄 IP）
                              即中心从自己的内网地址绕公网回来，抓包时别把它当成外部流量
```

一句话：**数据面只有一个公网端口 19191**，控制面（443 上的 `/satnet/settle`、
`/satnet/directory`、`/satnet/enroll`、`/api/satnet/provider/*`）全在 nginx 后面。

---

## 5. 这次请求的实测数字（`logs` / satnetd `/metrics`）

```
最近三次（渠道 72 = 112-rtx4090，流式）
  12:31:17  qwen3.8-flash-next-iq3_s  use_time 10s  quota 423
  12:31:50  qwen3.8-flash-next-iq3_s  use_time  6s  quota 233
  12:32:29  qwen3.8-flash-next-iq3_s  use_time  4s  quota 155
nginx      POST /v1/chat/completions 200，body 44 KB – 160 KB

satnetd（卫星累计）
  tunnels=4  consumer_ok=263  consumer_rejected=138  consumer_auth_rejected=0
  consumer_timeout=2  ledger_rows=366  ledger_charge_micro=15,840,064
  settlement_rows_accepted=268  settlement_batches_ok=251
  money_cleared=0  ← 钱**没结出去**（结算闸门关闭：卫星自报 meter_token_gate_closed，
                      中心按「可自愈」推迟判决，见 satset 的 deferred id=89）
```

`consumer_auth_rejected=0` 是关键：说明中心以**请求者本人 key** 出站这条身份路线是通的
——satcred/1 快照里已经有这把 key 的摘要，卫星认得它。

---

## 6. 怎么确认「现在走的是 C 不是 A」

```
option satnet.direct_tunnel_enabled = false   ← 链路 A 是**被关掉的**，不是碰巧没人连
      （satnet/tunnel.go:171 在准入处就拒绝升级；satnet/proxy.go:367 是第二道）
option satnet.sat_forward_enabled  = true     ← 路径 C 的开（代码默认 false）
渠道 base_url 全部指向 http://127.0.0.1:3101/n/<url_key>   ← 流量必须先拐进内部代理
satnetd 侧 satnetd_tunnels = 4，中心侧入向隧道 = 0        ← 隧道全挂在卫星上
```

链路 A 的代码还在（`satnet/proxy.go roundtrip` + `router/main.go GET /satnet/tunnel`），
但闸门关着，桩连上来会被直接拒；`ServeHTTP` 里那个「隧道不在→先看路径 C」的分支
就是 12 月这轮迁移补上的东西。

---

## 7. 五个看图时容易读错的点

1. **模型名要用全名。** `qwen3.8-flash-next-iq3_s` 才是渠道/abilities 里的名字；发短名
   `qwen3.8-flash-next` 在**中心第②步**就选不出渠道（这台桩的 `model_detail` 里
   `name == platform_model`，没有别名可退）。
2. **`X-Satnet-Node-Id` 卫星根本不读。** 中心把「我选的是这台机器」写在头上，但
   `satnetd/src/consumer.rs` 全文没有消费这个头——真正决定落点是卫星自己的
   `candidates()` + `claim_slot()`。所以「渠道=机器」只是**记账口径**，不是 affinity；
   同一个渠道的请求可以从另一台桩走出去。要么把 affinity 做成真协议字段，要么把这个头
   改名成 `X-Satnet-Hint`，否则排查时会以为它是硬绑定。
3. **中心重算 ≠ 桩的 usage。** 桩自报的 usage 只作对照存进证据行，不参与任何人拿多少钱
   （`satmeter_relay.go` 开头第 3 条）。卫星那边另有自己的逐字节口径（satmeter/1）。
   线上 `satnetd_usage_divergent` 不为 0，这条对账目前只是「记账」，还没有变成动作。
4. **这条链上有两套「结算」，一套成功一套卡着，别把它们读成同一件事。** 通用日志里
   miner/平台那两行来自 **relay payout 路径**（`service.SettleBilling` →
   `satnet.SettleProviderPayout`），它是**真成功**：钱包确实到账（见 §9）。
   `money_cleared=false` / `sat_declared_not_settleable` 说的是**另一条** satset 清算路径
   （卫星 ledger 372 行、`charge_micro` 16,499,627 全在那边，`attached=true` 但凭证未发）。
   所以「推理成功」= relay 侧结算成功；satset 侧的闭环仍未走完。两条路目前**互不影响**，
   这正是 §10 那条对账链断掉的原因所在。
5. **19191 是公网可 TLS 直达的。** 用户拿自己的 key 直接打卫星就能绕开中心 relay 的模型路由
   与渠道选择（计费仍在，因为卫星自己计量、账本照上）。要「中心是唯一入口」就得在边界
   上限制 19191 的来源，或者明确接受「卫星 = 第二个公开入口」这个设定——这是个产品决定，
   现在处在「没说过但事实如此」的状态。

---

## 8. 这条路上还有几件事没做（图上看不出来的承诺缺口）

* **没有全局重排/跨卫星 failover**：中心按渠道随机挑一次，落到哪颗卫星就在哪里选路；
  卫星排空/满 → 直接 503，中心不重试另一颗。
* **`via` 只用来防回环**（桩不会把自己转发的请求再送回来），不表示多跳编排能力。
* **响应不缓存、不重放**：幂等键命中已完成的请求返回 409，明确说明「不存提示词正文」。
* **供应闸是双份的**（中心 + 卫星），两侧都从同一条 satnodes/1 签名名单派生。中心被跳过时
  （直连卫星）闸仍然生效——这是当初「桩不走中心」迁移必须同时落的**执行层**。

---

## 9. 结算解剖（截图那三行，中心库实查 2026-12-26）

同一笔 `request_id = 202612260441553913145984Bge9qLPJsObegVt` 在 `logs` 里是**三行**：

```
type=2 root/default        q=716  p=127104 c=3053   ← 消费：中心向 root 收 716 micro
type=8 mike/satnet-supply   q=708   p=0 c=0          ← provider.payout   ratio_bp=9900
type=8 satnet_platform/…    q=  8   p=0 c=0          ← provider.platform_revenue platform_bp=100
716 = 708 + 8
```

* 三行的 `admin_info.admin_username = "satnet"`、`auth_method="internal"`：
  后两行不是人发起的，是结算器代写的。
* 令牌真名 `satnet-supply` / `satnet-platform`（UI 显示成「供给结算」「平台分成」）；
  `provider_user_id=29`(mike) / `consumer_user_id=1`(root) / `platform_user_id=226`。
* 消费行 `billing_mode=tiered_expr`，价从 `expr_b64` 解出来：
  `tier("base", p*0.074626865672 + c*0.298507462687 + cr*0.001791044776)`，
  `cache_tokens=123075`、`frt=3797`（首 token 3.8s）、`use_channel=["72"]`。
  **价格表在中心，桩改不了。**
* payout 行 `basis="wallet"`、`policy_version="m0b-1"`、`self_trade=false`、`settled=true`。

账本守恒（全表 2323 行，`provider_payouts`）：

```
sum(charge)=1,147,586  sum(payout+platform)=1,147,586  不守恒行数=0
钱包对账  mike:  账本累计 1,134,046 / users.quota 1,133,160
          平台:  账本累计    13,540 / users.quota    13,551
skip_reason 只有 self_use_zero(10) / self_trade(2) / zero_charge(1)，没有一条被计量结论拦下
```

`self_trade` 那 2 行带 128 micro 却仍 `settled` —— 自供归零时**计量照记、信用不铸**，
这正是 `splitConserved` 里那段注释要的「差额必须看得见」。

**为什么 `meter_enforce_at_gateway=false` 也照样结钱**（`satnet/payout.go` 的注释写得很硬）：
金额一律 = 中心实际向消费者收取的额度 × 分成，**不受计量结论影响**；
「不支持模型的前置拒绝」在网关（`satMeterRelayPre`），「拒了就不结钱」在 **satset 清算路径**。
relay 这条路上计量只是**标注**。我先前那句「永不结钱」把两条路混成一条了。

---

## 10. 真缺口：路径 C 上「中心重算 ↔ 结算行」的对账链是断的

`provider_payouts.upstream_request_id` 在路径 C 上**恒为空**，于是绑不上证据行：

```
notes 分布（provider_payouts）
  meter_center_recompute_missing: no upstream request id (sid) to bind   307  ← 最近全在这
  meter_scope_out:qwen3.8-flash-next-iq3_s                               846  ← 更早：当时模型不在 satmeter 表内
  meter_scope_out:qwen3:4b                                                15
  (空)                                                                  1155
sat_meter_evidence：643 行 satfwd-*（354 行有 satmeter/1 口径）—— 写是写了，payout 一行都没绑上
```

断点在三处，串起来才通：

1. `satnet/satforward.go:306` 生成 `sid = "satfwd-" + randHex(20)`，只作为
   `X-Satnet-Request-Id` 发给卫星，证据行也以它为键；
2. `copySatResponseHeaders`（`satforward.go:553`）白名单只带 `Content-Type` /
   `Content-Length` / `X-Request-Id` / `X-Ratelimit-*`，**不把 sid 回写给 relay**；
3. `relay/channel/api_request.go:614` 只认上游响应头 `X-Oneapi-Request-Id` →
   `c.Set(UpstreamRequestIdKey)`；`service/billing.go:82` 从 ctx 取它当
   `UpstreamRequestID` → `payoutMeterBinding(sid=…)` 拿不到 → `metering_trusted=false`、
   `metering_basis=''`。

**一行修法**：内部代理起响应头时 `w.Header().Set("X-Oneapi-Request-Id", sid)`，
relay 现成的逻辑就会把它搬进 ctx，证据行立刻可绑（金额不变，只是 `metering_trusted`
开始为真、token 两列改用中心数）。

**但要注意副作用**：`metering_trusted=true` 之后 `p.PromptTokens / p.CompletionTokens`
两列会从「桩自报」切成「中心重算」。历史行按自报数记账，切完同一张表里两列口径不一致，
拿它做「按 token 重算 payout」的对账会串味。所以要么连同**重算口径**一起评一遍再动，
要么在切换处留 `policy_version` 断点。当前状态（钱按 relay 计费、证据另存）是自洽的，
只是验收条件「网关可重算价格」在路径 C 上目前只有证据、没有接线。

---

## 11. 口径外的请求：透传，但只留证据（2026-12-26 改动）

现场症状：客户端带 `image_url` 段打到中心，拿回

```json
{"error":{"code":"meter_unsupported_content","type":"satnet_error",
 "message":"…content 段类型 image_url 不被支持…该请求不在 satnet 的 satmeter/1 口径内：不转发、不计费"}}
```

这条 400 **不是中心发的**，是卫星 19191 消费入口第 5b 步发的
（`satnetd/src/consumer.rs` 里 `satmeter_gate` 的调用点）。中心那侧同一层早就有开关：
`satnet.meter_enforce_at_gateway`（生产 = `false`，口径外**放行 + 只留证据**，见第 3 节）。
但中心 path C 拨的就是 19191 消费入口，于是卫星这道**没有开关**的硬闸把中心的策略顶掉了：
中心放行的口径外请求，到卫星照样 400。两条策略打架，这才是根因，"你没配"只是表象。

### 11.1 现在的语义：探测 ≠ 拦截

新增 `[consumer] meter_scope`（只在 `metering_basis = "satmeter_tokens"` 时有意义）：

| 取值 | 转发 | 落账 | `metering_basis` | 凭证 / satset | 本地额度 |
|---|---|---|---|---|---|
| `record`（**默认**） | 是 | 是 | 空 | 签不出 ⇒ 不结钱 | 照常预扣 |
| `reject`（旧行为） | 否，执行前 400 | 不落账 | — | — | reserve 立刻还回 |
| `off` | 是 | 是 | 空 | 不结钱 | 照常预扣 |

`record` 下这一行的 `usage_source` 挂 `+out_of_scope:<码>`，例如
`token:char_estimate+out_of_scope:meter_unsupported_content`。为什么必须挂：中心独立重算
也会得出"这一行没法按 token 结"，两边说得上同一句话，事后对账才不用猜。

### 11.2 为什么默认放行，而不是补白名单

这一层是**计量器**，不是请求体**校验器**。补白名单的真实成本是：改卫星二进制 + 改 Rust
`satmeter` + 改 Go `tokenkit/satmeter.go`（两侧各 67 / 43 处 `MeterError`）+ 换规范修订号 +
重钉中心 option `satnet.meter_spec_digest` + 同步 `satmeter-v1.json` 里那 8 条 reject 向量。
上游协议每个月都在长新段类型和新顶层字段，这条路走不通。放行把"要不要收这个形制"的决定权
留在价格与结算层，而**不是**留成盲区：

* 计数 `satnetd_meter_scope_recorded`（`/metrics`，19192 loopback）；
* 按码分布 `/status` → `meter.meter_scope_by_code`（下一版规范该补什么，从这台机器直接读）；
* 本机首次见到某个码时打一行 `[satnetd consumer] … meter_scope=record out_of_scope=…`。

### 11.3 代价（明码标价，别当免费）

口径外照跑，但这一行**结不出钱**：`metering_basis` 空 ⇒ 无 pair hash ⇒ 签不出凭证 ⇒
进不了 satset。也就是说 provider 白跑一次算力，而任何人只要在 `content` 里加一个
`image_url` 段就能把别人的算力白吃到自己额度耗尽。所以这一级只是**止血**（用户不再被
400 挡在门外），不是终局：

1. 价格层要对 `+out_of_scope:` 行加价或降路由权重（未做）；
2. 真正的"透传 + 中心仍可逐字节复算"要 satmeter/2：解析器从校验器改成抽取器，未知段/未知
   顶层字段按已有的字节级 compaction 原语写进 canonical（`m{i}.part{j}.opaque=<len>:<raw>`），
   那才需要换 spec digest 并双侧同版本发布；
3. 中心侧 `satfwd-*` 证据行与 payout 的绑定仍然断着（第 10 节），这次没动。

### 11.4 上线注意

只换卫星二进制，不改规范、不动中心 option、不动 Go 侧。
**默认值变了就是行为变了**：不写 `meter_scope` 的卫星，原先 400 的口径外请求会变成放行 +
只留证据。私有卫星要旧的"要么可信计量要么不跑"，显式写 `meter_scope = "reject"`。
取值拼错不静默：selfcheck 会点名 `meter_scope = "…"` 不被识别（可用 record / reject / off），并按默认 record 处理（不会猜成 400）。

机检：`cargo test -p satnetd` 里新增 5 条 ——
`meter_scope_record_forwards_out_of_scope_but_never_pays`、
`meter_scope_reject_answers_400_before_any_compute`（集成，含"预算还得回去"与"没跑就不落账"）、
`meter_scope_off_skips_probe_while_record_and_reject_both_produce_a_code`、
`out_of_scope_rows_say_why_and_stay_unsettleable`（含中心 `classify` 必须拒）、
`a_metered_row_never_carries_the_out_of_scope_suffix`。

### 11.5 改之前先量了一遍（生产中心库 `sat_meter_evidence` 实查 2026-12-26 16:4x）

近 7 天按天 × 码（`(none)` = 计量成功）：

| 日期 | 码 | 行数 |
|---|---|---|
| 12-20 … 12-24 | `meter_unsupported_model` | 1 / 626 / 149 / 72 / 15 |
| 12-25 | `meter_unsupported_content` / `(none)` / 截断 | 117 / 77 / 3 |
| 12-26 | `meter_unsupported_content` / `(none)` / 截断 | **193** / 446 / 4 |

两条读数：

1. **`meter_unsupported_model` 已经消失**：12-25 起没有新行。那是两侧"表外模型按规范
   兜底编码计"的平价改动（0.1.21）落地前留下的历史行；库里那 863 行是历史，不是现行行为。
   今天看到的 400 不会再是模型名引起的。
2. **现在挡住的是形制**：12-26 当天 643 行里 193 行（≈30%）是 `meter_unsupported_content`，
   正是本次 `meter_scope` 要处理的那批。

同一时刻卫星侧（19192 loopback）：`consumer_ok 440`、`consumer_rejected 217`、
`consumer_oversize 100`、`consumer_cancelled 7`、`consumer_timeout 5`。

诚实的保留：中心证据行与卫星那 400 **对不上账**——当天中心记了 193 条形制外，而观察窗内
卫星 `consumer_rejected` 只动了十几个；中心 docker stdout 里 `grep` 不到计量日志（日志在文件里）。
所以"这 193 行里有多少真的走到 19191 被卫星挡下"**没查实**，别拿这个比例当上线依据。
上线后这个比例直接可读：`satnetd_meter_scope_recorded` + `/status` 的按码分布，
对中心 `meter_reject <> ''` 的行数即可。
