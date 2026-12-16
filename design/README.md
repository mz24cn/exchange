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
