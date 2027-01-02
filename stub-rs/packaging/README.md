# SatNet 本地供给桩（stubd）：安装与使用

一份包对应一个平台。安装顺序建议：先跑 `--self-check` 确认引擎接得上，再启动常驻服务。

## 它是什么

stubd 是**你机器上的常驻进程**，做三件事（供货方向）：

1. 用本地协议问你的推理引擎有哪些模型（Ollama `/api/tags`，或 OpenAI 兼容 `/v1/models`）；
2. 通过 **一条出站的 WebSocket 隧道**（STun v0）把模型目录报到中心；
3. 中心把用户请求经同一条隧道转回你这台机器，由本地引擎生成，结果原路返回中心结算。

另外两个方向是**可选**的，都默认不改变上面这三条的行为：

- **本机直连入口**：`127.0.0.1:19191` 上一个 OpenAI 兼容口。配了消费中继时先让卫星按模型
  选路（选中的渠道标签原样带回，桩按标签交给对应引擎），排不出算力才回退本机主渠道；
  没配中继则只跑本机引擎、不产生结算。不配证书 = 明文只绑环回；配了证书 = HTTPS；绑非环回必须有令牌。
  详见 `packaging/LOCAL-DIRECT-API.md`。
- **消费中继**：这台机器也要**买**算力时，桩替本机应用去卫星的 `/v1/*` 下单，出示的是
  **中心发的 apikey**（`SATNET_API_KEY`），不是 `link_secret`。默认 `relay = off`。
  详见 `packaging/CONSUMER-RELAY.md`。

不开公网入站端口，不需要公网 IP（本机入口只绑环回；中继是出站）。中心侧的渠道与结算记录**按 `link_secret` 认机器、按 `account` 认归属**：
配置里的 `account` 是供应者账号名（中心用户名），收益进它；`link_secret` 是这台
机器的凭据；编号（`node_id`）由中心生成，桩自己不保存身份。**换掉 `link_secret`
= 换一台节点**，历史结算不会跟过来。重装系统前请备份配置文件（里面存着 link_secret）。

## 包从哪来（五个平台一个来源）

五个包都由 GitHub Actions 出，放在同一个 release 里：`linux-x86_64`、`linux-arm64`、
`windows-x86_64`、`macos-arm64`、`macos-x86_64`，外加一份 `stubd-<ver>-SHA256SUMS.txt`。
下载名里的架构就是包本身的架构（`x86_64` / `arm64`，不写 `amd64`）。

```sh
sha256sum -c stubd-0.1.0-SHA256SUMS.txt --ignore-missing   # 下载回来先验，别只看文件名
```

中心首页那份清单（`/satnet-stub-manifest.json`）默认由这个 release 生成，所以下载链接、
体积、SHA-256 与 release 里的字节一致，不会出现「中心说自己有 mac 包」这种假事实：

```sh
# 先有 release（打 tag 触发 CI），再生成清单，最后编译前端：
./packaging/publish-manifest-from-github.sh                 # STUB_GH_REPO / STUB_GH_TAG 可覆盖
# 它对每个 URL 做真实可达性检查、从 SHA256SUMS.txt 取哈希；拿不到就失败退出，
# 绝不写一份点了才 404 的清单。
```

清单里除了包名/sha/字节数，还带一段 **`install`**：每个平台一段首页要显示的安装命令
（`short` + `title` + `lines`，行里用 `{{base}}` / `{{center}}` / `{{version}}` 占位符）。它由
`packaging/install-block.py` 从**同一份清单**算出来，`publish-manifest.sh`、
`publish-manifest-from-github.sh`、`mirror-manifest-to-center.sh` 都会调 —— 所以改首页文案是改这个
生成器 + 换那份 JSON，**不用重出中心镜像**；手改 JSON 会被下一次发布覆盖，别那么干。对照测试：
`./packaging/tests/install-block.sh`（把生成物喂给前端解析器，还把 `home_install_commands.js
--from-manifest` 取到的命令逐行对上，两边必须是同一份文案）。

**只有「换成一种老镜像不认识的包格式」那一次仍要先出镜像再换清单**（0.1.31 就是这种：
`.tar.gz`/`.zip` → 自解压 `.sh`/`.ps1`）。那次实际踩了：中心镜像（satnet-63）里没有读 `install` 的
代码，只会按版本号自己拼 `<ver>-<平台>.tar.gz`，而清单已经指向 `-install.sh`，于是线上首页给出
`curl -LO .../stubd-0.1.31-linux-x86_64.tar.gz` —— 那个名字不再发布，点了 404。判断某个镜像认不认识
清单里的说明：`grep -aoc -- '{{base}}' <中心二进制>`（那条占位符是解析器里的字面量，编译后就嵌在那儿）。
规则与那次的回滚记录在中心 `docs/07-satnet-center-deploy.md` §1.2 / §40。

从这台机器直连 `github.com` 拉 release 资产会在 15s 左右超时（API 元数据倒是通）。两种走法：

```sh
https_proxy=http://172.28.99.99:9999 ./packaging/publish-manifest-from-github.sh
# 或者先把 release 资产落到本地目录，再用离线入口跑同一个脚本（哈希照旧逐条重算）：
STUB_GH_OFFLINE_DIR=/tmp/ghrel ./packaging/publish-manifest-from-github.sh
```

