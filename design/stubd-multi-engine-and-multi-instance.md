# 提案：一台机器多个 stubd + 单 stubd 多引擎

> 日期：2026-12-13 / 更新：2026-12-16
> **状态：主要决策已定（§13）。刀 A（引擎侧 https）与刀 B（`[[engines]]` 配置解析 + 诊断）已实现并测过，
> 随桩 `0.1.10` 发版；C–E 未动。
> 2026-12-26 追加 §14：`[[engines]]` 改名成 `[[channels]]`、**一段一份身份**（渠道化第一刀，桩 `0.1.26`）。
> §14 的第二刀（把每一路真的接进隧道）与 C 是同一件事，仍未动。**
> 位置：本文写的是桩（`stub-rs`）的行为，2026-12-16 起放在本仓库 `design/` 下，和代码同仓同一次提交对齐。
> `design/` 里的文档**不带编号**——编号只有在「一个目录里排顺序」时才有意义，跨仓库引编号必然引到不存在的文件。
> 文中「07 文档 §16 / §13」指 `new-api/docs/07-satnet-center-deploy.md`（中心侧部署与各版上线记录，
> 在 new-api 那个独立 git 里，那边的编号是那边的文件名）。
> 第二轮改动：配置两种形态都收；撞名不再炸（警告 + 丢后来者）；不做转售标记；多实例与物理机器无关；不做本机指纹。
> 读的现状：桩 `stubd 0.1.9` → `0.1.10`（`stub-rs`）、中心 `satnet/`（`v0.1.0-satnet-22` 已上线）。
> 刀 A + 刀 B 进 `0.1.10`；C（多引擎路由）按 §10 单独一刀，不夹在补丁版里。
> 目标版本：桩 `0.2.0`（本提案全部桩侧 + 打包）；中心侧可选 `satnet-23`（§9 那一刀）。

---

## 0. 需求拆成能验收的六条

1. 一台机器上可以跑**多个 stubd**，互相独立（各自连中心、各自记账）。
2. 实例 A 接本地推理后端，实例 B 接第三方 OpenAI 兼容接口（带 api-key）。
3. 一个 stubd 可以接**多个引擎**，各用各的 api-key，对外汇总成一份模型清单。
4. **同一个 stubd 下面，对外模型名不能重复**（撞名要有明确处置，不能悄悄二义）。
5. 桩侧配置里可以写**输出模型名单**，控制对外露哪些。
6. 中心供应页的逐模型开关（`satnet-21` 已上线）与桩侧名单**叠加共存**，不是二选一。

下面 §2 起按这条顺序展开；§13 是要你拍的六个决定。

---

## 1. 先把「只能接一个引擎」这件事落到代码上

不是某一处写死，是五处一起写死，所以改造得分层：

| 处 | 事实 | 位置 |
| --- | --- | --- |
| 配置 | 一根 `engine` + 一根 `engine_base` + 一根 `api_key`，全是标量 | `stub-rs/src/config.rs:153-156`（`FileConfig`）、`:188-191`（`Config`） |
| 引擎对象 | `let engine = match cfg.engine` 造出**一个** `Engine`，后面全程只传它 | `stub-rs/src/main.rs:609-620` |
| 会话 | `Sessions { engine: Engine, .. }`，一个并发闸 `Semaphore::new(max_concurrency)` | `stub-rs/src/session.rs:17,102` |
| 上报 | `advertise_models(engine, …)` 只列一个引擎，帧里 `"engine": engine.name()` 单值 | `stub-rs/src/main.rs:880-897` |
| 打包 | 一份 config、一个 unit、一个状态目录、一个计划任务，路径钉死 | `packaging/systemd/satnet-stubd.service`（`--config /etc/stubd/config.toml`、`STUB_STATE_DIR=/var/lib/stubd`） |

另外两条**已有**能力，多引擎要在它们上面叠，不能绕过去另建一份逻辑：

- 名单与命名：`modelname::Policy::publish` = 规范化 → `model_alias` → `model_allow/deny` → 按对外名去重（`src/modelname.rs:395-430`）。allow/deny **同时**按引擎原串和对外名匹配（`hits()`，`:389`）。
- 撞名中心侧已能容纳：桩上报帧刻意保留撞名的多条（`publish_report`，`:436`），中心 `applyModels` 按名字去重后把多出来的一条另开一个 `model_detail` 键存着（`satnet/nodes.go:575`、`:630-660`）——这是为了「我停过这个模型」的选择能跨改名搬过去。**对外只有一份名字**这一点，中心早就这么处理了。

---

## 2. 两个正交的维度，别混

```
维度一 实例（进程）  = 一个身份 = 一个 link_secret = 中心一个节点档案 = 一个渠道
维度二 引擎（上游）  = 一个实例里的几路上游，汇总成一份对外清单
```

- 一台机器 **两个实例** → 中心看到**两台节点**：两份 link_secret、两个渠道、两份 SLA、两份结算、供应开关各一份。
- 一台机器 **一个实例多引擎** → 中心还是**一台节点**：一份清单、一个渠道、一次结算。

两条都要，选择权在 provider。判据写进文档与 `--help`：

> 想让中心把它们当两台机器（分别开关、分别计价、甚至分别归到不同账号）→ 多实例；
> 只想「这台机器一个节点，对外一份清单」→ 多引擎。

身份这件事本来就已经是分开的：桩**不保存**节点身份，身份 = `link_secret` + `account`，编号由中心给（`config.example.toml` 的注释、systemd unit 注释），桩也**没有任何本地监听端口**（出站单向 WS）。所以「多个 stubd 抢端口/抢身份」不存在，缺的只是打包路径全是同一份（§3）。

---

## 3. 维度一：多实例

### 3.1 新开关 `--instance <name>` / `STUB_INSTANCE`

只改**默认路径与打包命名**，不改优先级链（命令行 > 环境变量 > 文件 > 默认，`config.example.toml` 开头已写）。`--config`/`STUB_CONFIG` 给了就按给的，跟今天一样。

| 项 | 不带 `--instance`（= 今天） | 带 `--instance office` |
| --- | --- | --- |
| 配置文件 | `/etc/stubd/config.toml` | `/etc/stubd/config.office.toml` |
| 状态目录 | `/var/lib/stubd` | `/var/lib/stubd/office`（账本 `ledger.jsonl` 跟着走） |
| systemd | `satnet-stubd.service`（**不动**） | `satnet-stubd@office.service`（新增模板 unit：`ExecStart=/usr/local/bin/stubd --instance %i`） |
| macOS | `com.satnet.stubd` | `com.satnet.stubd.office` |
| Windows | 计划任务 `satnet-stubd` + `run-stubd.cmd` | `satnet-stubd-office` + `run-stubd-office.cmd` |
| installer | 今天的用法一字不变 | `install.sh --instance office --name office-gpu --device "RTX 4090 24GB"` |

**升级零改动**：现有机器上没有 `--instance`，走的就是左边那一列，`link_secret` 不变 → 中心档案不变（换了 `link_secret` 等于换一台节点，这是 0.1.7 起就写死的行为）。

### 3.2 两条护栏（都是踩过坑的形状）

1. **同名实例只允许一个进程**：`<state>/instance.lock` 上 flock，抢不到就退出并点名「`office` 已在跑（pid …）」。systemd `Restart=always` + 手工再起一次是最常见的翻车姿势。
2. **两个实例用同一个 `link_secret` = 互相顶掉**：中心 hub 遇到同 `node_id` 的新连接会把旧隧道关掉（`satnet/hub.go:244` `replaced by new connection`），结果是两边来回 flap，日志里只有一串 401/重连。桩侧护栏：每个实例在**自己**状态目录写 `secret_fp = sha256(link_secret)`，启动时扫同级状态根目录，发现兄弟实例指纹相同 → **拒绝启动**，点名两个实例名。中心侧再补一条日志：同一 `node_id` 在 60s 内被替换 ≥3 次就 `SysError` 点名——这条不拦，只让运维看得见。

### 3.3 打包侧的连带（上次 0.1.7 就是栽在打包门禁）

`install.sh` / `install-service.ps1` 加 `--instance`/`-Instance`，并继续受 `packaging/verify.sh` 的 bash 3.2 与 `.ps1` UTF-8 BOM 门禁；`packaging/tests/install-identity.sh` 那 251 条的套路照搬一组实例用例：不带 `--instance` 落老路径、带 `--instance` 落新路径、同名重复装不覆盖 `link_secret`、两个实例各自 `--name/--device`、`--instance` 名字非法（含空格/斜杠/非 ASCII）当场退 2。

