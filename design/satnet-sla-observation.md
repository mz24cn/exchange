# satnet 观测：渠道 × 模型的 SLA 怎么算，以及现在算不出什么

状态：只读查询包可用并在现网跑通（2026-12-16）。本文所有数字都是当次查询的输出，
不是估的；整轮排查全程 SELECT / grep，库里没有任何写入。

工具（`new-api/scripts/satnet-prod/`，两个都只读）：

```
SATNET_SLA_SSH=satnet-prod SINCE='2026-12-16 10:00' UNTIL='2026-12-16 13:00' \
  ./scripts/satnet-prod/sla-report.sh          # 量、结局、分位、按天、分母体检
SATNET_TRAFFIC_SSH=satnet-prod DAYS=7 ./scripts/satnet-prod/traffic-attribution.sh   # 谁在调
```

## 1. 数据在哪（现网实测）

| 想要什么 | 在哪 | 有什么 | 缺什么 |
|---|---|---|---|
| 渠道 × 模型 × 计时 | `provider_payouts` | `channel_id` `model_name` `node_id` `ttft_ms` `duration_ms` `charge/payout_quota` `usage_source` `skip_reason` `upstream_request_id` | 只含拿到 usage 并结算的请求 |
| 每次请求的结局 | `provider_usage_events` | `finish_reason` `end_err_code` `client_cancel` `cold_start` `tunnel_*` | **没有 `channel_id`**；`drift_tokens` 现网全 0 |
| 失败次数 | `logs type=5` | `channel_id` `model_name` `content` | **没有计时列**（只有 `use_time`） |
| 客户端视角状态 | nginx `x.ei.ac.cn.access.log` | IP、UA、状态码、字节 | 200 不代表跑完（流式已发头就是 200） |

对齐键是 `upstream_request_id`（satnet 会话 id `stun-…`），不是 `request_id`：
`logs.upstream_request_id = provider_payouts.upstream_request_id = provider_usage_events.request_id`。
实测 674 ↔ 674 严格 1:1，`payouts_without_event = 0`，空 id 0 行——**直接 join `request_id` 命中 0**。
（674 是 2026-12-16 20:5x 的快照；一小时后同一句查询是 720。整篇里的行数都是当时那一次读数。）

## 2. 三条分母，为什么 p95 偏乐观

一个请求在库里可能出现在三条不同的分母上，混着用就会得出互相矛盾的结论：

- **A 结算侧**（`provider_payouts`）：有计时，但只含「跑到能结算」。
- **B 失败侧**（`logs type=5`）：有次数没计时，慢到超时的请求在这里，不进 A 的分位。
- **C 结局侧**（`provider_usage_events`）：有结局没渠道，要靠 join 才能归到渠道。

现网 12-16 10:00–13:00 UTC 的窗口里，107 笔结算按结局拆开（同一分母 join 出来的）：

| 结局 | n | charge | payout | 结算行里的 avg_ctok | ttft p50 | ttft p95 | dur max |
|---|---|---|---|---|---|---|---|
| 跑完 | 49 | 18667 | 18459 | 2206 | 1674 | 19852 | 73734 |
| `client_cancel` | 49 | 21732 | 21491 | 2424 | 1671 | 15701 | 80152 |
| `engine_timeout` | 9 | 8107 | 8020 | **0** | 10056 | 10114 | 90127 |

也就是说：这个窗口「n=107 全结算」里，**46% 是客户端中途取消、8% 是引擎超时**，
而 nginx 侧这 107 条全是 200、`logs type=5` 是 0 条。只看 A 会说「今天零失败」，
只看 B 也会说「今天零失败」，只有 C 说得出真相。评估节点 SLA 时 `client_cancel`
不该记在节点头上（首包已经发出去了），评估用户体验时必须记。

## 3. 时区：先换算再按天

`created_at` 是 epoch 秒（UTC 语义），nginx 日志带 `+0800`。12-15 那台机器凌晨的那波
在 nginx 记 12-15，换成 UTC 就落进 12-14——于是结算按天表出现「12-15 零行」，看着像断档。
12-16 当天 nginx（+0800）155×200 / 1×504，库里 UTC 窗口 107 笔，是同一批。

## 4. 现网结果（窗口绑死：UTC 2026-12-16 10:00–13:00）

在册节点（satnet 是一条渠道一个节点）：

