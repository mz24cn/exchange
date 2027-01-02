# 卫星本地：模型身份层与选路统计层（2026-12-28）

回答的是一个问题：**要在卫星上挑推理节点，先得看得见什么**。

前置决定（用户定的 C 方案）：推理节点的选择权在卫星，不依赖中心设的 `weight` 与优先级。
现网证据支持这个判断——中心 roster 里 `weight` 长期是 0（视为排空），卫星真实排序只用了
`weight`、空闲并发、`cold_start_ms`、node_id 字典序；**实测 TTFT、失败历史、连续失败次数
从来没被记过**。没有这些事实，任何"最优排序"都是猜。

这一轮只做两件事：

1. **模型身份层**（`satnet-core/src/modelkey.rs`）：把"消费者写的名字"和"桩实际供的名字"对上。
2. **统计层**（`satnet-core/src/stats.rs`）：把每一次选路的**依据**和每一次执行的**结果**记下来。

排序函数本身**故意先不动**——两件事做完，才有资格谈排序。

---

## 1. 模型身份层：放宽到哪一步为止

| 层级 | 规则 | 例 |
|---|---|---|
| `Exact` | 逐字节相等 | `qwen3.8-flash-next` == `qwen3.8-flash-next` |
| `Loose` | ASCII 小写 + 去掉**一个**命名空间前缀（最后一个 `/` 之后的部分）后再相等 | `NVIDIA/Nemotron-3-Ultra` ↔ `nemotron-3-ultra` |
| `Loose` | 请求**末尾** `*`：归一化后前缀匹配 | `nemotron-3-ultra-550b-a55b*` → 裸名与 `:free` 都算（见下） |

刻意**不**做的事：

- **不折叠量化标签**：`x-q4_k_m`、`x_iq3_s` 是不同供给（不同价、不同配额），不是拼写差异。
- **不折叠 `:free`**：`nemotron:free` 与 `nemotron` 是两个模型。
- **不自动做子串/前缀匹配**：`qwen3` 不匹配 `qwen3.8-flash-next`，否则 404 会变成随机命中。
  要这种语义只能由消费方自己在末尾写 `*`（见下面「末尾 `*`」）——卫星永远不猜。
- 名字里带 `|`（桩的多路标签）时取最后一段参与比较。

放宽必须**可追溯**，否则就是一次无人认领的改名：

- `Candidate.matched` = 这条供给**实际对外用哪个名字**；`Candidate.fuzzy` = 是否靠放宽命中。
- 命中层级写进决策记录（`exact` / `loose` / `none`）。
- 转发出的 JSON 请求体里的 `model` 会被改写成**被服务的那个名字**（仅当 body 是可解析的
  JSON 对象且 `model` 是字符串；否则原样转发）。日志打 `model_rewritten`。
- 查不到名字时 `near_misses` 只给**建议**（先子串、再"第一个 `:`/`.` 之前的家族名"），
  **不改变 404 语义**。给调用方的建议（`near_misses_offered`）只看中心放行的那份目录，
  被闸掉的模型不会从建议里漏出去；给运维/上报的那份（`near_misses`）保留桩声明的全部。

**同一个模型的 `:free` 版与不带标签的版本 = 两个模型。** 现网确实在同时报
`nvidia/nemotron-3-ultra-550b-a55b` 与 `nvidia/nemotron-3-ultra-550b-a55b:free`：裸名字只会
命中不带 `:free` 的那根隧道（大小写与命名空间前缀照旧宽匹配），点名 `:free` 只会命中带
`:free` 的那根；如果只有 `:free` 在报，裸名字是 **404 + 建议名**，不是"悄悄换成免费版"。
把两者当成同一个模型 = 用户点的和实际跑的不是一回事，账也按错的口径算。
测试：`a_free_variant_is_a_different_model_not_a_cheaper_route_to_the_same_one`。

**末尾 `*` 是消费方点名的通配（2026-12-29 决定）。** 上面那条"两种拼法是两个模型"是默认，
不是死规：消费方自己说"哪种拼法都行"时，得让他说得出。写法只有一种——**最后一个字符**是
`*`，且归一化后前缀至少 3 字符：