---

## 4. 维度二：一个 stubd 接多个引擎

### 4.1 配置形态：两种写法都收（解析成同一个 `Vec`），主推 A

**写法 A · 表数组 `[[engines]]`**（一个引擎一段，注释写在字段右边）

```toml
# 现有键全部保留，含义不变（见 §4.2 的继承表）
link_secret = "…"
account = "mike"
name = "office-box"

[[engines]]
id = "local"                      # 可省；省了按顺序给 e1/e2。[a-z0-9][a-z0-9_-]{0,31}
kind = "auto"                     # auto | ollama | openai（含义与今天 engine= 一致）
base = "http://127.0.0.1:11434"
device = "GTX 1080 8GB"           # 这一路的硬件（中心展示/评分用）
vram_mb = 8192
cold_start_ms = 30000
sla_ttft_ms = 3000

[[engines]]
id = "vendor"
kind = "openai"
base = "https://api.vendor.example/v1"
api_key = "sk-…"                  # 只进「桩→引擎」这一跳的 Authorization
timeout_ms = 120000
max_concurrency = 1               # 这一路的闸（第三方常有 RPM/并发限制）
prefix = "vendor/"                # 命名空间：对外名加前缀，见 §6
model_allow = "vendor-a,vendor-b"
```

**写法 B · inline 一行一个引擎**（紧凑，`config.example.toml` 里也照样给一份）

```toml
link_secret = "…"
account = "mike"
name = "office-box"

# 本地 Ollama：不写 key；硬件按这台机器标
engines = [
  { id = "local",  base = "http://127.0.0.1:11434", device = "GTX 1080 8GB", vram_mb = 8192 },
  # 第三方：自己的 key、更长的超时、只放两个名字、加前缀防撞名
  { id = "vendor", kind = "openai", base = "https://api.vendor.example/v1", api_key = "sk-…", timeout_ms = 120000, prefix = "vendor/", model_allow = "vendor-a,vendor-b" },
]
```

差别只在人手上，不在语义上：**B** 一行一个引擎、好读好复制，但 TOML 的 inline table **内部不能换行也不能插注释**，字段一多就是根两百字符的线，改中间某个值顺手删个逗号就少一路；**A** 一个引擎六到八行，「哪一路哪一项」在文件里当场说得清。0.1.7 那轮学到的就是**配置里的注释比错误信息管用**，所以 `config.example.toml` 与文档主推 **A**，B 留给「一两个引擎、纯本地」的紧凑场景。

### 4.1b 规则（按「不随便失败、尽量按成功跑」重写）

- **两种键都不出现 → 与今天 100% 一致**：内部等价于一个 `id="default"` 的引擎，取 `engine`/`engine_base`/`api_key`/`engine_timeout_ms`。不写新东西的老机器不经过任何新代码路径。
- **老键与引擎列表同时出现 → 不报错，合并**：老键那一路当成**第一个**引擎（`id="default"`）与列表拼起来，同时打一条点名警告：「`engine_base=…` 已作为引擎 `default` 接入，它和列表里的 `local` 是不是同一台？」。既然撞名都不炸了（§6），合并的最坏结果就是「后来者的名字被丢 + 一条警告」；不会出现「我删了 `engine_base` 它怎么还在连」，因为警告明确写着它被接进来了，`--print-engines` 也能看到最终生效集合。
- **上限 8 路**。`base` 重复**不是错误**：同一个网关配两个 key 各放一批模型是合法配法（前提是对外名不撞）。
- `id` 缺失或非法一律**清洗**（转小写、非法字符换成 `-`、清洗后撞车就追加序号），清洗与追加都打警告，不炸。
- CLI 只保留老那一套（`--engine-base`、`--api-key`、`--model-allow` …）：多引擎走配置文件。把 `--engine` 做成可重复会让优先级链（CLI>env>文件）变成列表对列表，收益小、事故大。
- 新增 `stubd --print-engines`：逐路打 id / kind / base / api_key(mask) / 实际生效的超时与并发闸 / 这一路进来了几条、被丢了几条，**末尾打这份汇总清单**——中心看到的名字必须能在本地一眼复现（0.1.9 命名那次学到的）。
- 唯一真的退 2 的，是「桩无法确定自己是什么」而不是「可以降级」：TOML 语法错、一个能用的 base 都没有（老键空 + 列表空/全是空 base）、`link_secret` 不合法（已有）、实例锁被占（§3.2）、两实例同 `link_secret`（§3.2）。其余一律 warn + 继续跑。

### 4.2 继承表（引擎级没写就取节点级，写了就覆盖）

| 引擎级字段 | 缺省 |
| --- | --- |
| `kind` | `auto`（先 `/api/tags` 再 `/models`，探测带**这一路自己的** key，见 `engine/mod.rs:80-95`） |
| `timeout_ms` | 节点级 `engine_timeout_ms` |
| `max_concurrency` | 节点级 `max_concurrency` |
| `cold_start_ms` / `sla_ttft_ms` | 节点级同名（`Disclosure`，`engine/mod.rs:36-40`） |
| `api_key` | **不继承**节点级 `api_key`：老键的 key 只跟着老键的 base 走。否则「节点级 `api_key` 本是本地 llama-server 的」会被当 Bearer 发给第三方 host——把 key 送到不相干的域名，是这类改造最容易顺手写出来的洞 |
| `device` / `vram_mb` | **不继承**，按路写，不写就空。拿本机显存去标一路云 API，中心的 SLA 评分就会把它当本地卡比 |
| `model_allow` / `model_deny` / `model_alias` / `prefix` | **不继承**：引擎级不筛就是全露，节点级名单仍然生效（§5） |

### 4.3 执行路径

`Sessions` 从「一个引擎」变成「引擎列表 + 一份 `对外名 → 引擎下标` 快照」。快照在每轮 `publish` 后**整体替换**（今天的 `cold_ms: Mutex<HashMap>` 同一个套路），不做逐请求现算——逐请求现算意味着每个请求都要遍历引擎列清单，且「这轮列不到」的引擎会被误判成没有这个模型。

- **查不到名字** → `404 satnet_model_not_found`，消息带上「这台机器现在对外的名字（前 20 个）」。今天这一步是把名字原样丢给引擎（`session.rs:300-305` 取 `body.model` 后直接 `engine.execute`），错误形状由引擎决定，`modelname.rs` 顶部那条「不建规范名→原始路径映射」的取舍因此只能靠桩自己说清楚。
- **语义闸门**：中心按**渠道类型**决定打 `/v1/chat/completions` 还是 Ollama 原生 `/api/chat`（`satnet/proxy.go:204-218`；桩侧 `session.rs:259-263` 判 native）。多引擎后，native 请求只能落到讲该协议的引擎（`Engine::speaks`，`engine/mod.rs:60-68`）。落到只讲 OpenAI 的引擎 → `409 satnet_protocol_mismatch`，消息点名「模型 X 在引擎 `vendor`（openai）上，这台节点的 Ollama 类型渠道接不了它；把它配到 ollama 引擎，或用 OpenAI 类型渠道」。这条限制在 §8 的 v2 里去掉，v1 先用明确错误兜住，**不要**偷偷改写语义。
- **并发**：节点级闸（`max_concurrency`，中心的 `capacity` 帧与 429 语义不变）+ 引擎级闸（`max_concurrency`），按 节点→引擎 顺序拿，任一满 → `429 satnet_busy`，消息带 engine id。「本地 GPU 2 路 + 第三方 API 1 路」这种配法，没有引擎级闸就会被中心按节点级放进来、然后被第三方 429。
- **超时**：`budget = 该引擎 timeout_ms + 该模型已披露 cold_start_ms`，中心 `X-Satnet-Timeout-Ms` 更小则从之（`session.rs:310-325` 现逻辑，只把 `self.engine_timeout_ms` 换成按模型取到的引擎值）。第三方 API 的超时天然比本地长，这一刀必须按引擎，不按节点。
- **换引擎重试：不做。** 一个对外名只路由给一路（§6），不存在「同一模型两路都挂」可切；失败就失败，重试归中心的渠道重试策略管。真要给同一模型配两路做冗余，得先有跨路/跨节点的质量分，那是积分那轮的事。
- 本地留底账本（`ledger.jsonl`）里 `engine` 字段从「kind」改成「engine id」——事后对账要能分清是哪一路出的钱。

---

## 5. 名单叠加：三层都只能收窄

```
可路由(名字) = 引擎实际列出 ∩ 引擎级名单 ∩ 桩级名单 ∩ 中心供应=on
```

