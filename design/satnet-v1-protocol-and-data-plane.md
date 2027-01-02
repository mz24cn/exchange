# SatNet v1：数据面协议与运行语义（19191 / stun/0 兼容基线 + 卫星增量）

状态：**实现依据**（2026-12-17）。上位文档：`design/satnet-v1-requirements-and-decisions.md`。
本文只写"跑起来是什么样子"，需求裁定与冲突合并看上位文档。

代码对照（写本文时逐字读过，不是凭印象）：

- 中心：`new-api/satnet/frames.go`（帧/错误码/限额）、`tunnel.go`（握手与收帧循环）、
  `proxy.go`（消费侧 relay）、`config.go`（限额默认值）、`hub.go`、`ledger.go`
- 桩：`stub-rs/src/frames.rs`（同一套帧）、`src/session.rs`、`src/tls.rs`
- 冻结向量：`stub-rs/tests/vectors/stun-v0.json`（**这份是进版本库的那一份**；
  `docs/testvectors/stun-v0.json` 是未进版本库的历史副本，见 `design/README.md`）

---

## 1. 端口与面

**19191 是唯一对外端口**（需求 9）。同一 TCP 端口上按 URL 分面：

| 路径 | 面 | 协议 | 认证 |
|---|---|---|---|
| `GET /satnet/tunnel` | 供给 ingress | WSS（HTTP/1.1 Upgrade）→ stun/0 帧 | `Authorization: Bearer <link_secret>` + 首帧 `hello` |
| `POST /v1/chat/completions`、`POST /v1/completions`、`POST /v1/embeddings`、`POST /v1/responses` | 消费 | HTTPS，HTTP/1.1 + SSE | `Authorization: Bearer <消费凭证>` |
| `GET /v1/models` | 消费 | HTTPS | 同上 |
| `GET /platform/v1/requests/{id}[/receipt]`、`POST .../cancel` | 消费 | HTTPS | 同上 |
| `GET /healthz` | 探针 | HTTP | 无 |

- TLS：TLS 1.3（可回落 1.2），ALPN `http/1.1`。WS 与 REST 共用一个证书、一个端口。
- 桩的**本机消费入口**同用 `19191`，但绑在 `127.0.0.1`（不同机器/不同绑定，不冲突）。
- **19199 退役**：新部署不监听；中心渠道 BaseURL 迁移到 `https://<sat>:19191`。
- 卫星另有一个**回环内部口**（默认 `127.0.0.1:3101`，等价于中心现有的 `satnet_proxy_addr`），
  只用于本机诊断与集成测试；默认不对外。

## 2. stun/0 兼容基线（已上线，卫星必须照此实现）

### 2.1 限额：冻结向量文件 ≠ 中心实际默认值（只有写死在代码里的那一份才算数）

向量文件 `satnet-rs/tests/vectors/stun-v0.json`（2026-12-01 冻结，`status=frozen-for-m0`；
从 `docs/testvectors/stun-v0.json` 拷进版本库，见 `design/README.md`）与中心
`new-api/satnet/config.go:134-146` 的默认值**并不一致**：

| 项 | 冻结向量文件 | 中心实际默认 | v1 采用 |
|---|---|---|---|
| `max_frame_bytes`（ingress） | 4194304 | 4 MiB（`SATNET_MAX_FRAME_BYTES`） | 4 MiB |
| 出站帧上限 | 未列 | **48 MiB**（`SATNET_MAX_EGRESS_FRAME_BYTES`） | 48 MiB（2026-12-27，见下） |
| `max_body_bytes` | 2097152（2 MiB） | **32 MiB**（`SATNET_MAX_BODY_BYTES`） | 32 MiB（2026-12-27；桩 hello 也自报 32 MiB） |
| `resp_body` 分片 | 32768 | 32 KiB，且配到 `>64 KiB` 回落 32 KiB | 32 KiB |
| `ping_interval` | 20s | **15s**（<2s 回落 15s） | 15s |
| `idle_timeout` | 45s | 45s | 45s |
| `head_timeout` | 未列 | 60s（节点/模型披露 `sla_ttft_ms` 时按其放宽） | 60s |
| `first_token_timeout` | 未列 | 0 = 不额外加 | 0 |
| `handshake_timeout` | 未列 | 10s | 10s |
| 重连退避 | [1,2,4,8,16,30] | 桩实现是 2 起步、×2、封顶 30（`stub-rs/src/main.rs:787-790`） | 向量值（桩侧待改） |
| 写队列 | 256 帧 | Go 侧未实现（直接写） | 256 帧（卫星实现） |

