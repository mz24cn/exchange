# SatNet 生产落地记录：中心机（233.51）自带卫星节点

日期：2026-12-19。全部结论来自当场执行与查询，未做的事写在 §5。

## 1. 中心侧升级（本条已完成）

- 镜像：`satnet/new-api:v0.1.0-satnet-24`（含 satset/1+satset/2 结算接收端、satdir/1 目录签发、
  relay 计量闸门、自成交拦截、补结/退款通道）。
- compose 已加 `SATNET_SETTLE_ENABLED=true` + `SATNET_SETTLEMENT_TOKEN=${SATNET_SETTLEMENT_TOKEN}`
  （值在 `/opt/new-api/.env`，600）。
- 迁移预检：生产 587 列 → 升级后 802 列，**没有被删的生产列**；只新增卫星/结算表 +
  `provider_payouts.metering_basis/metering_note/metering_trusted`。
- 备份：`/opt/new-api/backup-2026-12-19/`（pg_dump + data/satnet-stub + compose + env）。
- 升级后 4 个老桩全部重连，`channel #27/#28/#32/#35 供应 N 个上报模型` 正常刷。

### 1.1 升级引入的**生产回归**（已修）

新版本的 relay 计量闸门默认 `satnet.meter_enforce_at_gateway=true`，而生产在跑的
`qwen3.8-flash-next-iq3_s` **不在 satmeter/1 的 54 模型表内** → 每条 satnet 请求在执行前 400
`meter_unsupported_model`，即升级后生产推理入口实际是断的（logs type=2 在升级后没有新增）。

处置：写 `satnet.meter_enforce_at_gateway=false`。语义不是"口径放宽"，而是把拒绝从执行前挪到
执行后（证据行仍写 `meter_reject`，永远不参与结钱）。实测恢复：

```
POST /v1/chat/completions  model=qwen3.8-flash-next-iq3_s  → HTTP 200, 1.92s
usage: prompt 59 / completion 10
```

遗留（未做）：把该模型登记进 satmeter 排除表或补进支持表，之后把闸门开回 true。

## 2. 中心机卫星节点

| 项 | 值 |
|---|---|
| 二进制 | `/usr/local/bin/satnetd` sha256 `a732f2eb…`（0.1.0，本地构建） |
| 单元 | `satnetd.service`（active + enabled，EnvironmentFile=`/etc/satnetd/env` 0600） |
| 身份 | `sat_id = sat-cn-main`，`kid = sat-cn-main-2026a`，pub `fN4UnHZy165mXpPRwpxi10IkTg/HLEq5mxGF0SYgaYM=` |
| 对外 | `0.0.0.0:19191` HTTPS/WSS（消费入口 + 供给隧道同端口） |
| 内部 | `127.0.0.1:19192` `/healthz` `/metrics` `/v1/models`（仅环回） |
| 证书 | 私有 CA（10 年）+ 叶子（2 年，至 2028-12-18），SAN `DNS:x.ei.ac.cn, IP:<旧机内网地址·已停用>, IP:127.0.0.1`，SPKI pin `22CSGP9xCxlvCDXhxUsvpngLfDZrbDENAXZMn9X6jM8=` |
| 落盘 | `store_dir=/var/lib/satnetd/store`（ledger.jsonl + settlement/{outbox,ack}） |
| 上行 | `[center].enabled=true url=ws://127.0.0.1:3000/satnet/settle proto=satset/2` |
| 目录 | 中心已签发：kid `satdir-cn-2026a`，pub `bUB9zKLm5kbCsMeaR3_tHOsJqAjFlrqnbBtqV-oOOwU`，ttl 900s，epoch 1，条目 `wss://x.ei.ac.cn:19191` 带 pin |

> ⚠️ 2026-12-26 复核：叶子里那条旧机 IP SAN 是**签发时抄进来的旧值**，至今没有任何客户端按它连过——
> 桩和中心都用域名拨（卫星侧不看 SNI；反过来 `https://<公网IP>:19191` 会在桩/浏览器那侧卡主机名验证，
> SAN 里没有那个公网 IP，实测 `curl: (60) no alternative certificate subject name matches`）。
> 下次 `--rotate-leaf` 时 `--san` 只写 `DNS:x.ei.ac.cn`（真要按 IP 直连才补当时生效的地址），
> **不要照抄 `/etc/satnetd/tls/trust.txt` 里那行旧命令**。不动 `leaf.key` ⇒ SPKI pin 不变 ⇒ 目录不用重发。