| 层 | 在哪 | 语义 |
| --- | --- | --- |
| 引擎级 `model_allow/deny/alias/prefix` | 桩（新） | 这个引擎里哪些条目、对外叫什么 |
| 桩级 `model_allow/deny` | 桩（已有，含义不变） | 跨所有引擎汇总后再收一次，**只收窄不放大**（`config.example.toml`：「中心不会替你决定该暴露哪些模型」） |
| 中心级逐模型开关 | 中心 `provider_node_supply`（`satnet-21` 已上线） | 供应页上逐个开关；`SetSatnetChannelModels` 写渠道 models 与 ability 索引 |

两条与已上线语义必须一致，这里显式写死：

1. **任何一层放开都不会把「已经关掉的」放回来。** 桩重报清单不会放开已停供的模型（`satnet/nodes.go` 那段「重报一次，停掉的模型全放回去」正是要堵的洞），改名/挪目录/换引擎也一样要靠 `native_id` 把停供决定接过去（`modelname.rs` §6 的规则）。
2. **桩侧把某模型从名单里摘掉，中心供应页那一行不会自动消失**，只是不再可路由；下次 advertise 起中心按上报清单收敛（`clearReportedModels` / `SetSatnetChannelModels`）。这条要在供应页文案里写明白，否则 provider 会以为「名单里没写 = 中心也删了」。

**不支持「放大」**：桩级名单写一个引擎里没有的名字，只会得到「列不出名字」的日志和空清单，不会凭空多出一个模型——中心按能力索引路由，凭空的名字等于给用户一条必然失败的路由。

---

## 6. 撞名（你点名要的那条）

**定义**：同一个 stubd 内，两个引擎的**对外规范名**相同（不是引擎原串相同）。今天单机就能撞（两个 gguf 文件 basename 相同），多引擎只是把概率放大。

**处置：只警告，丢后来者，绝不因为撞名退出。**（你定的这条，也确实是这台机器该有的行为——为了一个名字把整台机器下掉，损失比留着大。）

| 时机 | 动作 |
| --- | --- |
| 启动时（含 `--self-check`） | 打一条点名警告：`对外名 qwen2.5 同时来自引擎 local 与 vendor：留 local（声明在前），vendor 的那条不上报`；然后照常用第一路继续跑 |
| 运行期（周期 advertise，引擎列表会变） | 同样只警告（`warn_once`，同一条不刷屏），裁决结果不变 |

**裁决量必须确定**：按 `[[engines]]` 配置文件里的**声明顺序**保留前者，不能按「谁这一轮先列出来」——后者会随引擎重启顺序变，导致中心这一轮模型是 A、下一轮变成 B。`--print-engines` 打得出这份裁决结果。

**「丢弃」只作用于两处，不作用于上报帧**：

| 处 | 撞名时 | 为什么 |
| --- | --- | --- |
| 隧道里的目录（`GET /v1/models`、`GET /api/tags`） | 只留前者（走 `Policy::publish`，`modelname.rs:395`） | 你要的「对外模型名不能重复」；两个同名算力也卖不出两份 |
| 请求路由（`对外名 → 引擎`） | 只留前者 | 中心按名字索引，二义只会让预算与 SLA 说不清 |
| `models` 上报帧 | **两条都留着**（走 `Policy::publish_report`，`:436`） | 中心 `applyModels` 本来就按名字去重、并把多出来的一条另开一个 `model_detail` 键存着（`satnet/nodes.go:630-660`）。这条记录是「我停过这个模型」的选择跨改名/换目录/换引擎搬过去的**唯一证据**；桩这边先丢了，中心就看不见，被 basename 撞名绕过一个已关掉的模型——正是 `satnet-21` 堵过的那类洞 |

消歧手段（按好用程度排）：

1. `prefix = "vendor/"` —— 引擎级命名空间，作用于对外名（中心早就容忍带前缀的名字，`ollama/` 那套 `TrimPrefix` 双查在 `satnet/proxy.go:66-69,129`）。
2. `model_alias = "vendor-a=vend-a-70b"` —— 已有能力。
3. 引擎级 `model_allow` / `model_deny` —— 直接把其中一个藏掉。

跨引擎的 `native_id` 保持**今天的算法不变**（`sha256(引擎原串)`），只在上报条目里加 `engine: "<engine id>"`。理由：`native_id` 是中心接旧停供选择的证据，改算法等于把线上所有已登记的停供选择抹掉；两个引擎交出同一条原串（同一个文件挂两路）也不是错误，两条都留、路由给前者即可。

---

## 7. 帧与兼容矩阵

新增都是**加字段**，桩侧解码本来就宽容（`frames.rs` 全 `#[serde(default)]`），中心 Go 侧 `EngineModel` 加字段即可。

| 帧 | 不变（老中心靠这些） | 新增（新中心才读） |
| --- | --- | --- |
| `hello` | `engine` = 第一个引擎的 kind、`engine_base_url` = 第一个引擎 base、`max_concurrency`、`device`/`vram_mb`/`cold_start_ms`/`sla_ttft_ms`（`main.rs:744-762`） | `engines: [{id,kind,base,has_auth,max_concurrency,timeout_ms,device,vram_mb,model_count}]` |
| `models` | 顶层 `engine`、每条 `name`/`platform_model`/`native_id`/`state`/`cold_start_ms`/`sla_ttft_ms`…（`main.rs:897`） | 每条 `engine: "<id>"`、`protocol: "openai"\|"ollama"` |
| `capacity` | `max_concurrency`/`active`/`state` | 可选 `per_engine: [{id,max,active}]`（只为显示，不参与中心排队） |

矩阵：

- 老桩 + 新中心：帧字段全是可选，中心按单引擎路径走，行为 = 今天。
- 新桩 + 老中心：`engines`/每条 `engine` 被忽略，顶层 `engine`=主引擎 → 中心渠道类型仍按主引擎判，能跑；限制就是 §4.3 那条 `protocol_mismatch`。
- 桩版本照旧进 `stub_version`（中心已按 varchar(64) 截断，见 07 文档 §16 那个坑）。

---

**硬前置（已做完，2026-12-15）**：原来 `src/httpclient.rs` 明确拒绝非 `http` scheme，`engine_base = "https://…"` 直接报错，注释自己写着「等 M1 把这段换成 rustls」。所以「一个 stubd 接第三方接口（带 api-key）」**第一步不是多引擎，是先把桩→引擎这一跳出站加上 TLS**。已落地的形状：

- `tokio-rustls` + `webpki-roots` 提成直接依赖（两个版本本来就在 `Cargo.lock` 里，连中心 `wss://` 用的就是它们，不新增下载）。`http` 走明文，`https` 走 rustls，SNI 与证书主机名核对照做。
  **没有加 `MaybeTls` 流类型**：`Response` 与 `Body` 改存 `Box<dyn AsyncWrite>` / `Box<dyn AsyncRead>`，明文与 TLS 在 `connect()` 一处抹平，`engine/ollama/openai` 一个字没改；TLS 流没有 `into_split`（加解密有状态），读写共用同一个流对象由 `tokio::io::split` 分。
- 信任锚只有 webpki 内置根（跟连中心那条 TLS 同源），**不读系统信任库，也没有 `insecure`/`skip_verify`**：那种开关一旦存在，总有一天会被写进别人的配置里。自签 / 内网 CA 连不上，报错按原因点名（证书链 / 名字不匹配 / 已过期 / 对端不像 TLS），并写清出路：换一张正经 CA 的证书，或在引擎那台机器上放个明文反代做 TLS 终止。
  （顺带更正：两个仓库都搜不到 `SATNET_CA_FILE` / `SATNET_INSECURE`，上一轮口头说「照 07 §13 试这两个变量」是错的，别去找。）
- `ClientConfig` 进程级缓存一次：桩每帧都新建连接（没有会话复用），不缓存就成了每帧白付一次「解析一百多个根证书」。
- `Host:` 头只省默认端口（`https://api.x` 发 `Host: api.x`，非 443 端口照带），避免对面按 SNI + Host 做虚拟主机路由时被 :443 挑头。
- `main.rs` 那条「api-key + 引擎不在 loopback = 密钥明文上网」的警告收进 `should_warn_plaintext_key(key, base)`：**有密钥 + 非本机 + 非 https** 三件凑齐才打，接 https 第三方不再被误警告。
- 测试（`src/httpclient.rs` 新增 6 条 + `tests/fixtures/` 一张自签证书）：协议白名单、Host 头只省默认端口、对面是明文服务时出站第一个字节是 `0x16`（ClientHello）而不是 `GET`、**默认信任锚拒自签证书**、换成自签锚之后完整 TLS 往返（key 确实在密文里）、以及一条纯函数验 Host 头规则。