| 节点 | 渠道 | 状态 | 桩 | 模型 | `sla_ttft_ms` | `cold_start_ms` |
|---|---|---|---|---|---|---|
| node-mike-3c15 | 27 | 在线 | 0.1.4+linux-musl | qwen3.8-flash-next-iq3_s | 0 | 0 |
| node-mike-0f63 | 28 | 在线 | 0.1.4+linux-musl | qwen3.8-flash-next-iq3_s | 0 | 0 |
| node-mike-9c3a | 32 | 在线 | 0.1.8+windows-gnu | qwen3:4b + 一串 cloud | 0 | 120000 |
| node-mike-5c21 | 35 | 离线 | 0.1.9+aarch64-darwin | UI-Venus-2-9B-Q6_K_L | 0 | 0 |

计时（`provider_payouts`，A 分母）：

| 渠道 | n | ttft p50 | p90 | p95 | max | dur p95 | dur max | 生成 tok/s |
|---|---|---|---|---|---|---|---|---|
| 27 | 55 | 1798 | 10124 | 15496 | 22274 | 90054 | 90127 | 69.5 |
| 28 | 52 | 1238 | 10054 | 18494 | 20484 | 69500 | 90111 | 136.2 |

按天（跨天能差三倍，所以不带窗口的 p95 没有意义）：

| 天(UTC) | 结算 | ttft p95 | `logs type=5` |
|---|---|---|---|
| 12-11 | 146 | 11327 | 0 |
| 12-12 | 113 | 10355 | 3 |
| 12-13 | 142 | 10064 | 89 |
| 12-14 | 164 | **31487** | **140** |
| 12-15 | 0（那波在 +0800） | — | 0 |
| 12-16 | 109 | 17319 | 0 |

`no resp_head within 10s` 130 条全落在 12-12 03:37 ~ 12-14 16:42；现镜像 12-15 01:12Z 起来之后 0 条。

慢首包不是排队也不是 prompt 大小：

- 尾巴是双峰的（同一窗口 107 笔按 2s 分桶）：<2s 有 68 笔，2–3.5s 9 笔，5–6s 5 笔，
  8–9.6s 4 笔，**10.0–11.5s 聚了 12 笔**，再往上 13.5/15.3/17.9/18.0/19.2/20.3/20.5/22.3s 各一。
  「p95 = 15.5s」不是长尾的连续值，是第二个峰被切在分位上——这种分布报 p95 会误导，
  该报「双峰 + 各自占比」。
- 同渠道在飞数 = 0 → n=89 p50 1674 / p95 17958；= 1 → n=18 p50 2464 / p95 15394。**排队解释不了尾巴。**
- 按 prompt 分桶（排掉 `usage_source=none`）：<800 → n=38 p50 2020 / p95 **20302**；≥2500 → n=57 p50 1663 / p95 9112。
  **小 prompt 的尾巴反而更差**，所以不是预填充代价；最慢 8 笔的 prompt 都在 700–750 token，
  且它们的前一笔往往是 3.4k token 的长上下文。方向指向节点内部（缓存被挤掉之类），
  但中心侧数据到此为止——要坐实得看桩自己的台账。

## 5. 现在算不出什么（要改代码才补得上，本轮没改）

1. **客户端断开两头无行**。`model/relay/satnet_proxy.go` 的 `roundtrip` 里
   `case <-r.Context().Done()` 只 `mClientGone++` 就 return，不写日志也不结算；
   nginx 却留下一条 200。这类请求不花钱也不进 SLA，12-15 就能看到 3 笔这种 200。
2. **失败侧没有计时**。`logs type=5` 只有 `use_time`；`RecordErrorLog` 写 token/quota 都是 0。
   「慢到超时的请求」不进 A 的分位，p95 因此系统性偏乐观。
3. **`provider_usage_events` 没有 `channel_id`**，按渠道拆结局必须 join；`drift_tokens` 现网 0 行非零，
   桩上报的中心/桩用量偏差这条线实际上没有样本。
4. **`logs.ip` 对 satnet 路径为空**：谁在调只能翻 nginx。这次「我自己另一台机器在跑、
   库里查不出来」就是这么发现的（令牌 `default` id 159：无限额度、`allow_ips` 空、无模型限制）。

## 6. `usage_source='none'` 的账本后果

全历史分布（12-16 21:2x 快照，合计 717 行）：