中心选项（当前 7 条，全是非资金项）：

```
satnet.directory_enabled=true
satnet.directory_key_file=/data/satnet-dir/dir-signing-key.pem   # 宿主 /opt/new-api/data/satnet-dir/
satnet.directory_kid=satdir-cn-2026a
satnet.directory_ttl_secs=900
satnet.meter_enforce_at_gateway=false
satnet.meter_spec_digest=2aaf4418c34ebd99a1eba0337b2485e7406c24ef89debbd31058abc6f96fb6a5
satnet.settle_price_version=prices-2026-12
```

资金闸门仍然全关：`satnet.clearing_enabled`、`satnet.settle_token_enabled`、
`satnet.lease_max_quota_per_sat`、`satnet.credentials_enabled` 均未写（=代码默认 false/0）。

## 3. 端到端实测（同机卫星 + 真引擎）

测试桩：本机 stubd 0.1.10（`--center wss://x.ei.ac.cn:19191/satnet/tunnel --ca-file ca.crt`，
引擎 ollama `gpt-4o:latest`）。

1. TLS：`openssl s_client -servername x.ei.ac.cn -CAfile ca.crt` → `Verify return code: 0 (ok)`；
   桩侧加载私有根 1/1（webpki 根仍在），仍按链+主机名严格校验。
2. 认证：无 key → 401 `missing_credential`；带测试 key → `/v1/models` 列出
   `gpt-4o:latest supply_count=1 max_concurrency=2`。
3. 补 node→owner 登记（`[[node]] id=auto-232813a110c2 owner_account=satver-provider`）后：
   `POST /v1/chat/completions` → **HTTP 200 / 3.88s（首条含冷加载），第二条 2.35s**，
   `x-satnet-request-id` 每请求一条。
4. 卫星本地账本 2 行；结算队列两轮全部被中心收下并推水位
   （`ack_seq 0→2`，`outbox.jsonl` 清空，pending 0）。
5. 中心 `settlement_rows` 2 行：`usage_source=token:engine_claim`、`sat_settleable=f`、
   `skip_reason=sat_declared_not_settleable`、`charge_quota=0`；
   `settlement_credits` **0 行**，root/mike 的 quota 未因卫星路径变动 → 零铸币，符合闸门。
6. 重启排空：卫星 SIGTERM 后桩侧打出
   `排空迁移：center 仍持有在途请求，先按目录补连候选（当前 1/4)` → `隧道 center 结束（连了 100s，排空/对端关闭）`
   → 重连接入，同一 `node_id` 不变。
7. 残缺口径不落正式账：重启后读到持久化的上一轮口径但字段不齐 → 入口执行前 503
   `meter_context_unavailable`；中心重新声明后（约 1 分钟内）恢复 200。

## 4. 本轮发现的三个实现问题（未改代码，只记录）

1. `satnetd keygen` 写出的 PEM 是 OneAsymmetricKey **version=1**，OpenSSL 3.0
   `pkey -pubout` 直接读不了（`unsupported`）——运维无法自查公钥，只能信 keygen 的打印。
   应写 version=0 的 PKCS#8。
2. 计费响应头写死 `settlement upload enabled (satset/1)`，实际协商是 satset/2
   （`/healthz.settlement.meter_negotiated.proto`）——对外口径与协议版本不一致。
3. 重启后到中心重新声明之间存在约 30–60s 的 503 窗口（fail-closed 是对的，但目录里
   weight 不会自动降 0，桩会把这一窗口的流量打到这颗星上）。需要"重启即置 weight=0，
   收到声明后再抬"这一条运维闭环。

## 5. 明确还没做

- **异地 2–3 颗卫星（含美国）**：一颗都没建。中心机这颗的 `[center].url` 是本机 `ws://127.0.0.1:3000`
  （明文只允许本机）；异地必须 `wss://x.ei.ac.cn/satnet/settle` + 中心叶子 pin，否则卫星按硬错误拒启动。
- 生产桩仍只连中心 3000：`sat-cn-main` 这颗星上没有 mike 的节点，目录已发布但没有桩配
  `dir_trust_keys/dir_cache`。给桩铺 CA+pin+trust key（或走 satcred 中心签发消费凭据）
  是把流量搬过来的前置条件。