### 发布这一步的四个卡点（0.1.1 这天全踩了一遍）

1. **push 到 main 只出 artifact，不出 release**。要 release 必须打 tag：
   `git tag v0.1.1 && git push origin v0.1.1`。本地 `build.sh` 出的 `dist/` 不是发布物，
   只是给中心做镜像的一批字节。
2. **release job `needs: [linux, macos]`：macos 一红（或排队到被 cancelled），五个包一个都发不出来**。
   0.1.1、0.1.2 都是这样：linux 绿了，macos 在 mac runner 队列里排十几分钟后被 GitHub 直接
   `cancelled`，release 于是 skipped（needs 里有个被 cancel，下游就是 skipped，不是红）。
   处理办法就一条：**删 tag 重推**（`git push origin :refs/tags/vX && git push origin vX`）——
   0.1.2 重推后 macos 6 分钟就跑完、release success。排队拥塞是时段问题，不是配置问题。
   看状态时注意 `commits/<sha>/check-runs` 会把 push-to-main 那次 run 和 tag 那次 run 混在一起：
   按 run 号分开看，别把 branch run 的 skipped release 当成 tag run 的。
   所以「中心里没有 mac 包」通常不是出不了包，而是那一版压根没发布成功。
3. **改清单前先 `verify.sh`**。`mirror-manifest-to-center.sh` 已把它当前置门禁（体检对象按
   **清单自己声明的版本**找 `dist/<ver>`，加镜像目录本身），不过就拒绝改下载链；例外要显式
   `STUB_SKIP_VERIFY=1`。0.1.1 那天我跳过了它直接改清单，同一批包在 CI 上红了两次；
   0.1.2 反过来被它挡了一次——脚本按 `dist/VERSION` 去体检上次本地构建的 0.1.1，
   那份不会发出去的旧字节在新闸门下如实报错，把正常的下载链翻转挡在门外。现在按清单版本找。
4. **包是 `go:embed` 进中心二进制的**（`new-api/web/public/satnet-stub-dist/`，由
   `router/web-router.go` 挂在 `/satnet-stub-dist/`）。但 embed 的是 **`web/dist`**：包是 Vite
   从 `web/public/` 抄进去的。所以换包 = `cd web && npm run build` → `go build` → 重出镜像，
   少第一步就会出现「清单是新版、二进制里嵌的还是旧包」（0.1.2 踩过：新二进制里 0.1.2 出现 0 次、
   0.1.1 还有 22 处）。自检：`grep -c 'stubd-<新ver>-macos-arm64' 二进制` 非 0、旧版本号 0 次。
   往运行中的容器 `docker cp` 一重启就没了。
5. **线上换版不必重编中心：`STUB_LIVE_DIR`**。中心把 `/satnet-stub-manifest.json` 与
   `/satnet-stub-dist/<包>` 两条路径优先指向 `$SATNET_STUB_DIR`（其余仍走内嵌那份，白名单只有
   这两条 —— 同一个数据目录里还有 SQLite 库和会话密钥）。于是发版只剩「换文件」：

   ```bash
   STUB_LIVE_DIR=/tmp/satnet-stub-live ./packaging/mirror-manifest-to-center.sh
   # 上传分两步，顺序仍是「先包后清单」—— rsync -a 整目录不保证清单最后落：
   #   tar -C $LIVE -cz dist VERSION | ssh 中心 'tar -xz -C <SATNET_STUB_DIR 的宿主路径>'
   #   cat $LIVE/satnet-stub-manifest.json | ssh 中心 'cat > …/.manifest.tmp && mv 到位'
   ```

   （中心机只用域名 `x.ei.ac.cn` 指代，ssh 别名 `satnet-prod-x`；换版目录在宿主
   `/opt/new-api/data/satnet-stub`。那台机的 sshd 对新连接限速：别用 rsync、别并发开会话，
   见 `new-api/docs/07` §2.1。历史文档/旧 ssh 别名里那个 `172.x` 内网地址属于**已停用旧机**，
   别再往配置、命令或证书 SAN 里抄。）

6. **`dist/` 只留最近两版**：`prune-dist.sh`（`mirror-manifest-to-center.sh` 收尾自动调一次）。
   只删 `stubd-<版本>-*` 这种带版本号的包名，清单正在用的那一版脚本自己保住，
   `STUB_PRUNE_KEEP=0` 是预演只打印。代价也写清楚：**回滚窗口只剩一版** —— 更早那些
   `.prev-` / `.bak-` 清单换回去就是 404，指向已删包的备份该一起删。中心那条从 0.1.3 攒到
   22 版 287M、根分区 90%；2026-12-31 清成两版剩 36M。

   首页上本来就没有版本号（它读清单），所以不必把 URL 写成 `latest`：清单就是那个 latest 指针，
   包名仍带版本、sha256 仍跟包绑定，旧版本的包留在目录里旧链接也照用。脚本按「先包后清单」写，
   缺包时整次拒绝（`tests/live-dir.sh`）。清单响应带 `Cache-Control: no-store` 且不进压缩字节
   缓存，否则要等中心那条 `max-age=604800` 才被浏览器看见。详见 `new-api/docs/07` §1.2。