**密钥卫生**（沿用今天，逐条确认不松）：只拼进出站 `Authorization: Bearer`；含 CR/LF/NUL 直接拒发（防请求头注入）；不进任何出站帧；日志与 `--print-paths` 只打 mask；配置文件 `root:stubd 0640`。

**不做「外部 API / 转售」标记。** 判据本身可绕（在本机放个明文反代，`base` 就变回 `127.0.0.1`），做出来只是个可以被随手抹掉的标签，还要为它加中心侧字段与供应页文案。

于是这条路的诚实性靠两件本来就在的东西：

- **超时与 SLA 按引擎写**（§4.2、§4.3）：云 API 的 TTFT 天然比本地长，`timeout_ms` / `sla_ttft_ms` / `cold_start_ms` 必须能一路一个值，否则第三方那一档会把本地模型的超时预算一起放宽（今天节点级一个值就是这个问题）。
- **中心已有实测**：`provider_usage_events.tunnel_ttft_ms` / `provider_payouts.ttft_ms` 是每一跳实测（satnet-22 已在写）。实测比披露硬：一路自称 `sla_ttft_ms=3000` 的云 API，被实测打出来就不好看，不需要桩自证是本地还是外部。

桩里那句注释（`session.rs`「允许接入任意模型（含引擎代跑的上游云 API）」）保留，措辞改成「这一路可能是别人的 API，超时预算按引擎给」。

---

**刀 B 已做完（2026-12-15）**：`[[engines]]` 进主干，形态与 §4.1 A 一致。落下来的形状：

- **两层结构，别合成一层**。`EngineFile` 只描述「TOML 里写了什么」（字段全 `Option`，写没写一眼看得出来），`EngineSpec` 是**继承 + 清洗 + 校验之后**的样子。§4.2 那张继承表本质是一句「这一路自己没写吗」，把它摊平成一个结构，`None` 和「填了节点级的值」就再也分不开，`--print-engines` 答不出「这一路的超时是哪来的」。
- **老键那三个值 = 排在最前那一路的快照**，在 `Ok(Config {..})` 之前先 clone 出来。所以 hello 帧、`Engine` 构造、所有读 `cfg.engine_base` 的老代码**一行没改**——只有列表、没写老键的配置也自动落在 `engines[0]` 上，中心看到的 `engine` 类型不会因为「加了列表」而变。
- **`legacy_present` 判的是「有没有真写过值」，不是「CLI 传过没有」**。只填 `link_secret` 的配置（既没老键也没列表）不合成空 base 那一路：否则它先白警告一句 `base="" 不是合法 URL`，再报那条真正该看懂的致命错。
- **一路坏 = 只丢那一路**：`base` 非法（不是 http/https、没有主机名）就跳过那一段并点名是第几路、坏在哪；其余照配。`id` 非法字符换成 `-`、清完撞车追加 `-2/-3`、`prefix` 非空没斜杠就补一个——全都只警告。同一 base 写两路是**合法**的（一台网关两把 key），只提示一句「两边都有的模型按声明顺序只露一次」。
- **`api_key_env` 的名字不是值**。`STUB_API_KEY` 那层老规矩只作用于节点级那一路；引擎级想间接引用就写变量名，`--print-engines` 那一行打 `key=set(env=VENDOR_KEY)`，变量没设上则是 `key=unset(env=VENDOR_KEY 没设上)`——**值不进任何输出**。变量没设上→那一路没密钥 + 警告点名，**不**当成「配了空 key」。
- **`[engines]`（一个方括号）在解析这一步就停，并把正确写法打出来**。TOML 里单表是 map、表数组才是 sequence，serde 那句 `invalid type: map, expected a sequence` 不告诉人改哪儿；而「写成单表」恰恰是抄示例时最容易漏一个括号的手误。只有文件里真出现过 `[engines]` 才补这句，别的类型错误不跟着乱指引擎。

- **引擎级别名两种形状都收**：`model_alias = { "gpt-4o-mini" = "vendor-4o-mini" }`（TOML 表，最自然
  的写法）与 `model_alias = "gpt-4o-mini=vendor-4o-mini,l3=l3"`（与节点级那个标量同格式）解析成同一份；
  同一个原名以引擎级为准。原来只认字符串，写成表的用户拿到的是
  `invalid type: map, expected a string`——配置报错里最没用的一种，因为它不说该怎么写。
- **`build.rs` 的三元组加了 `rerun-if-changed=src`**：之前只盯 `build.rs` 自己，改了代码不改它时
  `--version` 打印的还是上一次的 commit 与时间戳（`packaging/build.sh` 里那句 `touch build.rs`
  就是这个坑的旧绕法，保留）。出包路径本来就是 touch 后重编，所以已发布的包没受影响；受影响的是
  本地 dev 构建——而排查时人恰恰是拿本地构建的 `--version` 去比对发布包的。

- **未知键检查穿透引擎子表**：顶层 `engines` 算已知键（`[engines]` 单表与 `engines=[]` 不在此列，那是误用），子表里的拼写错误点名叫到 `engines[2].api_keyn` 这个粒度。拼错 `model_alow` 不会炸、也不会悄悄把名单丢掉，但运维需要知道**它没生效**。
- **只剩三种致命**：TOML 语法错、`link_secret` 非法（既有）、一个能用的引擎都没有。最后那条在 `--print-paths` / `--print-engines` 下**放行**——诊断开关正是给「配坏了」的时刻用的，先拦门就答不了「我哪儿写错了」。
- **`--print-engines` 离线摊开**每路 id/kind/base/mask 后的密钥/超时/并发/前缀，外加各路自己的 allow-deny 与节点级那一份（交集在 `session.rs` 里算，这里给的是**原料**）。
- **`--self-check` 在线把每一路都列出来**再探活，且明说本轮只探排在最前那一路。只打印不探测是有意的：真探测要连第三方 API、可能计费，那该由人决定跑哪一路（把 id 排到最前面再跑）。
- **明文密钥警告改成逐路判**：多引擎最常见的形状是「一路本机（明文无所谓）+ 一路第三方」，只看排在最前那一路会漏掉第二路送 key。

**顺手记一笔损失（查回来之前别再往同一个坑里写文档）**：stub 自己那套文档
（`stub-rs/docs/` 下 00–04：README、p2p-ai-grid、communication-protocol、stub-compile-deploy、
stub-external-model-naming）连同 `stub-rs/README` 已经不在工作区，**git 里没有副本**
（`git log --all -- stub-rs/docs stub-rs/README` 一条记录都没有）。原因就在版本控制策略上：
仓库根 `.gitignore` 里有一条 `docs/`，它会挡掉**任何层级**名叫 `docs` 的目录。`new-api/docs/`
那几篇活着不是因为这个仓库收了它们——本仓库连 new-api/ 整个目录都不看（它是自带 git 历史的 fork 工作副本，它的远端只有上游 QuantumNous/new-api：那批中心文档同样只有本机一份，没有私有备份）。
什么时候没的我查不出来（`stub-rs/README` 很可能是前一轮一次 `rm -f README` 的误删，那次只是想给
补丁文件取个标题名）；能确定的只有一件事：**这类文档只要写在 `*/docs/` 下就等于没有备份**。
所以重建时写进 `design/`——本仓库唯一被跟踪的文档目录，理由见同目录 `README.md`。本轮起，
多引擎的配置形态与规则已经写在本文 §4/§6/§7 与
`stub-rs/packaging/config.example.toml`，命名规则本身还写在 `stub-rs/src/modelname.rs` 的头注释里，
这两处是活的。

**还没做（刀 C 的边界，别在 B 里顺手改）**：`Sessions` 仍是单引擎 + 一个并发闸。这一版只把**排在最前那一路**接进隧道，多引擎配置会打印一句提醒（`配了 N 路引擎，这一版只会用排在最前那一路（xxx）`）——**不是**「已经全接上了」的假象。要做的仍是 §4.3 那五条：按名字路由的快照、逐路并发闸与超时、三层名单求交、`models` 帧逐条带 engine id、账本里 `engine` 记 id。

