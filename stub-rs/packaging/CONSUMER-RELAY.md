# 消费中继（stub → 卫星 `/v1/*`）— 这台机器也要**买**算力时

桩（`stubd`）默认只干一件事：**供货**。卫星通过隧道把单子推进来，桩跑本机引擎。
消费中继是反过来的那一条：**本机应用要买算力，桩替它去卫星下单**。

```
隧道（供货）  卫星 ──推单──▶ 桩 ──▶ 本机引擎          谁跑：卫星挑中这台
中继（消费）  本机应用 ──▶ 桩 ──下单──▶ 卫星 19191 ──▶ 别人的引擎   谁跑：卫星决定
```

两条路共用同一份入口（`127.0.0.1:19191`，见 `LOCAL-DIRECT-API.md`）与同一套帧语义，
调用方看不出差别；差别在**这一单在谁的机器上跑、钱往哪儿走**。

**默认关（`relay = off`）。** 升级不会平白多出一条「拿着你的 key 往外发」的出站路径。

---

## 1. 中继出示的是哪张 key

三张 key 各有各的位置，混了就当场失效：

| key | 用在哪一段 | 放在哪儿 |
|---|---|---|
| `link_secret` | 供货侧隧道鉴权（`/satnet/tunnel` 的 Bearer） | 配置文件（安装器生成，0600） |
| `STUB_API_KEY` | 桩 → **本机引擎**那一段 | 环境变量（引擎开了 `--api-key` 才需要） |
| `SATNET_API_KEY` | **消费侧这一段**（`relay_token_env` 默认指它） | 只从环境变量读 |

中继发的是 `Authorization: Bearer <中心 apikey>`，也就是你在中心令牌页上已有的那张
`sk-xxx`（中心表里 `SatCredentialGrant.token_id` 指的就是它）。之所以必须把明文带上：
**卫星侧只存 SHA-256 摘要**（`satcred/1` 快照，中心不发明文、卫星不存明文），卫星只能
按摘要比对。

明文 key 不落配置文件（配置会被面板读、会被导出、会进备份），也不写日志、不进
`--print-paths`、不进 hello 帧。`/healthz` 里只出现 `token_env` 与 `token_set`，永不出现值。

调用方自己带的 `Authorization` **不会被转发**：本机入口的令牌表示「谁能用这台桩」，
卫星要认的是「这张 apikey 是谁」，两者不是一回事。

## 2. 卫星为什么可能回 401（四件事，缺一即每单 401）

桩在 401 的回话里把这四条逐个写出来，不用现场猜：

1. 中心开关 `satnet.credentials_enabled = true`（**默认 false**，刻意默认关）；
2. 这张 apikey **授予了这台卫星**：中心 `POST /api/satnet/admin/credentials`
   `{"sat_id":"sat-cn-main","token_id":<key id>,"quota_micro":<微额度>,"expires_at":<unix 秒>}`；
3. 中心签的 `satcred/1` 快照**真的下发到了这台卫星**（卫星 `/healthz` 看凭据快照 epoch）；
4. 卫星侧 `[credentials]` 认中心的签名公钥（默认复用 `[directory].trust_keys`）。

快照是**全集语义**：没出现在最新快照里的授予（含卫星本地 `[[consumer_token]]`）视为已撤销。
这也是「为什么昨天还能用、今天每单 401」最常见的那一条。

自成交在**中心路由前**就被排除（只有中心能把 `provider_nodes.owner_user_id` 对上请求者）：
自己买自己的算力不结算。卫星侧对这种情形回的是与「没有这个模型」**同一句话**（404），
桩不做区别——这是有意的，避免把「这台候选属于你」泄露给路由观察。

## 3. 开关与目标

| `relay` | 行为 |
|---|---|
| `off`（默认） | 不起中继，只有本机引擎与隧道供货 |
| `auto` | 中心签名目录里的卫星轮转（要配目录：`dir_trust_keys` + `dir_cache`） |
| `<sat_id>` | 只认那台卫星（要配目录；不在候选里就说「拼错了或被撤了」） |
| `https://host:19191` | 写死一台，不查目录 |

- **明文 `http://` 只允许回环**（本机联调用）。指向非回环地址的明文写在配置里就**拒绝
  启动**：同一张 Bearer 发明文到公网 = 把用户的钱包钥匙寄出去。