结论：**限额以中心代码为准**；向量文件里更严的那几个值（2 MiB body、20s ping）只作历史基线。
satnet-rs 的 `Limits::center_parity()` 就是中心那一列，测试钉住它——改任一值都要显式改测试。

#### 2.1.1 2026-12-27：请求体口径统一抬到 32 MiB

三处**必须同源**，任何一处单独抬都是假抬：中心 `SATNET_MAX_BODY_BYTES`、
`satnet-stun::Limits::center_parity().max_body_bytes`、卫星 `[consumer] max_request_bytes`；
桩侧另有两处（`hello` 申报的 `max_body_bytes`、`localapi` 的 `MAX_BODY_BYTES`），
隧道里生效的是 **min(卫星, 桩申报)** —— 老桩（≤0.1.27）申报 4 MiB，
所以只换卫星二进制的结果是「消费口放行、隧道拒（413 body_too_large）」，别以为抬完了。

出站帧为什么是 48 MiB 而不是 32 MiB：**请求体不分片**，`req` 帧带 `b64`
（分片只有响应方向的 `resp_body`）。32 MiB 的体 → base64 ≈ 43 MiB → 帧 ≈ 44 MiB。
入站仍留 4 MiB：桩→卫星方向只有 `resp_head`/`resp_body` 分片（单片 ≤64 KiB）。
再往上（体 > 约 48 MiB）会顶到 tungstenite 的消息天花板（桩 0.1.28 显式写 48 MiB 帧 /
64 MiB 消息），那时要改的是协议（给请求体也分片），不是数字。

抬之前现网是什么样：`sat_meter_evidence` 1815 行里 333 行 > 768 KiB；**口径内（可结算）
的文本请求最大只有 394,519 字节**，超过 768 KiB 的几乎全是 `meter_unsupported_content`
（多模态，平均 1,042,232 字节）。也就是说那几天 80% 以上的 413 出自消费口一个从未与
可结算流量相遇的默认值。现在这四个数字在 `satnetd /status` 里当场念出
（`size_max_request_bytes` / `size_max_body_bytes` / `size_max_egress_frame_bytes` /
`size_max_frame_bytes`），不用反推；`satnetd selfcheck` 也会在「消费口比隧道宽」时点名。

### 2.2 帧名/字段的历史漂移（同样以实现为准）

| 冻结向量文件写法 | 实现写法（中心 `frames.go` + 桩 `frames.rs`/`session.rs`） |
|---|---|
| `{"t":"error","code":…,"msg":…}` | `{"t":"err","err_code":…,"message":…}` |
| `hello_ack.node_id` 是整数 | `node_id` 是字符串（`frames.go:85`；新桩不自带 id，身份由 `link_secret`+account 认定） |
| `hello{version:0, engine, caps[]}` | `hello{proto:"stun/0", account, node_id, name, stub_version, engine, engine_base_url, max_concurrency, max_body_bytes, group, weight, priority, tags, device, vram_mb, cold_start_ms, sla_ttft_ms}`（`stub-rs/src/main.rs:821-843`） |
| `capacity{max_concurrency, active, …}` 平铺 | `capacity{"capacity":{max_concurrency, active, free_vram_mb, state}}` **嵌套**（`stub-rs/src/main.rs:927-934`、`frames.go:106,126-131`） |
| `resp_body{…,eof:true}` 收尾 | 实现里 `resp_body{sid,seq,b64}` **没有 eof**，收尾靠 `resp_end{sid,seq,…}`（`stub-rs/src/session.rs:379-411`） |

这几处**不改实现去迁就向量文件**；测试里显式记录漂移，免得下一个人"照文档再实现一遍"。

### 2.3 中心收帧循环的实际行为（`tunnel.go:160-219`，卫星要一模一样）

