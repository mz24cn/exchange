# messageboard

最小自研留言板 / FAQ 页面，Node.js 原生实现，不依赖 npm 包，不依赖数据库。
本项目从 `new-api/scripts/messageboard-disco` 独立出来，放在工作区根目录，独立发展。

## 频道（版面）

频道之间完全独立：投稿、待审队列、精选回答、后台筛选、`/health` 计数都按频道隔离。

| 频道 | id / slug | logo | 路径 | 地址栏快捷入口 |
|---|---|---|---|---|
| 无问西东 | `inf3` | ☯️ | `/`（默认频道） | `#inf3` |
| 玲珑 | `agentsvc` | 💎 | `/c/agentsvc` | `#agentsvc` |

- 默认进入无问西东；两个频道并列在顶栏，各自带 logo，当前频道高亮。
- 地址栏加 `#agentsvc`（或 `#inf3`）会跳到对应频道；页面已打开时改 hash 也会切换。
- 频道名称与 logo 可用环境变量覆盖：`CHANNEL_INF3_NAME`、`CHANNEL_INF3_NAME_EN`、
  `CHANNEL_INF3_LOGO`、`CHANNEL_AGENTSVC_NAME`、`CHANNEL_AGENTSVC_NAME_EN`、`CHANNEL_AGENTSVC_LOGO`。
  增删频道改 `server.mjs` 顶部的 `CHANNELS` 数组即可。
- 顶栏另有两条外链，排在颜色（主题）切换按钮之前，新窗口打开：
  「无问西东 - 算力置换，昼夜相援」→ `https://x.ei.ac.cn/`，
  「玲珑AgentService - 一处推理，处处执行」→ `https://github.com/mz24cn/agents`。
  用 `BRAND_LINKS` / `BRAND_LINKS_EN` 覆盖，格式 `名称 - 副标语|URL;名称 - 副标语|URL`
  （「 - 副标语」可省；URL 非 http(s) 的条目直接丢弃）。窄屏（≤760px）只留名称。

## 功能

- 公开页只显示审核通过的留言；顶部展示被标记为“精选到 FAQ”的回答。
- 中英文界面：顶栏按钮切换，结果写入浏览器 `localStorage`（`board-lang`）与 Cookie（`mb_lang`），
  也支持 `?lang=zh|en`；未设置时按浏览器 `Accept-Language` 兜底。
  站名「留言板」三个字同样跟着切：中文取 `PUBLIC_TITLE`，英文取 `PUBLIC_TITLE_EN`
  （没配就用内置的 `Message Board`），标签页标题、顶栏站名、后台标题走同一套。
  早期英文切换失效的原因是 document 级事件委托被 `<html>` 上的 `[data-theme]` 选择器误伤，
  现在主题与语言按钮各自直接绑定，主题变量写在 `html[data-board-theme]`，不再冲突。
- 版面自适应：宽度 ≥1000px 时消息列表用 `minmax(0,1fr)` 撑满留言框以外的全部空间，
  留言列固定为 `clamp(320px, 26vw, 480px)`；窄屏改为整宽堆叠，且无横向溢出。
- 浅色、深色、跟随系统三种主题，选择持久化到浏览器 `localStorage`（`board-theme`）。
- 留言正文与管理员回答支持 Ctrl+V 粘贴图片，也支持拖入图片文件；
  仅 PNG、JPEG、GIF、WebP，默认单图 5MB，每则留言最多 6 张。
- 联系方式拆成邮箱、手机、微信、QQ、支付宝五个选填框，只在管理员后台显示。
- 未填任何联系方式时，浏览器用 `localStorage` 的 `board-submitter-id` 作为本地标识（表单 hidden
  `submitter_token` 提交，后端只存哈希）；后端同时记录客户端 IP 与浏览器 UA。
- 管理员可按频道筛选，并可编辑称呼/联系方式/正文、撰写回答、显示回答、精选到 FAQ、
  显示、隐藏（reject）、恢复、删除。
- 「删除」是软删除：留言标成已删除，公开页与精选不再显示，但仍留在 `state.json` 里，可以恢复。
- 已删除的留言另有一个「彻底删除」（purge）：记录本身从 `state.json` 移除，正文、联系方式、
  本地标识与它占用的上传图片一并抹掉，不可恢复。只有状态为已删除的卡片才出现这个按钮，
  待审核/已显示的留言点不到；后端同样会挡（返回 `notice=purge_blocked`）。每次彻底删除会在
  服务日志里留一行 `purged message #<id> channel=<频道> images=<图片数>`。

