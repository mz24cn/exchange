# epay-alipay-bridge

**不改 new-api 一行源码**，把 new-api 的 Epay（易支付）通道接到**支付宝电脑网站支付**（`alipay.trade.page.pay`）。

new-api 仍然以为自己在跟一个标准易支付站点通信：

```
new-api  POST /submit.php (Epay MD5)  ──►  本进程  ──RSA2──►  https://openapi.alipay.com/gateway.do
   ▲                                            │
   └── GET /api/user/epay/notify (Epay 回调) ───┘◄── POST /alipay/notify (支付宝异步通知, RSA2 验签)
```

## 已验证的部分（`go test`）

| 测试 | 证明的事 |
|---|---|
| `TestGoEpayRequestVerifiesInBridge` | new-api 用的 `go-epay@v0.0.6` 生成的下单请求（`/submit.php` + MD5）本桥能验签通过；改金额即失败 |
| `TestBridgeCallbackVerifiesInGoEpayMD5` | 本桥生成的回调能被 `go-epay` 的 `Verify()` 接受，`TRADE_SUCCESS` / 金额 / 单号解析正确 |
| `TestRSAInteropBothDirections` | RSA 模式走 `/api/pay/submit`、带 `timestamp`（±5 分钟窗口），双向互操作通过；PKCS#8/PKIX Base64 密钥可直接用 |
| `TestAlipayNotifySignature` | 支付宝异步通知 RSA2 验签正确，篡改 `total_amount` 被拒 |
| `TestEndToEndTopUpLoop` | 全链路回环：下单 → 生成支付宝表单（`biz_content` 金额/单号正确、RSA2 签名可验）→ 支付宝通知 → 回调 new-api（用 go-epay 真实验签）→ `success`；**重复推送只回调一次（幂等）**；金额不符回 `failure`；伪造下单回 403 |

跑测试（离线，用本地 module cache）：

```bash
GOPROXY=off go test -count=1 -v .
```

## 一、生成密钥

MD5 模式最简单（只需一个共享密钥）；RSA 更安全（推荐，且 new-api 只在 RSA 模式校验 `pid`）。

```bash
./genkeys.sh            # 生成 MD5 密钥 + 两对 RSA（平台/商户），输出到 ./keys/
```

`genkeys.sh` 产出：

| 文件 | 用途 |
|---|---|
| `keys/epay_md5_key` | MD5 模式共享密钥 → new-api「Epay 密钥」/ 本桥 `EPAY_KEY` |
| `keys/platform_private_key.pem` | 本桥（平台）私钥 → 本桥 `EPAY_PLATFORM_PRIVATE_KEY_FILE` |
| `keys/platform_public_key.pem` | → 粘到 new-api「**平台公钥**」 |
| `keys/merchant_private_key.pem` | → 粘到 new-api「**商户私钥**」 |
| `keys/merchant_public_key.pem` | 本桥（平台）用来验 new-api 请求 → `EPAY_MERCHANT_PUBLIC_KEY_FILE` |

> 命名对照 new-api 表单：`商户私钥`/`平台公钥` 是 new-api 侧填的两个；另一半私钥/公钥留在本桥。**两套密钥方向相反，别搞混。**

支付宝侧密钥用官方密钥工具或 openssl：

```bash
openssl genrsa -out app_private_key.pem 2048
openssl pkcs8 -topk8 -nocrypt -in app_private_key.pem -out app_private_key_pkcs8.pem   # 上传这个的公钥，填这个私钥
openssl rsa -in app_private_key.pem -pubout -out app_public_key.pem                    # 上传到开放平台，换回“支付宝公钥”
```

本桥接受 PEM 与支付宝密钥工具那种「无 PEM 头分行 Base64」，私钥 PKCS#8/PKCS#1、公钥 PKIX/PKCS#1 都可以。

## 二、跑起来

```bash
cp .env.example .env   # 填 ALIPAY_APP_ID / 密钥路径 / EPAY_PID / EPAY_KEY 或 RSA / PUBLIC_BASE
docker compose up -d   # 或： go build -o bridge . && ./bridge
```

`.env` 关键项：

| 变量 | 说明 |
|---|---|
| `PUBLIC_BASE` | 本桥对外根地址（**不带路径**），如 `https://pay.example.com` |
| `EPAY_PID` | 你给 new-api 的“易支付商户 ID”（随便定，两侧一致） |
| `EPAY_SIGN_TYPE` | `MD5` 或 `RSA`，**必须与 new-api 的签名方式一致** |
| `EPAY_KEY` / `EPAY_*_KEY_FILE` | MD5 密钥，或 RSA 的平台私钥 + 商户公钥 |
| `EPAY_ALLOWED_TYPES` | 允许的 `type`，默认 `alipay`（要和 new-api 付款方式里的 `type` 一致） |
| `ALIPAY_APP_ID` `ALIPAY_PRIVATE_KEY(_FILE)` `ALIPAY_PUBLIC_KEY(_FILE)` | 开放平台应用 APPID、应用私钥、**支付宝公钥**（验通知用） |
| `ALIPAY_SUBJECT` | 支付宝账单上的商品名，默认 `API充值-{name}`（`{name}`/`{amount}` 可占位） |
| `ORDERS_FILE` | 订单 JSON 落盘位置（容器里挂 volume） |
| `ADMIN_TOKEN` | 打开 `GET /orders?key=...` 调试页的令牌，不设就是禁用 |