| 帧（桩→中心） | 行为 |
|---|---|
| 解码失败 | 回 `err{err_code:"proto"}`，**连接不断**，计数 `satnet_tunnel_bad_frames_total` |
| `hello`（重复） | 忽略（连接已建立） |
| `ping` | 回 `pong{seq}` |
| `pong` | 刷新节点 `last_seen` |
| `models` | `applyModels`（engine 为空则沿用 hello 里的 engine） |
| `capacity` | `applyCapacity` |
| `resp_head`/`resp_body`/`resp_end`/`err` | `dispatch(sid)` 投递给等待中的代理请求 |
| 其它未知 `t` | 忽略（计数 bad frames），**不断链** ← 这是向后兼容的口子 |

发送侧（中心→桩）实际用到的帧：`hello_ack{node_id,max_body_bytes,max_concurrency,max_frame_bytes,server_time}`、
`req{sid,method,path,headers,body_len,body_sha256,b64,deadline_at,request_id}`、`cancel{sid,reason}`、`err{err_code,message,sid}`、`ping/pong`。

**兼容性结论**：新增帧类型或新增字段都不需要改 stun 版本号——Go 侧 `json.Unmarshal` 与 Rust 侧
`serde` 都会忽略未知字段/未知 `t`。所以 v1 的增量按 §3 走"加字段 + 加帧类型"，不引入 `stun/1` 双栈。
只有当**已有字段语义改变**时才升版本号，且握手用 `proto`/`proto_min`/`proto_max` 协商（旧稿 02 §5 保留）。

## 3. v1 增量帧（卫星 ⇄ 桩）

| 方向 | 帧 | 字段 | 语义 |
|---|---|---|---|
| 卫星→桩 | `hello_ack`（扩展） | `sat_id`、`epoch`、`dir_epoch`、`lease_id` | 告知桩"你连的是哪颗卫星、目录版本" |
| 卫星→桩 | `drain` | `reason`、`grace_ms`、`candidates[]`（`sat_id/endpoint/pin/spki/weight/expires_at`）、`sig` | 排空：grace 内不再投新 `req`；在途 `req` 跑完；桩按 candidates 迁移 |
| 卫星→桩 | `revoke` | `model`、`reason` | 摘模型，保留隧道（旧稿 `ModelWithdraw`） |
| 桩→卫星 | `migrate_ack` | `from_sat_id`、`to_sat_id`、`ts` | 桩确认已迁走（可选，用于排空可观测） |
| 桩→卫星 | `capacity`（收紧） | 现有字段 + `scope_id`、`state:"busy"` | 并发 1 的引擎**接单瞬间**就发 `active+1`，不等下一轮 advertise（需求 1） |
| 桩→卫星 | `usage_signed` | `sid`、`usage`、`finish_reason`、`ts`、`kid`、`sig` | 桩对自己上报的 usage 签名；与 `resp_end` 二选一到达即可，先到者生效 |

约束：

- `drain` 的 `candidates` 必须是**中心签名目录**里的条目（卫星不能自己造候选），否则桩必须拒绝并回退到自行拉目录。
- `req.via`（可选，int）：跳数。卫星收到 `via >= 1` 的 req 必须在本地执行，不得再次路由（防环）。
- 隧道内**绝不**再向另一颗卫星转发请求；卫星不互信。

## 4. 一次请求的生命周期（v1）

```text
消费者 --HTTPS 19191--> 卫星 /v1/chat/completions
  1. 鉴权：凭证 → user/token（读缓存，miss 才批量回源）
  2. 幂等：Idempotency-Key → (request_id, 状态)；相同键返回同一 request_id
  3. 准入：模型可路由？额度够（可用 = 余额 - 已预留 + 透支）？RPM/TPM？
  4. 预留：BudgetLease(reserve_micro)，epoch 单调
  5. 选路：模型有供给 → 排除自成交 → 按权重/SLA/容量租约选隧道
  6. 转发：req{sid,...} → 桩本地执行
  7. 流式：resp_head → resp_body* → resp_end（SSE 边收边推）
  8. 计量：observed usage（正文自算优先）+ 桩 usage（带签则校验 kid）
  9. 结算：charge（中心定价版本）/ payout（桩方）→ 本地账本追加（hash chain）
 10. 释放：lease settle(actual) → 幂等表标记 done
 11. 上报：批次写回中心（批量 SQL 或 /control/v1/settlement-batches）
```

失败路径：`head_timeout` → `satnet_timeout`；隧道断 → `tunnel_closed` 且在途请求按
"已送出未收到响应头"判定：只有**幂等键存在且从未收到 resp_head** 才允许换供给重试（旧稿 §5）。

