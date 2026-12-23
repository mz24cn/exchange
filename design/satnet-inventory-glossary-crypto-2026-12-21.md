# SatNet 设计与实现盘点：名词表 · 密码学代价 · 简化路径 · 多方时序 · 老桩升级 · 新卫星接老桩

日期：2026-12-21（核对基准：桩 `stubd 0.1.11`、卫星 `satnetd`（satnet-rs workspace）、中心 `new-api/satnet/`）
时序图：`design/satnet-flows-sequence-2026-12-21.svg`（五张：装机 / 桩接卫星 / 一次推理与结算 / 卫星上下线与漂移 / 老桩升级）

## 0. 一句话盘点

现在有三条链路。口径已经定死：**B 是主干，C 只是「买算力」的可选面且依赖 B；A 是早期形态，已默认关闭**
（代码保留、可配置回开，但不再作为部署形态维护）：

| 链路 | 谁装得出来 | 数据面 | 结算 |
|---|---|---|---|
| A 桩 → 中心（供货，直连） | ✅ 装机脚本一条命令 | 中心派单 `req/resp_*` | 中心渠道口径 |
| B 桩 → 卫星（供货隧道） | ❌ 要手加目录信任公钥 + 卫星侧登记节点 | 卫星派单 `req/resp_*` | 卫星落账 → `settle_batch` 上报中心 |
| C 应用 → 桩本机入口 → 卫星 → 别人的引擎（消费中继） | ❌ 要 `relay` + `SATNET_API_KEY` + 中心授权 + 中心签的凭据下发 | 桩 HTTPS 拨卫星 19191 | 卫星计费 |

装机脚本（`stub-rs/packaging/linux/install.sh`）只写 `account / link_secret / engine / center`，`center_url` 编译期烧进二进制；**脚本里没有 CA、没有 SPKI pin、没有 `dir_trust_keys`、没有 `relay`** —— 而自 2026-12-22 起这**不再是缺陷**：B/C 需要的信任锚改由程序自己在已认证的信道上取（见下一节），脚本本来就不该搬信任材料。

### 0.1 本轮定下来的四条（已落地，含代码位置）

| # | 结论 | 落在哪 |
|---|---|---|
| 1 | **只有 B、C 是要留的，且 C 依赖 B。** 桩先把隧道接到某颗卫星（B），卫星才可能有它的算力可被中继（C）；没有 B 就没有可路由的供给。 | `stub-rs/src/main.rs` 拨号只按中心签名名单（`dial_targets`：卫星优先、`center_url` 兜底）；中继候选同一份名单（`relay_targets`） |
| 2 | **A（桩直通中心）默认关闭。** 配置键 `satnet.direct_tunnel_enabled`，默认 `false`；关闭时中心在**读请求体之前**回 503 `direct_tunnel_disabled`，并让桩在 `hello_ack` 里收到 `direct_tunnel_off`，桩把「这条隧道只做建档与可见性」打在日志上。代码保留，改回 true 即回旧行为。 | 默认值 `new-api/setting/satnet_setting/settings.go:616`；闸门 `new-api/satnet/proxy.go:337`；信号 `new-api/satnet/tunnel.go:123-135` → `stub-rs/src/main.rs` |
| 3 | **B/C 的密码学原样保留；分发缺口由程序补，不再要求带外抄物料。** 中心在两条**已认证**的信道上自报签名公钥（kid + 公钥 + 公钥 sha256）：卫星侧 `settle_hello_ack` 的 `signing_kid/signing_pubkey/signing_key_sha256`，桩侧 STun `hello_ack` 的 `dir_kid/dir_pubkey_b64url/dir_fingerprint_sha256`。接收端 TOFU 钉住（卫星 `<roster_cache>.key.json`、桩 `<dir_cache>.key.json`），此后每次比对；换 key 不一致就大声报错停下，绝不信新 key、绝不停旧链。桩的名单消费改为**默认开**（`dir_cache` 默认落在状态目录 `satdir.json`；只有 `dir_cache=""` 是明确关闭）。 | 中心 `new-api/satnet/satset.go:259`、`new-api/satnet/tunnel.go:122`（同一 `SigningKeyAnnounce()`）；卫星 `satnet-rs/crates/satnetd/src/roster.rs` `adopt_center_key` + `center.rs:974-1005`；桩 `stub-rs/src/satdir.rs` `adopt_center_key/with_pinned` + `main.rs` hello_ack 处理；默认开与关闭开关 `stub-rs/src/config.rs:1441-1479` |
| 4 | **卫星本地不再记录任何桩信息。** 准入改为一份中心签名名册（`satnodes/1`：`settle_nodes_get → settle_nodes / settle_nodes_none`），条目里只有 `link_secret` 的 **SHA-256**（中心本来就没有明文可发）、`owner_account`、`user_id`、`max_concurrency`、`status`。卫星验签 + epoch 不回退 + 过期宽限（≤3600s，只能调小）后按名册放行；名册生效时本地 `[[node]]` **不参与准入**（否则中心停用一根桩在这台星上无效）。 | 新代码 `new-api/satnet/nodes_roster.go`、`new-api/model/satnet_node_roster.go`、`satnet-rs/crates/satnet-trust/src/roster.rs`、`satnet-rs/crates/satnetd/src/roster.rs`；闸门 `satnetd/src/ingress.rs`；开关 `satnetd [nodes]`（默认开，`enabled=false` 才退回 `[[node]]`）；示例 `satnet-rs/crates/satnetd/config.example.toml`（示例里一条 `[[node]]` 都不留） |