7. **verify.sh 除了查包，还扫仓库里每一份 .sh**（新增的测试脚本也算在内）。0.1.35 第一次
   发不出去就红在这条：`in-place.sh` / `in-place-live.sh` 里 `$PID0）` 这种裸变量紧跟全角
   括号，bash 3.2 会把 `）` 吞进变量名，那行变成「找不到命令」。本地 bash 5 全绿、所有套件
   全绿，只有 macOS 那个解释器炸 —— 所以这道「包体外」的门禁不是洁癖。发之前先跑：
   `bash packaging/bash32-lint.sh $(git ls-files '*.sh')`。
8. **mac runner 的 rustc 比开发机旧**：别用只有新 std 才有的 API。这是 0.1.35 那一次红的
   第二条：`std::os::unix::process::parent_pid()` 本机 1.100 编得过，mac runner 上
   E0425（not found in `std::os::unix::process`）。要问父进程就换 `ps -o ppid= -p <自己>`，
   BSD ps 与 GNU ps 都认，一次 fork 换掉「绑某个编译器版本」。

失败时怎么看日志：Actions 的 runs/jobs/artifacts 三个 REST 接口对匿名请求一律 404（公开仓库
也一样），开发机上通常只有 SSH key。所以除了 `gh issue` 那条通道，`ci-diag.sh` 会把日志按 job
推到 `ci-diagnostics-<job>` 分支，`git fetch origin 'refs/heads/ci-diagnostics-*:refs/remotes/origin/*'`
就能读；再不行就用匿名可读的 `commits/<sha>/check-runs` 与 `/annotations`，至少拿到退出码和行号，
然后照着在干净 clone 里把 CI 的步骤顺序复跑一遍 —— 0.1.1 那次就是这么定位到 verify.sh 的。

2027-01-02 起这条通道补硬了：「失败时开 issue」那步原本排在出包**之后、自检之前**，红在
verify.sh 时它已经 skipped，issue 里连一行 FAIL 都没有；现在它挪到 linux / macos 两个 job 的
末尾，并把 `build.log` + `verify.log` 一起带出去（macos 那条还会把 mac 安装器重新 `--unpack`
一遍）。顺带破了一桩旧悬案：macos job 上一版红在「看包」那步、退 127 却毫无原因，其实是
build.sh 把编译失败的平台列进「跳过」后仍退 0，dist 里没有 mac 包，那一步的 glob 展开成空 →
`bash` 找不到一个叫 `stubd-*-macos-*-install.sh` 的命令。（旁证：那一次 release 只有 linux 与
windows 三个包、一个 mac 包都没有。）

清单里还带一份**出厂默认中心地址**（`default_center_url = wss://x.ei.ac.cn/satnet/tunnel`），
首页的安装命令就是用它拼的；**清单缺失时首页也回落到同一个地址**，不会给出
`<wss://your-center/satnet/tunnel>` 这种贴上去必然失败的占位符（自建中心仍自己传
`--center`）。中心跑起来后有一条只读校验：`bash packaging/tests/manifest-serve.sh`
（`STUB_SITE_URL` 默认 `http://127.0.0.1:3002`）——清单 200 + 有效 JSON + 五个平台、
清单里每个包的 URL 与 `/satnet-stub-dist/` 镜像都拿到 2xx、页面上的命令带的是出厂中心地址。

中心二进制自己带包（`STUB_PUBLISH_DIST=1 ./packaging/publish-manifest.sh`）保留为**镜像**
用途：GitHub 到不了的网络里可以走 `/satnet-stub-dist/...`。镜像最好直接拷 release 的包
（五个平台都在，字节与 release 一致，拷完 `sha256sum -c` 一下）；中心自己出包只覆盖这台
机器编得动的平台（Linux/Windows），别把它当全量。

## Linux

只有一种包：`stubd-<ver>-linux-<arch>-install.sh`（**自解压**：外壳是一段带 SHA-256 +
字节数校验的 POSIX sh，载荷仍是 musl 全静态的 tar.gz）。**0.1.31 起对外只发这一个文件**，
不再发裸 tar.gz —— 老用户脚本里的 `tar xzf` 到此为止。CentOS/RHEL/Alma/Rocky、
Ubuntu/Debian、Alpine 用的都是它 —— 二进制里不带 libc，所以没有 glibc 版本可对，
也就不需要 deb/rpm 两种包格式去维护。install.sh 负责建服务用户、设配置权限、
装 systemd 单元，并默认 `systemctl enable` + 启动。

身份先过闸再动服务：`account` 与 `link_secret` 没凑齐（配置里已有也算凑齐）就在
**写任何文件、建服务用户、注册 / enable / 启动服务之前**报错退出，中英各说一遍并附上中心网址，
不会替你填一个默认账号。`link_secret` 缺了、或整串正好是示例里那句占位原文，就用 `/dev/urandom`
生成一个 64 位十六进制写进配置（不打印明文，权限最小化、原子写），已有合法值原样保留。
占位只按整串精确匹配 —— 你自己填的 secret 里出现 `replace` 不算占位；显式传进来但太短
（<16 字符）或带引号/控制字符的值直接报错退出，不会悄悄换掉这台机器在中心的身份。