## 5. 额度与离线租约（中心不可达时仍能推理的前提）

卫星本地维护 `BudgetLease`：

```jsonc
{
  "lease_id": "L-...", "account_id": "u:42", "epoch": 7,
  "reserve_micro": 120000, "actual_micro": 0,
  "overdraft_limit_micro": 0,
  "issued_at": 1770000000, "expires_at": 1770003600,
  "state": "open" // open | settled | released | expired
}
```

规则（实现口径，测试要覆盖）：

1. **可用额度** = `balance_micro - sum(open.reserve) + min(overdraft_limit, 未用透支)`；
2. `reserve_micro` 取"该模型近 N 次的 p95 费用"，冷启动用定价上限估算，宁高勿低；
3. `settle(actual)`：actual 可小于 reserve（退还差额）；actual 超过可用 + 透支 → 记 `overdrawn`
   事件，进中心对账，但不影响已完成的推理；
4. `epoch` 必须单调：卫星重启后先回放到中心 ack 的水位，**拒绝 epoch 回退**（双花防护）；
5. 中心不可达：继续用最后一次 ack 的余额 + 未过期租约服务；**陈旧期**（默认 3600s，可配）后
   只允许服务"已建立且 usage 可核实"的请求，不再给新租约；
6. 主账本只在中心：卫星的余额是 `ack 水位 + 本地增量`，上报 ack 后才前推水位。

## 6. 卫星本地账本与批量上报

- 追加式，`seq` 从 1 单调，`prev_hash` 串成 hash chain（旧稿 02 §11 不变）；
- 每行带 `sat_id`、`sat_kid`、`sat_sig`（对 canonical JSON 的 Ed25519 签名）；
- 批次上报：`batch_id`、`first_seq`、`last_seq`、`rows_digest`、`sat_sig`；
  中心 ack 回 `ack_seq` + `policy_epoch` + `settlement_id`；
- **幂等**：同一 `batch_id` 重放必须 no-op；同一 `request_id` 重放必须 no-op；
- 断链后果：批次可无限重放（幂等），卫星重启从 `last_seq+1` 续写；
- 上报里**不含** prompt/completion 正文（隐私约束不变）。

## 7. 排空与迁移（需求 2、6）

| 触发 | 动作 |
|---|---|
| 卫星主动下线 | `drain{reason:"shutdown", grace_ms}` + 候选列表 → 桩另连新卫星后**再**关旧隧道（先建后断，不中断在途） |
| 卫星崩溃/网络断 | 桩按退避重连同一颗；同时按目录试其它颗；消费者侧由桩本机入口重试到另一颗（幂等键保证不重复计费） |
| 中心不可达 | 目录用本地缓存 + `stale_grace`；已建隧道不受影响；新隧道需要已缓存的 link_secret 才能握手（缓存 TTL 内允许） |
| 桩下线 | 隧道断 → 卫星把该隧道上的模型从路由表摘掉，`ModelWithdraw` 语义 |
| 模型被摘 | `revoke{model}` 或 `capacity.state="busy"` → 卫星不再把该模型投给该隧道 |

`GET /v1/models` 在降级时带响应头：`X-SatNet-Mode: full|degraded|offline`、`X-SatNet-Dir-Epoch: N`、
`X-SatNet-Stale-Age-S: N`。

### 7.1 排空收尾的硬要求（现场验证出来的三条，别再改回去）

1. **SIGINT 和 SIGTERM 都必须走排空**。systemd 停服务发的是 SIGTERM：只装 Ctrl-C 的卫星
   会被"直接进程退出"，桩看到的是 TCP RST，于是按*意外断线*退避重连，
   排空候选列表等于白发了。
2. **收尾必须显式排一个 WS Close（1001 Going Away）**，不能靠"把隧道从表里摘掉 / 丢掉出站
   Sender 让 writer 自己退出"：处理器任务和保活 ping 循环各自还握着 Sender 的 clone，
   队列不会结束，Close 永远不会被写出去。出站队列因此是**指令**而不是裸字符串
   （`Out::Text` / `Out::Close`），且一条隧道只有一个写者。
3. **grace 期间再收到一次信号就跳过剩余 grace 立刻关链**。systemd 的 `StopWaitSec` 之后就是
   SIGKILL；被硬杀时桩看到 RST，我们自己关链时桩看到 Close。grace 内新来的隧道直接
   `err{draining}`（桩会记一次"中心错误"然后正常结束，不会卡住）。