### 0.2 发布与上线：顺序错了会断供（2026-12-22 实测记录）

- **0.1.12 已构建并过发包体检**：`packaging/build.sh` 出 musl 全静态三份（linux-x86_64 / linux-arm64 /
  windows-x86_64；macOS 仍需真机，清单里如实列为不可构建），`packaging/verify.sh` 全绿（含 qemu 跑 arm64、
  `--version` 读得出 0.1.12）。仓库镜像目录 `new-api/web/public/satnet-stub-dist/` 只留 0.1.12 与
  `stubd-0.1.12-SHA256SUMS.txt` —— `publish-manifest.sh` 的门禁要求「目录里的包 ↔ 校验和」一一对上，
  0.1.3–0.1.10 的旧包因此移到中心机外归档（`/ccwork/stub-releases-archive/`），**不是删除**。
- **中心侧发版不用重编**：`SATNET_STUB_DIR=/data/satnet-stub` 已在 compose 里，换版就是放两个东西——
  `$SATNET_STUB_DIR/satnet-stub-manifest.json` 与 `$SATNET_STUB_DIR/dist/<包>`（机制见
  `new-api/common/stub-dist-overlay.go`，白名单只有这两条路径）。`packaging/tests/live-dir.sh` 9 条通过。
- **上线顺序：中心 → 卫星 → 桩**。中心把直通供应默认关之后，桩（0.1.12 起）默认读中心签名目录并优先拨目录里的
  卫星；如果那时卫星不可达、或目录登记的 `spki_sha256` 与实际证书不符，这台桩就只剩「已关的中心通道」→
  推理 503 `direct_tunnel_disabled`。反过来（先升桩、后升中心）不会断，但桩会一直走中心兜底，看不出 B 链路。
- **外部实测（本轮工作区看不到宿主机 `/ccwork`，也调不到 docker，只能从公网侧看）**：
  `/satnet-stub-manifest.json` 仍是 **0.1.11**（0.1.12 尚未发布到中心）；`19191` 上的证书是**自签**
  （subject=issuer=`CN=satnet-satellite`，有效期 2026-12-19 → 2028-12-18），
  `SPKI sha256 = db609218ff710b196f0835e1c54b2fa6780b7c366b6c310d01764c9fd5fa8ccf`。
  供货隧道只按目录里的 SPKI 比对（不要求 CA 链、不校验域名），所以**中心目录里那叶登记的 spki 必须等于这个值**，
  桩才连得上；443 那张是 Let's Encrypt 的 `*.ei.ac.cn`（SPKI `98d599e0…1a5b`），与供货隧道无关。


**因此普通用户路径变成这样**：桩装完 = `account/link_secret/engine/center` 四项，第一刷 TOFU 钉中心公钥 → 取签名名单 → 拨卫星 19191（CA 内置 + 名单里的 pin）；卫星装完 = 连上中心即自动取名册；桩的建档归中心（`provider_nodes`），owner 归中心。**人工登记环节为 0**。

**仍带外的只剩两样**，都不是信任材料：① 桩要消费则中心 `satnet.credentials_enabled` + 那张 key 授予该卫星（一次性中心侧动作）；② 卫星自己的 TLS 叶子与中心目录里的 `spki_sha256` 必须一致（`satnetd pin` 打印）。


## 1. 名词表（是什么 → 为什么引入 → 长什么样）

### 1.1 身份与凭据

| 名词 | 是什么 | 为什么要有它 | 示例 / 落点 |
|---|---|---|---|
| `link_secret` | 桩↔平台（中心或卫星）的隧道Bearer 令牌，32 字节十六进制，下限 16 字符 | 一台机器的**身份**。中心与卫星各自缓存它的 SHA-256，谁都不存明文 | `config.toml` 里 `link_secret="…"`（安装器生成、0600）；中心 `provider_nodes.link_secret_sha256` |
| `account` | 桩主人在这平台的中心用户名 | 收益归谁、预租额度归谁、自成交判定 | `install.sh --account mike` |
| `node_id` | 中心给这台机器发的编号 | 渠道面板与账本行对齐用；**鉴权绝不用它**（可伪造） | `node-mike-1a2b…`；卫星侧未登记桩退化成 `auto-<sha12>` |
| `sat_id` | 卫星编号 | 目录条目主键、预租主键、结算批次主键 | `sat-cn-main` |
| `owner_account` | 卫星本地登记「这台供货桩属于哪个中心账号」 | **三层本地用途**：① 接单闸门（执行前，无 owner 直接 404 `owner_unknown`，算力与额度都不花）② 自成交判定（owner==消费账号 → 路由里剔除，回同样 404 文案）③ 本地结算分类（缺 → 行 `owner_unknown` 只留证据）；**付给谁不由它决定**：中心按 `node_id → provider_nodes.owner_user_id`，查不到或 owner<=0 → `node_unknown`，消费账号未登记 → `account_unmapped` | `satnetd [[nodes]] owner_account="satver-provider"`、`state.node_owner()`、`consumer.rs` 步骤 6.5、`satset_policy.go:314` |
| `token_id` / apikey | 中心令牌页那张 `sk-…`（消费侧） | 用户买算力的钱包钥匙 | 桩侧只从环境变量 `SATNET_API_KEY` 读，绝不进配置文件 |