读已有配置**不挑引号**：旧包的 `key = "v"`、新包的 `key = 'v'`、前面带空格或 Tab、行尾带注释
都读得出来；读到有效值就原样复用，读到**重复 key、没有引号、引号没闭合、引号后还有杂串**
这类可疑状态就报错退出、**一个文件都不动**——绝不会把「读不出来」当成「没有」再随机生成
一个身份。首页给出的命令按同一条规则挑要传的参数。归属只由 `--setup-key`（中心「API 密钥」页里那条
`sk-…`）决定：`--account` 已废弃，带上来只会提示「已废弃并被忽略」，改不了归属。要把一台已
登记过的机器挪到别的账号，先在中心删掉那个节点，再用新账号的密钥**加一把新的 link_secret**重跑安装（删节点不换身份：同一枚 link_secret 接回来还是原账号那份档案，会被直接拒）。

**`--setup-key` 是一次性的，不进配置文件**（0.1.36 起）。安装器现场拿它打一次
`/satnet/enroll`（凭据走环境变量交给 `stubd --enroll`，不落进命令行，也不落进 `config.toml`），
脚本退出这枚 key 就没了 —— 这台机器往后的身份只有 `link_secret`。为什么改：0.1.35 及以前把
这一行写进配置、指望桩登记成功后自己删，而登记没成（key 打错 / 中心不可达 / 档案被拒）它就一直
在盘上，那是一枚能花钱的 API key；更糟的是系统级安装下配置属 root、桩以 `stubd` 身份跑，那一行
根本删不动，「用后即焚」在最常见的那种安装里从来没发生过。桩仍然读得懂老配置里遗留的那一行：
已登记就直接把它烧掉（不再打中心），没登记就登记完再烧；安装器重跑一次也顺手清掉（只删节点级
那一条，`[[channels]]` 里的同名键属于引擎，不碰）。想让命令行上也不留痕：
`SATNET_SETUP_KEY='<sk-…>' ./install.sh`（安装器接住后立刻从自己环境里抹掉，免得那枚 key
常驻在桩的 `/proc/<pid>/environ` 里）。

```sh
sha256sum -c SHA256SUMS.txt --ignore-missing     # 不查也行：自解压外壳自己会校验载荷字节与 SHA
bash ./stubd-<ver>-linux-x86_64-install.sh --setup-key <中心「API 密钥」页里的 sk-…>   # arm64 换 arch
# 就这一句：外壳验完载荷自己展开，再跑里面的 install.sh。不带参数只打印用法、不装东西
#   （漏了 --setup-key 绝不会悄悄造一个新身份）；只想验包：--verify-only；想看里面：--unpack <目录>
# 形态不用选：能装常驻服务就装（systemd / launchd，开机自启），装不了就退成后台
#   进程，最后打印「本次形态：…」说清选了哪种。要钉死：--system / --run / --no-start
# --center 可省：默认连包里烘好的中心（wss://x.ei.ac.cn/satnet/tunnel）；
#   自建中心再加 --center wss://你的中心/satnet/tunnel
# --secret 省略即可：安装器用密码学随机源生成一个 64 位十六进制写进配置，不打印明文；
#   已有合法值不会被换掉（换 secret = 换一台节点：旧渠道、历史结算、健康记录不再关联，不是删掉）
# install.sh 已经做了：/usr/local/bin/stubd、专用用户 stubd、
#   /etc/stubd/config.toml（root:stubd 0640）、systemd 单元、enable + 启动
# 引擎不在默认地址、或自己开了鉴权：再补 --engine-base 与 --api-key
#   --engine-base http://127.0.0.1:8080 --api-key '<引擎密钥>'
#   （密钥也可 export STUB_API_KEY 或写进配置里的 api_key，优先级 CLI > 环境变量 > 文件；
#    值只落进 config，不进服务命令行 / 日志，--print-paths 只打 set(N 字符)）
journalctl -u satnet-stubd -f          # 看到 registered 即接入
bash ./stubd-<ver>-linux-x86_64-install.sh --uninstall   # 停服/停后台进程 + 删二进制，保留配置与账本
```