| 请求 | 命中 | 说明 |
|---|---|---|
| `nemotron-3-ultra-550b-a55b*` | 裸名**与** `:free` | 都是 `Loose` |
| `nemotron-3-ultra-550b-a55b` | 只有裸名 | 带不带命名空间前缀决定 `Exact` 还是 `Loose` |
| `nemotron-3-ultra-550b-a55b:fr*` | 只有 `:free` | 前缀是在**归一化之后**比对的，所以标签也能当锚 |
| `*`、`nvidia/*` | 不算通配 | 空前缀 = "随便给一个"，禁止：点名是账本口径的一部分 |
| `ne*` | 不算通配 | 前缀宽到没边，多半是打错 —— 404 + 建议名比路由到不相干模型便宜 |
| `nemotron-3-ultra*550b` | 不算通配 | `*` 不在末尾就是名字里的普通字符 |

通配永远到不了 `Exact`（桩报的名字里没有 `*`），所以 `fuzzy` 必为真，响应体的 `model`
会被改写成实际供的名字——消费者永远看得见这单跑的是哪个拼法。

命中之后还有一步**收敛**：同一根隧道里 `...a55b` 与 `...a55b:free` 是两条真不同的供给
（不同上下文、不同 channel、不同冷启动预算）。选路必须先收敛到一个具体模型，再读它的
channel / context / cold_start / state，否则落账时说不清跑的是哪个。收敛规则是确定性的
**附加限定最少的那个优先**（公开名最短，再按字典序），不是"桩先报哪个"——让声明顺序决定
价格，事后查起来像 bug。跨隧道选哪条仍由 `Registry::candidates` 的排序决定。

一个方向的代价：通配是**收敛之后**才过中心供给闸的。被挑中那个若恰好被中心关掉，这一单
按 `SupplyOff` 拒掉，**不会**偷偷换到另一根被放行的拼法——与"放宽不许把中心明确关掉的模型
从别名这条路放出去"同向。要精确控制就在中心侧按声明名管、让消费者点名具体拼法。

账本照旧保持原貌：带 `*` 的问法原样进 `LedgerRow.model`；统计里 `model_asked` 带 `*`、
`model_served` 是实际供的名字。离线租约的 meter scope 按名字匹配时 `x*` 与 `x` 是两个 key，
各算各的（与"两种拼法两个 key"同一取舍）。

还有一条要说清：satmeter/1 的**计量口径按问法选 tokenizer**。编码表是逐字节匹配的，所以放宽命中（`Vendor/GPT-4O`）与末尾 `*`（`gpt-4o*`）都会落到 spec 的 `default_encoding`，而不是该模型自己声明的那份。这不是两边不一致——canonical 里 `model=` 用的就是未剥离的原名，中心独立重算时也拿这份，数仍然可重算；但口径更粗。**要按某模型的精确 token 口径结算，就别让这个名字经过放宽或通配**：点名。这条对放宽匹配本来就成立，通配只是把它照出来。

还有一句：**通配只在卫星入口生效**。调用方若走中心 new-api 那道入口，new-api 先按自己的
模型表校验，带 `*` 的名字到不到得了卫星是另一回事——现网要这个语义就得让 new-api 透传。

测试：`a_trailing_star_lets_the_caller_accept_either_spelling`、
`a_star_that_found_nothing_still_gets_concrete_suggestions`、
`a_star_converges_on_one_model_before_any_metadata_is_read`、
`a_trailing_star_routes_but_the_ledger_keeps_the_asked_spelling`。

**账本按原貌记，不归一化**（2026-12-29 决定）。归一化只发生在**选路与统计的键**上；
`LedgerRow.model` 仍是消费者写的那个拼法，桩侧计费口径与中心对账都不动。代价说清楚并
接受：同一个模型的两种拼法在离线租约的 meter scope 匹配里是两个 key，各算各的。理由是
"消费者到底怎么写的"这条线索一旦在账本里被抹平，就再也查不出是谁在用什么名字调、
宽匹配到底救回了谁。统计表里两边分开（`by_asked` 按原文、`by_model` 按归一化），
账本与统计表按 `request_id` 对号。测试：`a_loose_match_forwards_the_served_name_and_records_both_spellings`。

同一台机器同时报两个拼法（现网 cc-gtx1080 的 `Qwen3.8-Flash-Next` 与 `qwen3.8-flash-next`，
两个上下文、两路上游）时：精确命中只取精确那一组，**不跨组借元数据**（channel、context、
cold_start 都只从被选中层级取）。`hard_for` 返回 `(context, quant, vram_mb, input_modalities)`，
`cold_start_ms_for` / `sla_ttft_ms_for` 取该层级内的最大值——宁可保守。

---

## 2. 统计层：记什么