| usage_source | 行数 | token 全 0 的行 | charge | payout |
|---|---|---|---|---|
| upstream | 659 | 0 | 267979 | 264959 |
| **none** | **56** | **56** | **26712** | **26411** |
| engine | 1 | 0 | 117 | 0 |
| stub | 1 | 1 | 0 | 0 |

机制：桩在引擎超时时回 `err_code=engine_timeout / usage_source=none`、usage 全 0
（`stub-rs/src/session.rs`），中心**照自己的流式计数计费并照付**——所以结算行里
token 列是 0，钱却动了（窗口里那 9 笔扣了 8107、付了 8020，`completion_tokens` 全 0）。

对「网关可重算价格 + 账本守恒」这条要求，这 7.8% 的行（占全部 quota 的 9%）**无法从结算行自身重算**：
按 token 计价会算出 0，按渠道 p95 时它们的 ttft 又全在 ~10.0s（跟真实首包不是一回事）。
补法有两条，都不该顺手做：要么结算时回落中心日志的 token 并标 `usage_source=center_log`，
要么明确「`engine_timeout` 不计费不结算」——后者是定价决策，不是 bug 修复。

## 7. 超时上限实际由桩说话

今天这 9 笔 `engine_timeout` 的 `duration_ms` 全在 90,030–90,127，正是桩的
`engine_timeout_ms` 默认 `90_000`（`stub-rs/src/config.rs`）。桩的算法是
`budget = engine_timeout_ms + 该模型的 cold_start_ms`，再与中心给的 `X-Satnet-Timeout-Ms`
取较小值（`stub-rs/src/session.rs`）——中心侧 `SATNET_EXECUTION_TIMEOUT=330s`、
`SATNET_TUNNEL_HEAD_TIMEOUT=300s` 到今天为止一次没轮到过，因为 90s 先到。

**但这个天花板不是每次都兜住**：全历史 `duration_ms` 最长 119,241ms、`ttft_ms` 最长
109,912ms（12-11 的 ch27，`usage_source=upstream`，结局是跑完）。13 行超过 90.5s，
而它们在库里的 `cold_start_ms` 是 0——按公式解释不通，方向是引擎在阻塞调用里越过
deadline（首包本身就到了 100s+）。这条留给下一轮，别当成已解释。
谈「首包预算」「执行预算」时必须写清是哪一侧的数，否则两边的数字对不上。

## 8. 「谁在调 / 是不是试探」

只有 nginx 说得出（`traffic-attribution.sh`）。现网判读过的三种形状：

- **agent 会话**：UA `Mozilla/5.0 (compatible; AgentService/1.0)`，一个 IP 连续多天，
  prompt 单调增长（3.2k→3.4k）、成对相隔 5s、`finish_reason=tool_calls` 占最大桶、响应体 46KB–2.4MB。
  12-11 起从 `223.166.135.66`（141/118 次）换到 `183.193.158.69`（189/69）再到 `.102`（204/156）——
  同一 /24 的动态地址，一台机器。
- **扫描试探**：`GET /v1/models` 大面积 401（`python-httpx`、`curl/8.5.0`、
  `authorized-ai-gateway-fingerprint/1.0`），**不产生结算行**，可忽略但值得知道。
- **对着管理 API 打**：`401 /api/user/self` 206 次（43.225.196.242）、
  `401 /api/channel/?page_size=1` 65 次（189.24.109.77）——全是 401，但这条面比 `/v1/models` 更该盯。

## 9. 冻结 SLA 口径时建议写进去的六条

1. 任何 p50/p90/p95 必须带 **窗口 + n**；表在实时写，不绑窗口的数字每次跑都在变（实测 40 分钟内 659→674）。
2. 一个指标一句分母：节点 SLA 用 A∪C 但排掉 `client_cancel`；用户体验用 A∪C∪B；两条不能混。
3. 最小样本：按渠道 × 模型 × 天，n < 60 只报 p50/p90 与 max，不报 p95（现网一天 50 上下，p95 就是最慢那一两笔）。
4. 失败侧要单独报「次数 + 阶段」，别把它的计时当 0 塞进分位（现在它根本没有计时）。
5. 首包预算说明写「哪一侧的超时」：中心 330s 与桩 90s 是两回事。
6. 价格与结算的可重算性先补 `usage_source='none'`（§6），否则守恒核对会在 7.8% 的行上失败。