- 形态（0.1.21 起默认自动挑，末尾那行「本次形态：…」会告诉你挑了哪种）：

  | 怎么跑 | 结果 |
  |---|---|
  | 不带形态参数 | root + 跑着的 systemd / macOS 上有 launchd 清单 → 常驻服务；否则退成后台进程；普通用户 → 只落文件并打印启动命令 |
  | 身份跟着形态走 | 以前按用户级装过（`link_secret` 在 `~/.config/stubd/config.toml`），这次装成系统级服务：那条 secret 被**接进** `/etc/stubd/config.toml`，不在新位置现生成第二条（中心认的是 link_secret 本身，不是文件位置）。读不出来的（重复 key / 引号没闭合）停手退出，不猜不搬 |
  | `--system` | 必须常驻服务：装不成非 0 退出（CI、镜像构建要的是这个——别出现「装成功了但没进程」）；与 `--run` 同时给 = 服务优先、服务起不来退成进程（0.1.19 在容器里的老写法） |
  | `--run` | 必须后台进程：不碰 systemd/launchd，日志与 pid 写在状态目录（用户级 `~/.local/share/stubd/`，root 是 `/var/lib/stubd/`），`--uninstall` 会顺手停掉它。它**不是**开机自启 |
  | `--no-start` | 只落文件：不 enable、不起服务、也不起进程（自己拼镜像、或让容器把桩当 PID 1） |

  「有 systemd」判断的是 **systemd 真在跑**（`/run/systemd/system` 在），不是机器上有没有
  `systemctl` 这个二进制：很多容器里有 `systemctl` 但没有跑着的 init，光看命令会认错的。
  容器里想开机自启，别用 `--run`，把桩写进容器 CMD：`CMD ["stubd", "--config", "/etc/stubd/config.toml"]`。
  退成后台进程时那句提示必须**说中卡住的那一条**（「不是 root」还是「这台没有跑着的 systemd」）：
  两条出路不同，前者 `sudo` 重跑就把现在这条 `link_secret` 接过去（不现生第二条身份），后者得先
  启用 systemd 或改成容器 CMD。合成一句「没有 systemd 或不是 root」在一台有 systemd 的机器上读着
  像骗人——gpu-dev 上就是这么被问的（那边 PID 1 就是 systemd，缺的只是 sudo）。
- 只给当前用户装、又不想起进程：`./install.sh --no-start --setup-key <sk-…>` →（`--no-start`
  只是不起进程；登记照打一次中心 —— 不然下次启动还得再要一遍那枚凭据）→
  `~/.local/bin/stubd` + `~/.config/stubd/config.toml`（0600）。root + 有 systemd 的机器上
  不带参数会装成系统级服务，想留在用户级就显式加 `--run` 或 `--no-start`。
- `install.sh` 里的 awk 一律用**正则字面量**，别用双引号字符串拼带反斜杠的动态正则：脚本叫的是
  `awk`，而这个 `awk` 是谁看发行版（Ubuntu 默认 mawk、装了 gawk 的机器是 gawk、Alpine/容器是
  busybox awk），三派对字符串里 `"\["` 这种未定义转义不一样——gawk 警告后当 `[`，动态正则里剩一个
  没闭合的字符类，**直接 fatal**，busybox 报 bad regex，mawk 也死。0.1.31（1e672f8 起 install.sh
  随自解压包对外发）就这么在改配置那步中断，报的还是「读 config.toml 失败（权限 / 磁盘）」，
  看着像权限问题。要插值变量才不得不动态拼时，反斜杠写成 `"\\["`。守卫：
  `packaging/tests/awk-flavour.sh`（每种 awk 各跑一遍真安装 + 静态扫写法）。
- musl 的已知差异：不读 `nsswitch.conf`（`myhostname`/mdns 不生效）、`resolv.conf`
  只取前 3 个 ns。对只出站连中心的桩没有实质影响；IPv6 坏的网络里最多首次连接慢几秒。
- 别改链接方式：glibc 静态链接会让 `getaddrinfo` 加载不了 NSS 模块，DNS 会以更隐蔽的
  方式坏掉；`verify.sh` 会把「产物带 PT_INTERP」直接判失败。

## Windows

在**管理员**终端里（开始菜单右键 → 「终端(管理员)」/「命令提示符(管理员)」）：

```powershell
# 下载（PowerShell 里别用 curl：PS 5.1 的 curl 是 Invoke-WebRequest 的别名，不认 -LO；
# $ProgressPreference 那半句不是讲究，PS 5.1 的进度条能把几 MB 拖成几分钟）
$ProgressPreference = 'SilentlyContinue'
Invoke-WebRequest -Uri https://x.ei.ac.cn/satnet-stub-dist/stubd-<ver>-windows-x86_64-install.ps1 -OutFile stubd-<ver>-windows-x86_64-install.ps1

# 0.1.31 起不再发 zip：这一个 .ps1 就是自解压安装器（外层验字节 + SHA-256，展开后跑里面的
# install-service.ps1）。执行入口还是那句 wrapper —— 双击 .ps1 会被记事本打开（见下面要点）
powershell -NoProfile -ExecutionPolicy Bypass -File .\stubd-<ver>-windows-x86_64-install.ps1 --setup-key <中心「API 密钥」页里的 sk-…>
# 不带参数只打印用法；-VerifyOnly 只验载荷；-Unpack <目录> 展开看里面；升级加 -Update
# 想要名字/设备信息：--name win-4060-01 --device "RTX 4060 8GB"
schtasks /query /tn satnet-stubd /v /fo LIST
```

PowerShell 里同理（`.\install-service.cmd ...`）。要点：

- **别双击 `.ps1`，也别在 PowerShell 里直接 `.\stubd-<ver>-windows-x86_64-install.ps1`。** 双击也好、
  直接敲也好，走的是 `.ps1` 的文件关联，而很多机器上它的默认「打开」动作是**记事本**（双击弹记事本
  也是这条）—— 于是安装器被当作文本打开：屏幕零输出、没报错、什么都没写、中心看不到节点，
  看起来跟「静默装好了」一模一样（0.1.7 用户实测）。所以外层这个自解压 `.ps1` 也要用这句 wrapper 跑：
  `powershell -NoProfile -ExecutionPolicy Bypass -File .\stubd-<ver>-windows-x86_64-install.ps1 ...`
  展开目录里的 `install-service.cmd` 写死了同一条 wrapper，习惯先解压再装的照旧用它。