- 信任路径与隧道**同一条**：编译进二进制的卫星 CA（`assets/satnet-ca.crt`）+ 目录里的
  `spki_sha256` pin。有 pin 就用 pinned 配置，构不出来就报错，**不降级成「只验链」**。
  `stubd --print-paths` 打印本机带的那份 CA 的 sha256。
- 目录每刷新一轮换一次候选（`--print-dir` 看当前选路顺序与被剔除原因）。
- 一单硬上限 `relay_timeout_ms`（默认 300000，含首字节等待）。**超时由桩掐掉，但这一单
  可能已经在卫星侧产生用量**——回话里写死了「结算以卫星/中心的用量行为准」，避免「超时＝
  没花钱」这个误读。

只转发推理与模型目录这几条路径（`/v1/chat/completions`、`/v1/completions`、
`/v1/embeddings`、`/v1/responses`、`/v1/models`、`/api/chat`、`/api/generate`、
`/api/embed`、`/api/show`、`/api/tags`）。通配转发等于让本机任意进程借这张 key 去敲
卫星的其它路由（管理面的路由不认这张 key，但故障现场没人知道是桩帮着打出来的）。

## 4. 什么时候退回本机引擎，什么时候绝不

| 卫星回 | 退回本机引擎？ | 为什么 |
|---|---|---|
| 404 / 408 / 429 / 5xx | **退**（`relay_fallback = auto`，默认） | 这是「这里排不出算力」，本机跑一通对用户是正确答案 |
| 401 / 403 | **永不** | 把「你没被授权」洗成「本机跑通了」是最难查的一类故障：调用方拿到了回答，而平台上没有这一单，钱没走到任何地方 |
| 400 / 413 / 422 | **永不** | 请求本身不对，换台引擎也是一错 |

退回还有第二个硬条件：**一个字节都还没发给调用方**（状态行都没发出去）。桩把状态行
推迟到第一个响应字节才发，正是为了留住这一条退路；流式已经吐出内容之后，重试与退回
都会变成「重复回答」，只能停在这里。

退回在两个地方留痕，不会只表现为「好像有点慢」：

```
[stubd] 消费中继：fixed http://… 回 404
[stubd] 本机入口：卫星这一路回 404 且没有吐字节给调用方 —— 退回本机引擎（openai）
```

## 5. 中继不领本机引擎的并发闸

这一单在**别人的机器**上跑。若中继也去 `enginepool` 领一格，「只想买算力、不供货」的
机器就必须留一个空闲引擎才能下单——那是把消费入口绑在供应能力上。反过来，如果卫星把
这一单又派回本机隧道，那条路径自己领闸（`Sessions::run`，与卫星排期共用同一份名额），
两处不会重复计数。

## 6. `/healthz` 里的中继一段

```json
"relay": {
  "mode": "sat-cn-main", "targets": ["sat-cn-main https://x.ei.ac.cn:19191 +pin"],
  "token_env": "SATNET_API_KEY", "token_set": true,
  "fallback_engine": true, "timeout_ms": 300000,
  "ok": 12, "sat_non2xx": 1, "failed": 0, "fallback_used": 1,
  "last_error": ""
}
```

三个计数分得很开，别只盯一个：

- `ok`：中继跑完且卫星回 **2xx**；
- `sat_non2xx`：中继跑完、卫星回了话但不是 2xx（含 401 这类不退回首单）——看到它就去看回话正文，那里有卫星原话；
- `failed`：**没到卫星的推理路由**（连不上、TLS 不过、超时、读不到响应头）；
- `fallback_used`：退回本机引擎的次数。`ok` 低而 `fallback_used` 高 = 卫星那边排不出算力，而本机应用感觉不到。

## 7. 现场实录（0.1.11，两个方向都跑过）

**① 真卫星 + 未授予的 key（401 不退）**——桩连生产卫星的 `19191`，凭据是随手编的：