- 资金闸门没开：结钱需要 `settle_token_enabled` + `clearing_enabled` +
  `settle_budget_quota_per_round/day` + `lease_max_quota_per_sat`，并按账户建
  `satellite_account_links`；本轮全程零铸币就是这套默认关在起作用。
- 中心机的 satnetd 目录里权重仍是 100（active）；在桩真正接进来之前，可以先置 0 避免误判"已接量"。
- `19191` 公网可达已确认（安全组未拦）。当前这颗星只有一把本地测试消费凭据、余额已降到
  50000 micro，且 `allow_unknown_nodes=true`（过渡，异地必须 false）。

## 6. 2026-12-20 复核：中心机已迁移，桩仍直连中心（含一处空闲握手死锁，已修）

中心已迁到新机：`ssh x.ei.ac.cn` 免密登录（主机 `iZ2ze7mhjzhpuldvp43qprZ`，
`eth0 172.25.14.70`，`wg0 172.28.216.90/16`，公网解析 `x.ei.ac.cn → 60.205.216.90`）。
旧机那个内网地址起作废（见下）。迁移带过来的东西经当场核对：镜像 `satnet-24`、`options` 里 7 条
satnet 选项一字不差、`satellite_registrations/satellite_endpoints` 各 1 行（epoch/权重/tier 未变）、
`/etc/satnetd/{config.toml,env,tls/*,sat-cn-main-2026a.pem}` 齐全、`/usr/local/bin/satnetd`
sha256 仍是 `a732f2eb…`、结算 bearer 三处（容器 env / `/etc/satnetd/env` 的 `SATNET_CENTER_TOKEN` /
`/opt/new-api/.env`）sha256 相同。**没带过来**：`/var/lib/satnetd/store`（新盘 `ledger_rows=0
ack_seq=0`）；satset 水位（中心 `settlement_rows` 仍 2 行、latest 是 12-19 的旧 ts）。

桩的连接形态（当场取数，不是推断）：

| 证据 | 读数 |
|---|---|
| `provider_nodes.stub_version` | `0.1.4+…linux-musl@2026-12-11` ×2、`0.1.8+…windows-gnu@2026-12-12`；离线那台 `0.1.9+aarch64-darwin` |
| 在线与心跳 | 3 台 `online=t`，`last_seen_at` = 查询当下（12:17:18） |
| 隧道落在哪 | nginx `x.ei.ac.cn.access.log` 里 `GET /satnet/tunnel` → `101`（443 反代到容器 3000），`wshub` 0 命中 |
| 卫星侧 | `journalctl -u satnetd` 的 `tls accept` 0 条、`/healthz.models = 0` |

→ **在用桩全部还是直连中心**（中心 443 反代的 `/satnet/tunnel`），卫星上一条桩都没有。
顺带一条硬约束：桩侧自定义根 CA（`ca_file`）是 12-18 的 `bc8955b` 才进主干的，而卫星 19191
发的是自签叶子（公网侧 `openssl` 报 `Verify return code: 21`）——所以 0.1.4/0.1.8 这类老桩
**连不上现在这颗星**：要么升桩，要么把 19191 换成公共可信证书（LE 通配符可用，但 pin 就失去意义）。

发现并修掉的死锁：新盘卫星 80 分钟里 `satnetd_meter_declared=0`，消费入口实测
`HTTP 503 meter_context_unavailable`（报文自己写着 "no settle_hello_ack seen"）。原因是 satnetd
空闲且队列为空时**只有 `lease_accounts` 非空才连中心**，而 `lease_accounts` 没配 → 永远不握手
→ 永远没有中心口径 → 每条计费请求执行前被拒 → 永远产生不了行（自己咬自己）。配置层先止血
（`[center].lease_accounts = ["satver-consumer"]`，diff 只有 3 行，备份 `config.toml.bak-20261220`）：
重启后立刻拿到 `settle_hello_ack`，`meter_declared=true`、`meter_negotiated.spec_digest`
= 钉住的 `2aaf4418…`、`price_version=prices-2026-12`、`policy_epoch=1`；消费入口从 503 变成
`404 model_not_supplied`（正确：没有供给接）。根因仍要一处代码修：**空队列也必须跑一轮握手**，
不能把"有没有中心口径"寄托在"恰好有没有账户/行要投"。