- 测试：`cargo test` 72 条（`config.rs` 新增 17 条）：声明顺序与老键排最前、`api_key`/`device` 不继承、`api_key_env` 只写名字、坏配置下诊断模式放行、一路坏不连带、`id` 清洗去重、alias 合并时引擎级赢、`engines` 算已知键、子表拼写点到 `engines[2].api_keyn`、`[engines]` 单表给出正确写法。
- 运行时用例 `packaging/tests/engines-config.sh`（38 条断言）：单元测试看的是「解析出来的结构对不对」，而多引擎最容易出事的地方在**进程边界**上——警告文案点没点名、坏配置下退出码对不对、以及密钥会不会被继承到第三方那一路（这条写错**没有任何症状**，出事前一切正常）。

---

## 9. 中心侧要不要改：v1 不改，v2 才改

**v1（桩 0.2.0，中心一字不动）**：多实例、多引擎、三层名单、撞名裁决（警告 + 丢后来者）、按模型选引擎、per-engine 超时/并发、明确错误码。中心今天「一节点=一渠道=一组上报模型」的工作方式完全无感——多引擎在桩里就汇总成一份清单了。限制只有两条：整节点一种渠道语义（§4.3），外部 API 不可见。

**v2（中心 `satnet-23`，各 1 天）**：

1. `hello.engines` 落进 `model_detail`，供应页每个模型标出来自哪个引擎（`local` / `vendor`）——provider 关模型时能对上号。
2. `protocol` per model：一节点混协议（ollama 原生 + openai）不再互相卡。
3. **撞名可见性**：桩上报帧里那两条同名条目现在只存在于 `model_detail` 的第二个键（§6），供应页把它们显示成「`qwen2.5` 还有一条来自 `vendor`，因与 `local` 撞名没上线路」。不显示的话，provider 只会看到「我配了它，中心没有」。

---

## 10. 拆刀（每刀单独可发、单独可验）

| 刀 | 内容 | 风险 | 估 |
| --- | --- | --- | --- |
| A | 已做：`httpclient` 支持 `https://`（rustls + webpki 根 + 按原因点名 + 警告判据），带 6 条用例与一张自签测试证书 | 低，纯出站 | 0.5d |
| B | 已做：`[[engines]]` 解析成一个 `Vec`、宽松清洗而非报错（§4.1b）、继承表、`--print-engines`/`--self-check` 逐引擎、`api_key_env`（§8.2） | 中，兼容主干在这 | 1.5d |
| C | `Sessions` 多引擎路由 + 快照 + per-engine 闸/超时 + 错误码 + 帧加字段 | 中 | 1.5d |
| D | 多实例打包：`--instance`、unit 模板、plist、计划任务、installer、`install-identity.sh` 风格的实例用例、`verify.sh` 门禁继续跑 | 中（0.1.7 那轮的坑就在这） | 1d |
| E | 中心 v2（§9） | 低 | 1d |

发版：**A + B 已随 `0.1.10` 发出去**（2026-12-16，只动配置解析与出站 TLS，隧道里的运行时行为与 `0.1.9` 一致——多引擎配置仍打印「只用排最前那一路」）；C → D 仍捆成桩 `0.2.0`；E 单独一版中心。线上机器不升 `0.1.10` 也一切照旧。

---

## 11. 验收用例（照仓库现有风格，每条一个测试）

配置（`config.rs`）：

- 只有老键 → 等价单引擎，`default` id，帧里 `engine` 不变（回归今天）。
- 老键与引擎列表并存 → **不炸**：老键那一路排在最前（`id=default`）、警告点名、`--print-engines` 里两路都在。
- `id` 缺失 / 非法字符 / 清洗后重名 / `base` 重复 → **都不炸**：清洗、追加序号、照配，警告点名。
- 真该退 2 的四例：TOML 语法错、一个可用 base 都没有、实例锁被占、两实例同 `link_secret`。
- 引擎级 `timeout_ms` 覆盖、`api_key` 继承、`model_allow` **不**继承。
- `config.example.toml` 继续通过 `unknown_keys` 与 serde 解析测试（`:830-845` 已有）。

命名与撞名（`modelname.rs`）：

- 两引擎各自 publish → 汇总清单；`prefix` 生效且节点级 deny 仍能杀掉带前缀的名字。
- 跨引擎撞名（启动期与运行期同一条规则）→ 进程不退出；目录与路由只认声明顺序前者；`models` 帧仍带两条；`warn_once` 点名两个 engine id；重启顺序打乱后裁决结果不变（按声明顺序，不按快慢）。
- 三层名单叠加：引擎级 allow ∩ 节点级 deny ∩ 中心 supply，逐层断言「放开不会把停过的放回来」。

执行（`session.rs`）：

- `model → engine` 快照替换原子：一轮列不到的引擎，其模型仍按旧快照可达（与今天「列模型失败不发帧」的不变量一致，`main.rs:880-890`）。
- 未知名字 → `satnet_model_not_found` 且消息带清单；native 请求落到 openai 引擎 → `satnet_protocol_mismatch`；per-engine 闸满 → `429` 带 engine id。

打包（`packaging/tests/`）：

- `--instance` 落新路径 / 不带落老路径；同名实例 flock 退；两实例不同 `link_secret` 各自成节点；`link_secret` 相同 → 第二个实例拒绝启动。
- `.ps1` BOM / bash 3.2 门禁全绿（`verify.sh` 的仓库侧门禁）。

中心（v1）：只回归「一个节点汇总多引擎清单 → `applyModels` → `SetSatnetChannelModels` → 账本守恒」这条既有路径。

---

## 12. 明确不做

- 不做「一个模型挂在两个引擎上做冗余/负载均衡」（一个名字只路由给一路；要做先有质量分）。
- 不做「外部 API / 转售」标记与展示（§8）：本机放个反代就绕开了，做了也拦不住，只多一个可被抹掉的字段。
- 不做 CLI 重复 `--engine`（多引擎走文件）。
- 不做桩侧多引擎间的健康探测重试（引擎挂了 = 那一轮列不到，中心维持已登记清单，与今天单引擎一致）。
- 不做中心侧「一台机器一个节点」的强约束：多实例就是多节点，这是 provider 的选择，不在中心侧拦。

---

## 13. 这轮已定，与剩下要定的

**已定（你 2026-12-13 的答复）**：

1. **配置形态：`[[engines]]` 表数组就是正式形态**——文档、`config.example.toml`、测试用例全用它（§4.1 A）。inline `engines = [{…}]`（§4.1 B）也能解析成同一个 `Vec`（TOML 解析器免费给的），但不进文档、不推荐写；同一文件里两种写法同时出现 → 合并 + 点名警告。
2. **撞名只警告、丢后来者，绝不退出**（§6）：启动期与运行期同一套规则；「丢」只作用于对外目录与请求路由，`models` 上报帧仍带两条，中心的「我停过这个模型」迁移证据不被绕过。
3. **不做转售/外部 API 标记**（§8）：中心不加 `upstream` 字段，供应页不显示，不判罚；靠 per-engine 超时与 SLA + 中心已有的 `tunnel_ttft_ms` 实测兜住。TLS 那一刀（§8 前半）仍然要做——那不是标记问题，是密钥明文上网问题。
4. **多实例 = 多渠道**，与是否同一台物理机无关；中心不加「一台机器一个节点」约束，也不上报本机指纹。桩侧只留两条本地护栏：实例 flock、两实例同 `link_secret` 拒启（§3.2）。
5. **三层叠加成立**（§5）：引擎级名单 → 桩级名单 → 中心逐模型供应；三层都只收窄，放开任何一层都不会把已关掉的放回来。
6. 本机指纹 / 兄弟实例显示：不做。

**那三条小决定（2026-12-15 已定，且都按下面这条执行）**：

1. 老键与引擎列表并存时，老键那一路排**最前**还是**最后**？排最前意味着帧里顶层 `engine`/`engine_base_url` 仍是老键那一路，老中心的渠道类型不会因为加了列表而变（我选最前）。
2. `--print-engines` 与 `--self-check` 分两个命令还是合一？我倾向 `--self-check` 顺带打全部引擎，另留 `--print-engines` 不联网、只打配置解析结果——离线也能查配置。
3. 引擎级 `max_concurrency` 缺省 = 节点级值（一路一闸），还是干脆不设引擎级闸？倾向前者：第三方常有 RPM/并发限制，默认带一道闸更安全。

第 1、2、3 条都定了，实现落在这里：老键排最前（§7 顶层 `engine`/`engine_base_url` 因此不变）、
`--self-check` 列出全部但只探最前那一路 + 另留一个离线的 `--print-engines`、引擎级闸缺省继承节点级。