### 1.2 四条协议（名字即版本）

| 协议 | 载体 | 帧 | 用途 |
|---|---|---|---|
| `stun/0` | WSS `/satnet/tunnel`（中心与卫星都用） | `hello/hello_ack/ping/pong/models/capacity/req/resp_head/resp_body/resp_end/cancel/err/drain` | 数据面：把单子送进别人机器的引擎 |
| `satset/1·2` | WSS `/satnet/settle`（卫星→中心，控制面） | `settle_hello(+_ack)`、`settle_policy_get→settle_policy`、`settle_dir_get→settle_dir/_dir_none`、`settle_cred_get→settle_cred/_cred_none`、`settle_batch→settle_ack`、`lease_req/lease_ack/lease_release(+_ack)`、`err` | 账本上报、策略/目录/凭据快照下发、预租 |
| `satdir/1` | HTTPS `GET /satnet/directory`（中心→桩） | 一份 JWS（见 1.3） | 让桩**不需要知道卫星地址**也能找到卫星 |
| `satcred/1` | `satset` 控制面帧（中心→卫星） | 中心签名的凭据快照（只含 apikey 的 SHA-256 摘要） | 卫星能离线鉴权，且**永远见不到用户的明文 key** |

### 1.3 密码学物件

| 名词 | 是什么 | 为什么要有它 | 示例 |
|---|---|---|---|
| Ed25519 / JWS compact | 目录与凭据快照的签名形式 | 桩只信任「持有指定公钥的人」发的名单；任何人改一个字节即失效 | `header.payload.sig`，`alg:"EdDSA"` |
| `kid` | 签名密钥编号（Key ID） | 密钥轮换时新旧并存；也是**白名单**：不在桩配的名单里的 kid 一律不认 | `kid:"satdir-cn-2026a"` |
| `crit:["kid"]` | JWS 临界头 | 强制验签方真的处理 kid，不允许「看见就忽略」 | header 里必须出现，缺了桩拒收 |
| `dir_trust_keys` | 桩配置里的 kid→公钥表（base64url 公钥） | 信任的**带外锚点**：谁有这把私钥，谁就能给这台桩派卫星。2026-12-22 起**不再是必填锚点** —— 中心会在已认证信道上自报、桩 TOFU 落盘；这一项只用于「想第一刷就验过」和轮换期并放新旧两把 | `dir_trust_keys = "satdir-cn-2026a=lsBQ…"` |
| SPKI pin（`spki_sha256`） | 叶子证书公钥的 SHA-256，写在目录条目里 | 目录回答"地址是谁"，CA 回答"证书谁签的"，**只有 pin 能回答"19191 上这台机器还是不是名单里那台"**。有 pin 就必须匹配，构不出来就报错，不降级成"只验链" | `22CSGP9xCxlvCDXhxUsvpngLfDZrbDENAXZMn9X6jM8=` |
| 编译期 CA（`assets/satnet-ca.crt`） | 打进桩二进制的平台根证书 | 让桩不必向系统信任库伸手，也免了用户装 CA | `stubd --print-paths` 打印它的 sha256 |
| `ca_file`（卫星侧 `[settle].ca_file`） | 卫星连中心用的 CA | 现在**可选、只增不替**：二进制内置 webpki 根默认可信，自签中心才需要它 | 2026-12-21 改的正是这条 |
| `epoch`（水位） | 单调递增快照代数：目录 epoch、条目 routing_epoch、凭据 epoch、`policy_epoch`、租约 epoch | 防旧快照回放；「比已接受的旧」就直接拒收 | 水位文件 `~/.local/share/stubd/satdir.json.epoch`，内容 `4` |
| `nbf/exp`、`grace`、`usable_until` | 快照生效/到期/到期后宽限 | 中心不可达时还能按最后一份安全快照干活，过期即停 | `dir_stale_grace_secs=300`（10..86400）；凭据 `usable_until = expires_at + settle_grace_secs(900)` |
| `hello_ts` / `now_ms` + 时钟偏差上限 | 握手时间戳防重放；`satset.hello_max_skew_secs` 默认 300（1..3600） | 挡住"录一份握手再放一遍" | 偏差过大 → `auth_failed`；同一 ts 重发 → `hello_ts_replay` |
| `batch_id` / `seq` / `ack_seq` / 幂等窗 8192 | 结算批次的连续性与去重 | 断线重传不能重复扣钱 | `satset/1:sat-cn-main:31-31:<hash>` |
| `digest` + `sig`（`settle_hello`/`settle_batch`） | 批次指纹 + 卫星签名 | 中心能验"这批确实是这台星报的、内容没被改" | `{"t":"settle_hello","sat_id","kid","digest","sig"}` |
| 预租（lease：`grant_id/remaining_micro/expires_at`） | 中心先给「某账户在某星」划额度，卫星本地扣 | 中心短暂不可达也能继续计费，且不会超支 | `lease_ack{grant_id:"lease-1:88"}`；无 grant → 行 `evidence_only` |
| `ratio_bp` / `platform_share_bp` / `policy_epoch` | 分成基点与口径代数（1bp=0.01%） | 分成属**中心**的口径，卫星只拿快照对账 | 当前测试值 9900 / 100 / epoch 1 |
| `evidence_only`、`metering_basis`、`usage_source`、分歧标记 | 计量口径字段 | 让"只留证据、不结钱"这种状态**一眼可见**，而不是悄悄少一笔 | `metering_basis="evidence_only"`、`usage_source="token:engine_claim"` |