运维上必须处理的两件事：

1. 旧机（上面那个已停用内网地址）上 `satnetd` 当时仍是 enabled + active（重启会自动起）。它和新机是同一个
   `sat_id=sat-cn-main` / `kid=sat-cn-main-2026a` / 同一把签名私钥 + 同一个结算 bearer，且旧机备份
   目录里还留着含 `SATNET_SETTLEMENT_TOKEN` 的 `.env`。旧机要下线/禁用，并轮换结算 token。
2. satmeter 回归（§1.1）在新机上同样成立：`satnet.meter_enforce_at_gateway=false` 也迁过来了，
   把 `qwen3.8-flash-next-iq3_s` 登记进排除/支持表这条待办还没做。

## 2026-12-28 夜：sat-cn-main 0.1.25 → 0.1.29（升级记录）

换的是二进制，**配置一行没动**：新构建只新增 `stats_journal` / `stats_journal_max_bytes`
两个键，缺省就是 `<store_dir>/stats.jsonl`（32 MiB，轮转留一份 `.old`）。

- 产物：`/usr/local/bin/satnetd` = 0.1.29，sha256 `33160fa5…`（开发机 release 构建，两侧 glibc
  同为 2.39；先 scp 成 `satnetd-0.1.29.new`，两端 sha 对上再换）。
  回滚件留在 `satnetd.bak-0.1.25-20261228-234415`、`satnetd.bak-0.1.28-20261228-235442`；
  状态目录备份 `/root/satnet-backup/store-20261228-234415.tgz`（含 688 KB `ledger.jsonl`）。
- 上线内容：模型名命名层（脱 `Vendor/` 前缀、大小写、标点折叠 + 请求末尾 `*` 前缀通配，
  命中一律 fuzzy 且响应体 `model` 改写成实际服务的名字）、卫星本机选路统计与
  `/supply-stats`、`stats.jsonl` **只写不读**（跨重启的分析在进程外读文件）、`models[].channel`
  走完整条路。账本与计量口径不变：落账仍是消费者写的那个名字。
- 开机横幅：`stats = 选路统计已回灌 1109 行账本历史`；`/supply-stats` 的 `journal` 块
  `replayed_at_boot: false`、`bytes` 49458（那是上一轮 0.1.28 写的，没灌回内存）。
- 验证：换完 0.1.28 后跑 `/root/satnet-deploy/smoke.sh` **PASS**（桩接入 → 供给闸逐模型生效 →
  端到端调用 → 停供止血 → 恢复 → 该节点记账 usage_events=4 / payouts=1 → 自动清理）；
  换 0.1.29 后 `tunnels=4`、`models=6`、`settlement.attached=true`、`creds_live=14`、有 in-flight。
- 顺手修掉一个统计口径错（这就是统计层该干的事）：账本回灌把 `finish_reason = "tool_calls"`
  当失败计，`/supply-stats` 的 `fail_rate` 假报 58% —— 1092 行里 591 行是 `tool_calls`，
  那是正常收尾。0.1.29 起 `tool_calls` / `function_call` 按成功计，生产实测降到 **4.2%**
  （47/1109）。认不出来的收尾词仍按失败计（`content_filter` 那类），这条没放宽。
- 观察（不是这次改出来的）：`/` 已用 94%、剩 2.5 G。选路日志量级无害（单份 32 MiB 上限），
  但这台机的盘该清了；另外 `/etc/satnetd/config.toml` 上还挂着一个三小时前的 `vi`。

### 镜像卫生（长期规矩，别再忘）

每次发新镜像之后，旧的就不要留。2026-12-28 清过一次：`satnet/new-api` 攒了 **28 个 tag**
（-24 … -53，每个 1–2 G），把 40 G 的盘吃到 94%；删掉没有容器引用的 27 个之后
`/` 从 85% 回到 **60%（剩 15 G）**，镜像从 32 个降到 5 个。判定"在用"靠容器引用而不是记住版本号：

```sh
/root/satnet-deploy/prune-images.sh        # 默认 IMAGE=satnet/new-api
IMAGE=satnet/someother /root/satnet-deploy/prune-images.sh
```