```
$ export SATNET_API_KEY='sk-NOTISSUED-deadbeef0000'
$ stubd --relay https://x.ei.ac.cn:19191 --local-listen 127.0.0.1:19313 …
$ curl -s -X POST http://127.0.0.1:19313/v1/chat/completions -d '{"model":"local-only",…}'
http=401  耗时=0.117s
{"error":{"code":"sat_401","message":"卫星不认这张消费凭据（401）。逐项核对：
   ① 中心开关 satnet.credentials_enabled 要为真（默认是 false，刻意默认关）
   ② 这张 apikey 要**授予这台卫星**：中心 POST /api/satnet/admin/credentials
   ③ 中心签的凭据快照（satcred/1）要真的下发到这台卫星：卫星 /healthz 看凭据快照的 epoch
   ④ 卫星侧 [credentials] 要认中心的签名公钥（默认复用 [directory].trust_keys）
   另注：这里填的必须是**中心的 apikey**，不是 link_secret、也不是引擎 key
        （{"error":{"code":"unknown_credential",…}}）"}}
```

要点：卫星的原话（`unknown_credential`）被保留在括号里；**本机引擎一次都没被打**——
401 不退回，这一单不会「看起来成功了」。

**② 排不出算力 → 退回本机**——把「卫星」换成本机一台对任何推理都回 404 的替身：

```
$ stubd --relay http://127.0.0.1:11436 --local-listen 127.0.0.1:19314 …
$ curl -s -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:19314/v1/chat/completions -d '{…}'
200                     ← 本机引擎的回答
[stubd] 消费中继：fixed http://127.0.0.1:11436 回 404
[stubd] 本机入口：卫星这一路回 404 且没有吐字节给调用方 —— 退回本机引擎（openai）
relay.fallback_used = 1
```

## 8. 排错顺序（先跑不连中心的那两个）

1. `stubd --print-paths` —— 带的是哪份信任根、配置从哪条来；
2. `stubd --print-dir` —— 目录 epoch、候选为什么被剔除（`relay = auto/<sat_id>` 拨不到目标九成在这里）；
3. 看 `/healthz` 的 `relay`：`targets` 空 = 目录没给候选；`failed` 涨 = 没到卫星；`sat_non2xx` 涨 = 到了卫星但被拒；
4. 401 就按 §2 四条核；404 先看卫星有没有那个模型（`GET /v1/models` 走中继也能问）。

### 8.1 桩重启之后目录"看着有、其实没给"（0.1.11 实测）

`--print-dir` 同时说两句话时就是这种状态：

```
dir_epoch_floor=2 (水位文件 ~/.local/share/stubd/satdir.json.epoch)
中心发来的目录**不被接受**：epoch 2 不高于已接受的 2（旧目录回放）
缓存目录可用：epoch=2 entries=1 expires_at=…
```

此时 `/healthz` 的 `relay.targets` 是空的，每一发都记 `failed`+`fallback_used` ——
**中继不会用缓存目录里的候选**，只有"这一轮真的接受了一份新目录"才会把候选灌进中继。
而中心那边目录不是每刷一次就换 epoch（没变化就不 bump），所以重启的桩最长要等到
`directory_ttl_secs` 之后才拿到下一份。

两条解法（任选）：

- 中心侧把目录 epoch 抬一格（运维动作，不动卫星/桩的进程）；
- 或者清掉本机水位：`rm <dir_cache> <dir_cache>.epoch`，桩下一轮就重新接受（等于回到首次安装的状态）。

别把这条坑当成"卫星不可达"：拨号失败是 `failed`，目录没给候选是 `targets` 为空——先看 `targets`。

## 9. 这条路径在整张图里的位置

一次请求从本机到别人机器上的引擎，中间每一步**谁做决定、花谁的钱、失败落到哪个码**，
画在 `design/satnet-inference-execution-sequence.md`（照 0.1.11 实现画的，含终端版时序、
每跳时间预算、四个并发闸、计量点 reserve→settle→ack、以及「这张图里没有的东西」）。
排障时的两个高频误解都在那张图里对着代码写清了：

- 中继**只看 HTTP 状态**决定回不回退；卫星的语义码（`satnet_no_route` / `budget_exhausted` /
  `draining`…）被截成 200 字符塞进 `message` 的括号里，不是结构化字段；
- 「没钱」和「没货」在桩中继看来都是可重试的 4xx，但**只有「没货」退本地引擎是有意义的**——
  账户没钱时退本地只是本机主自己出电，中心侧该记的账一分都不会少。