判据（写进冒烟，不靠人肉看日志）：桩侧必须出现"隧道连接结束"，且**不得**出现
`[stubd] ... Connection reset without closing handshake`。

## 8. 并发与容量（需求 1 的关键）

- 一个 `scope_id = sha256(machine_id + engine_url + model)`（旧稿 04 §7.4）代表**一个真实引擎**；
- 桩在多卫星下必须聚合：`active` 是全机实际在途，**不是**每颗卫星各算各的；
- 并发 1 的引擎：接单瞬间 `capacity{active:1,state:"busy"}`，结束时 `active:0`；
- 卫星侧对 `scope_id` 做**准入租约**（`admission_lease`，含 `sat_id` 与 TTL）：租约被别的卫星持有则本颗不投。
  v1 实现：卫星之间**不通信**，靠桩的 `active` 上报 + 中心 `routing_epoch` 下的串行准入；
  真正的跨卫星原子租约（`supply-leases` 端点）留到 v1 之后，并在本文这里明确记为已知限制。

## 9. 错误码（沿用现网，新增标 ★）

`proto`、`proto_mismatch`、`auth`、`auth_failed`、`node_disabled`、`frame_too_large`、
`body_too_large`、`seq_out_of_order`、`body_digest_mismatch`、`satnet_no_route`、`satnet_busy`、
`satnet_timeout`、`satnet_upstream_error`、`client_cancel`、`model_not_supplied`；
★ 新增：`draining`（该隧道正在排空）、`budget_exhausted`（可用额度不足）、`stale_directory`（目录陈旧且超期）、
`capacity_leased`（同 scope 已被别的卫星占用）。

## 10. 测试与一致性要求（每批都要跑）

1. **跨实现 golden 向量**：`satnet-rs` 与 `new-api/satnet/frames.go` 必须对同一份 JSON 得到同样的
   必填/限额判断（向量文件：`satnet-rs/tests/vectors/stun-v0.json`）；
2. stubd 0.1.10 的 `hello` 必须能被卫星接受（兼容性回归）；
3. 端到端：假桩（实现 stun/0 的测试客户端）连卫星 → 声明模型 → 消费者 HTTPS 请求 → SSE 流式 → usage 结算 →
   账本行数 +1 且 hash chain 可校验；
4. 排空：`drain` 后新 `req` 不再投该隧道、在途跑完；
5. 离线：中心不可达（测试里不起中心）时，已缓存凭证 + 未过期租约仍能完成一次请求；
6. 双花：同一 `request_id` 重放只结算一次；epoch 回退必须拒绝。

## 11. 实现状态与验收（每批更新；"没做"必须写在这里，不许含糊）

代码位置：`satnet-rs/`（外圈仓库，受版本控制）。中心 `new-api/` 本批**零改动**（`git status` 为空）。

已落地并通过测试：