**一张表四个上卷 + 两个近期窗口**，全在卫星本机内存，开机时从**已落盘账本**回灌：

- `by_node_model`：`(node, 归一后的模型键, channel)` —— 一台桩可以在相似名字下跑不同量化、
  不同上游，**不按 channel 分开就会把两条路的历史混成一条**。
- `by_node` / `by_model` / `by_asked` / `overall`。
- `by_asked` 按**消费者写的原样**归档（不归一）：宽匹配把五种拼法收敛成一个模型之后，
  "这五种拼法各自多少次、各自成功率"只剩这张表能回答。
- 分位数窗口（`WINDOW=200`）+ EWMA（`EWMA_ALPHA=0.3`）：EWMA 给选路的敏感度，
  窗口给 SLA 那套说法（均值把长尾巴藏起来）。

每个请求一条 `Sample`：account、请求名、**实际服务名**、fuzzy、channel、engine/桩版本、
选路时声明的 state/cold_start/context/quant、是否自用、选中名次与候选数、上报陈旧度、
候选空闲并发与 weight、结局与错误码、HTTP 状态、TTFT、全程、输出 token/字符、
**输入字符数**、入体字节、是否流式、计费微分。

**不记提示词正文、不记响应正文**：挑节点不需要知道用户问了什么。

聚合口径里几个必须写清楚的点：

- 吞吐按 **µs/token**、**µs/字符**存（ms 口径下 2000 tok/s 的引擎会算成 0），
  且只算**成功且生成段（duration − ttft）为正**的样本——"跑了 3 秒没出一个字"绝不能
  变成 0 µs/token，那会把最坏的机器算成最好的。
- 冷/热按**选路当时**的声明状态分桶（`picks_loaded` / `picks_cold` / `picks_state_unknown`），
  不是事后的 `finish_reason`。
- `declared_cold`（桩声明的冷启动预算）**0 不记**：0 是"没声明"，记进去等于把不声明
  伪装成"很快"。它和 `cold`（实测首字）并排存在，才能回答"这台的声明能不能信"——
  现网大量节点把 `cold_start_ms` 报成 0。
- `in_chars`（单位 `chars`）与 `ttft_per_kchar`（单位 `ms_per_kchar`）：**单位写在数据里**，
  否则一定有人把字符数当毫秒读。这两列是为了把"输入规模明显不同的两台"分开比。
  **别把它当真相**：`satnet-sla-observation.md` §4 按 prompt 分桶的现网结论是
  「小 prompt 那一桶 p95 反而更差」（<800 → p95 20302；≥2500 → p95 9112），
  说明输入规模至少**解释不了**那条尾巴。尾巴的成因（排队、冷、抢占）看 cold/warm 与 `fail_by`。
- `fail_by` 用 outcome 或 err_code（谁有名用谁）；账本回灌时 `ERR_UPSTREAM` → `tunnel_closed`，
  原始 `finish_reason` 不许盖住隧道断开这个事实。
- 收尾词的分类里 **`tool_calls` / `function_call` 算成功**：OpenAI 语义里这就是完成，只是停在
  工具调用上。sat-cn-main 上第一次回灌后 `fail_rate` 报 58%，拆开账本一看 1092 行里 591 行是
  `tool_calls`——按失败计会把一整批健康节点判成坏节点，还会让 shadow 排序据此惩罚它们。
  认不出来的收尾词仍按失败计（`content_filter` 就是这么处理的），别顺手放宽整条规则。

回灌走 `seed_from`：**喂分位数窗口和聚合，但不进"近期逐条样本"窗口**。
"近期样本"是本次进程亲眼看见的请求，从历史伪造出来会让排查对不上号。
刻意不再单独存一份统计文件——账本之外多一份历史，就是两份会互相矛盾的事实。

---

## 3. 每次选路的决策记录（包括选不出来的）

`Decision`：请求 id、请求名、命中层级、实际服务名、选中的 node/channel、拒绝结论
（`no_supplies` / `busy` / `draining` / `owner_unknown`）、候选总数、可投数、
**被剔原因分布**（`NoModel` / `SupplyOff` / `Busy` / `Draining` / `ScopeLeased` / `SelfTrade`）、
前 8 条候选快照、影子选法与口径。

为什么没路由出去也要记：404/429 不落账（没消费算力就不该有账），但它是
"这个模型在这台卫星上到底有没有货"的唯一证据。`SupplyOff` 多 = 中心供应闸在削；
`Busy` 多 = 真的满了；`NoModel` 多 = 名字没对上（宽匹配上线后这一项就是它的效果计量）。