反代（Nginx）最简：

```nginx
server {
  server_name pay.example.com;
  listen 443 ssl http2;
  # ssl_certificate ...
  location / { proxy_pass http://127.0.0.1:8080; proxy_set_header Host $host; }
}
```

## 三、new-api 侧配置（系统设置 → 支付）

「Epay」标签页：

| 字段 | 值 |
|---|---|
| Epay 端点 | `https://pay.example.com` |
| 回调地址 | `https://api.example.com`（new-api 自己的根域，**不带 path/query**；留空则用「系统设置→通用→服务器地址」） |
| 易支付商户 ID | 与 `EPAY_PID` 一致 |
| 签名方式 | 与 `EPAY_SIGN_TYPE` 一致 |
| Epay 密钥 | MD5：与 `EPAY_KEY` 一致 |
| 商户私钥 / 平台公钥 | RSA：填 `keys/merchant_private_key.pem` / `keys/platform_public_key.pem` |

「常规」标签页（**付款方式列表为空 = 在线充值不显示**）：

```json
[{ "name": "支付宝", "type": "alipay", "icon": "SiAlipay", "min_topup": "10" }]
```

以及：`价格（本地货币/美元）` 默认 7.3 → 10 元档实收 **73.00**；`最低充值`；`充值金额选项`。改完点「保存所有设置」，然后**硬刷新**钱包页。

## 四、验收顺序

```bash
# 1) 桥活着 + 路由可达
curl -s https://api.example.com/api/user/epay/notify    # 期望：fail（未配置/无参数时）

# 2) new-api 开关确实打开了
#    浏览器控制台：
fetch('/api/user/topup/info',{credentials:'include'}).then(r=>r.json()).then(d=>console.table(d.data))
#    期望 enable_online_topup=true 且 pay_methods 含 alipay

# 3) 真付 1 单，两侧看日志
docker logs -f epay-bridge            # checkout ready → paid and credited
docker logs -f new-api | grep -i epay # Epay top-up order created → Epay webhook received → signature verified → top-up succeeded

# 4) 对账
curl "https://pay.example.com/orders?key=$ADMIN_TOKEN"
# 支付宝商家后台账单  vs  new-api 管理后台「充值/订单」
```

排错对照：

| 现象 | 结论 |
|---|---|
| 桥日志 `submit rejected: md5 signature mismatch` | new-api「Epay 密钥」≠ `EPAY_KEY`，或签名方式两侧不一致 |
| 桥日志 `submit rejected: rsa signature/timestamp invalid` | 两侧密钥配反/成对不上，或**服务器时钟不同步**（RSA 要求 `timestamp` ±5 分钟，先 `timedatectl sync`） |
| 桥无 `checkout ready`，浏览器白屏 | `PUBLIC_BASE`/`EPAY_ALLOWED_TYPES` 配错，或 `type` 不在白名单 |
| 桥有 `checkout ready`，支付宝报错页 | 支付宝侧问题：APPID/密钥/签约产品/域名未备案/证书模式（本桥用公钥模式） |
| new-api 无 `Epay webhook received` | 支付宝→桥通了但桥→new-api 不通：查 `回调地址`、反代 `/api`、new-api 域名公网可达 |
| new-api `signature verification failed` | 桥的 `EPAY_KEY` 与 new-api 不一致；RSA 模式下 new-api 的「平台公钥」与桥的平台私钥不配对 |
| 支付宝反复推送、用户已付款未到账 | 看桥日志 `callback to new-api failed`（桥会回 `failure` 让支付宝重试；到账幂等，重复推送不会重复入账） |

## 五、这份代码刻意做的安全约束

- **只按本桥配置的签名方式验签**，不会“MD5 失败再试 RSA”这类降级。
- **金额硬校验**：支付宝通知的 `total_amount` 必须等于 new-api 下单金额，否则回 `failure`。这补上了 new-api 侧 `RechargeEpay` **不比对回调金额** 的空缺（它只信签名）。
- **到账幂等**：同一 `out_trade_no` 只会向 new-api 推送一次 `TRADE_SUCCESS`；支付宝重试直接回 `success`。
- **回调 URL 白名单**：只允许回调到路径含 `/api/user/epay/notify` 或 `/api/subscription/epay/notify` 的地址，防 SSRF。
- 未付款前不落任何“成功”状态；同步回跳（`/alipay/return`）只做 302，**不作为到账依据**。

## 六、还没做（按需再加）

微信支付通道、订单主动查询对账任务（`alipay.trade.query` 定时补偿漏单）、退款、限流/IP 白名单、把订单落到 new-api 用的同一个 MySQL。