## 2. 引入这些密码学机制：收益与代价

### 2.1 收益（各自买到了什么）

- **satdir/1 签名目录**：桩不必知道卫星地址；中心下线一颗星 = 目录条目消失（**全集语义**）+ epoch++，桩不必被逐个触碰；也满足需求 2「无需知晓卫星地址、动态漂移」。
- **`spki_sha256` pin**：把"地址正确"和"机器正确"分开处理；DNS/证书都换代时仍能确认对端就是那台机器，且明确不降级。
- **satcred/1 摘要凭据**：卫星能离线鉴权（中心挂了继续接单），但它**拿不到用户的钱钥匙**，卫星被撬也不产生可用 key；撤销凭据即刻生效（快照全集语义）。
- **epoch 单调 + 本地钟**：旧目录/旧凭据回放被拒；撤销不会被"重启后又捡回旧缓存"复活。
- **`link_secret` 只走 WSS、禁明文公网**：一台桩即便被写错配置，也不会把身份令牌发到公网上。
- **预租 + 批次幂等**：钱不会因断线重传重复扣，中心短停不影响计费连续性。

### 2.2 代价（要认的账）

| 代价 | 具体表现 | 能不能靠程序消掉 |
|---|---|---|
| **带外物料** | `dir_trust_keys`（每中心一把 kid+公钥）、卫星侧 `[[nodes]] id+secret+owner_account`、中心凭据授权、目录里的 pin | **2026-12-22 已把前两项变成程序内自取**：中心公钥经 `settle_hello_ack`（卫星）/ STun `hello_ack`（桩）自报 + TOFU 落盘；节点准入经 `satnodes/1` 名册下发（卫星只存摘要）。剩余带外：CA 与 SPKI pin（随装机物料/接入页发布，属同类物料）、中心凭据授权行（后台填一次） | 机制上仍是「带外锚点的替代」，安全等价于 SPKI pin 的首见即锚；换 key 不一致一律大声报错 |
| **一套静态安装说明装不出目标配置** | 0.1.11 的 `install.sh` 只写 account/secret/engine/center → 装出来必然是「只连中心的供货桩」；B/C 两条链路都要人改配置 | 是：只要把 B1 实现，静态说明就够；否则安装说明必须写「还要抄这把公钥」 |
| **配置项数量** | 桩侧一次接卫星要动 4 处：`dir_trust_keys`、`dir_cache`、`relay`、（可选）`relay_token_env`/`local_token_env`；卫星侧要动 `[[nodes]]`、`[credentials].trust_keys`、`[center].lease_accounts` | **已消**：`dir_trust_keys`（TOFU 自取）、`dir_cache`（默认落点）、`[[nodes]]`（名册下发，桩信息不落卫星配置）；`relay` 在中心目录有 endpoint 时也可从目录取（0.1.11 起已接目录 → 待现网验证到达率） | 剩下的都是「策略」而非「信任物料」：租约账户白名单、`[credentials].trust_keys` 轮换期并放 |
| **失败模式变多且互相掩蔽** | 「中心 200 + 我这侧拒收」（epoch 水位挡旧目录）→ `relay.targets` 空、每单 `failed+fallback_used`；凭据窗口不滚动 → 公网侧 403 `expired_credential` 而 `attached=true` | 可观测性已补（`--print-dir`、`/healthz` 的 relay/credentials 段、`cred_expired_note`），但根因仍是两处代数互锁 |
| **时钟要求** | 桩用本地钟判 `exp`、卫星用本地钟判 `usable_until`、握手有 300s 偏差闸 | 只能靠文档与监控；NTP 漂移会伪装成"被撤销" |
| **调试门槛** | 三张 key（`link_secret` / `STUB_API_KEY` / `SATNET_API_KEY`）混了就当场失效；`hello.node_id` 不参与鉴权，排查时容易错认 | 桩已在 401 回话里逐项列出四条前提 |

结论：**密码学本身没有过度**（每一条都对应一条明确威胁）；问题在**分发通道缺失** —— 信任锚目前只能由运维手抄。

## 3. 如果要简化：改配置就够 vs 必须改代码