**顺手修掉的一处真不一致**（B 里做完，不在原计划内）：`hello` / `capacity` 帧里的
`max_concurrency`、`engine_timeout_ms`、`device`/`vram_mb`/`cold_start_ms`/`sla_ttft_ms`
现在取**真正执行那一路**的值。在此之前，节点级写 4、第一路写 1 时，帧会对外说 4、桩实际只放 1——
中心按 4 排队，多进来的三路吃 `429 satnet_busy` 再被中心重试一遍。这一版只接最前那一路，
所以帧说的就是最前那一路的实际数字；等 C 把每一路都接上，帧里才需要真正的 `per_engine`（§7 新增列）。

---

## 14. 2026-12-26（第二次修正）：`[[engines]]` → `[[channels]]`，**渠道是标签不是身份**

### 14.0 先把概念钉死：`link_secret` 只代表桩 / 隧道，不代表渠道

provider 纠正的原话：「之前 `link_secret` 代表的是桩、隧道还是渠道？**不能再代表渠道了**，只能代表
桩或隧道。因此卫星下发的推理请求，需要加一个额外的渠道字段。卫星侧应该有渠道信息，把渠道信息
附着到请求上推到桩上即可。」

代码侧本来就是对的，是这节的第一版把它讲歪了。中心那边**一直**是「一台节点挂 N 条渠道」：

| 证据 | 含义 |
|---|---|
| `model/provider_node.go`：`ChannelId int gorm:"index"` 一列，节点档案没有「渠道数组」也没有「每渠道身份」 | 节点 → 渠道是 1:N |
| `model/channel.go`（1403 行）：`channels` 各自 `status` / `type` / `auto_ban` / `group` / `weight` / `model_mapping` / `setting` / `tag` | 每条渠道各自开关、各自行为 |
| `model/provider_payout.go`：`ChannelId` + 每渠道 `ratio_bp`；`satset/settlement_rows.go`：`channel_id` 每行 | 钱按渠道结，不按隧道结 |
| `model/channel.go` `GetProviderNodeByChannelId` / `satnet/hub.go` `nodeForChannel` | 渠道 → 节点是反查出来的映射，不是外键 |

所以「一台桩对应多个中心渠道」不是新需求，是把现状接上。**上一版这节写的**「一段渠道带一份身份」
（per-channel `link_secret` + 生成 key 文件 + 各自档案/ledger）已经回退：那等于用 `link_secret`
表达渠道，把一台机器拆成 N 个账号，在线态、SLA、`sat_max_connections` 全都要按身份复制一遍，
还和上面那张表冲突。

### 14.1 现在的模型：身份在桩，区分在标签

```
一台桩  =  一枚 link_secret  =  一条隧道  =  中心一条节点档案
                                        └─ N 条渠道：各自模型表、供应开关、SLA、结算行
```

渠道靠**标签**区分，标签在协议里流两个方向：

| 方向 | 字段 | 状态 |
|---|---|---|
| 桩 → 卫星 → 中心 | `models[].channel`（上报每个模型属于哪条渠道） | **早就是硬通货**：中心 supply gate 就按它准入 |
| 中心 → 卫星 → 桩 | `req.channel`（这一单是按哪条渠道准入的） | **本刀新增**，空 = 不带（老桩） |

桩侧只认标签，不持中心 `channel_id`（那个整数桩这边没有，也不该有）。标签对不上就回
503 `channel_unavailable`，**绝不换一路顶**：换引擎这一单会成功，但钱和 SLA 记到另一条渠道档案上 ——
错账比一次 503 难查得多，而且 provider 侧对不上账没人能发现。

四条约束仍然成立：`sat_max_connections` 仍是物理隧道数；并发不碰（多条渠道共用本桩
`max_concurrency` 与 enginepool 的整机配额）；价格 / 抽成仍在中心按模型定；本机直连仍走卫星选渠道。

### 14.2 已落地（桩 `0.1.26` + 卫星 `satnet-rs`）

**桩侧配置**（`src/config.rs`）

| 改动 | 说明 |
|---|---|
| `[[engines]]` 推荐改名 `[[channels]]` | 两者等价，同时写拒绝启动（两段各配一半说不清哪份生效） |
| `id` = 渠道标签 | 进 `models[].channel`、进 `req.channel` 对号；改名 = 中心当成新渠道，供应要重开 |
| `name` = 给人看的展示名 | 只进日志 / `--print-engines`；不再是身份的一部分 |
| `link_secret` **只在顶层** | 段内写 `link_secret` / `secret_file` 直接 fatal；写在 `[[engines]]` 里给一句改名提示 |
| 账本按渠道分文件 | `ledger.jsonl` + `ledger.<id>.jsonl`；provider 自己那本账每条渠道各记各的 |

**协议**（`satnet-rs/crates/satnet-stun/src/frames.rs`、桩 `src/frames.rs`）

```rust
pub struct EngineModel { pub channel: String, ... }   // 桩上报；空 = 单路桩/老桩，不序列化
pub struct ReqOut    { pub channel: Option<String>, ... }  // 卫星下发；None = 整字段缺席
```

**桩执行门**（`src/session.rs`）：`Sessions::channel` 在 `satnet.rs` 构造时填成本路标签；
`run()` 开头对号，位置在**拿并发额度之前**（挑错引擎的单连额度都不该占）。

**卫星**（`satnet-core/src/registry.rs`、`satnetd/src/consumer.rs`）：`Candidate.channel`
从桩上报的 `models[].channel` 来；`pick_supply` 顺带把标签交给调用方，构造 `ReqOut` 时附上。
准入本来就是渠道维度的（`admit(model, channel, node)`），这里只是把已经用过的标签带到请求上。

**中心不改**：1:N 已成立，渠道准入已按 `models[].channel`；`req.channel` 是桩↔卫星之间的事，
中心不产生也不裁决这个值（它的值来自桩自己的上报）。

### 14.3 兼容矩阵（升级顺序因此完全自由）

| 桩 | 卫星 | 行为 |
|---|---|---|
| 新桩（多路） | 老卫星 | `req` 不带 `channel` → 跑排在最前那一路，与 0.1.25 一致 |
| 老桩（0.1.25，本来就有 `channel` 字段但没填） | 新卫星 | 上报不带标签 → 卫星没有标签 → `req` 不带 → 一切照旧 |
| 新桩（多路） | 新卫星 | 中心按渠道准入 → 卫星带标签 → 桩对号；派到未接线渠道的单明确回 503，不静默换路 |
| 老配置写 `[[engines]]` | 任意 | 与 0.1.25 逐字节一致；账本仍一个文件，不建 `channels/` 目录 |

### 14.4 测试

- 桩：`cargo test` **206** 全绿。新增 `channels_share_the_stub_identity_and_split_ledgers`
  （多路共用本桩身份、账本分文件、`link_secret` 只在顶层）、
  `link_secret_inside_a_channel_section_is_fatal`、
  `a_channel_label_that_does_not_match_stops_instead_of_guessing`（门在拿并发额度、打引擎之前拦住：
  底座故意指向 `127.0.0.1:1`，碰了错误码就变引擎侧的）。
- 桩运行期脚本：`engines-config.sh` 41 条（老写法行为逐条钉死）、`channels-config.sh` 48 条
  （改名等价、`--print-engines` 列渠道、账本分文件、`link_secret` 进段里 fatal、混写 fatal）、
  `install-identity.sh` 341 通过 / 2 跳过。
- 卫星：`cargo test` 全绿（`satnetd` lib 102、`consumer` 28、`settlement` 22、`tunnel` 16、
  `credentials` 19、`roster_channel` 7、`cred_channel` / `dir_channel` 6、`node_report` 6、
  `lease` 9、`tls_rotation` 3、`key_relay` 2、`satnet-core` / `satnet-trust` 若干）。
  新增帧级断言：老桩 `models` 无 `channel` → 解析成空且**不序列化**该字段；
  `req` 的 `channel: None` → 整个字段缺席；`Some("vendor")` → 序列化出 `"channel":"vendor"`。
  新增集成测试 `the_channel_the_stub_reported_comes_back_on_the_request`：桩上报
  `models[].channel="local"`，必须原样出现在到桩的 req 帧上。

### 14.5 还没做

1. **桩按标签把每一路各自接进隧道**：这一版只有排在最前那一路被执行；其余各路已解析、
   已逐路自检、已按标签上报模型，但接到它们的单会明确 503。`enginepool` 已按 scope 分池，
   接多路不会破这台机器的整机配额。
2. **中心侧是否核对 `req.channel` 与准入渠道**（不一致按 `channel_mismatch` 拒结算）：
   卫星带的是它准入时用的值，桩核对的是自己上报的值，三方谁都不产生新信息 —— 要不要
   把这层核对做成结算硬条件，等中心侧 supply 改动落地后再定。
