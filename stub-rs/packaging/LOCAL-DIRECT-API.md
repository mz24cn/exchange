# 本机直连入口（127.0.0.1:19191）— 给运维和「用它的人」

桩（`stubd`）除了连卫星的出站隧道，还在本机开一个**直连入口**：调用方不需要知道任何
卫星地址，也不需要拿到卫星那侧的凭据，直接对自己这台机器发 OpenAI 格式的请求。推理仍然
**只在这台桩本地执行**，不是二级路由。

这个口有两种模式，取决于有没有证书，**不存在「明文和 TLS 都收」**：

| 情况 | 这一侧的行为 | 调用方怎么写 |
|---|---|---|
| 没证书（默认） | 明文 HTTP，只绑环回 | `http://127.0.0.1:19191/v1/...` |
| 配了 `local_cert` + `local_key` | 只走 TLS，明文一律失败 | `https://<SAN 里的名字>:19191/v1/...` |

明文模式只绑环回是有意的：同机其他进程/容器能连进来，所以**即使明文也建议配令牌**
（`local_token_env`）。要跨机器给别人的应用用，就必须配证书并设令牌，见 §2 与 §5。

这篇文档只讲两件事：**客户端怎么信任它**、**证书怎么轮换**。
两者都不是「可选的最佳实践」——这一节的写法决定运维最后是用 `--cacert` 还是用 `-k`。

---


## 这个口与渠道（`[[channels]]`）

一台桩接几路引擎时，本机口**不按模型名猜渠道**——那是卫星/中心的事，桩只认标签：

- 配了消费中继（`relay = on`）：这一单先交给卫星按模型选路，选中的渠道标签原样带回来，
  桩按标签交给对应引擎。走中继这一条与走隧道的单同一套判定，不会出现「本机口和隧道
  各自一套谁服务这个模型」。
- 中继排不出算力（404/408/429/5xx）时才回退本机，回退用的是**排在最前那一路（主渠道）**。
  401/403/400 不回退：把「这张 key 没被授权」洗成「本机引擎跑通了」是最难查的故障——
  调用方拿到了回答，而平台上没有这一单，钱也没走到任何地方。
- 要指定哪一路：请求头 `X-Satnet-Channel: <id>`，或 `?channel=<id>`。这一桩没有那个标签
  就明确回 503 `channel_unavailable`，不会换一路顶（换引擎这一单的钱和 SLA 会记到另一条
  渠道档案上，那是错账）。
## 1. 默认值与覆盖

| 项 | 默认 | 覆盖方式 |
|---|---|---|
| 监听 | `127.0.0.1:19191` | `--local-listen` / `STUB_LOCAL_LISTEN` / 配置文件 `local_listen` |
| 证书 | `<state>/local-tls/leaf.crt` | `--local-cert` / 配置文件 `local_cert` |
| 私钥 | `<state>/local-tls/leaf.key` | `--local-key` / 配置文件 `local_key` |
| 令牌环境变量名 | `STUB_LOCAL_TOKEN` | `--local-token-env` / `STUB_LOCAL_TOKEN_ENV` / `local_token_env` |
| 关掉入口 | 开 | `--no-local` 或 `STUB_LOCAL_DISABLE=1` |
| 到期告警阈值 | 30 天 | `--local-warn-days` / `STUB_LOCAL_WARN_DAYS` / `local_warn_days` |

- **19191 是「语义端口」，不是写死的端口。** 卫星那侧的 19191 是「同一台机器双面」：
  `wss://:19191/satnet/tunnel`（供给隧道）+ `https://:19191/v1/*`（消费入口）。
  桩这里同样默认 19191，但测试可以随便换：
  `stubd --local-listen 127.0.0.1:0` 会挑一个空闲端口，**启动日志会打出真实地址**
  （`--print-paths` 也打）。冒烟脚本用的就是空闲端口，不是靠 19191 没被占。
- **默认只绑环回，且绑到非环回时有硬前置。** `local_listen` 指到非环回地址而令牌没设置
  ⇒ **拒绝启动**（同网段谁都能花这台机器的算力，这条不能「先开着再说」）。令牌设置了才允许
  绑非环回，绑 `0.0.0.0`/`::` 时日志会明确提醒「已启用令牌鉴权，请确认只有可信网段可达」。
  纯供给节点用 `--no-local` 关掉入口，这时绑全网段不再是问题。
- 令牌只在**绑到非环回**时是硬前提（没设 = 拒绝启动）。绑环回而没设令牌时入口不鉴权
  （只有本机可达），日志会提醒这一点；`--local-listen` 指到 `0.0.0.0`/`::` 而没设令牌，
  桩不会起来。
- **同机端口归属**：19191 是约定的入口端口，卫星上 satnetd 也用它。桩在绑之前会去探这个
  端口在全网卡层面是否已被占；被占就**不起本机入口**（卫星隧道照常），报错里写清楚该改
  哪一侧。不要靠 `SO_REUSEPORT` 把同一个端口分给两个进程 —— 那只会让"连到谁"变成随机的。

## 2. 路线：私有 CA（长期）+ 它签的长期叶子

```
scripts/gen-local-cert.sh                 # CA 3650 天 + 叶子 730 天，默认 SAN=IP:127.0.0.1,DNS:localhost
scripts/gen-local-cert.sh --rotate-leaf   # 只换叶子，CA 不动 ⇒ 客户端不用重装信任
```