### A. 只改配置就能落地（不动代码，按省事程度排）

| 目标 | 配置动作 | 换来什么 / 失去什么 |
|---|---|---|
| 让一台桩的消费走卫星，且**不要目录** | `relay = "https://x.ei.ac.cn:19191"`（写死）+ `relay_token_env` 指向 `SATNET_API_KEY` | 立刻可用；失去漂移与撤销（换星要改每台桩，卫星被撤仍会往它拨） |
| 卫星接受未登记桩（只做实验） | 卫星 `allow_unknown_nodes = true` | **仅对名册关闭的实例有效**（配了中心名册时这个旁路会被明确忽略并记日志）；代价是这批桩的行 `owner_unknown` **不结钱**、自成交无法判定 |
| 卫星连中心不必带 CA | `[settle].url = wss://…` 且不写 `ca_file` | 本次已实现：内置 webpki 根默认可信，`ca_file` 变可选/只增；自签仍必须给（给了又不读是假安全感） |
| 消费侧凭据不必带外 | 中心 `satnet.credentials_enabled=true` + `POST /api/provider/satnet/credentials{sat_id,token_id,quota_micro,expires_at}` | 凭据走已有 API；桩只多个环境变量 |
| 目录刷新别互锁 | 中心侧 bump 目录 epoch，或清桩侧 `rm <dir_cache> <dir_cache>.epoch` | 排障用，不是长期方案 |

### B. 必须改代码才能真正简化（1–3 已于 2026-12-22 实施；4–5 仍未做）

1. ~~**装机器写两行目录信任**~~ **已实现，且不需要装机脚本写任何东西**：`dir_cache` 有默认落点（状态目录下 `satdir.json`，绝对路径），名单消费默认开；`dir_trust_keys` 只在两种情况写（想第一刷就验过、或轮换期并放新旧两把）。桩不再靠「抄一串公钥」才认名单。 `stub-rs/src/config.rs:1423-1490`、`packaging/config.example.toml` 新增段落。
2. **`dir_trust_on_tunnel`（首份快照钉锚）已实现**，形式比原方案更省：钉的不是「首份快照」而是**中心的签名公钥**本身。中心在两条已认证信道上自报（卫星 `settle_hello_ack.signing_kid/signing_pubkey/signing_key_sha256`；桩 STun `hello_ack.dir_kid/dir_pubkey_b64url/dir_fingerprint_sha256`），接收端 TOFU 落盘（桩 `<dir_cache>.key.json`、卫星 `<roster_cache 同级>/center-key.json`），钉上后**立即强刷一次**名单，不必重启。原方案担心的「首见被 MITM ⇒ 锚被污染」仍在（同一攻击者也能污染你抄来的 pin），换 key 时不一致一律大声报错、不信新 key、不断旧链。
3. **卫星准入自动化已实现**，取的是「名册」而不是「attestation」：`settle_nodes_get → settle_nodes / settle_nodes_none`，条目带 `node_id + link_secret 的 SHA-256 + owner_account + user_id + max_concurrency + status`。选摘要不选 attestation 的理由：中心库里只有 `link_secret_hash`，本来就没有明文可发；摘要比对与`secret_matches` 的逐字节比较已足够，且省掉桩侧改动（桩继续对中心出示 link_secret）。原表里设想的 `ratio_bp` 没进名册：分成属中心口径，卫星不需要也不应拿到。
4. **凭据窗口自动滚动**（已定位未修）：中心签名会 bump 凭据 epoch，卫星只在「中心 epoch > 本地 epoch」时要快照 → 两边永远相等 → 窗口到期后公网 403，只能手改库。修法：剩余可用寿命低于阈值即请求，中心允许**同 epoch 重签**。
5. **目录 epoch 与桩水位互锁**（已实测）：中心 300s 合并 bump + 桩「必须严格更高」→ 重启的桩可能长时间 `targets` 为空。修法：同 epoch 且 payload 指纹相同视为可接受（不放宽"更旧"）。

### C. 不建议简化的三条（简化=削弱）

- 让卫星拿到消费 key 明文（satcred 摘要 → 明文）；
- 没有 pin 时降级成"只验证书链"；
- 允许 `http://` 中继指向非回环地址。

### 3.4 B3 展开：节点名册为什么必须从中心下发（现已下发：`satnodes/1`，下面是当时的论证）

**当时的状态（2026-12-21；现已被 `satnodes/1` 取代，见 §0.1 第 4 条）**：`[[nodes]]` 是三字段（`id/secret/owner_account`）的本地静态表，
`config.rs:471 auth_store()` 在启动时一次性建表，交给 `State::new`（`main.rs:341`），
运行期**没有任何更新路径**。入站认证是 `AuthStore::lookup(secret)` —— 对 `Vec<NodeAuth>`
**线性比对明文 secret**；`owner_of(node_id)` 同样线性扫描。satset 帧表里
（`settle_hello / _ack / _batch / _ack / _dir_get / _dir / _dir_none / _cred_get / _cred /
_cred_none / _token_enabled / err`）**没有任何节点准入通道**。
唯一的旁路 `allow_unknown_nodes` 是反例：owner 留空 → `consumer.rs` 6.5 直接 404
`owner_unknown`（等于不接单），注释也写明默认关的理由：「卫星是数据面，放行未建档节点
等于允许任何人把本地引擎接到计费面上」。

