# design/ · 设计文档放这里（这个仓库里唯一进版本库的文档目录）

放这里不是审美选择，是补一个已经发生过的漏洞。**写文档前先跑一句
`git check-ignore -v <路径>`**，输出为空才说明它会被版本库收进去。

## 为什么不在 docs/

本仓库 `.gitignore` 里那句 `docs/` 匹配的是**任意层级**名叫 `docs` 的目录，不是只有根目录那一个：

| 位置 | 状态（2026-12-16 实测） |
|---|---|
| `docs/`（根，01-topology … 06-m0-local-stub + testvectors） | 被忽略、未跟踪，本机唯一一份 |
| `stub-rs/docs/`（桩自己的 README、p2p-ai-grid、communication-protocol、stub-compile-deploy、stub-external-model-naming） | 被同一句吞掉；工作区里已不存在，`git log --all -- stub-rs/docs stub-rs/README` 查无此文件，只能照代码重写 |
| `new-api/docs/`（01、05、06、07-satnet-center-deploy、08-alipay…） | 不在本仓库里——`new-api/` 整个目录都不被本仓库看；它有自己的 git，而那份 `origin` 指向上游 `github.com/QuantumNous/new-api`，没有私有远端可推，所以也只有本机一份 |

`new-api/docs/` 那几篇留在那边是有原因的：中心代码里的报错文案和前端 i18n 直接引它们的编号
（`见 08 §7.5`、`见 08 §9.6`），搬走就把线上文案的指向挖掉了。

## 规矩

- **桩侧的设计、决定、验收标准**写进 `design/`，和 `stub-rs/` 的代码同仓、进同一次提交——
  文档与代码走在同一条 `git log` 上，才不会「文档说一套、代码做一套」。
- **中心侧部署与上线记录**留在 `new-api/docs/`，两边按「哪个仓库的哪个文件」互引，不复制正文。
- 一份内容只在一个地方有正文。需要两边都能找到时，另一边放指路，不放副本。
- 文件名**不带编号**。编号只在「一个目录里排顺序」时有意义，而那个顺序 `git log` 已经给了；
  跨仓库引编号必然引到不存在的文件。文内引用别的仓库的文档时写清仓库与文件名。

## 现有内容

- `stubd-multi-engine-and-multi-instance.md` —— 一台机器跑多个 stubd、一个 stubd 接多路引擎：
  配置形态（`[[engines]]`）、继承与撞名裁决、多实例与配置根、刀 A–E 的切分与落地状态
  （A + B 已随桩 `0.1.10` 发版）、留给中心的那一刀。原来在 `new-api/docs/` 下带 09 编号，
  那个路径现在只剩一条指路。
- `satnet-sla-observation.md` —— 渠道 × 模型的 SLA 怎么算：哪张表有什么、三条分母为什么互相矛盾、
  现网一个窗口的读数（含「107 笔全结算」其实是 49 跑完 / 49 客户端取消 / 9 引擎超时）、
  `usage_source='none'` 对「按 token 重算价格」的后果、以及「谁在调」为什么只能问 nginx。
  配套两个只读脚本在 `new-api/scripts/satnet-prod/`：`sla-report.sh`、`traffic-attribution.sh`。
- `satnet-v1-requirements-and-decisions.md` —— **当前生效需求（十条逐字）+ 与 `docs/01/02/04/05`
  的冲突合并 + 裁定记录**。凡与旧稿冲突，以本文为准；旧稿只作历史脉络
- `satnet-v1-protocol-and-data-plane.md` —— v1 数据面：19191 单端口双工面、stun/0 兼容基线
  （照抄中心现网行为）、增量帧（`drain`/`revoke`/`usage_signed`）、请求生命周期、
  额度与离线租约、本地账本与批量上报、排空迁移、错误码、每批要跑的测试
- `satnet-inference-execution-sequence.md` —— **一次推理的多方执行时序（照 0.1.11 实现画的）**：
  六个参与方各自攥着什么钥匙、主时序图（mermaid + 终端版）、每跳时间预算、
  每个错误码定在第几步 / 中继会不会退回本地、计量点与「谁能重算」、
  **每请求落账 vs 按批上报**（rows/bytes/age 触顶成批、ack 可只接批次中段、中心入库
  守 `payout + platform = charge`、额度租约不是每请求一次中心往返）、
  桩从不就钱上报中心（信任假设：桩默认不可信、卫星可信）、
  四个并发闸（中继不占本机引擎闸是刻意的）、自消费的三个拦截点与 `satown/1` 缺口、
  谁能看到 prompt 明文、排障对照表、「这张图里没有的东西」，
  以及「卫星口径」与「渠道口径」两条路为什么不能混为一谈