3. **本机直连入口按标签选路**：现在固定排在最前那一路（§1.3 B3 的 `Sessions::via` 已为此留好签名）。
4. **`enrollment` 的 `claim_models` 逐路上报**：现在只探排在最前那一路。

---

## 15. 2026-12-27（第三次）：一台桩在中心 = N 条渠道行；谁能看、谁能改

§14 把桩侧定死了：`link_secret` 只认桩，`[[channels]]` 是标签。这轮补的是**中心那一半**——
标签落到中心之后必须变成什么，以及谁能看见、谁能改。

### 15.1 中心的形状：一台机器一个身份，几条路几条渠道行

新增登记表 `provider_node_channels`（`model.ProviderNodeChannel`）：

| 列 | 含义 |
|---|---|
| `node_pk` / `node_id` | 哪台桩（一台桩 = 一个 `provider_nodes` 行 = 一条隧道） |
| `label` | 桩给的清洗后 id（小写 `[a-z0-9_-]`）。**空串是一条真实的行** = 不带标签的主路（顶层 `engine`/`engine_base` 合成的那条，也是 0.1.26 以前老桩唯一那条） |
| `(node_pk, label)` | 唯一。桩重报按这个键 upsert |
| `channel_id` | 这一路在中心占的渠道行（0 = 还没建起来） |
| `models` | 这一路**上报**的模型（引擎里有什么），不掺生效集合 |

于是：`provider_nodes.channel_id` 仍是主渠道（历史与兼容都在这），第 2..N 路各自一条渠道行，挂在登记表上。
一台桩在中心从「一条渠道混装所有模型」变成「N 条渠道，各带各路」。

按路切模型的口径只有一处（`model/provider_supply.go`）：

```
生效 = (档案上报 ∪ 各卫星视图)  →  先按 channel 标签切给这一路  →  再与「逐模型供应选择」取交集
```

顺序不能反。先取交集再切，一路的云 API 会把另一路关掉的模型顶回路由里。
渠道菜单里那条渠道显示的模型，就是调度真按它过滤的那份——两边同源，不存在「面板说在、路由里没了」。

节点级的启停与删除现在对这台桩名下**全部**渠道行一起动（`setNodeChannelsRouting` /
`disableNodeChannelsForDelete`，任一失败整台回滚）。只关主渠道那一跳等于纸面限制：
第二路还在 abilities 里，消费者照旧能选到它，而它背后的机器已经被停掉。

### 15.2 面板：供应节点页显示节点 + 它的渠道列表

用户报的形状是对的——一台机器两条路（本机 Ollama + 一路第三方 API），页面上只看到 Ollama 那条渠道，
`QwenAMD` 那路根本没有出现的地方。所以：

- 卡片按机器排（机器 = 身份），机器下面列出**它自己的几路**：标签、这一路上报几个模型 /
  现在生效给出几个、挂在哪条渠道行、这条渠道进没进路由；
- 「上报 / 生效」分开报数：`上报了但没供应` 与 `供应了但引擎里没了` 就在这两个数字对不上时暴露；
- 框里给出这一路的渠道行号 `#<channel_id>`：那就是渠道菜单里**同一条**行，接线与进不进路由去那儿改；
  自助页**不放编辑器**（原先那张只能改五项的就地表单已于 2026-12-28 撤掉，见 15.3）。

模型仍然不是机器的属性：模型属于渠道。老桩（顶层 `engine` 一路）在中心就是**一条**渠道，
列表里给它一条、不带标签、`primary=true`，观感与改动前一致——不假称它有标签，也不凭空多造一条。

### 15.3 权限边界：管理员看全部并接线，机主只看自己那台 + 点模型

| | 谁能 | 接口 |
|---|---|---|
| 全站渠道列表、接线（`type` / `base_url` / `key`）、进不进路由（`status`）、价格/映射/header | 只有管理员 | `/api/channel/*`（AdminAuth） |
| 看**自己那台桩**每一路此刻的状态、各自对外给哪些模型 | 节点机主 | `GET /api/provider/self/nodes/:id/channels`（同上，节点列表里也直接带 `node_channels`） |
| 逐模型供应（这一路对外给哪个模型） | 节点机主 | `POST /api/provider/self/nodes/:id/models`（已有） |

不给机主的三样，各有各的理由：

1. **接线**（`type` / `base_url` / `key` / `auto_ban` / `param_override` / `header_override`）：
   一改，中心连的就不是这台机器了。这类改动必须由按渠道管价格与供给的人（管理员）做。
2. **进不进路由**（`status`）：这是平台的开关。机主要停，按的是**节点**开关
   （`POST /nodes/:id/status`，现在把这台机器名下几条渠道一起按），不会出现「停了一路、另一路还在接活」。
3. **模型清单**：由桩上报（`[[channels]]` 的 `model_allow`）+ 逐模型供应决定。渠道上直接写 `models`
   会被下一次重报覆盖，留这个口子只会让面板和路由各说一套真值。

**2026-12-28：自助侧的渠道编辑整条撤了**（原先是 `PUT /api/provider/self/nodes/:id/channels/:channel_id`，
只让改名称/分组/标签/权重/优先级五项；`satnet/self_channels.go` 现在只剩列表，路由只剩 GET）。理由不是
嫌麻烦，是那张表单教的是错的事：

- 渠道上真正要改的是 `type`（这一路用什么协议打）、`base_url`/`key`（中心与隧道之间的接线）、
  `status`（进不进路由）、`auto_ban`、header 覆盖 —— 全归运营侧渠道菜单，中心不打算在自助页做残缺版；
- 能改那五项里，`group`/`weight`/`priority` 本来就是桩在注册时声明的（`[[channels]]` 与节点级配置），
  在面板改一遍，桩下次重报又把它盖回去；`name`/`tag` 只是面板上的称呼。两头改 = 「谁改的」永远查不清；
- 现场代价：有人照着那个「编辑」按钮找了一圈，指望的是完整渠道编辑页，最后仍要靠运维调接口把渠道接进路由。

于是这一页只回答两件事：**这几路各自现在什么状态**、**各自对外给哪些模型**。要让某一路对外服务，点渠道框里的
模型开关（`POST /nodes/:id/models`，中心会把承载这个模型的渠道行一起接进路由）；要让整台机器对外停，
按节点开关（`POST /nodes/:id/status`，一次按住这台机器名下全部渠道行）。
`weight`/`priority`/`tag` 现在会出现在自助视图的 `node_channels` 里（早先的守卫把它们当管理员口径挡掉）。
这是有意扩的：这几项本来就是桩在注册时声明的（`[[channels]]` 与节点级配置），中心只是把它落进行，
机器主有权看见自己声明了什么。2026-12-28 起自助侧**不再编辑**它们，读口留着；仍然一个不出的是：渠道 `key`、`base_url`、
`model_detail`、`capacity`、`ratio_bp`、`link_secret`/`url_key`。渠道行号 `channel_id` 从「管理员口径」
改成「自己那条渠道的把手」——它是渠道编辑页的入口，不是凭据。

### 15.4 access token 口径顺手补齐（不是新扩口）

自助组六条全部 session-only（脚本用的 access token 一律拒），与整组既有口径一致：
**能不能看到/改动某台机器的渠道，取决于登录的是谁，不是 token 带什么 scope。**

路由层守卫（`router/access_token_scope_test.go`）要求每条面板路由在 access-token 规则表里恰好声明一次。
这轮发现这个 fork 之前加提现 / 支付宝路由时**漏了声明**（不是本次改动引入的）——漏声明等于
「个人 access token 在这些路由上行为未定义」。补齐：提现与支付宝下单/查询按 `wallet:*`，
管理员侧提现工单按 `billing:*`，支付宝 `notify` / `return` 登记为匿名 exempt（它们注册在匿名
userRoute 上，入账只认验签结果）。

### 15.5 缺表容错与升级顺序

`provider_node_channels` 读不到（老库迁移没跑完、测试里只建部分表）时，读路径按「这台桩没有分路登记」
回答——即一台机器一条渠道的老口径——并**只说一次**该去跑迁移，而不是每次渠道更新都吐一行 SQL 错误。
不是把错误吞掉：缺表意味着按标签分路整体失效（面板只看到一条渠道、第二路不进路由）。

升级顺序因此完全自由：**中心先升**（建表、按上报登记各路、给第 2..N 路建渠道行），桩不用动；
老桩不带标签 → 落成一条空标签行 → 行为与改动前一字不差。