| 模块 | 文件 | 说明 |
|---|---|---|
| 帧/限额/校验 | `crates/satnet-stun/` | stun/0 兼容 + v1 增量帧（`drain/revoke/usage_signed/migrate_ack`）、中心 parity 限额、`SeqGuard` |
| 信任/目录/账本 | `crates/satnet-trust/` | SPKI pin 提取、Ed25519 密钥、签名目录与验签、hash-chain 账本、卫星排序（weight<=0 视为排空） |
| 数据面内核 | `crates/satnet-core/` | 额度租约（reserve/settle/release/expire、epoch 不回退）、路由排除、请求状态（HeadSeen 后不换供给）、模型目录（路由与对外列表同一份真相）、排空计划 |
| 模型身份层（2026-12-28 起） | `crates/satnet-core/src/modelkey.rs` | 请求名 ↔ 桩声明名：`Exact` = 逐字节；`Loose` = ASCII 小写 + 去一个命名空间前缀（`nvidia/x` ↔ `x`）。**不**折叠 quant、**不**折叠 `:free`、**不自动**做子串/前缀。要前缀语义只能由消费方在末尾写 `*`（2026-12-29）：`nemotron-3-ultra-550b-a55b*` 同时命中裸名与 `:free`，永远算 `Loose`，并在同一隧道内先收敛到一个具体模型（公开名最短者优先）再读它的 channel/context/cold_start；空前缀与归一化后不足 3 字符的前缀不算通配。命中层级与**被服务的实际名字**进候选、日志、账本、统计；转发时把 JSON body 的 `model` 改写成实际名字（不可解析就原样透传）；`near_misses` 只给建议，不改 404 语义 |
| 卫星本地选路统计（2026-12-28 起） | `crates/satnet-core/src/stats.rs` | 逐请求样本 + 逐次选路决策（含选不出来的 404/429）+ 被剔原因分布 + 影子选法（口径整轮统一）。落盘在 `<store_dir>/stats.jsonl`（与账本按字段分工：账本记结果，这份记选路现场，`request_id` 对号；不发中心），超 `stats_journal_max_bytes`（默认 32 MiB）转 `stats.jsonl.old` 留一份。**只写不读**（2026-12-29 定）：开机不把日志灌回内存，跨重启的分析在卫星进程外读这个文件；开机只从账本回灌二手结果，且不往日志里多写一行。落盘位置/额度/失败原因由 `/supply-stats` 的 `journal` 块报出（含写死的 `replayed_at_boot: false`）。不记提示词与响应正文。语义与口径见 `design/satnet-satellite-routing-stats.md` |
| 卫星进程 | `crates/satnetd/` | 19191 供给隧道 WSS（Bearer link_secret，<16 字符升级前就拒）、注册/保活/坏帧容忍、排空广播 + WS Close(1001)、TLS 装载与 pin 自检、仅回环诊断口（`/healthz`、`/status`、`/v1/models`、`/metrics`、`/supply-stats`、`/supply-stats/brief`）、`keygen/pin/selfcheck/run` 子命令、未知配置键当场点名 |
| 回环冒烟 | `scripts/loopback-smoke.sh` | 真实 `satnetd` + 真实 `stubd` + 本机 ollama：接入、模型目录、指标、SIGTERM 排空必须是 Close 而不是 RST |

**尚未实现（别当成已完成）**：

- 消费者 HTTPS `/v1/*` 入口：卫星对外目前只有供给隧道（诊断口的 `/v1/models` 仅回环，不是消费者入口）。
  接入侧的鉴权、计费、SSE 转发、取消传播都在下一批。
- 卫星侧对中心签名目录只做**尽力解析**（取候选），严格验签在桩侧/高保证路径（`verify_directory`）。
- `usage_signed` 上报与中心主账本对账、离线租约跨卫星原子性（§8 已记为已知限制）。
- 多卫星发现/迁移的桩侧改造（桩目前只连一个 `center_url`）。
- **真实排序仍然把中心 `weight` 放第一位**（`weight<=0` 视为排空）：硬参数过滤（`context` /
  `input_modalities`）、冷状态准入、按实测 TTFT 与失败史排序**都还没上线**——统计层刚把证据
  记下来，`shadow_differs` 就是换排序键的对照依据。决定权在卫星（用户方案 C），中心 weight
  只是目前还挂在那儿的第一键。
- **两条链路都是拉式，没有中心 → 卫星的推送**：
  - 桩 → 卫星：桩每 `advertise_interval_secs`（默认 15s，下限 5s）发一帧 `T_MODELS`，
    整表替换该隧道的模型列表；隧道内模型列表**没有 TTL**，只有新帧 / 隧道移除 / 断连会改它。
    所以桩侧的模型启用、停止、加载最坏 15s 后被卫星看见。
  - 中心 → 卫星：只有卫星主动问 `satnodes/1`（`ROSTER_POLL_SECS = 300`，且中心 epoch
    按内容指纹**惰性**推进 —— 没卫星来问就不推）。中心 web 上改一个模型的启用/停用，
    最坏 ~300s 后才变成卫星的供应门。中心侧目前没有面向卫星的常驻接收端，
    卫星也只有每次上报时短开一条 WSS —— 想做"中心一改，卫星立刻知道"，
    要先补的是这条常驻控制连接，不是调度算法。

验收命令（每批都跑）：

```bash
cd satnet-rs
cargo fmt --all -- --check
cargo test --workspace            # 帧/信任/内核/卫星：436 通过（含集成，2026-12-28）
bash scripts/loopback-smoke.sh    # 真实二进制回环：SMOKE OK
cd ../stub-rs && cargo test       # 现网桩 73 通过（M0 链路未被改动）
```