**影子选法**（`stats::shadow_pick`）只对照、不参与真实决策：同一批可投候选里，
"当时若只按已知历史挑"会挑谁。要点是**口径必须整轮统一**——每千输入字符毫秒比裸 TTFT
小一到两个数量级，一半候选按这个排、另一半按那个排，结果只是把"谁接长上下文"洗成"谁快"。
所以只有当**所有**可投候选都攒够 `SHADOW_MIN_SAMPLES = 3` 条归一样本，这一轮才用
`ttft_per_kchar`，否则退回 `ttft`；用的口径记在 `shadow_basis` 里。
没有历史的候选排最后（不当 0 ms = 凭空偏好新机器，也不当无穷慢）。

真实排序 vs 影子排序的差异（`shadow_differs`）攒够样本之后，就是换排序键的依据。

---

## 4. 怎么看

仅回环诊断口（默认 `127.0.0.1:19192`）：

- `/supply-stats` —— 完整快照：`overall` / `nodes` / `models` / `asked` / `node_model`
  （key 形如 `node | model | channel`）/ `no_route` / `recent_samples` / `recent_decisions`。
- `/supply-stats/brief` —— 只给聚合 + no-route（带目录里的近似名建议），便于脚本轮询；
  逐条样本与逐次决策的条数在这里以计数出现。

两条路径顶层都带一个 `journal`：`enabled` / `path` / `bytes` / `max_bytes` /
`written_this_boot` / `rotations` / `loaded_at_boot{samples,decisions,no_route}` / `error`。
**没落盘时它会明确报 `enabled: false`** —— "这张表存不存"不该靠读代码回答，也不该在
没写文件时装成写了。

---

## 5. 记在哪：账本之外的那一份

统计表本体在内存。**落盘是两份互补的文件**，都在 `store_dir` 里：

| 文件 | 记什么 | 谁读它 |
|---|---|---|
| `ledger.jsonl`（已有） | **结果**：谁、哪个模型、token、时长、收多少钱；链式哈希，发给中心结算 | 对账、`/metrics`、开机回灌聚合 |
| `stats.jsonl`（这一轮加） | **现场**：声明状态、桩自报的冷启动预算、走哪条 channel、fuzzy、rank/considered/report_age、候选快照、输入规模、结果分类 | 本机 `/supply-stats` + **离线分析**；**不发中心** |

两份**按字段分工、不重叠**（只有 `request_id` 用来对号），所以不会出现两份互相矛盾的历史。
为什么不把现场塞进账本：账本要经 `satset/1` 上行，卫星的私人观测不进那条路；而且账本行
有链式哈希，加字段 = 改历史。

### 只写不读（2026-12-29 决定）

`stats.jsonl` **不在开机时灌回内存**。它是给后续算法分析用的语料：拟合打分函数、比对影子
选择与真实选择的分歧，都在卫星进程外读这个文件做。开机只做两件事——挂上文件（为了知道
何时轮转）、从**账本**把二手结果补进聚合。理由与代价都摆明：

- 重放的代价是具体的：要么把现场重复计一遍（同一单日志里一份、账本回灌又一份，样本数
  虚高，"这台很稳"变成自己重复计数的结果），要么为此引入去重与重播排序，只换一次重启后
  的连续性；而那份连续性账本回灌已经提供二手版本（缺现场字段，但够选路热身）。
- 代价也写清楚：**内存里的现场随重启归零**。跨重启看现场靠离线读文件，不靠进程重放。
  内存表因此是"这个进程活着时看到的最近"，日志是"跨重启的完整流水"。
- 账本回灌**不往日志里多写一行**：每次重启都往分析语料里灌一份重复流水，等于自己污染
  自己的样本。回灌进来的历史也不进"本次亲眼看到"的近样本列表。
- `/supply-stats` 的 `journal` 块里有个写死的 `replayed_at_boot: false`——找"上周的现场
  去哪了"的人不必猜。

### 路径与额度

- 缺省 = `<store_dir>/stats.jsonl`（跟账本同一个目录，运维只记一个地方）；
  显式 `stats_journal = ""` = 关；`stats_journal = "<路径>"` = 挪走。
- **不要求 `[center].enabled`**：结算队列必须对着中心才有意义，选路证据对一台独立卫星
  同样有意义。没有 `store_dir` 也没有 `stats_journal` = 不落盘，和账本同一口径。