脚本保住所有被容器（含已停止但还存在的容器）引用的 tag，其余 `docker rmi`，再 `docker image prune -f`
清悬空层。发完新镜像就顺手跑一遍，或把它接在部署流程末尾。
还能再挤的（没动，等点头）：`postgres:15`（659 MB，没容器引用）、`debian:bookworm`（185 MB）
以及几个镜像仓库前缀重复标签（与在用镜像同一 image id，删了不省空间，只是列表干净）；
`docker system df` 报可回收 1.8 G。
### 卫星公开入口：专用主机名 t.ei.ac.cn（2026-12-29）

**问题**：19191 上是卫星自签证书（`CN=satnet-satellite`，SAN 里有 `x.ei.ac.cn`/`127.0.0.1`/`172.28.233.51`），
普通用户的浏览器/SDK 不认，`/v1/*` 根本连不上。

**做法**：给卫星一个专用主机名 `t.ei.ac.cn`，nginx 443 上用那张 Let's Encrypt 通配符
（SAN 只有 `DNS:*.ei.ac.cn`，**已经覆盖 `t.ei.ac.cn`，不用重签**）终结公网 TLS，反代到 `127.0.0.1:19191`。
先前试过在 `x.ei.ac.cn` 上挂 `/sat/` 前缀，**已撤**：x 的 443 上有 `Strict-Transport-Security: max-age=31536000`，
谁为了试卫星在浏览器里访问过一次 `https://x.ei.ac.cn:19191`（自签），浏览器就把整台 x 锁一年
"必须走证书有效的 HTTPS"，用户接着就抱怨"网站打不开"。挪到独立主机名把这个连坐摘掉，
并且 `t` 上**刻意不加 HSTS**（卫星入口是 SDK/curl 在用，加 HSTS 只有自锁风险）。
x 配置里星相关路径已清空：现在 `https://x.ei.ac.cn/sat/healthz` 命中的是 new-api 的 SPA
（`x-new-api-version` 头 + text/html），不再转给卫星。

用户侧地址：

| 用途 | 地址 |
| --- | --- |
| OpenAI 兼容 base_url | `https://t.ei.ac.cn/v1` |
| 模型表 | `https://t.ei.ac.cn/models` |
| 健康 | `https://t.ei.ac.cn/healthz` |
| 桩隧道 | `wss://t.ei.ac.cn/satnet/tunnel`（**只能 HTTP/1.1**） |

配置两份（仓库副本 `satnet-rs/ops/`，生产在 `/etc/nginx/`）：

- `conf.d/t_ei_satnet.conf`（ops 副本 `nginx-t-ei-satnet.conf`）：80 端口跳转 + 443 server 块 +
  自带的 `map $http_upgrade $t_ei_connection_upgrade`。
- `snippets/satnet-satellite-proxy.conf`（ops 副本 `nginx-satnet-satellite-proxy.conf`）：只含 `proxy_*` 指令，
  在 `location / { include ...; }` 里引入。

nginx → 19191 那一段**照常校验卫星证书**，不是 `proxy_ssl_verify off` 糊过去：
`proxy_ssl_trusted_certificate /etc/satnetd/tls/ca.crt` + `proxy_ssl_verify on` + `verify_depth 2` +
`proxy_ssl_name x.ei.ac.cn`。**这个 Host/SNI 必须是 `x.ei.ac.cn` 而不是 `t.ei.ac.cn`**：
卫星 leaf 的 SAN 里没有 `t.ei.ac.cn`，写 t 会握手失败。要真想内部跳也统一成 t，得重签卫星 leaf
（satnetd 自签，一条命令的事），届时这里的 `proxy_ssl_name`/`Host` 一起改。
`proxy_buffering off` / `proxy_request_buffering off`（流式）、`client_max_body_size 34m`
（satnetd 自己限 32 MiB，nginx 默认 1 m 会先撞 413）、`proxy_read_timeout 1200s`（一次请求要在隧道里等上游生成）。

**实测**（凭据用中心 `satcred` 快照里在用的 key；卫星侧系统 CA 校验，不带 `--cacert`）：