- **要管理员。** 注册/删除开机计划任务需要提权，没提权时脚本会先打 `[err] 需要管理员权限…`
  再退 1，什么都不动（`.cmd` 自己也会先按完整性级别 SID 拦一道，免得你在普通终端里看到
  半截效果）。
- 装到 `%ProgramData%\satnet\`（可执行 + `config.toml` + `state` + `logs`），**不是**解压目录：
  解压目录只是脚本读 `bin\stubd.exe` 和 `etc\stubd\config.example.toml` 的地方，装完可删；
  备份要备份 `%ProgramData%\satnet`，那里面的 `config.toml` 含 `link_secret`（这台节点的身份）。
  **0.1.8 起 zip 里不再带目录**：Windows 资源管理器「全部提取」会按 zip 名先建一层，包里再带一层
  就成了 `stubd-0.1.7-windows-x86_64\stubd-0.1.7-windows-x86_64`（用户实测「安装路径也不对」）。
  0.1.7 及更早的包确实是套一层的，用它们要先 `cd` 进那一层。tar.gz 那侧仍带根目录 ——
  `tar xzf` 默认在当前目录铺开 bin/etc/share，没根目录会把解压目录弄脏。
- `-Name` / `-Device` 在**中心建档那一刻**被取走；不给名字就留空，**新中心按 `node_id` 显示**这台
  （升级前的中心会写一个「账号 · 设备」—— 实测三台机器全叫 `mike` 就是这么来的，那种旧名字中心
  不改写）；建完档再改配置不会刷新旧名字。已经接入过的机器想换个好认的名字：补一次 `-Name` 重跑
  安装器就行 —— 中心只给「还没有名字」的档案补名，不用重装、不换 `link_secret`、供应选择也不丢。
  引擎走 OpenAI 兼容地址时桩报不出显存，`-Device` 是中心唯一能看到硬件的一行。
- `-Secret` 省略就现场生成一个写进配置（不打印明文），已有合法值不会被换掉；
  `-Center` 也可省（默认连包烘好的中心），自建中心再传 `-Center wss://你的中心/satnet/tunnel`；
  `-EngineBase http://127.0.0.1:11434 -ApiKey '<引擎密钥>'`：引擎不在默认地址 / 开了鉴权才要。
- 首次先验一下引擎连得通（可选，推荐）：

```powershell
Unblock-File .\bin\stubd.exe
.\bin\stubd.exe --self-check --config .\etc\stubd\config.example.toml
```

- 随包生成的 `run-stubd.cmd`（装在 `%ProgramData%\satnet` 里）才是计划任务真正执行的入口：
  它设 `STUB_CONFIG_DIR` / `STUB_STATE_DIR` 把身份目录钉在 `%ProgramData%\satnet\state`，
  并把 stdout/stderr 追加到 `%ProgramData%\satnet\logs\stubd.log`。计划任务既不能设环境变量
  也不留日志，这两件事不做，Windows 节点出问题时无从下手。
- 钉死身份目录还有一层意义：以后把计划任务的运行账号从当前用户改成 `SYSTEM`，
  配置（含 `link_secret`）与本地留底账本不会跟着账号搬走（搬走 = 中心侧变成另一台节点，
  通道与结算历史断链）。
- 卸载：`uninstall-service.cmd`（保留配置，里面的 `link_secret` 就是这台机器的身份；
  `-Purge` 才删）。

## macOS

包名同样是架构本身：`stubd-<ver>-macos-arm64-install.sh`、`stubd-<ver>-macos-x86_64-install.sh`。
这两个包只能在 macOS 上产出（Apple 的 ld 与 SDK），所以由 GitHub Actions 的 `macos-latest`
runner 出；Linux 机器上交叉链 Mach-O 缺的是 Apple SDK 的链接桩（`libSystem.tbd` 之类），
不是源码问题 —— 源码 `cargo check --target aarch64-apple-darwin` 早就过。

```sh
# 跟 Linux 一模一样的一句：下载自解压 .sh，直接跑（Intel 换 x86_64）
curl -LO https://x.ei.ac.cn/satnet-stub-dist/stubd-<ver>-macos-arm64-install.sh
bash ./stubd-<ver>-macos-arm64-install.sh --setup-key <中心「API 密钥」页里的 sk-…>
# --center 可省（默认 wss://x.ei.ac.cn/satnet/tunnel），自建中心才传
# 引擎地址与密钥同 Linux：--engine-base http://127.0.0.1:8080 --api-key '<引擎密钥>'
# 同一个 install.sh：认出 Darwin 后走 launchd，装 /Library/LaunchDaemons/com.satnet.stubd.plist
sudo launchctl print system/com.satnet.stubd        # 看是否已加载
log stream --predicate 'process == "stubd"'          # 或看 /var/log/satnet-stubd.log
sudo bash ./stubd-<ver>-macos-arm64-install.sh --uninstall   # 停 + 删 plist/二进制，保留配置
```