- `satnet-onebox-0-1-11-test-runbook.md` —— **单机一套怎么跑起来测**（0.1.11）：版本一致性核对表、
  端口/文件表（**桩只留一份**：同一进程既是供给侧又是消费入口，19291 纯直通口已回收）、
  两条可测路径（消费中继 → 卫星 → 绕回本机引擎 / 卫星直连）与判定命令、看账的三个地方、
  当前闸门状态（记证据不落付费账）、本轮七个坑（同 epoch 目录被当回放 → 中继无候选；satnetd 重启后
  约 1 分钟 503；租约循环每 500 ms 握手把单调 `hello_ts` 推离真实时钟 → 结算握手 auth_failed 停闸；
  租约轮不刷快照 → 凭据一过期全站 403；撞顶时重复发同一个 ts；thinking 模型回空 content；
  **凭据快照窗口不滚动 → 每过一个 TTL 全站 403，未修**）与绕法；
  自路由/自消费已实测：判据是**中心账号**（`Exclude::SelfTrade` = 隧道 owner == 消费账号），不是哪台机器。
  另附开发机 `ar`/`nm` 段错误时怎么用 `scripts/pyar.py` 把 release 构建跑通
- `satnet-inventory-glossary-crypto-2026-12-21.md` —— **设计与实现盘点**：名词表（`link_secret`/`kid`/
  `epoch`/SPKI pin/预租/`evidence_only`… 每条带示例与「为什么引入」）、四条协议（`stun/0`、`satset/1·2`、
  `satdir/1`、`satcred/1`）的帧表、密码学机制的**收益与代价对照**（含带外物料清单：谁生成、写在哪、
  缺了会怎样）、简化路径分「改配置就够」与「必须改代码」两类、0.1.4 老桩升级后**不会**自动连卫星的
  结构性原因、加新卫星与老桩发生联系的渐进路线（准入至今没有下发通道）、以及 D1–D7 缺陷清单。
- `satnet-flows-sequence-2026-12-21.svg` —— **已被 12-25 版取代，留着做历史对照**：五张多方时序图（装机→首次上线 /
  桩接卫星 / 一次推理与结算 / 卫星上下线与隧道漂移 / 老桩升级），当时按 0.1.11 + satnetd 0.1.0 核对帧名。
- `satnet-flows-sequence-2026-12-25.svg` —— **现行配图（按当前实现核对）**：六张时序图——① 装机→登记→名册跟进（「看得见」
  不等于「在供应」）/ ② 控制面快照下发（名册、`satcred/1` 凭证、观测回报）/ ③ **一次推理的现行主路径：消费者→卫星 19191→桩→引擎，
  推理那一跳里没有中心**（卫星本地鉴权与计量、执行前的租约/口径/归属三道闸、桩本机 127.0.0.1:19191 直连兜底）/
  ④ **中心侧入口（次要路径 / 回落）**：中心 relay（TokenAuth·计费）→ 内部代理 `:3101` → `satforward` → 卫星，含网页游乐场 `/pg`
  的出站身份——与 ③ 对照着看，别把它当主路径 / ⑤ 结算上行（卫星声明→中心判定：现在到底动了哪些钱）/ ⑥ 入口限流
  （会话续期与登录分家）。标 ★ 的是相对 12-21 版新增或改动的动作。生成：`../scripts/gen_satnet_flows_svg.py`（改图改脚本，
  别手改 SVG）；体检：`../scripts/check_flow_svg.py`（越界 / 叠字 / 节高，不用肉眼）。
- `satnet-v1-trust-and-certificates.md` —— 信任边界、身份/密钥分层、证书方案（自建 CA + 长周期
  叶子 + SPKI pin；**不用** 90 天公共 CA）、降级语义、密钥运维、与现网 `link_secret`/公共 CA 的衔接

## 卫星侧（闭源）的实施状态

用户明确：**桩开源、卫星不开源**。所以卫星侧的实施状态**正文不写进本仓库**——它在 satnet-rs 仓库的
`docs/satnet-v1-implementation-status.md`（闭源树，本仓库不跟踪、也不该跟踪）。这里只留可公开的口径：

- 本仓库根 `.gitignore` 忽略整个 `satnet-rs/`；外圈跟踪文件里该目录 0 个文件；`satnet-rs/.git` 没有 remote，
  不推送。CI 只有桩出包（`stubd-release.yml`，只碰 `stub-rs/dist/*`），不引用 satnetd。
- 当日实测口径（命令照抄在闭源文档里）：satnet-rs `cargo test --workspace` **129** 项通过
  （其中 19191 消费入口集成 21 项、供给隧道集成 16 项）；桩侧 `cd stub-rs && cargo test` **73** 项通过。
- **模式声明**：卫星侧现在只有 `local-test`——没有向中心提交结算、没有验证桩的签名用量，
  因此"已计费""可生产接单"这类说法不成立；桩侧多卫星也还没做。

## 与 `docs/` 的关系（别再踩同一个坑）

根 `.gitignore` 的 `docs/`（`.gitignore:5`）匹配**任意层级**的 `docs` 目录，所以 `docs/01..06`
那批设计稿从未进过版本库；仓库里能看到的只有 `new-api/docs`（被 `!**/docs/` 白名单放行）那批部署文档。
因此：

- **新的设计文档只写进 `design/`**，`docs/` 那批不再改、不再作为实现依据；
- 需要进版本库的测试向量跟着代码走：STun v0 冻结向量的受版本控制副本在
  `stub-rs/tests/vectors/stun-v0.json` 与 `satnet-rs/tests/vectors/stun-v0.json`。