为什么不是一张 90 天自签证书：自用入口的客户端是**人手里**的 curl/SDK，不是会自动续期的
浏览器。90 天一换等于让每个客户端每三个月重装一次信任，最后的结局就是大家开始写
`curl -k`。所以这里刻意选「CA 十年 + 叶子两年」：换叶子不惊动客户端，CA 才是需要
分发的那一份。

`ca.key` 只留在签名的那台机器上，**不打包、不进仓库**；发给别人的只有 `ca.crt`。

## 3. 通用 API 客户端怎么信任它

不要为了连上它而关掉校验。桩这边**没有任何跳过校验的开关**（`httpclient` 里那句
「refuse insecure bypass」是真的），入口侧也只有「严格链校验 + 主机名校验」。

先拿到 `ca.crt`（签名机上 `local-tls/ca.crt`），然后按客户端选一种：

```sh
# curl：一次性
curl --cacert ca.crt -H "Authorization: Bearer $STUB_LOCAL_TOKEN" \
  https://127.0.0.1:19191/v1/chat/completions \
  -d '{"model":"...","messages":[{"role":"user","content":"hi"}]}'

# 任何读 SSL_CERT_FILE 的栈（curl、Go、Python 的 urllib/requests、Ruby…）
export SSL_CERT_FILE=/path/to/ca.crt
# Python requests / 一些只认这个变量的库
export REQUESTS_CA_BUNDLE=/path/to/ca.crt
```

```python
# Python OpenAI SDK（显式传 httpx 的 verify 最清楚）
import httpx, openai
client = openai.OpenAI(
    base_url="https://127.0.0.1:19191/v1",
    api_key=os.environ["STUB_LOCAL_TOKEN"],
    http_client=httpx.Client(verify="/path/to/ca.crt"),
)
```

```js
// Node：把 CA 加进进程的信任根（不是关掉校验）
// NODE_EXTRA_CA_CERTS=/path/to/ca.crt node app.js
const r = await fetch("https://127.0.0.1:19191/v1/chat/completions", {
  method: "POST",
  headers: { authorization: `Bearer ${process.env.STUB_LOCAL_TOKEN}` },
  body: JSON.stringify({ model: "…", messages: [{ role: "user", content: "hi" }] }),
});
```

```java
// Java：把 ca.crt 导进一个 truststore，然后指给它
// keytool -importcert -file ca.crt -keystore satnet.jks -alias satnet-local -storepass changeit
// java -Djavax.net.ssl.trustStore=satnet.jks -Djavax.net.ssl.trustStorePassword=changeit …
```

连不上时先看桩日志：握手失败的那行会打出**真实监听地址、证书路径、到期时间、
SHA-256 指纹**，以及上面这一整套 `--cacert / SSL_CERT_FILE / REQUESTS_CA_BUNDLE /
NODE_EXTRA_CA_CERTS / -Djavax.net.ssl.trustStore` 的提示。
最常见的三种报错：

- `UnknownIssuer` → 没把 `ca.crt` 交给客户端（或交的是旧 CA）；
- `NotValidForName` → 用的地址不在 SAN 里（换地址就重签叶子，加一条 `--san`）；
- `CertNotValidYet` / 过期 → 系统时钟不对，或者叶子真的到期了（见下一节）。

> 注意：卫星目录用的是 SPKI pin，**那条路不适用于这里的直连入口**。
> 直连入口走的是标准 PKI 链校验：信任 `ca.crt`，别针叶子。

## 4. 轮换

| 要换什么 | 命令 | 客户端要不要动 |
|---|---|---|
| 叶子（2 年到期、密钥疑似泄露、加了新 SAN） | `gen-local-cert.sh --rotate-leaf` | **不用**。CA 没变 |
| CA（10 年到期、信任根要换） | 去掉 `--rotate-leaf` 重新签（会覆盖 `ca.crt`） | **要**：所有客户端换 `ca.crt` |

- 桩这边是**热加载**（`localapi::watch_cert`）：把新的 `leaf.crt`/`leaf.key` 落到原位，
  桩自己换，不用重启进程，已建立的连接不受影响。
- 启动时和每次检查都会报剩余天数，少于 `local_warn_days`（默认 30）就在日志里点名。
  别等到期：到期只是日志里的黄字，第二天客户端才成片报错。
- 换 CA 的正确顺序：先在新 CA 下签叶子 → 桩热加载 → 客户端装上并验证通过 →
  才让旧 CA 退役。反过来做就是停机。

## 5. 它和卫星隧道共用同一份引擎名额

入口不是「另一条免费通道」：本机直连和所有卫星隧道走的是**同一个引擎并发闸**
（`enginepool`），闸值来自引擎配置里的 `max_concurrency`。

- 名额被占用时，后来的一方（不管是本机还是某条隧道）拿到 **HTTP 429 +
  `err_code = satnet_busy`**，响应里带上是谁占着这一格；调用方应当退避重试。
- 卫星看到的 `capacity` 就是这个闸的真实值，不是配置文件里的字符串——
  所以「本机正在跑」的时候卫星不会把请求派到一个必然失败的桩上。
- 隧道断开时，在途请求的名额会**归还**给池子；不会泄漏成「永远少一格」。

冒烟脚本 `satnet-rs/scripts/multi-sat-migration-smoke.sh` 会实测这一条：
不带 CA 的 curl 被拒、无令牌 401 且**不落到引擎**、带令牌的本机直连一笔真实消费完成。