签名这一层要说清楚，否则装不上时找不到原因：

- CI 出的是 **ad-hoc 签名**（arm64 由 Apple 的 ld 自动签，x86_64 由 build.sh 补 `codesign --sign -`）。
  签名这一层只解决一件事：这台机器允不允许执行——arm64 macOS 连完全没签名的二进制都不给跑，
  ad-hoc 就够。`verify.sh` 每次发布都实测 Mach-O 里有没有 `LC_CODE_SIGNATURE`
  （Linux 上重新打包这类操作能把签名洗掉，光看 CI 日志不算数）。
- **不做 Developer ID 签名、不做 notarize**：这是定下的取舍，不是漏做，也别在文档里说成已公证。
  代价只有一条：Gatekeeper 只认「下载这个文件的那个程序」打上的 `com.apple.quarantine` 隔离位——
  浏览器下载才打，`curl` / `wget` / `scp` 不打；Finder 双击解压还会把它传染给解出来的文件。
  所以上面那三步用 `curl` 走，Gatekeeper 全程不参与：没有弹窗，没有「无法验证开发者」。
- 浏览器下载来的包也照样能装：install.sh 在最开头（**执行包里的二进制之前**）就把整棵解包目录的
  隔离位清掉，并打印一行说明。0.1.1 不是这个顺序——它清在两处、但都排在 `--print-paths` 自检之后，
  于是第一个撞上 Gatekeeper 的是自检那一步，脚本报的是「`$BIN` 读不通这份配置」，
  用户照着去查 config 永远查不出东西。0.1.2 起顺序反过来了，`verify.sh` 与
  `install-identity.sh` 都盯着这个顺序（看行号，不看「清了几处」）。
  要手动清：`xattr -dr com.apple.quarantine stubd-<ver>-macos-arm64`。
- 仍想确认签名：`codesign -dv bin/stubd`（会写 `Signature=...`，`Authority` 为空是正常的，
  ad-hoc 本来没有发行者）。
- launchd 下环境变量与登录 shell 不同，plist 里已显式设 `HOME` 与 `STUB_STATE_DIR=/var/lib/stubd`；
  不显式设，重启后配置与本地账本会落到工作目录，中心会把它当成另一台节点。

## 配置

优先级：命令行 > 环境变量（`SATNET_CENTER_URL` / `STUB_*`）> 配置文件 > 默认值。

`api_key` 是**引擎自己的密钥**（`llama-server --api-key` / vLLM `--api-key`），三种给法同走上面这条链：
`--api-key <k>`、`STUB_API_KEY`、配置里的 `api_key`。桩只把它加在「桩 → 引擎」这一跳的
`Authorization: Bearer <k>` 上：中心到桩用的是 `link_secret`，中心也不会把消费端的 `Authorization`
透传进隧道，所以这个密钥只能在桩这一侧给，不能指望从隧道里带进来。粘贴错的常见方向要拦：把整行认证头
粘成 `Bearer sk-xxx` 会被剥掉前缀并提示一句；含空格 / 换行 / 控制字符 / 非 ASCII（中文、全角）的值直接
拒收——这个值会被放进 HTTP 头，宁可报错也不写坏 toml。日志、`--print-paths`、安装器输出都只打
`set(N 字符)`，不打明文；`--api-key` 传错值的报错也只说长度、不说值。
配置位置（别凭印象找，跑 `stubd --print-paths` 它把真正生效的那条连来源打出来）：不指路径时看
`$STUB_CONFIG_DIR`（没设看 `$XDG_CONFIG_HOME`，再退 `~/.config`）下的 `stubd/config.toml`，同目录
再试 `config.json`；Windows 再试 `%USERPROFILE%\.satnet\config.json`。装成服务时路径是钉死的：
systemd 单元与 macOS LaunchDaemon 用 `/etc/stubd/config.toml`（`root:stubd 0640`：服务用户读得到、
别人读不到），Windows 计划任务用 `%ProgramData%\satnet\config.toml`。
所有可用键见随包 `etc/stubd/config.example.toml`。两个可选方向各有一篇专文：
`packaging/LOCAL-DIRECT-API.md`（本机入口三态与证书轮换）、`packaging/CONSUMER-RELAY.md`
（中继的开关、卫星回 401 时那四件前置事、什么情况下才退回本机引擎）。

身份目录可以被显式钉死，优先级高于平台约定：

```sh
STUB_CONFIG_DIR=/etc/stubd          # 找 config.toml / config.json 的目录
STUB_STATE_DIR=/var/lib/stubd       # 本地留底账本写在这里（身份不在桩侧，配置里的 link_secret 才是）
```

做服务的机器（systemd / 计划任务 / launchd）建议总是设 `STUB_STATE_DIR`：
配置（`link_secret`）一旦跟着运行账号或工作目录搬家、读不到了，中心就把你当成
另一台节点，通道、频控、历史结算都不会跟过来。`stubd --print-paths` 会打印实际读到的
配置、状态目录、`account` 及其来源，以及目录是第几级兜底来的。

不认识的键会被点名警告（拼错的键过去会静默失效，白查半天）。