- 额度 `stats_journal_max_bytes`（默认 32 MiB，下限 64 KiB）：超了就把当前文件转成
  `stats.jsonl.old` 另起一份，**只留一份 old**。轮转不读回内容，只把体积统计接上
  （`attach` 时 stat 一次），否则重启后轮转点跑偏。
- 写不进去不阻止内存里的表继续长，但失败原因会挂在 `/supply-stats` 的 `journal.error` 上：
  只活在内存里的统计，重启后就是没统计。

### 写哪些行

样本每条都写（打分要吃）；`no_route` 每条都写（它不进账本，只有这里能回答"这个模型在
这台卫星上到底有没有过货"）；**决策只在影子选择与真实选择不一致时写** —— 一致的那些没有
信息量，写下来只会把真正值得看的几条淹掉，而决策行比样本行重一个量级。

隐私口径与账本一致：账号、模型名、request_id、时延与用量计数；**不含提示词与响应正文**。

### 半衰期

只留一份 old = 更早的现场会被覆盖。这是有意的取舍（观测的价值在最近，钱的凭证在账本里
一行不少）；要留长历史就在轮转前把 `stats.jsonl` 拷走。生产上一天十几单的卫星，一份
32 MiB 大约能装几十万个样本，远大于"攒够一次裁决"需要的量。测试：
`the_stats_journal_is_an_export_and_is_not_replayed_at_boot`（含"回灌不写日志"）、
`rotation_keeps_the_previous_generation_on_disk`、
`the_stats_journal_sits_next_to_the_ledger_unless_told_otherwise`。

---

## 6. 与中心的两条独立链路（别合并）

| 方向 | 协议 | 回答的问题 |
|---|---|---|
| 中心 → 卫星 | `satnodes/1` 签名 roster：`supply_default` / `allowed` / `denied` | **中心允许投什么**（供给门；整表替换，缺条目 = `Unknown` = 不裁） |
| 卫星 → 中心 | `settle_node_report`：online / models / model_detail / engine / stub_version / max_concurrency / observed_at | **卫星看得见什么**（可见性；新鲜度阈值须与中心 `TunnelIdleTimeout` 对齐） |

两条**都是拉式**：中心没有面向卫星的常驻接收端，卫星也只在上报时短开一条 WSS。
中心 web 上的启用/停用要变成卫星的供应门，靠的是卫星主动问 `satnodes/1`
（`ROSTER_POLL_SECS = 300`；中心 epoch 按内容指纹惰性推进，没人来问就不推）——
**最坏 ~300s**，不是 15s。要"中心一改卫星立刻知道"，缺的是那条常驻控制连接。

桩侧变化（模型启用/停止）走隧道里的 `T_MODELS` 帧：每 `advertise_interval_secs`（默认 15s，
下限 5s）整表替换该隧道的模型列表，隧道内**没有模型列表 TTL**——列表一直留在注册表里，
直到新帧、隧道移除或连接断开。所以"卫星准确知道所有模型情况"这句话要拆两半：

- **声明层面**准确：桩报的名字、context、quant、loaded/state、并发都是逐帧事实，
  且 `model_detail` 带着 channel 标签原样上报中心。
- **可路由层面**是"声明 ∩ 中心供应门"：现网曾出现桩声明 19 个名字、卫星对外目录只有 7 个，
  差值全是被中心默认关闭的闸削掉的（`SupplyDefaultOpen=false` 自 2026-12-25 起为默认）。
- **结果层面**此前完全没有：实测 TTFT、真实失败、连续失败、冷启动实测——这一轮补的就是这块。

---

## 7. 现在还不能回答什么（下一步就是按这份清单做）

1. **硬参数准入**：`context` / `input_modalities` 已能拿到（`hard_for`），但还没做
   "请求要 200k 上下文就别投只报 128k 的那台"这类硬过滤。
2. **冷状态准入政策**：`picks_cold` / `cold` / `declared_cold` 三列已就位，
   "要不要投一台睡着的机器"该由它们决定，而不是由某句"冷启动一般两分钟"决定。
3. **中心 weight 降级**：真实排序里它还在第一位；要按 C 方案换成硬参数 + SLA 软参数 +
   实时状态（故障、近期服务史）。影子差异就是这一步的换法证据。
4. **事件驱动的模型刷新**：现在 15 秒一帧；中心 web 上停用一个模型，最坏 15 秒后才生效。
5. **抢占/白天定价、自路由计量、credit 兑换**：等这些产品决定，统计层先把现场证据攒起来。