- `healthz` → `{"ok":true,"sat_id":"sat-cn-main","tunnels":4}`；`v1/models` → 6 个模型；
- 非流式 `qwen3.8-flash-next-iq3_s` → 200，`好`，含 `reasoning_content`，0.66 s；
- 流式 → 200，**ttfb 0.084 s**，40 个 `data:` 块 + `[DONE]`（h2 客户端也没问题，缓冲没吞首字节）；
- 隧道 `--http1.1` upgrade → satnetd 的 `401 missing bearer link_secret`，同一秒卫星日志
  `[tunnel] 127.0.0.1:57254: reject 401 Unauthorized` —— 是 satnetd 在拒，不是 nginx 半路拦。

**踩过的坑，一次记全**：

1. 只含 `location` 的片段**不能放 `/etc/nginx/conf.d/`**（`conf.d/*.conf` 在 http 层 include），
   会 `[emerg] "location" directive is not allowed here`。放 `snippets/`。
2. 本 nginx **没有**全局 `$connection_upgrade`，各家自己 map（`$x_ei_connection_upgrade` 等）。
   照抄公共写法会让 `proxy_set_header Connection $connection_upgrade;` 指到不存在的变量。
   同理 `$upstream_host` 也不是内建变量，别凭空写。
3. `ssl-params.conf` 在这台机器上**不存在**（x 的 ssl 参数是 server 块内联的），别 include 不存在的片段。
4. 三次 `nginx -t` 失败期间 `systemctl reload` 全无效，**老 master 继续按上一份有效配置服务**
   （线上没断），但磁盘上的配置是坏的 —— 那一刻 nginx 若被重启就起不来。所以改完必须 `nginx -t`
   通过再 reload，别把 `&& reload` 直接串上去。
5. **HSTS**（见上，这是换独立域名的真正理由）。
6. 隧道必须 HTTP/1.1：`listen 443 ssl http2` 下 h2 没有 `Upgrade` 头，nginx 1.24 也不支持 h2
   extended CONNECT，用 h2 客户端手工试隧道会得到 satnetd 的 `404 no such path /satnet/tunnel`
   （本入口只在 upgrade 时受理该路径），**极易误判成"隧道坏了"**（我自己又踩了一次）。

**代价（要说清）**：satnetd 不读 `X-Forwarded-For`/`X-Real-IP`（消费者只认 Bearer token），
所以经 443 进来的请求在卫星眼里来源全是 `127.0.0.1`（隧道日志里那个 `127.0.0.1:57254` 就是）。
按来源 IP 计数的东西（认证失败计数、以后要加的限流）会把多个用户和一个真客户端混成一坨。
头照带，但要真生效得 satnetd 侧单独认这两个头。
另一件：台账里没有 entrance 字段（`seq/ts/request_id/node_id/account_id/model/…`），
卫星**分不清**一条请求是走 443 反代、直连 19191 还是中心转发，要按入口排障得先加入口标记。

**19191 仍然对外开着**：4 个在跑的桩连的是中心签名名单里的 `wss://x.ei.ac.cn:19191/satnet/tunnel`。
收口顺序（改登记，不改桩）：端点存在 `satellite_endpoints` 表（`model.SatelliteEndpoint`，
经登记接口 `UpsertSatelliteEndpoint` 写），校验器允许端点带路径，所以改成
`wss://t.ei.ac.cn/satnet/tunnel` 后桩随名单自动跟上；再观察隧道都从 443 进来；最后把 satnetd 的
`listen` 收回 `127.0.0.1:19191`。别一上来就收。

**顺带发现（对积分算法直接相关）**：台账里 `finish_reason=error` 的行 **`charge_micro` 与
`payout_micro` 相等**（82 行合计 332439）—— 上游报错、一个字都没吐出来
（`observed_completion_chars=0`、`stub_completion=None`、`err_code=engine_timeout`）照样向消费者扣满、
向桩付满。跟"质量硬准入"正面冲突，冻结结算规则前要处理。
现网错误来源主要是 AMD ferry `node-db55d9df1ef3`（`qwen3.8-flash-next` ok=4 fail=11）：
上游配额空了回 `insufficient_quota`，卫星映射成 504/402 并计费。

**镜像**：new-api 已滚到 `v0.1.0-satnet-55`，按约定删掉不再被容器引用的 53/54 两个 tag。
但 `df -h /` 仍是 25 G used / 13 G avail（66%）—— 这两个 tag 与 55 共用绝大部分层，
只删标签几乎不回收空间（`postgres:15` 659 MB、`debian:bookworm` 185 MB 才是真能省的）。