**规模算术**：桩 `N` 根、卫星 `M` 台，手工量 = `N×M` 条记录，且 `N` 份 secret 明文散落
在 `M` 台机器上（多数卫星机房不由运营方控制）。本机 `1×1` 所以完全暴露不出来。
改成中心下发后 = `N×1`（桩在中心登记，本来就有）+ `M×0`，secret 明文只剩桩与中心两处。

**不能只是"把表下发"**：中心库里存的是 `link_secret_hash`（`model/provider_node.go:26`，
`varchar(64) uniqueIndex`，`GetProviderNodeBySecretHash`）—— **中心没有明文，物理上无法下发**。
所以卫星侧认证方式必须换形态，从「共享对称 secret」变成「中心签名的节点凭证（attestation）」：

- 桩连卫星时出示中心签发的短凭证：`{node_id, owner_account, ratio_bp, aud, exp, epoch, nonce, kid}`；
- 卫星用**已有的** kid 信任表验签即可 —— 这套机制在 satnetd 里已经跑着：
  `[directory].trust_keys`（`kid=<base64url 公钥>`，注释「撤销是按 kid 做的，只比签名不比 kid
  等于换把键就能绕过撤销」）+ 按 kid 取键 + 受众固定 `aud=satnet-satellite`
  （拿错受众的目录 = 拒）+ epoch floor（防降级）+ `stale_grace`（过期宽限）+ 取不到不断线；
  而且 `DirCtx` 注释说明这份签名目录**就在结算连接上顺带取**，「不必再为目录引入一套凭据」；
- 落地只需新增一帧 `settle_nodes_get → settle_nodes{entries, epoch, kid, exp, nonce}`，
  签名/epoch/nonce 沿用 satcred 那套；桩侧一行不用改（继续对中心出示 link_secret，中心验 hash 后签）。

**代价与必须一起想清楚的事**：
① 新增故障面 —— 中心不可达 + 缓存过期 = 全平台桩连不上卫星，所以「过期宽限 + 幂等续期」
不是可选项（同 satdir 的处理）；② owner / ratio 变更语义要与 credential epoch、lease 撤消宽限
对齐，否则会「卫星按旧名册接单、中心按新账拒付」；③ 撤销粒度：删节点或换 owner 要能在分钟级
让卫星停手（epoch 前进 + kid 轮换）；④ 本地 `[[node]]` **只作显式回退**：设 `[nodes].enabled = false` 才生效，用于离线自测与名册通道故障时的应急接管（此时桩信息回到卫星本地，属于明知故犯的降级，日志与 selfcheck 都会说清楚）。
**顺带修掉的**：owner_account 原本有两套登记（卫星本地一份、中心 `owner_user_id` 一份）会漂移，
B3 之后只剩中心一个权威。

**迁移三态**：`legacy`（本地表，小规模/测试）→ `pull-hash`（只下发 `node_id+secret_hash`，
明文仍不出中心；比现状省掉明文外泄，但仍需中心为每颗卫星维护名册）→ `attest`（目标形态，
卫星不持任何长期秘密）。三态可共存，按卫星开关。


## 4. 多方时序图

见 `design/satnet-flows-sequence-2026-12-21.svg`（五张，均标注每步走 WSS 帧、一次性 HTTPS 还是本机明文 HTTP，帧名按实现取）：

1. **① 装机 → 首次上线**：`install.sh --account` → 生成 `link_secret` → `GET wss://x.ei.ac.cn/satnet/tunnel` → `hello{proto:"stun/0"}` → 中心 `sha256(secret)` 查 `provider_nodes`（未知则 TOFU 建档）→ `hello_ack` → `models/capacity` 心跳 → 渠道面板可见。带外物料 = 0。
2. **② 桩接上卫星**：桩连中心时中心在 `hello_ack` 里自报签名公钥 → 桩 TOFU 钉住并强刷名单 → `GET https://…/satnet/directory`（Bearer link_secret）→ 中心签 JWS（`crit:["kid"]`）→ 桩验签 + `epoch > 水位` → `dial_urls()` 把卫星排在 `center_url` 之前 → `wss://…:19191/satnet/tunnel` → 卫星按中心签名名册（satnodes/1）对 link_secret 做 SHA-256 比对准入（名册外 → 401，理由分 `NoRoster` / `StaleRoster` / `Unknown`）→ `hello_ack` → 心跳进注册表。
3. **③ 一次推理**：应用 → 桩本机入口 19191 → 卫星 `/v1/chat/completions`（Bearer `sk-`）→ `satcred/1` 摘要比对 →（若 `lease_enforce`）`lease_req/lease_ack` → 选路（模型 ∧ owner≠消费者 ∧ weight>0 ∧ 非 draining）→ `req` → 供方桩 → 本机引擎 → `resp_head/resp_body/resp_end{usage}` → 卫星落账 → `settle_batch/settle_ack`。回退矩阵：404/408/429/5xx 且未吐字节才退本机，401/403/400/413/422 永不退。
4. **④ 卫星上下线与漂移**：中心注册/改权重 → 目录 epoch++ → 桩刷目录换候选（消失=撤销）；卫星 SIGTERM → `drain{reason}` + `Close(1001)`，`drain_grace_ms=5000` 等在途 → 桩抢刷目录换下一颗；在途单**不自动重放**；`/v1` 新单 503 `draining`。
5. **⑤ 老桩升级路径**：见 §5。