改完配置要重启进程才生效。

## 装完怎么确认接上了

```sh
stubd --print-paths --config <配置>     # 版本、构建目标、读到的配置、状态目录、account/node_id
stubd --self-check  --config <配置>     # 引擎可达 + 将广播哪些模型
stubd --self-check --engine-base http://127.0.0.1:8080 --api-key '<引擎密钥>'   # 引擎开了鉴权时
# 启动后日志里看到:  [stubd] registered models=[...]  即已接入
# 中心：系统设置 → 运维 → 供给结算（Satnet） → 节点，该行应 online
```

排障顺序建议：`--print-paths`（路径/身份对不对）→ `--self-check`（引擎接不接得上）
→ 隧道握手（令牌、wss 证书、中心地址）→ 模型是否被 `model_deny` 收窄掉。

## 升级

```sh
# 0.1.31 起：升级就是同一句加 --update（覆盖二进制；配置与状态目录不动，令牌有效则自动 restart）
bash ./stubd-<新ver>-linux-x86_64-install.sh --update
#   --update 要求本机已有 link_secret（没有就报错退出，不会把你变成另一台节点）；
#   升级不需要 --setup-key：档案早就在了。带着它也只多做一次登记（key 不落盘，见上面那节）；
#   包版本 == 已装版本就直接退出：不 stop 服务、不改配置、不 restart。跨版本才换二进制
# windows：powershell -ExecutionPolicy Bypass -File .\stubd-<新ver>-windows-x86_64-install.ps1 -Update
# 旧包（tar.gz 时代）：重跑里面的 install.sh 效果相同，只是没有版本比较这一步
# 或者只换二进制：sudo cp bin/stubd /usr/local/bin/stubd && sudo systemctl restart satnet-stubd
```

`stubd --version` 会打印构建目标与构建时间，能确认「装的到底是哪个包」。

## 回归测试（这台 Linux 上能跑的部分）

```sh
sh   packaging/tests/install-identity.sh    # 安装器的身份规则：缺 account、生成/保留 token、引号矩阵、权限、回滚
bash packaging/tests/home-install-flow.sh   # 首页那几行命令逐字跑：假包 + curl/tar/cd/install --system 全走一遍
sh   packaging/tests/awk-flavour.sh         # 装机脚本里那几段 awk：机器上每种 awk 各跑一遍真安装 + 静态扫写法
bash packaging/tests/install-block.sh       # 清单里的 install 块：生成物 + 喂给前端解析器跑一遍（19 条）
bash packaging/tests/prune-dist.sh          # dist 只留最新两个版本，清单在用的那版绝不删（11 条）
sh   packaging/tests/manifest-serve.sh      # 中心清单与镜像可达（要在跑起来的中心上）
bash packaging/verify.sh                    # 真发布物：五平台包、sha256、qemu 跑通 --version
```

`install-identity.sh` 的 `--system` 那一组**默认关着**：它要 root，而且会真写本机的
`/etc/stubd`、`/usr/local/bin/stubd`、`/var/lib/stubd`、systemd 单元并建 `stubd` 系统用户。
一次性容器 / CI runner 里开闸跑（`.github/workflows/stubd-release.yml` 已加这步）：

```sh
sudo env STUB_TEST_ALLOW_SYSTEM_WRITES=1 bash packaging/tests/install-identity.sh
```

开发机上直接跑就是 12 条 SKIP——那是有意的。2027-01-02 在这台跑着真桩的机器上没开闸时它是
照常执行的，结果测试造的假二进制进了 `/usr/local/bin/stubd`、系统用户被建起来，卸载用例还把
在跑的用户级桩连 pid 一起收走了（那份 pid 文件属于另一个形态，本不该被 `--system` 卸载读）。
两处都补了：脚本侧只停本次形态的进程，用例侧要显式开闸；退出时的 cleanup 现在按「跑之前有没有」
来收尾，数漏一个入口也不会留东西在机器上。


**这两个要在本机编 Rust，9p 挂载上跑不了**：`channels-config.sh` 和 `engines-config.sh` 第 45 行是
`cargo build --offline --quiet`，没有 `target/debug/stubd` 就现编。这台开发机的 stub-rs 在 9p 共享盘上，
`cargo build` 会在编 `ring` 时让 `ar` 直接 SIGSEGV —— 不是回归，是环境。要跑它们就换本地盘的检出，
或者看 CI（172.28.70.13:3000/zhanghua/satnet-rs）。别为此把 `target/` 留在共享盘（3.0G）。

`home-install-flow.sh` 的命令不是手抄的，是 `tests/home_install_commands.js` 从
`new-api/web/.../home/components/sections/stub.tsx` 里切出 `installCommands` 求值后原样执行的；
锚点找不到就非 0 退出。它专门跑一遍「把首页注释里的引擎参数取消注释」那条命令，所以首页写的
`--engine-base` / `--api-key`（Windows 是 `-EngineBase` / `-ApiKey`）只要和安装器对不上号就会红。
这台机器上没有 launchd、没有 pwsh：macOS 的 bootstrap/kickstart 与 Windows 计划任务只做了
参数名的静态核对，两项目在结尾计为 skip，不算跑过。