### 15.6 这轮的测试

- 中心 Go：`satnet/self_channels_test.go`（一台两路的桩按渠道列出；老桩仍只有一条；
  五项改得动、接线一个字节不动；越界按「找不到」答且一行都不改；`selfNodeChannelTarget` 认这台桩的每一路、别的一律不认）；
  `satnet/self_service_test.go`（扁平白名单之外**再套一层**渠道字段白名单）；
  `router/provider_self_router_test.go`（自助面恰好六条、全部 session-only）；
  `router/access_token_scope_test.go`（每条面板路由恰好声明一次）。
- 修掉一个真 bug：`model.keepLabel` 之前抓全局 DB 而不是调用方的事务——在 `Channel.Update()` 的事务里
  读自己刚写的一半状态，单连接驱动的测试里直接死锁。现在 tx 一路传到底。
- 前端：`web/src/features/provider-nodes/__tests__/provider-nodes.test.tsx`（两条渠道各一行、
  标签与状态可见；编辑只发那五项，接线字段压根不出现在请求里）；
  i18n 契约测试要求新句在七个 locale 都存在且 zh/zh-TW 真译过。

---

## 16. 2026-12-27（第四次）：让「一台桩几条路」在生产里真的出现

中心 `v0.1.0-satnet-43` 已上线（§15 那套落地），卫星生产上是 `satnetd 0.1.24`
（`models[].channel → 候选 → req.channel` 这条链在中段是通的）。剩下没通的只有一段：**桩端**。

### 16.1 三端版本口径

| 段 | 生产现状 | 要不要动 |
|---|---|---|
| 中心 | `v0.1.0-satnet-43` | 已换；`provider_node_channels` 已 AutoMigrate（PG），空 label 是一条真实行 |
| 卫星 | `satnetd 0.1.24` | 不用动（含 §14 的标签透传 + 请求体 32 MiB） |
| 桩 | 4 台：3 台 `0.1.25`、1 台 `0.1.27` | **要**：多路只有 ≥0.1.27 才写得出 `[[channels]]`；建议直接上 `0.1.28`（桩侧三处尺寸口径跟上卫星的 32 MiB，否则大请求仍在桩上被拒） |

清单已换到 `0.1.28`，`download_base` 指中心自己的镜像（国内机器 GitHub 经常 000）；
五个包字节数与 sha256 逐个从线上核过，SHA256SUMS 与 release 那份逐字节一致。

### 16.2 升级一台桩的两件事

1. **配置段名**：`[[engines]]` 这个段名在 0.1.27 已删除，撞上直接致命退出并点名句名与文件。
   改法就一句：整段改名成 `[[channels]]`，字段一模一样，一路都不用删；
   **改名前后 `link_secret` 不变、台账主文件不变、中心那条节点档案不变**。
   只有一路上游又不想要标签，就把这几段删掉改用顶层 `engine` / `engine_base` / `api_key`
   （等价于一段不带标签的渠道，中心仍是一台机器一条主渠道）。
2. **升级后重启那台桩**：中心登记分路**只在 models 帧上跑**
   （`satnet/tunnel.go` → `applyModels` → `syncNodeChannelRows`）。换中心不会让桩重报
   ——桩↔卫星的隧道没断——所以此刻生产 `provider_node_channels` 是 0 行、面板上每台
   一条**不带标签的兜底行**（来自 `provider_nodes.channel_id`）。这是兜底，不是漏。
   桩重启那一次才会变成 N 条真行。

### 16.3 重启后会看到什么

- 渠道菜单里多出的那几条形如 `satnet-<机器名>#<label>`，主那一路**复用**原有渠道行
  （不带 `#`），运营在那条上按住的 status / 价格 / 分组照旧有效；
- 新建的那一路默认 `status=2`，不进路由，等运营按（`SATNET_NODE_AUTOENABLE=true` 才自动接）；
- 结算按请求实际命中的那条渠道记，不再全糊到主渠道名下；
- 同一台机器两路播同名模型：中心按**先登记的那一路**算归属，并在日志里点出来
  ——桩侧是按请求标签分派的，两路都真在供，这种情况必须看得见。

---

## 17. 2026-12-28（第五次）：同名两路都要进路由，引擎按路记

§16.3 最后一条口径（「同名模型按先登记的那一路算归属」）**已废除**。理由不是审美：
New API 的 `abilities` 主键是 `(group, model, channel)` —— 同一个 model 在两条 channel 行上
可以各有一条开关行。所以同名两路各自成行、各自进路由，是 New API 本来就支持的形状；
旧规则把第二条的模型摘掉，是让中心比下游更保守，代价是「面板上第二条路是死的」。

### 17.1 同名两路的新行为

- 桩：`drop_exact_duplicates` 只压「同一路同一引擎」的重复上报（一次 `/models` 抖动出两行），
  两条路各自上报同名模型 = 两条，各有自己的 `channel` 与 `engine`；
- 中继：`collect_detail` 的 map 键原本是裸模型名，同名两路会塌成一个。现在冲突时键追加
  `\x01<路名>`，**路名与引擎在条目自己身上**，中心不应再把 map 键当模型名读；
- 中心：两条路各得一条 `provider_node_channels` 行、各得一条中心渠道行，
  类型按**那一路自己的** engine 判（不是节点主引擎兜底）；`repairLabelChannelType`
  只改中心自建（`other_info.source=satnet`）的行，人工建的碰都不碰。

**验证点（生产 node-db55d9df1ef3，两条 ModelScope 路同名）**：`#95 qwen-modelscope` 与
`#96 qwen-ada` 都是 `type=1`（OpenAI）`status=1`，两边 `models` 都含该模型名，
`abilities` 里该模型名**两条开关行**（每路一条）。

### 17.2 引擎按路记，是要一路把证据透到底

`/healthz` 早就按路报引擎，但上报链上每一跳都把它丢了，于是中心只能拿节点主引擎（ollama）
去建 OpenAI 路 → `type=4` 打 `type=1` 协议 → 该路调用失败且**面板上看不出任何异样**。
0.1.29 / 0.1.25 / satnet-53 分别补上三处：

| 段 | 补的东西 | 可观察处 |
|---|---|---|
| 桩 0.1.29 | 上报模型条目带 `engine`（由引擎自己 `name()` 盖章，不是读配置）+ `channel` | 上报帧 |
| 中继 0.1.25 | `EngineModel.engine` 透传；同名冲突时 detail 键带路名 | 视图详情（`view --detail` 里键带 `\u0001`） |
| 中心 satnet-53 | 按路建/修行类型；简报新增 `engine_source`：`path`=这条路自己报的，`node`=只有机器级证据（桩太旧） | 节点页每条路的状态徽标 tooltip |

**别把 `engine_source=node` 当作「引擎就是这样」**：那只是没证据时的兜底，兜底恰恰是这次的病根。

### 17.3 同名两路时，面板上那两个开关要知道的事

逐模型供应开关按 `(node_id, 模型名)` 记，**不按路**。所以同名两路时：

- 关掉 = 两条路一起停（本次生产上 #95/#96 同时空模型列表，就是这个原因）；
- 打开 = 两条路各自得一条 abilities 行；
- 前端因此给模型标签加 `×N` 标记与说明，避免「以为只切了一条路」。

要把开关做成按路，得先改 `provider_node_supply` 的键 —— 未做。

### 17.4 这次绕的两条时间线（不是 bug，但会误判成 bug）

1. **桩上报周期约 3 分钟**：改完中心、桩也在线，但同名那一路的新行不会立刻填上模型；
2. **模型列表只在中心启动时对齐一次**（`alignSatnetSupplyAtBoot`，跑在迁移之后）。
   所以手工把开关补开后，`POST /api/provider/nodes/<id>/resync` 只刷渠道 status/type，
   不会补 abilities —— 要么等一轮上报，要么重启中心。

### 17.5 版本口径

| 段 | 生产现况 | 说明 |
|---|---|---|
| 中心 | `v0.1.0-satnet-53` | §17 落地；smoke PASS；两条 abilities 行已核 |
| 卫星 | `satnetd 0.1.25` | detail 保序 + 同名不塌 + engine 透传 |
| 桩 | 本机 `0.1.29`；公开清单仍 `0.1.28` | 0.1.29 的 release 只有 linux×2 + win + SHA256SUMS：macos 两个 job 被 runner 抢不到而 **cancelled**。清单只发布「六个产物全部可下载」的版本，缺产物就不换 —— 否则别的平台按新清单去取不存在的包 |
