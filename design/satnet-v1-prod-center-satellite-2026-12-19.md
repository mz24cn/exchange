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