## 路由

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/`、`/c/inf3` | 默认频道 无问西东 |
| GET | `/c/agentsvc` | 频道 玲珑 |
| POST | `/`、`/c/<slug>`、`/messages` | 提交留言（表单带 `csrf`、`board`、蜜罐 `website`） |
| POST | `/messages/<id>`、`/c/<slug>/messages/<id>` | 管理员动作：`save`/`approve`/`reject`/`restore`/`delete`/`purge` |
| POST | `/uploads.json` | 图片上传，返回 `{ok,id,url,mime,size}` |
| GET | `/uploads/<id>` | 图片读取，`cache-control: private` |
| GET | `/admin`、`/admin/login` | 后台与登录（支持 `status`、`q`、`board` 筛选） |
| POST | `/admin/login`、`/admin/logout` | 登录 / 退出 |
| GET | `/health` | `{ok,messages,boards:[{id,messages}]}` |
| GET | `/robots.txt` | 屏蔽 `/admin` |

## 环境变量

```bash
HOST=127.0.0.1
PORT=8091
DATA_DIR=/var/lib/messageboard-disco
ADMIN_USER=admin
ADMIN_PASSWORD=...
PUBLIC_TITLE=留言板
PUBLIC_TITLE_EN=Message Board
SESSION_NAME=mb_sid
LANG_COOKIE_NAME=mb_lang
SESSION_TTL_MS=604800000
DISPLAY_TIMEZONE=Asia/Shanghai
MAX_FORM_BODY_BYTES=65536
MAX_IMAGE_BYTES=5242880
MAX_IMAGE_BODY_BYTES=8388608
MAX_IMAGES_PER_MESSAGE=6
CHANNEL_AGENTSVC_NAME=玲珑
CHANNEL_AGENTSVC_NAME_EN=Linglong
CHANNEL_AGENTSVC_LOGO=💎
# 顶栏外链（不写就用内置的无问西东 / 玲珑AgentService 两条）
# BRAND_LINKS=无问西东 - 算力置换，昼夜相援|https://x.ei.ac.cn/;玲珑AgentService - 一处推理，处处执行|https://github.com/mz24cn/agents
# BRAND_LINKS_EN=Wuwenxidong - swap compute, day aids night|https://x.ei.ac.cn/;Linglong AgentService - infer once, run anywhere|https://github.com/mz24cn/agents
```

会话保存在进程内存中，重启后需要重新登录。

## 生产文件

当前线上仍沿用原路径与单元名，代码来源改为本目录：

| 路径 | 说明 |
|---|---|
| `/srv/messageboard-disco/server.mjs` | 部署用代码（从本目录复制） |
| `/srv/messageboard-disco/backup.sh` | 备份脚本 |
| `/etc/messageboard-disco/env` | 环境变量，权限 `640 root:messageboard` |
| `/var/lib/messageboard-disco/state.json` | JSON 数据，schema 4，权限 `640 messageboard:messageboard` |
| `/var/lib/messageboard-disco/uploads/` | 粘贴图片及元数据 |
| `/etc/systemd/system/messageboard-disco.service` | systemd 服务 |
| `/etc/nginx/conf.d/b_ei_messageboard.conf` | `b.ei.ac.cn` 反代到 `127.0.0.1:8091` |
| `/root/messageboard-disco-admin.txt` | 管理员凭据，权限 `600` |

`disc.ei.ac.cn` 已改给 Discourse-RS（`127.0.0.1:8080`），留言板入口是 `https://b.ei.ac.cn/`。

`b.ei.ac.cn` 同样走 nginx 反代：80 直接 301 到 https，443（通配符证书、HSTS）
`proxy_pass http://127.0.0.1:8091`，带 `Host`、`X-Real-IP $remote_addr`、`X-Forwarded-For`、
`X-Forwarded-Proto`、`X-Forwarded-Host`、`X-Forwarded-Port`；`client_max_body_size 20m`，
`proxy_read/send_timeout 3600s`、关闭缓冲。所以服务只绑 `127.0.0.1`、不直接对外，
真实客户端 IP 从 `X-Real-IP` 读，访问日志在 `/var/log/nginx/b.ei.ac.cn.access.log`。

无问西东首页顶栏也挂着这条「留言板」。它的地址不是写死在前端，而是中心 `/api/status` 下发的
`message_board_url`（设置项 `MessageBoardUrl`）：

```bash
curl -X PUT https://x.ei.ac.cn/api/option/ -H "Authorization: <access_token>" -H "New-Api-User: <uid>" \
  -H 'Content-Type: application/json' -d '{"key":"MessageBoardUrl","value":"https://b.ei.ac.cn/"}'
```

置空即顶栏不显示这一条；填成中文词或相对地址会被中心挡下。详见 new-api
`docs/07-satnet-center-deploy.md` §33。

## 常用命令

```bash
node --check server.mjs            # 语法自检
systemctl restart messageboard-disco
journalctl -u messageboard-disco -n 100 --no-pager
curl http://127.0.0.1:8091/health
```

部署（沿用现有实例）：

```bash
install -m 640 /etc/messageboard-disco/env          # 需要时补齐 CHANNEL_* 变量
cp messageboard/server.mjs /srv/messageboard-disco/server.mjs
cp messageboard/backup.sh /srv/messageboard-disco/backup.sh
systemctl restart messageboard-disco
curl -s http://127.0.0.1:8091/health
```

## 备份

`/etc/cron.d/messageboard-disco-maintenance` 每天 03:17 运行 `backup.sh`，产出：

```text
/var/backups/messageboard-disco/messageboard-*.json.gz
/var/backups/messageboard-disco/uploads-*.tar.gz
```

保留最近 14 天。

## 设计边界

- 没有 npm 依赖、没有数据库；状态写入采用临时文件 + rename，单实例足够简单可靠。
- 表单使用会话 CSRF、蜜罐字段、IP 速率限制、本地标识/联系方式维度速率限制和字段长度限制。
- 图片上传使用 CSRF、同源校验、内容类型 sniffing、大小限制、随机 ID、`private` 缓存和未使用附件清理。
- 界面 JS/CSS 全部内联，不引入外部静态资源；语言与主题状态只在浏览器本地保存。
- 当前是测试实例，若升级为长期正式服务，建议增加数据库、验证码、备份巡检和操作审计。