**图里没有的东西（别从图里读出承诺）**：没有全局质量分与时区定价；没有跨卫星的供应共享（中心侧的桩不会被卫星借用）；没有"中心把老桩的账漂到卫星"的通道；没有用户可兑换信用。

## 5. 两台 0.1.4 老桩：是直连中心吧？怎么升？升完会自动连卫星吗？

**是直连中心**：0.1.4 的配置模板只有 `link_secret / account / engine / engine_base / max_concurrency / engine_timeout_ms`，没有任何卫星端点；它们的数据面是中心派单 `req/resp_*`，账在中心渠道口径里，**卫星的注册表里没有它们**。

升级（保留身份，已核对装机器行为）：

```bash
# 0.1.11 包（SHA256SUMS 校验后）
tar -xzf stubd-0.1.11-linux-x86_64.tar.gz
cd stubd-0.1.11-linux-x86_64 && sudo ./install.sh --system          # 不带 --account 就复用旧配置里的 account/link_secret
systemctl restart stubd            # 非 systemd 装法：~/.local/bin/stubd + ~/.config/stubd/config.toml
stubd --print-paths                # 看它带的那份 CA 的 sha256、配置从哪条来
```

- 身份不变：状态目录与 `link_secret` 原样保留 → 中心那行 `provider_nodes` 还是同一个节点（若你传了**不同的** `--account`，脚本直接退 2，不会悄悄换主人）。
- 老协议兼容：`stun/0` 的 `hello` 中心照收；0.1.5+ 才带 `sat_caps:["dir","satcred"]`，中心没有它就不发目录相关帧。
- **升级完不会自动连卫星**。两个原因都是结构性的：
  1. `relay` 默认 `off`；
  2. 0.1.11 的桩**没有"写死卫星隧道"这个配置键** —— 供货隧道的拨号目标只来自已验签目录（`dial_urls`：卫星优先，`center_url` 兜底）。当时没有 `dir_trust_keys` 就没有目录，于是只剩中心一条；现在目录默认开、公钥 TOFU 自取，所以**升级完就是会自己找卫星**（前提：`dir_cache` 没被写成空串，且中心目录里确有可用卫星）。
- 升级后要额外补的（**2026-12-22 起这条已不成立**，记录当时的判断）：中心 `GET /satnet/directory` 可用的目录 + 桩侧 `dir_trust_keys`/`dir_cache`；卫星侧 `[[nodes]]` 登记这台桩（含 `owner_account`，否则不结钱）；目录条目里卫星叶子的 `spki_sha256` 与真证书一致，且卫星证书由桩二进制内置的那把 CA 签；若要消费再补 `relay` + `relay_token`。现在：目录默认读、公钥 TOFU、准入走 `satnodes/1`，桩侧/卫星侧都不用抄；**仍成立的是证书与 pin 那条** —— 目录里必须写`spki_sha256` 且卫星证书由内置 CA 签，否则桩连不上（见 D4 之外的现网事故记录）。

## 6. 加一颗新卫星，如何与老桩逐渐发生联系

先把话说硬（2026-12-21 的口径）：**当时没有任何自动通道** —— 目录解决「桩找得到卫星」，不解决「卫星认得这把 link_secret」。现已补上：`settle_nodes_get → settle_nodes / settle_nodes_none` 把中心签名的节点名册送到卫星本地（摘要比对准入、epoch 不回退、过期宽限 ≤3600s），卫星配置里不再留桩信息。剩下的缺口只有「名册到达率」：中心不可达 + 名册过期 = 该星接新桩，见 D3 行。

渐进路线（按投入从小到大）：

| 阶段 | 做什么 | 老桩要动吗 | 卫星要动吗 |
|---|---|---|---|
| 0（2026-12-21 当时） | 新卫星上线，中心注册 + 目录发布 | 要：每台桩补 `dir_trust_keys`（否则连目录都不读） | 要：每台老桩的 `id+secret+owner_account` 手抄进 `[[nodes]]`，或临时 `allow_unknown_nodes=true`（只留证据不结钱） |
| 1（已实现：程序内自取） | 桩默认读目录 + TOFU 钉中心公钥（§0.1 第 3 条） | **不用动**：升级即可，无需补配置 | 不用抄公钥：中心在结算信道上自报 |
| 2（已实现：satnodes/1） | 中心签名名册下发，卫星按名册准入（含 owner / max_concurrency），不再持有桩的 secret 明文 | 不用动 | 不用逐台抄密钥；`[[node]]` 只作显式回退（`[nodes].enabled=false`） |
| 3（漂移自动化） | 卫星下线时把「建议接替的卫星」写进 `drain` 帧载荷；桩收到即定向重连（现在只有 `drain{reason}`，桩靠刷目录自己挑） | 不用动 | 不用 |

漂移动作本身已经实现且实测过形状：卫星发 `drain` + `Close(1001)`，桩收到抢刷目录、把这颗摘出候选、按新目录重连下一颗；**在途那一单不自动重放**（`satnetd`：no auto-replay），要调用方重试或桩退本机引擎。真正的缺口是「准入」和「目录到达率」，不是「切换」。

## 7. 本轮核对中判定为缺陷/待确认（不擅自修）

| 编号 | 现象 | 定位 | 影响 |
|---|---|---|---|
| D1 | ~~凭据窗口不滚动~~ **已修**（satnet-26 + satnetd 0.1.15）：卫星按到期时间/固定节奏主动问，并在 `settle_cred_get` 里带 `renew:true` 明说「我这份快到期了」；中心同 epoch 时按 `credDecision` 决定重签（节流窗 120s « TTL 900s），并重签即推 epoch | `new-api/satnet/satcred.go` `credDecision`/`writeSatCredentials`、`model.GetSatCredSignedAt`；`satnet-rs/crates/satnetd/src/center.rs` `cred_should_fetch`（`CRED_RENEW_AHEAD_SECS=300`、`CRED_POLL_SECS=300`） | 不再需要手改库续命。**注意**：现网 `satnet.credentials_enabled=false`，这条路径只由测试覆盖（`TestSatCredSameEpochRenewalWorksButIsThrottled`、`TestCredDecisionTable`），开中心凭据要在开启前先给消费 key 授权额（quota 0 = 不给花），否则消费入口会 `unknown_credential` |
| D2 | 目录 epoch 与桩水位互锁：中心 300s 合并 bump，桩要求严格更高 → 重启桩 `relay.targets` 空、每单 `failed+fallback_used` | `stub-rs/src/main.rs:1591-1595` 水位文件；`satdir.rs` accept | 已写进 CONSUMER-RELAY §8.1，属排障常识而非修复 |
| D3 | ~~卫星无节点准入下发通道~~ **已修**：`satnodes/1`（`settle_nodes_get/_nodes/_nodes_none`）+ 卫星按名册准入；中心开关 `satnet.node_roster_enabled`（默认 true）、TTL 300–86400 | `new-api/satnet/nodes_roster.go`、`satnet-rs/crates/satnet-trust/src/roster.rs`、`satnetd/src/roster.rs`、`ingress.rs` | 「加一颗新卫星」不再手抄 secret；新缺口是到达率：中心长期不可达 + 名册过期 → 该星拒新桩（旧桩按宽限内继续） |
| D4 | `stub-rs/packaging/config.example.toml` 提到 `satellite_url`；源码里该键不存在（只有 `center_url`/`relay`/`dir_*`） | 示例模板 vs `src/config.rs` | 用户照示例填 → 填了个不认的键 |
| D5 | **上一版这条写错了，现撤回**：曾说「中心没有后台路由」，依据是 `grep satnet new-api/router/api-router.go` 无命中 —— 那次 grep 在大目录上被 timeout 掐断，不可信。实际 `router/api-router.go:27-85` **有完整管理面**：`/api/provider/nodes*`（list/stats/rotate/status/resync/delete）、`/api/provider/satellites*`（register/status/links/endpoints/**directory preview**）、`/api/provider/credentials*`（list/upsert/revoke/**preview**）、`/api/provider/settlements*`（reconcile/deferred/lease-refunds），另有 `/api/provider/self/*` 用户自助面 | 「中心没有凭据/目录管理 API」这个判断作废。本机测试当时探到 `Invalid URL` 更可能是**镜像落后于源码**或探测路径写错，要重测才能定；当时改用 `psql` 抬 epoch 不是设计缺陷，是操作选择 |
| D6 | ~~`satnetd` 二进制版本串停在 `satnetd 0.1.0`~~ **已对齐**：workspace 版本升到 0.1.12，与桩同号；`satnetd --version` 现在能直接判断现场跑的是哪一版 | `satnet-rs/Cargo.toml` | 卫星需重新编译部署才见效 |
| D7 | 自路由场景下 `SelfTrade` 排除只看账户相等（同一台机器不阻止） | `satnet-core/registry.rs`；本机 owner=satver-provider、消费者=satver-consumer | 一机拓扑下"自己买自己"不会被拦，属有意设计但要写进产品口径 |

本轮之后仍待决（不自动动手）：**D1 凭据窗口不滚动**（名册已有 `ROSTER_RENEW_AHEAD_SECS=600` 的同 epoch 续期，凭据那条路没有 → 公网侧仍会到期 403）；**A 关闭的存量冲击**：只连中心且拿不到目录的老桩（0.1.4 一类）在中心升级后离线，需要先确认存量桩版本分布或临时 `satnet.direct_tunnel_enabled=true` 过渡；名册与目录的**真实环境到达率**（中心重启、epoch 合并 bump、桩水位互锁 D2）尚未在现网验证；D6 版本号仍未对齐。
