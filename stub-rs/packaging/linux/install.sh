#!/bin/sh
# 安装 stubd（Linux / macOS 通用）。这个文件现在是自解压 .sh 的「内层」——对外发出去的
# 就是它包着二进制，所以用户手上看到的文件名是 stubd-<版本>-<平台>-install.sh，命令：
#     bash ./stubd-<版本>-linux-x86_64-install.sh --setup-key <中心「API 密钥」页里那条 sk-…>
# 直接 sudo ./install.sh --setup-key <那条 sk-…> 也一样（自解压外壳解出来的就是这份）。
#     不带任何参数 = 只打这段说明然后退出码 2，不会装、不会生成 link_secret。
#     不带形态参数时自己选：能装成开机常驻服务就装成服务，装不成（容器 / LXC /
#     没开 systemd 的 WSL / 不是 root）就自动退成后台进程；结尾会写清选的是哪条路、
#     以及卸载该敲哪一条。
#
# 装到哪里、配置读哪里（--help 就是打印本文件开头这段注释：遇到第一行非注释自动收尾，
# 所以改这段注释不会让 --help 截多或截少 —— 之前写死 `sed -n 2,16p` 就是这个坑）：
#   形态怎么选（四个里只有一个生效，显式参数优先于自动判断）：
#       默认      有真在跑的 systemd/launchd 且能写 /etc（root）→ 常驻服务；否则 → 后台进程
#       --system  硬要求常驻服务：起不来就非 0 退出（CI、镜像构建、明确要开机自启的人）
#       --run     硬要求后台进程：不碰 systemd/launchd
#       --system --run  服务优先、服务起不来退成进程（容器里 0.1.19 的老写法，照样有效）
#       --no-start 以上三种都不碰：照样按上面的规则决定装到哪（有 systemd 仍是 /etc + 单元
#              文件），只是不 enable、不启动，也不起后台进程（自己拼镜像、想让桩当 PID 1 时用）
#   身份跟着形态走：以前按用户级装过（link_secret 在 ~/.config/stubd/config.toml 里）、
#       这次改成常驻服务，脚本把那条 link_secret 接进 /etc/stubd/config.toml，不在新位置
#       现生成第二条 —— 中心认的是 link_secret 本身，现生成等于多出一台节点、旧档案接不上。
#       读不出来的（重复 key、引号没闭合）一律停手，不猜、不搬。
#   常驻服务形态（--system，或默认选中它）：
#       可执行文件  /usr/local/bin/stubd
#       配置        /etc/stubd/config.toml（systemd 单元里 ExecStart 写死的就是这个路径）
#       systemd     /etc/systemd/system/satnet-stubd.service，enable + restart
#       身份        专用用户 stubd，状态目录 /var/lib/stubd
#       macOS 同理开机常驻：/usr/local/bin/stubd、/etc/stubd/config.toml、
#       /Library/LaunchDaemons/com.satnet.stubd.plist（launchctl bootstrap + kickstart）
#   后台进程形态（--run，或默认退到它）：可执行文件 ~/.local/bin/stubd，配置
#       ~/.config/stubd/config.toml（XDG_CONFIG_HOME 优先）。日志与 pid 写
#       ~/.local/share/stubd/{stubd.log,stubd.pid}（常驻服务形态是 /var/lib/stubd/ 下）。
#       拉起后确认真的还活着：两秒内就退了就打印日志尾巴并以非 0 退出，不会假装 [ok]。
#       它不是开机自启：机器或容器重启后得再拉一次。容器里更稳的做法是把
#       「stubd --config <配置文件>」直接写成容器 CMD，让桩当 PID 1，重启交给容器运行时。
#   已经跑着的机器上再跑一次本脚本是安全的：只换二进制、把参数写回原配置文件，
#   已有的 link_secret 与本地状态原样保留（secret 决定这台机器在中心的身份）。
#
# 退出码（脚本被自动化调用时按这个分流，别只看有没有红字）：
#   0  装好并按当前安装模式起好了（或按要求没起）
#   1  身份没凑齐：缺 --setup-key（新机器）又没有现成的 link_secret，或缺随机源生成不出
#      link_secret。明确给了 --system 但这台机器没有可跑的 systemd/launchd、或服务起不来
#      也算这一类（不带形态参数时不会走到这儿：默认会自动退成后台进程）。什么都没装、没注册、
#      没 enable、没启动。
#   2  参数本身不可用：未知参数、--secret/--account/--center 后面漏值，或传进来的值不合法
#      （太短、带双引号/反斜杠/控制字符）。这类绝不「顺手换一个」，同样什么都没动。
#      也包括已有配置里 link_secret / account 这一行读不出或同一个键写了两遍：双引号、单引号
#      都认，行首空白也认；裸值、引号没闭合、同一个键重复都不算「有值」—— 既不敢猜，
#      也不会当成没令牌去现场生成一个新的（换 token = 换一台节点），退 2 要求人工看这个文件。
#
# 参数从哪来（必填只有 --setup-key；--secret 省略就现场生成。参数没凑齐之前，本脚本不会
# 安装、注册、enable 或启动任何东西）：
#   --setup-key 你在中心（https://x.ei.ac.cn）「API 密钥」页里的那条密钥（sk-…），
#              或用环境变量 SATNET_SETUP_KEY 交进来（命令行上不留痕）。
#              它只用来在中心给这台机器开一条节点档案：安装器现场拿它打一次 /satnet/enroll，
#              用完即忘 —— **这一行不会写进配置文件**，落盘的只有 link_secret。也可以
#              SATNET_SETUP_KEY=sk-… ./install.sh：命令行上不留这枚 key。多台机器各换各的；
#              之后删掉或停用这条密钥，也不影响已建好的节点继续服务。
#              缺了它，新机器装的桩拨不进中心（直连隧道默认关闭、卫星名单也要先有档案），
#              所以新身份一律非 0 退出拒装 —— 装上去只会得到一台连不上网的常驻服务。
#   --secret   本机自己的 link_secret（32 字节 = 十六进制 64 个字符）。省略就现场用
#              密码学随机源生成一个写进配置文件，不打印明文；已有合法值绝不会被换掉。
#              只有「中心给同一节点 rotate 过令牌」时才手动传新值；从别的机器复制来的
#              secret 配新机器 = 两台共用一个身份，中心按 token 认收益会拒。
#   --new-identity  明确「这次就是要一枚新令牌」。只有它才能越过「配置文件里有一枚
#              被注释掉的 link_secret」那道闸：注释掉不等于这台机器没身份，中心认的是
#              link_secret 本身，换一枚等于另起一台节点，旧档案（历史结算、渠道行、
#              逐模型的供给选择）接不上。要接回旧档案就把那行的 # 去掉再重跑，
#              或 --secret '<同一枚值>'——中心见过这枚 secret 的，档案被删过也会接回来。
#   --update   升级/重上线：换二进制 + 重启服务，**沿用配置里已有的 link_secret**。
#              配置里没有可用身份时直接退出：现场生成一枚新令牌 = 中心眼里另起一台节点，
#              旧档案（渠道行、历史结算、逐模型的供给选择）接不上。第一次装请去掉
#              --update 并带 --setup-key。节点在中心被删过也要原身份回来就用它 ——
#              中心认的是 link_secret 本身，删过的档案也会被接回去。
#   --no-takeover  明知这台还有另一形态的桩（用户级 / 系统级各一份）也照装，不停不挪。
#              默认行为是反的：装之前先认出另一份，停掉它的进程、摘掉它的服务单元、
#              删掉它的可执行文件、把那份配置挪成 config.toml.takeover-<时间戳>，
#              两条 link_secret 不一样时留「正在跑的那一条」（中心认的就是它）。
#              状态目录（账本）永远不删。不加这个参数就不用管 —— 装完只有一份。
#   --root-prefix 只给造镜像 / 测试用：把系统级那套落到 <前缀> 下面（<前缀>/etc/stubd、
#              <前缀>/usr/local/bin/stubd、<前缀>/var/lib/stubd、
#              <前缀>/etc/systemd/system/satnet-stubd.service），且不 enable、不启动 ——
#              那个前缀是「将来才会成为根」的目录，现在碰它的服务管理器没有意义。
#   --account  已废弃（以前靠账号名定归属，中心会把节点挂到默认账号头上）。带上不报错，
#              只提示忽略；归属现在只由 --setup-key 决定，改它换不了归属。
#   macOS 怎么拿包：curl -LO <install.sh 地址>，然后 bash ./<那个文件> —— 跟 Linux 一样，
#       不再 tar xzf（发出去的本身就是一份自解压 .sh）。
#       命令行下载不带隔离位（com.apple.quarantine），Gatekeeper 不管它；浏览器下载才带。
#       我们 ad-hoc 签名、不做 Developer ID 签名与公证，这是定下的取舍，不是漏做。
#   --center   中心隧道地址（wss://…/satnet/tunnel）；公开版就是 wss://x.ei.ac.cn/satnet/tunnel。
#   --engine-base 推理引擎基址：vllm / ollama / llama_cpp / trtllm / custom，或 http://127.0.0.1:8000。
#              0.1.31 起这一项写到 [[channels]] 段里（一段 = 一路上游 = 中心一条渠道）：
#                已有 base 相同的段 → 只更新那一段（id 不变，中心那条渠道不换代）；
#                没有 → 末尾追加一段，id 由地址推出来（同一地址重跑必然同一个 id）；
#                追加时把节点级 engine / engine_base / api_key 那几行注释掉（值留在注释里），
#                两处都给桩会警告「以渠道段为准」，留着只会让人误判这台在跑哪个引擎。
#              link_secret / setup_key 只在节点级，**绝不写进段里**：渠道不带身份，
#              一台桩一份身份；写进段里桩直接拒启（src/config.rs ChannelFile 注释）。
#   --api-key  引擎自己的密钥（引擎开了鉴权才需要：llama-server --api-key / vLLM --api-key）。
#              桩在「桩 → 引擎」这一跳上带 Authorization: Bearer <key>；隧道请求里没有它，
#              中心到桩用的是 link_secret，所以引擎密钥只能在桩这边给。
#              值会写进配置文件（用户态 0600；--system 是 root:stubd 0640），不回显。
#              不想让它出现在 ps / shell history 里就别用这个参数，改环境变量 STUB_API_KEY
#              或直接写配置文件里的 api_key —— 三处同一优先级：命令行 > 环境变量 > 配置文件。
#   --name     这台在中心里的显示名（写进 config 的 name，hello 记录带给中心）。中心只在
#              第一次建档时取一次，之后改配置不会刷新旧名字；不传就留空 —— 新中心按
#              node_id 显示这台（升级前的中心会自己写一个「账号 · 设备」，那种旧名字它不改）。
#              一个人挂多台机器时给一个 --name，否则界面上只能靠 node_id 尾缀认（实测踩过）。
#              已经接入过的机器想换个好认的名字：补一次 --name 重跑本脚本就行 —— 中心只给
#              「还没有名字」的档案补名，不换已有名字，不用重装、不换 link_secret、供应选择不丢。
#   --device   硬件串，如 "GTX 1080 8GB"（写进 config 的 device）。引擎走 OpenAI 兼容
#              地址时桩探不到显存，这是中心能看到硬件的唯一一行（vram_mb 会是 0）。
set -eu
umask 077

HERE="$(cd "$(dirname "$0")" && pwd)"
BIN="$HERE/bin/stubd"
UNIT="$HERE/share/satnet/satnet-stubd.service"
PLIST="$HERE/share/satnet/com.satnet.stubd.plist"
EXAMPLE="$HERE/etc/stubd/config.example.toml"
[ -f "$UNIT" ] || UNIT="$HERE/../systemd/satnet-stubd.service"
[ -f "$PLIST" ] || PLIST="$HERE/../macos/com.satnet.stubd.plist"
[ -f "$EXAMPLE" ] || EXAMPLE="$HERE/../config.example.toml"

# macOS：清隔离位必须早于「执行包里的二进制」。0.1.1 里这一步排在后面，于是浏览器下载
# 那条路上第一个撞上 Gatekeeper 的是下面的 --print-paths 自检，脚本报出来的是「$BIN 读不通
# 这份配置」—— 用户照着去查 config，查什么都查不出来。隔离位是「下载这个文件的程序」打的：
# curl / wget / scp 不打，浏览器下载才打（Finder 双击解压还会把它传染给解出来的文件）。
# 命令行下载这条路上这段什么都不做。
if [ "$(uname -s)" = "Darwin" ] && [ -f "$BIN" ] && command -v xattr >/dev/null 2>&1; then
  if xattr -l "$BIN" 2>/dev/null | grep -q '^com\.apple\.quarantine'; then
    xattr -dr com.apple.quarantine "$HERE" 2>/dev/null || true
    echo "[i ] 这个包是浏览器下载来的，带 com.apple.quarantine，已清掉（不清 Gatekeeper 会拦住第一次运行）。"
    echo "[i ] 命令行下载不会有这个位：curl -LO <包地址> && tar xzf <包名>。"
  fi
fi

# 中心站点：缺参数时把人指到这儿，别让他在终端里猜下一步。
CENTER_WEB="https://x.ei.ac.cn"
# link_secret 最短 16 字节（中心发的是 32 字节 / 64 个十六进制字符）。这个下限同时是
# 「密钥太短会拖低握手性能」那条产品约束，不是随手取的数。
SECRET_MIN_CHARS=16

# setup-key 有两种给法：--setup-key <sk-…>，或环境变量 SATNET_SETUP_KEY（见参数解析之后那段）
SYSTEM=0; RUN=0; NO_START=0; SECRET=""; ACCOUNT=""; SETUP_KEY=""; CENTER=""; ENGINE=""; API_KEY=""; NAME=""; DEVICE=""; UNINSTALL=0; NEW_IDENTITY=0; UPDATE=0; NO_TAKEOVER=0; ADOPTED=0; ROOT_PREFIX=""
# 原地升级（桩自己触发自动更新时走这条）：只换正在跑的那条可执行文件 + 按原形态重启。
INPLACE=0; INPLACE_BIN=""; INPLACE_CFG=""
# 带没带过参数？只在「一个参数都没有」时打印说明（见下面 SEEN_ARG 那段）。用「循环前
# 看一眼 $#」而不是「循环里置位」：--secret 这类分支自己会 shift，置位点会漏。
# 用 if 而不是 `[ $# -gt 0 ] && SEEN_ARG=1`：脚本开头是 set -eu，条件不成立时这条顶层
# 语句返回非零，errexit 会在解析参数之前就把安装器打死（本仓库同款写法有回归测试）。
SEEN_ARG=0
if [ $# -gt 0 ]; then SEEN_ARG=1; fi
while [ $# -gt 0 ]; do
  case "$1" in
    --system) SYSTEM=1 ;;
    # 把桩以后台进程拉起来（容器 / LXC / 没开 systemd 的 WSL 用这个）。
    # 不加它，本脚本永远不碰进程 —— 这个取舍是有意的，别改成默认起。
    --run) RUN=1 ;;
    --secret) [ $# -ge 2 ] || { echo "[err] --secret 后面要跟值" >&2; exit 2; }; SECRET="$2"; shift ;;
    --account) [ $# -ge 2 ] || { echo "[err] --account 后面要跟值" >&2; exit 2; }; ACCOUNT="$2"; shift ;;
    # 装机登记凭据：你在中心 web 上那枚 API 密钥（sk-xxx）。桩第一次启动时拿它向中心
    # POST /satnet/enroll 建档，登记成功后会被从配置文件里删掉（用后即焚）。
    # 多台机器就各跑一次安装器：同一个 setup-key 换多把本机自生成的 link_secret。
    --setup-key) [ $# -ge 2 ] || { echo "[err] --setup-key 后面要跟值" >&2; exit 2; }; SETUP_KEY="$2"; shift ;;
    --center) [ $# -ge 2 ] || { echo "[err] --center 后面要跟值" >&2; exit 2; }; CENTER="$2"; shift ;;
    # 引擎基址（vllm / ollama / llama_cpp / trtllm / custom 或 http://127.0.0.1:8000）。
    # 首页默认那条不带它（引擎在默认的 127.0.0.1:11434 就不用说），只在注释里给出可追加的写法；
    # 参数名要是从首页注释里改掉，首页那块就装不上 —— packaging/tests/home-install-flow.sh 盯的就是这个。
    --engine-base) [ $# -ge 2 ] || { echo "[err] --engine-base 后面要跟值" >&2; exit 2; }; ENGINE="$2"; shift ;;
    # 引擎密钥。装了服务之后它就活在配置文件里，不在服务命令行上（ps 看不到）。
    --api-key) [ $# -ge 2 ] || { echo "[err] --api-key 后面要跟值" >&2; exit 2; }; API_KEY="$2"; shift ;;
    # 显示名 / 硬件串：值落在 config.toml 的 name / device（config.rs 的字段，main.rs 的
    # hello 带出去）。中心建档那一刻取一次，所以要么这次带上，要么去中心侧改档。
    --name) [ $# -ge 2 ] || { echo "[err] --name 后面要跟值" >&2; exit 2; }; NAME="$2"; shift ;;
    --device) [ $# -ge 2 ] || { echo "[err] --device 后面要跟值" >&2; exit 2; }; DEVICE="$2"; shift ;;
    --uninstall) UNINSTALL=1 ;;
    # 见头部 --no-takeover：默认会停掉并挪走另一形态那份，这个参数是「我知道，别动它」。
    --no-takeover) NO_TAKEOVER=1 ;;
    # 见头部 --root-prefix：只落文件到某个前缀（造镜像 / 测试用），不碰服务管理器。
    --root-prefix)
      [ $# -ge 2 ] || { echo "[err] --root-prefix 后面要跟目录" >&2; exit 2; }
      case "$2" in
        /*) : ;;
        *) echo "[err] --root-prefix 要的是绝对路径（它就是那台机器将来的根），现在给的是 $2" >&2; exit 2 ;;
      esac
      ROOT_PREFIX="${2%/}"
      shift ;;
    # --no-start 是「形态」之外的修饰：照样决定装到哪（有 systemd 就还是 /etc + 单元文件），
    # 只是不 enable、不启动。给「自己拼镜像、想让桩当容器 PID 1」的人留一条不落半注册状态的路。
    --no-start) NO_START=1 ;;
    # 「这次就是要一枚新令牌」的显式确认位：见头部 --new-identity 那段。
    --new-identity) NEW_IDENTITY=1 ;;
    --update) UPDATE=1 ;;
    # 原地升级：只换**正在跑的那条可执行文件**，路径一字不改，然后按原形态重启。
    # 为什么要有这条（2027-01-01 用户补的硬约束）：机器上可能有**别的方式按原路径把程序
    # 拉起来**（run.sh、nohup 包装、外部看门狗、cron、容器 CMD）。自动更新要是把二进制
    # 挪到 ~/.local/bin/stubd 这类「标准位」，那些拉起方式第二天起的还是旧的那份 ——
    # 中心那边看到版本号变了、人看到的还是老行为，比不更新更糟。
    # 于是桩自己触发更新时带上这三个参数，把落点交回给「这台实际在跑的那条路径」。
    --in-place) INPLACE=1 ;;
    --bin-path)
      [ $# -ge 2 ] || { echo "[err] --bin-path 后面要跟正在跑的那条可执行文件路径" >&2; exit 2; }
      INPLACE_BIN="$2"; shift ;;
    --config-path)
      [ $# -ge 2 ] || { echo "[err] --config-path 后面要跟那份 config.toml" >&2; exit 2; }
      INPLACE_CFG="$2"; shift ;;
    -h|--help) awk 'NR==1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"; exit 0 ;;
    *) echo "[err] 未知参数 $1（-h 看帮助）" >&2; exit 2 ;;
  esac
  shift
done

# 装机凭据也可以走环境变量：`curl … | bash` 这种形态里，命令行上那枚 key 会留在进程列表
# （/proc/<pid>/cmdline 任何本地用户读得到）和 shell 历史里。显式 --setup-key 优先，
# 环境变量只是补一条不留痕的给法 —— 两种都不写进配置文件。
if [ -z "$SETUP_KEY" ] && [ -n "${SATNET_SETUP_KEY:-}" ]; then
  SETUP_KEY="$SATNET_SETUP_KEY"
  # 立刻从自己的环境里抹掉：下面 --run 那种形态是安装器直接把桩 nohup 起来的，桩会继承这份
  # 环境 —— 那枚能花钱的 key 就会常驻在进程.environ 里（本机任何用户读 /proc/<pid>/environ
  # 都能看到），正是这次要修的东西换了个地方躺着。登记时用的是下面那份临时赋值。
  unset SATNET_SETUP_KEY
fi

# --root-prefix 定的是「系统级那一套住在哪个前缀下」，跟本次装哪一层是两件事：
#   --root-prefix X                → 顺带按 --system 装（只落文件，将来的根不 enable 不启动）
#   --root-prefix X --run          → 本次装用户级，但系统级那一份住在 X 下（接管/清理照旧）
# 前缀里的那个根还没成为根，现在这台机器的 systemd 不会去跑那个目录里的单元。
if [ -n "$ROOT_PREFIX" ] && [ "$RUN" != "1" ] && [ "$SYSTEM" != "1" ]; then
  SYSTEM=1
fi

# 什么都不带 = 打印参数说明，不是硬装。自解压外壳也走这一条：外层解完包把参数原样
# 转交进来，用户少打一个 --setup-key 就会在这里停住，而不是当场生成一枚新 link_secret
# 让中心多出一个陌生节点（台账对不上，旧档案也接不回来）。
if [ "$SEEN_ARG" = 0 ]; then
  awk 'NR==1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
  exit 2
fi

# ---------------- 0) 形态：先决定「常驻服务还是后台进程」，因为装到哪由它决定 ----------------
# 有真在跑的 systemd/launchd 并且能写 /etc，就默认装成开机常驻服务；否则自动退成后台进程。
# 为什么判在这里、并把 have_systemd 搬上来：配置路径、可执行文件路径、状态目录全跟着形态走
# （/etc/stubd + /usr/local/bin 还是 ~/.config + ~/.local/bin），等走到启动那一步再判就晚了。
have_systemd() {
  # 不是「有没有 systemctl 这个命令」，而是「现在跑在 init=systemd 的系统里吗」。
  # 判据只有 systemd 会建的 /run/systemd/system（debian policy 同款）：deb 装进容器、
  # 早期 WSL、systemd 没起来的机器上都有 systemctl，直接 enable 会报错让安装卡死。
  [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1
}

# 这台机器现在能把桩常驻起来吗？root 是硬条件：非 root 写不动 /etc 与 /usr/local/bin，
# 硬试只会得到一串权限报错；正确出路（sudo 重跑，或退成用户级后台进程）由这条判断替人说清。
service_possible() {
  case "$(uname -s)" in
    Darwin) [ "$(id -u)" = "0" ] && [ -f "$PLIST" ] ;;
    Linux)  [ "$(id -u)" = "0" ] && have_systemd && [ -f "$UNIT" ] ;;
    *)      return 1 ;;
  esac
}

# 「给不了常驻服务」得说中这台机器卡在哪一条：两种原因出路完全不同（加 sudo / 先启用 systemd），
# 合成一句「没有跑着的 systemd/launchd，或不是 root」两头都占。gpu-dev 上就是这么露馅的：那台
# PID 1 就是 systemd，用户看得见，读到的却是「这台机器撑不起开机常驻服务」，既不知道真正原因是
# 没加 sudo，也怀疑脚本在骗人。后面 service_failed() 那句「原因见上」也指着这儿。
SERVICE_WHY=""
SERVICE_WAY=""
service_reason() {
  case "$(uname -s)" in
    Darwin)
      if [ "$(id -u)" = "0" ]; then
        SERVICE_WHY="launchd 单元模板没随包发（不是权限问题）"
        SERVICE_WAY="换 Linux / WSL 装，或按文档手写 /Library/LaunchDaemons/satnet.stubd.plist"
      else
        SERVICE_WHY="不是 root（launchd 在跑，但写不动 /Library/LaunchDaemons）"
        SERVICE_WAY="sudo 重跑本脚本（把现在这份配置里那条 link_secret 接过去，不现生第二条身份）"
      fi ;;
    Linux)
      if ! have_systemd; then
        SERVICE_WHY="这台没有跑着的 systemd（容器 / 没开 systemd 的 WSL / init 不是 systemd）"
        SERVICE_WAY="想让重启后自己起，先给这台启用 systemd 再 sudo 重跑；容器里更稳的是把桩写成容器 CMD"
      elif [ "$(id -u)" != "0" ]; then
        SERVICE_WHY="不是 root（systemd 在跑，但写不动 /etc 与 /usr/local/bin）"
        SERVICE_WAY="sudo 重跑本脚本（把现在这份配置里那条 link_secret 接过去，不现生第二条身份）"
      else
        return 1
      fi ;;
    *) return 1 ;;
  esac
  return 0
}

# 用户级配置的位置（root 也可能有一份：以前不带 --system 装过、或直接前台跑过 stubd）。
# 下面挑形态、以及「系统级装但要沿用已有 link_secret」都用它，两边必须是同一个算法。
USER_CFG="${XDG_CONFIG_HOME:-${HOME:-}/.config}/stubd/config.toml"

MODE_EXPLICIT=1
MODE_NOTE=""
if [ "$SYSTEM" = "1" ] && [ "$RUN" = "1" ]; then
  MODE_NOTE="常驻服务（--system 指定；起不来会退成后台进程，这是 --run 已经答应的退路）"
elif [ "$SYSTEM" = "1" ]; then
  MODE_NOTE="常驻服务（--system 指定）"
elif [ "$RUN" = "1" ]; then
  MODE_NOTE="后台进程（--run 指定）"
else
  MODE_EXPLICIT=0
  if service_possible; then
    SYSTEM=1
    MODE_NOTE="常驻服务（本次自动选的：这台机器有在跑的 systemd/launchd）"
    echo "[i ] 这台机器有可常驻的服务管理器（systemd/launchd 在跑、能写 /etc）：默认装成开机常驻服务。"
    echo "[i ] 换形态：--run 只要后台进程；--system 硬要求服务（起不来就报错退出）；--no-start 只落文件不启动。"
  else
    RUN=1
    MODE_NOTE="后台进程（本次自动选的：这台机器给不了开机常驻服务）"
    service_reason || true
    echo "[i ] 这台机器这次给不了开机常驻服务，原因：${SERVICE_WHY:-服务管理器不可用}。本次退成后台进程。"
    echo "[i ] 要开机常驻：${SERVICE_WAY:-在有 systemd 的机器上 sudo 重跑本脚本}。"
  fi
fi
if [ "$NO_START" = "1" ]; then
  MODE_NOTE="只落文件、不启动（--no-start）"
fi

# 配置文件位置要先定下来：读已有 account / link_secret 全靠它，用不着等到装完。
# 用户态走 stubd 自己的默认路径（XDG_CONFIG_HOME 优先，否则 ~/.config/stubd）；
# 只有 --system 才用 /etc/stubd（systemd 单元 / launchd plist 里写死的就是它）。
: "${HOME:?HOME 未设置，无法定位配置与状态目录（--system 也要用它兜底）}"
if [ -n "$ROOT_PREFIX" ]; then
  [ -d "$ROOT_PREFIX" ] || { echo "[err] --root-prefix 指向的目录不存在：$ROOT_PREFIX" >&2; exit 2; }
  if [ "$SYSTEM" = "1" ]; then
    # 前缀是「将来才成为根」的目录：这一趟只落文件。enable / 启动都算越界 ——
    # 现在这台机器的 systemd 不会去跑那个目录里的单元。
    NO_START=1
    MODE_NOTE="只落文件（--root-prefix ${ROOT_PREFIX}，不 enable、不启动）"
  fi
fi
if [ "$SYSTEM" = "1" ]; then
  CFG="$ROOT_PREFIX/etc/stubd/config.toml"; DEST_BIN="$ROOT_PREFIX/usr/local/bin/stubd"
  STATE_DIR="$ROOT_PREFIX/var/lib/stubd"; PROTECT_DIR="$ROOT_PREFIX/etc/stubd"
else
  CFG="${XDG_CONFIG_HOME:-$HOME/.config}/stubd/config.toml"; DEST_BIN="$HOME/.local/bin/stubd"
  # 状态目录跟 stubd 自己的口径一致（XDG_STATE_HOME 优先，否则 ~/.local/share），
  # 否则脚本建了一个、stubd 又建另一个，备份时只备了其中一个。
  STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/share}/stubd"; PROTECT_DIR="$(dirname "$CFG")"
fi

# 示例配置 / 文档里出现过的占位串，只按「整串精确相等」判定。
# 绝不能用「包含 replace / 请替换 之类子串」判定：account 可以是任意用户名，
# 中心现在发的 secret 是十六进制（永不含字母 p/r…之外的词），但历史版本发过带连字符的
# 字符串，用户手填的更长随机串里出现 replace 完全合法 —— 误判会把好好的一台机器换掉。
is_placeholder_account() {
  case "$1" in
    "你的中心用户名" | "<your center username>" | "your center username" | "<中心账号名>" | "中心账号名") return 0 ;;
  esac
  return 1
}
is_placeholder_secret() {
  case "$1" in
    "请替换成中心发给你的节点令牌" | "<link_secret>" | "<你的 link_secret>" | "<从中心拿 link_secret>" | "link_secret") return 0 ;;
  esac
  return 1
}

# 读 toml 里的字符串值。TOML 的字符串有两种引号：双引号（basic，带转义）和单引号
# （literal，原样）—— 新一点的工具/人手改的配置很可能是单引号，只认双引号就会把
# 「明明有 token」读成「没有 token」，接着现场生成一个新的：那等于把这台机器变成
# 中心眼里的一个新节点，老通道、历史结算、健康记录全接不上。所以这里两种都认，
# 行首空白也认，并且把读不出来的情况如实报出来，绝不当成空值。
# 结果放全局 TOML_VAL / TOML_ST：
#   0 取到值（TOML_VAL）          1 这个键不存在，或值是空串
#   2 同一个键出现多次（哪条生效判定不了）  3 键在但值读不出（没引号 / 引号没闭合 / 引号后还有别的东西）
# 2 与 3 一律停下来让人工检查：猜一个、或者顺手生成一个新的，都可能毁掉一台机器在中心的身份。
TOML_VAL=""; TOML_ST=0
toml_get() { # $1=key $2=file
  TOML_VAL=""; TOML_ST=0
  [ -f "$2" ] || { TOML_ST=1; return 1; }
  TOML_VAL=$(LC_ALL=C awk -v key="$1" -v sq="'" '
    function trim(s) { sub(/^[ \t\r]+/, "", s); sub(/[ \t\r]+$/, "", s); return s }
    # 注意用 next / 嵌套 if，不用 continue：awk 的 continue 只能在循环里，
    # mawk 会直接报 "continue statement outside of loop"（整段读配置静默失败）。
    {
      line = trim($0)
      if (line ~ "^#") next                          # 注释掉的键不算赋值
      if (line !~ "^" key "[ \t]*=") next
      found++
      v = trim(substr(line, index(line, "=") + 1))
      if (v == "") { empty++ }
      else {
        q1 = substr(v, 1, 1)
        p = (q1 == "\"" || q1 == sq) ? index(substr(v, 2), q1) : 0   # 引号闭合位置
        rest = (p > 0) ? trim(substr(v, p + 2)) : ""                 # 闭合引号之后的残留
        if (p == 0 || (rest != "" && substr(rest, 1, 1) != "#")) bad++
        else { val = substr(v, 2, p - 1); ok++ }
      }
    }
    END {
      if (found > 1) exit 2
      if (bad) exit 3
      if (!found || empty) exit 1
      if (ok != 1) exit 3
      print val
      exit 0
    }
  ' "$2") || TOML_ST=$?
  [ "$TOML_ST" = "0" ] || return "$TOML_ST"
  return 0
}

# 要写进 toml 引号串里的值不该出现的字符：双引号会提前闭合字符串（能把后面的 key
# 改掉），反斜杠是转义符，控制字符会直接把这一行打断（之前 --account 带引号能装坏）。
# 换行 / 回车必须单独判：grep 是按行喂的，换行本身永远不会落在某一行里，所以
# '[[:cntrl:]]' 那道门看不见它——实测 --api-key "$(printf 'a\nb')" 会一路通过，最后在
# 配置里写出 `api_key = "a` + `b"` 这种断行 toml（多行粘贴就是这么进来的）。
# dash 不支持 $'\n'，只能把真换行放进变量再匹配。
NL='
'
CR="$(printf '\r')"
has_line_break() {
  case "$1" in
    *"$NL"* | *"$CR"*) return 0 ;;
    *) return 1 ;;
  esac
}

is_safe_value() {
  LC_ALL=C printf '%s' "$1" | LC_ALL=C grep -q '[^[:space:]]' || return 1
  case "$1" in *'"'* | *'\'*) return 1 ;; esac
  has_line_break "$1" && return 1
  if LC_ALL=C printf '%s' "$1" | LC_ALL=C grep -q '[[:cntrl:]]'; then return 1; fi
  return 0
}

die() { printf '[err] %s\n' "$1" >&2; exit 1; }
# 值本身不可用（太短、带引号/反斜杠/控制字符）走 2：调用方要能把它和「缺身份」（1）分开处理。
die_value() { printf '[err] %s\n' "$1" >&2; exit 2; }

validate_value() {
  # 只校验「命令行传进来的值」：它们要被写进 toml，带引号/反斜杠/控制字符会写出坏文件。
  # 报错时不回显 --api-key 的明文：错误信息会留在终端回滚缓冲和 CI 日志里，而那是某台机器的
  # 引擎密钥。只说长度和毛病，不重复值本身（account / center 那类值照旧打印，排查时要用）。
  SHOWN="$2"
  case "$1" in api-key|setup-key) SHOWN="（值不回显，${#2} 个字符）" ;; esac
  case "$2" in
    *[\"\\]*)
      echo "[err] --$1 不能含双引号或反斜杠（会破坏 toml 字符串）：$SHOWN" >&2; exit 2 ;;
  esac
  if has_line_break "$2"; then
    echo "[err] --$1 里有换行 / 回车（多半是多行粘贴带进来的）：值必须是单独一行。$SHOWN" >&2; exit 2
  fi
  if printf '%s' "$2" | LC_ALL=C grep -q '[[:cntrl:]]'; then
    echo "[err] --$1 含控制字符（换行 / 制表符等），拒了：$SHOWN" >&2; exit 2
  fi
}
# 命令行给的值先验（--center / --engine-base / --api-key 可能压根没传，用 :- 兜住 set -u）。
# 变量名必须跟上面解析出来的一致：这里曾写成 CENTER_URL / ENGINE_BASE，脚本里没有这两个
# 变量，于是 --center 与 --engine-base 实际上从没经过这道门（下面动手写文件前还有一道）。
for _pair in "account=${ACCOUNT:-}" "setup-key=${SETUP_KEY:-}" "secret=${SECRET:-}" "center=${CENTER:-}" "engine-base=${ENGINE:-}" "api-key=${API_KEY:-}"; do
  _value=${_pair#*=}
  if [ -n "$_value" ]; then validate_value "${_pair%%=*}" "$_value"; fi
done
unset _pair _value

# 两份各自的坐标（--root-prefix 只挪系统级那三个 + 单元文件）。这一段排在卸载分支之前，
# 因为 --uninstall 也要用它们：只本次这一份被摘，另一形态那份要当场说出口。
INST_UNIT="$ROOT_PREFIX/etc/systemd/system/satnet-stubd.service"
INST_PLIST="$ROOT_PREFIX/Library/LaunchDaemons/com.satnet.stubd.plist"
SYS_CFG="$ROOT_PREFIX/etc/stubd/config.toml"
SYS_BIN="$ROOT_PREFIX/usr/local/bin/stubd"
SYS_STATE="$ROOT_PREFIX/var/lib/stubd"
USR_BIN="$HOME/.local/bin/stubd"
# 跟 0) 里用户态 STATE_DIR 同一个算法，两边不能各写一份。
USR_STATE="${XDG_STATE_HOME:-$HOME/.local/share}/stubd"

# --root-prefix 是给「往镜像里落文件」和测试用的：那时候这台要装的东西 = 那个前缀。
# 这时候**不许**去读或接管宿主自己的另一形态坐标：否则在一台装着桩的机器上构建镜像，
# 探测会发现「宿主用户级那枚有身份」，于是把**构建机那枚 link_secret** 采纳进镜像——
# 一台机器一枚的凭证被烤进 N 份镜像，中心那边就成了 N 台身份相同的机器。
SCOPED_BY_PREFIX=0
if [ -n "$ROOT_PREFIX" ]; then SCOPED_BY_PREFIX=1; fi

# 卸载不需要身份：account / link_secret 那一两行坏没坏，都不该妨碍把服务停掉、把单元删掉。
# （反过来才要紧：装东西之前必须先把身份读明白，见下面第 1 步。）配置和状态目录是故意留着的，
# 这台机器在中心的身份就在配置文件里那行 link_secret，删了它等于抹掉这台机器的历史。
if [ "$UNINSTALL" = "1" ]; then
  # 先停 --run 起的后台进程：卸载脚本删的是二进制与单元，进程还活着就会一直握着旧配置跑。
  # 只停**本次这一种形态**的后台进程。带 --system 卸载时去读 ~/.local/share/stubd/stubd.pid
  # 是错的：那份属于用户级的桩，下面还要专门提示它没动、留着让人自己卸；上面却已经把它杀了。
  # （2027-01-02 本机踩过：一次 --system 卸载测试把在跑的用户级桩连 pid 一起收走了。）
  if [ "$SYSTEM" = "1" ]; then
    _pids="$SYS_STATE/stubd.pid"
  else
    _pids="${HOME%/}/.local/share/stubd/stubd.pid ${HOME%/}/.local/state/stubd/stubd.pid $USR_STATE/stubd.pid"
  fi
  for _pf in $_pids; do
    if [ -f "$_pf" ]; then
      _pid="$(cat "$_pf" 2>/dev/null || true)"
      if [ -n "$_pid" ] && kill -0 "$_pid" 2>/dev/null; then
        echo "[i ] 停掉 --run 起的后台进程：pid $_pid"
        kill "$_pid" 2>/dev/null || true
        sleep 1
        kill -0 "$_pid" 2>/dev/null && kill -9 "$_pid" 2>/dev/null || true
      fi
      rm -f "$_pf" 2>/dev/null || true
    fi
  done
  unset _pf _pid _pids
  if have_systemd; then
    systemctl disable --now satnet-stubd 2>/dev/null || true
    rm -f "$INST_UNIT"
    systemctl daemon-reload 2>/dev/null || true
    echo "[ok] 已移除 systemd 单元（$CFG 与 $STATE_DIR 保留）"
  elif [ -f "$INST_UNIT" ]; then
    # 容器里没有 systemd 在跑，可单元文件照样在盘上。只删单元不删程序、或者干脆两步都不删，
    # 下次谁按 PATH、run.sh 或容器 CMD 一拉又是一台在跑 —— 中心那边看见的是「这台还在供」，
    # 而人以为已经卸了。没有 systemctl 可 disable，就直接把文件拿走。
    rm -f "$INST_UNIT" && echo "[ok] 已移除 systemd 单元文件（这台没有 systemd 在跑）：$INST_UNIT"
  fi
  # 本次形态的那一份可执行文件也拿走。上一版只删单元，二进制留在 /usr/local/bin/stubd
  # （或 ~/.local/bin/stubd）里，PATH 一敲又是一台；卸载的语义应当是「程序没了、身份留着」，
  # 留着的是配置与状态（link_secret 在那儿，见下面那句「故意留着」）。
  # 用各自形态算好的那条路径，不再自己拼：--root-prefix 只挪系统级那份，用户级路径本来就是
  # 从 $HOME 算出来的（测试里 HOME 就在 prefix 里，再拼一次前缀会变成 $SYSR$SYSR/home/…）。
  if [ "$SYSTEM" = "1" ]; then UN_BIN="$SYS_BIN"; else UN_BIN="$USR_BIN"; fi
  if [ -f "$UN_BIN" ]; then
    if rm -f "$UN_BIN" 2>/dev/null; then
      echo "[ok] 已移除可执行文件：$UN_BIN"
    else
      echo "[!] 删不掉 ${UN_BIN}（权限不够？）：手工 sudo rm -f \"${UN_BIN}\"" >&2
    fi
  fi
  if [ "$(uname -s)" = "Darwin" ] && [ -f "$INST_PLIST" ]; then
    launchctl bootout system/com.satnet.stubd 2>/dev/null || launchctl remove com.satnet.stubd 2>/dev/null || true
    rm -f "$INST_PLIST"
    echo "[ok] 已移除 LaunchDaemon（$CFG 与 $STATE_DIR 保留）"
  fi
  echo "[next] 配置和状态目录是故意留着的：$PROTECT_DIR / $STATE_DIR"
  echo "[next] 这台机器在中心的身份就是配置里的 link_secret（本机没有单独的 identity 文件）"
  echo "[next] 真要彻底清除：rm -rf $PROTECT_DIR ${STATE_DIR}（先确认中心侧历史结算不再需要它）"
  # 只本次这一份被摘了。另一形态那份还在的话必须当场说：否则「卸了一次、还剩一台在跑」
  # 是最难查的一种残留（中心那边它照样在线、照样出结算行）。
  if [ "$SYSTEM" = "1" ] && { [ -f "$USER_CFG" ] || [ -x "$USR_BIN" ]; }; then
    echo "[!] 这台还有一份用户级的桩没动：$USR_BIN / $USER_CFG" >&2
    echo "[!]    要一并卸掉：不带 --system 重跑本脚本加 --uninstall（在它那个账号下跑）" >&2
  elif [ "$SYSTEM" != "1" ] && { [ -f "$SYS_CFG" ] || [ -x "$SYS_BIN" ] || [ -f "$INST_UNIT" ]; }; then
    echo "[!] 这台还有一份系统级的桩没动：$SYS_BIN / $SYS_CFG / $INST_UNIT" >&2
    echo "[!]    要一并卸掉：sudo $0 --uninstall --system" >&2
  fi
  exit 0
fi

# ---------------- 0.5) 这台已经有桩了吗：先认出来，再决定停谁 ----------------
# 只有一种形状会出事：用户级和系统级各装了一份。同一形态重装不会重复（同一个可执行
# 文件、同一个配置文件，所以正常升级本来就只有一份）。gpu-dev 2026-12-31 那次是：
# 先不带 sudo 装成用户级（~/.config/stubd + ~/.local/bin，注册成一条 link_secret），
# 后来带 sudo 装系统级 —— /etc/stubd 里还躺着 0.1.25 那条 link_secret。中心按
# link_secret 认节点，于是这台在中心那边是**两台**：一台在线、一台永远离线
# （node-308b6c9f4f6e 留了 751 行结算但 payout=0），而操作者只记得自己「装了一次」。
#
# 所以这里把「已有桩」当一等输入：认出来 → 挑该留的那条身份 → 停掉并挪走另一份。
# 分两步走是有原因的：probe 只读，排在身份闸门之前（缺 setup-key 时必须零副作用，
# 但「这台会有两台」这种话要当场说出口，该硬停的当场硬停）；apply 排在落盘之前，
# 真停进程 / 摘单元 / 挪配置都在那儿做。
# 状态目录（账本、链路证据）永远不删，只报路径 —— 那是钱的历史。
# 两份各自的坐标（INST_UNIT / SYS_* / USR_*）在上面 --uninstall 分支之前就已经定好了。

if [ "$SYSTEM" = "1" ]; then
  TGT_SCOPE="系统级"; OTH_SCOPE="用户级"
  OTH_CFG="$USER_CFG"; OTH_BIN="$USR_BIN"; OTH_STATE="$USR_STATE"; OTH_UNIT=""
else
  TGT_SCOPE="用户级"; OTH_SCOPE="系统级"
  OTH_CFG="$SYS_CFG"; OTH_BIN="$SYS_BIN"; OTH_STATE="$SYS_STATE"; OTH_UNIT="$INST_UNIT"
fi
if [ "$SCOPED_BY_PREFIX" = "1" ]; then
  # 前缀模式下只认「同一个根里」的另一形态：另一形态的配置要是落在前缀里面，那是这台要装的东西
  # 自己的另一份，接管照做；落在前缀外面（宿主自己的 ~/.config），就不读也不动。
  # 真实场景：在装着桩的机器上 `--root-prefix` 造镜像时，宿主那枚 link_secret 会被采纳进镜像——
  # 一台机器一枚的凭证被烤进 N 份镜像，中心那边就成了 N 台身份相同的机器。
  case "$OTH_CFG" in
    "$ROOT_PREFIX"/*) : ;;
    *)
      OTH_SCOPE=""; OTH_CFG=""; OTH_BIN=""; OTH_STATE=""; OTH_UNIT=""
      printf '[i ] --root-prefix=%s：只看这个前缀里的桩，不读也不接管前缀外的桩\n' "$ROOT_PREFIX"
      printf '     （前缀外那枚 link_secret 一旦被采纳，构建机上这一枚凭证就变成镜像里 N 台同名机器）\n'
      ;;
  esac
fi

# 某一份的桩进程：pid 文件那条 + 命令行那条，去重。systemd 起的那条也带
# --config <路径>，所以命令行这条对两种形态都管用（没 pgrep 的机器只看 pid 文件）。
pids_of() { # $1=配置文件 $2=状态目录
  _c="$1"; _s="$2"; _list=""; _seen=" "
  # 坐标为空（--root-prefix 时「另一形态」就是不成立）就直接返回：
  # 空串会让模式变成 "stubd --config "，那会命中**所有**桩进程，等于把宿主那台当成对象。
  if [ -z "$_c" ]; then return 0; fi
  if [ -f "$_s/stubd.pid" ]; then
    _p=$(LC_ALL=C tr -dc '0-9' < "$_s/stubd.pid" 2>/dev/null || true)
    if [ -n "$_p" ] && kill -0 "$_p" 2>/dev/null; then _list="$_list $_p"; fi
  fi
  if command -v pgrep >/dev/null 2>&1; then
    for _p in $(pgrep -f "stubd --config $_c" 2>/dev/null || true); do
      if [ "$_p" = "$$" ]; then continue; fi
      if kill -0 "$_p" 2>/dev/null; then _list="$_list $_p"; fi
    done
  fi
  for _p in $_list; do
    case "$_seen" in *" $_p "*) continue ;; esac
    _seen="$_seen $_p "
    printf '%s\n' "$_p"
  done
  return 0
}
scope_pids() { pids_of "$1" "$2" | tr '\n' ' ' | sed 's/[[:space:]]*$//'; }
alive_desc() {
  _ap=$(scope_pids "$1" "$2")
  if [ -n "$_ap" ]; then printf '在跑（pid %s）' "$(printf '%s' "$_ap" | tr ' ' ',')"; else printf '没在跑'; fi
  return 0
}
sec_prefix() { printf '%s' "$1" | cut -c1-8; }

# ---------------- 0.6) 原地升级：换正在跑的那条路径，然后按原形态重启 ----------------
# 桩自己触发自动更新时走这条（中心下发升级命令 → 桩下载并校验产物 → 跑这条）。它只管三件事：
#   1) 把包里的新二进制换到**正在跑的那条可执行文件路径**上（路径一字不改）；
#   2) 按这台原本的形态重启那一条（常驻服务就 restart，后台进程就 setsid nohup 同一条路径）；
#   3) 除此之外什么都不动：不写配置、不注册、不发单元、不动状态目录。
# 为什么不复用下面 1)~6) 那套完整装机：那套的落点是「形态的标准位」（/usr/local/bin/stubd
# 或 ~/.local/bin/stubd）。而这次要保的是「这台机器上别人是怎么把它拉起来的」——机器上可能
# 有 run.sh、容器 CMD、外部看门狗、计划任务按**原路径**再把它拉起来，路径一挪，它们第二天
# 起的还是旧的那份：中心看到版本号升了、机器上跑的却还是老程序，比不更新更糟。
# 宁可在这里重复几十行启停代码，也不去改那套被实测打磨过的装机分支（改错的代价是全量装机）。
if [ "$INPLACE" = "1" ]; then
  die_ip() { printf '[err] %s\n' "$1" >&2; exit 1; }
  die_ip_arg() { printf '[err] %s\n' "$1" >&2; exit 2; }

  # ---- 参数：路径只能由「正在跑的那个桩」给（它知道自己的 exe 与配置在哪），猜不得 ----
  if [ "$UPDATE" != "1" ]; then
    die_ip_arg "--in-place 只在 --update 时用：原地升级就是把正在跑的那份换掉，不是首装"
  fi
  if [ -n "$ROOT_PREFIX" ] || [ "$UNINSTALL" = "1" ] || [ "$NEW_IDENTITY" = "1" ] \
     || [ -n "$SETUP_KEY" ] || [ -n "$SECRET" ] || [ -n "$ACCOUNT" ] || [ -n "$NAME" ] || [ -n "$DEVICE" ]; then
    die_ip_arg "--in-place 只换二进制：不能同时带 --root-prefix / --uninstall / --new-identity / --setup-key / --secret / --account / --name / --device（那些是装机参数，会动身份）"
  fi
  [ -n "$INPLACE_BIN" ] || die_ip_arg "--in-place 要配 --bin-path <正在跑的那条可执行文件路径>"
  [ -n "$INPLACE_CFG" ] || die_ip_arg "--in-place 要配 --config-path <那份 config.toml>（拿它认进程，也拿它重启）"
  case "$INPLACE_BIN" in /*) : ;; *) die_ip_arg "--bin-path 要是绝对路径：$INPLACE_BIN" ;; esac
  case "$INPLACE_CFG" in /*) : ;; *) die_ip_arg "--config-path 要是绝对路径：$INPLACE_CFG" ;; esac
  case "$(basename "$INPLACE_BIN")" in stubd|stubd.exe) : ;; *)
    die_ip_arg "--bin-path 的名字得是 stubd（这台在跑的那份），给的是 $(basename "$INPLACE_BIN")" ;;
  esac
  [ -f "$INPLACE_BIN" ] || die_ip "这台没有 $INPLACE_BIN 这个文件：原地升级没有对象（进程可能已经退出，或路径给错了）"
  [ -x "$INPLACE_BIN" ] || die_ip "$INPLACE_BIN 不可执行：不像是正在跑的那份"
  [ -f "$INPLACE_CFG" ] || die_ip "读不到配置 ${INPLACE_CFG}：不动任何东西"
  case "$INPLACE_BIN" in
    "$HERE"/*) die_ip "--bin-path 指到了解包目录里（${HERE}）：那是这次下载来的新包，不是这台在跑的那份" ;;
  esac
  # 目录不可写就直接停：跑一半才发现权限不够，会把这台停在「旧文件已改名、新文件没落地」的半路。
  _bindir="$(dirname "$INPLACE_BIN")"
  [ -w "$_bindir" ] || die_ip "换不了 ${INPLACE_BIN}：目录 $_bindir 这台机器上的当前用户写不动（常驻服务那份得用 root 升级：sudo sh $0 --update --in-place --bin-path $INPLACE_BIN --config-path ${INPLACE_CFG}）"

  # ---- 身份：读不出 link_secret 就别动。换身份比不更新糟得多（中心那边会多出台机器） ----
  IP_SECRET_ST=0
  toml_get link_secret "$INPLACE_CFG" || IP_SECRET_ST=$?
  case "$IP_SECRET_ST" in
    2) die_ip "$INPLACE_CFG 里有不止一条 link_secret：哪条生效判定不了，原地升级不猜" ;;
    3) die_ip "$INPLACE_CFG 里的 link_secret 行读不出取值（没引号 / 引号没闭合）：不动任何东西" ;;
    1) die_ip "$INPLACE_CFG 里没有 link_secret：这台还没身份，原地升级不该跑（首装用带 --setup-key 的那句）" ;;
    *) : ;;
  esac

  # ---- 新二进制先自检，再动旧文件：架构不对 / 包坏了就原样退出，进程照旧跑 ----
  [ -x "$BIN" ] || die_ip "包里没有可执行的 bin/stubd（${BIN}）：下载没解出来？"
  if ! "$BIN" --config "$INPLACE_CFG" --print-paths >/dev/null 2>&1; then
    die_ip "包里的新二进制读不通 ${INPLACE_CFG}（架构不对 / 包坏了 / 配置改坏了）：一样没动，这台还在跑旧版本"
  fi

  # ---- 日志与 pid 落在哪：配置里写的 state_dir 优先，否则按这台是哪一级取默认 ----
  IP_STATE=""
  if toml_get state_dir "$INPLACE_CFG"; then IP_STATE="$TOML_VAL"; fi
  if [ -z "$IP_STATE" ]; then
    case "$INPLACE_CFG" in
      /etc/stubd/*|/etc/stubd/*/*|/usr/local/etc/stubd/*) IP_STATE="/var/lib/stubd" ;;
      *) IP_STATE="${XDG_STATE_HOME:-$HOME/.local/share}/stubd" ;;
    esac
  fi

  # 这条路径 + 这份配置的那个进程是谁：可能零个（桩已经自己退了），也可能因为看门狗多开着一两个。
  # 只按 pid 文件找不够：外部看门狗（run.sh / 容器 CMD / 计划任务）拉起的那份没有 pid 文件，
  # 杀不到它 —— 「重启」之后就变成两个同 link_secret 的隧道在中心互相顶，比不更新更难查。
  ip_pids() {
    _il=""; _is=" "
    for _pf in "$IP_STATE/stubd.pid" "/var/lib/stubd/stubd.pid" \
               "${XDG_STATE_HOME:-$HOME/.local/share}/stubd/stubd.pid"; do
      if [ -f "$_pf" ]; then
        _p=$(LC_ALL=C tr -dc '0-9' < "$_pf" 2>/dev/null || true)
        if [ -n "$_p" ] && kill -0 "$_p" 2>/dev/null; then _il="$_il $_p"; fi
      fi
    done
    # 命令行那条：argv[0] 得是桩（别把调用方 sh / grep 自己算进来），且带着这份配置。
    if [ -d /proc ]; then
      for _d in /proc/[0-9]*; do
        _p=${_d#/proc/}
        # 跳过我自己和派生我的那个桩（第一步已经停过它了；第二步才动它）。
        # PID 1 **不**跳过：容器里「这条桩就是 PID 1」是最常见的形态之一，
        # 认不出它反而会另起一份、两条隧道打架。怎么处理见下面重启那段。
        if [ "$_p" = "$$" ]; then continue; fi
        if [ "$_p" = "$PPID" ] && [ "$_p" != "1" ]; then continue; fi
        [ -r "$_d/cmdline" ] || continue
        _a0=$(LC_ALL=C tr '\0' '\n' < "$_d/cmdline" 2>/dev/null | LC_ALL=C sed -n '1p')
        case "$_a0" in "$INPLACE_BIN"|*/stubd|*/stubd.exe|stubd) : ;; *) continue ;; esac
        # 带着**别的** --config 的是另一份桩（一台机器多份时别误杀），跳过。
        _cl=$(LC_ALL=C tr '\0' ' ' < "$_d/cmdline" 2>/dev/null)
        case "$_cl" in
          *--config*"$INPLACE_CFG"*) : ;;
          *"--config=$INPLACE_CFG"*) : ;;
          *--config*) continue ;;
          *) : ;;   # 没写 --config 的就是默认配置那份；本机的默认配置正是我们手里这份
        esac
        _il="$_il $_p"
      done
    elif command -v pgrep >/dev/null 2>&1; then
      for _p in $(pgrep -f "stubd --config $INPLACE_CFG" 2>/dev/null || true); do
        if [ "$_p" != "$$" ] && kill -0 "$_p" 2>/dev/null; then _il="$_il $_p"; fi
      done
    fi
    for _p in $_il; do
      case "$_is" in *" $_p "*) continue ;; esac
      _is="$_is $_p "
      printf '%s\n' "$_p"
    done
    return 0
  }

  # ---- 换文件：路径不变，靠两次同目录 rename ----
  # 正在运行的可执行文件**不能写**（ETXTBSY），但**可以改名**：旧的挪成 .old，新的以同目录
  # rename 顶到原位（rename 是原子的）。已经在跑的进程拿着旧 inode 活到自己退出为止。
  # .old 留着当 rollback 材料，由新桩下次启动清扫（src/update.rs::sweep_old_binary）。
  ip_swap() {
    if cmp -s "$BIN" "$INPLACE_BIN"; then
      printf '[i ] %s 已经是这次要的版本了，不用再换文件\n' "$INPLACE_BIN"
      return 0
    fi
    _old="$INPLACE_BIN.old"
    if ! mv -f "$INPLACE_BIN" "$_old"; then
      die_ip "旧的那份改不成 ${_old}：路径保不住了，一样没动，这台还在跑旧版本"
    fi
    if ! install -m 755 "$BIN" "$INPLACE_BIN"; then
      mv -f "$_old" "$INPLACE_BIN" 2>/dev/null \
        || printf '[!] 回滚也失败：$INPLACE_BIN 现在没有文件，旧的还在 %s —— 先手动 mv 回去\n' "$_old" >&2
      die_ip "新的没落到 ${INPLACE_BIN}（已把旧的那份放回原位）：这台还在跑旧版本"
    fi
    printf '[ok] 原地换好：%s（旧的那份留在 %s，新桩启动时会扫掉）\n' "$INPLACE_BIN" "$_old"
    return 0
  }

  ip_swap

  # 第一步（桩在前台等结果）：只落文件，不碰进程 —— 失败信息才能回给中心。
  if [ "$NO_START" = "1" ]; then
    printf '[i ] --no-start：进程没动，这台**还在跑旧版本**；重启后才换成新的\n'
    exit 0
  fi

  # ---- 第二步：按这台原本的形态重启「这一条」，不换成别的形态 ----
  IPS_PIDS="$(ip_pids | tr '\n' ' ')"
  IPS_UNIT=""
  if [ -n "$IPS_PIDS" ]; then
    # 这个进程是谁管的：cgroup 里那个 .service 就是它的重启出口（systemd 起的桩一定有）。
    _first=$(printf '%s' "$IPS_PIDS" | cut -d' ' -f1)
    if [ -r "/proc/$_first/cgroup" ]; then
      IPS_UNIT=$(LC_ALL=C grep -o '[A-Za-z0-9_.@-]*\.service' "/proc/$_first/cgroup" 2>/dev/null | LC_ALL=C sed -n '1p')
    fi
  fi

  if [ -n "$IPS_UNIT" ]; then
    # 常驻服务形态：单元里的 ExecStart 指的就是这条路径，我们只换了文件，所以 restart 就够。
    printf '[i ] 这台是常驻服务（%s）：restart 它，路径不变\n' "$IPS_UNIT"
    if ! systemctl restart "$IPS_UNIT"; then
      die_ip "systemctl restart $IPS_UNIT 没成功（多半不是 root）：文件已经就位，重启这条进程就是新版本 —— sudo systemctl restart $IPS_UNIT"
    fi
    sleep 1
    if [ -n "$(ip_pids)" ]; then
      printf '[ok] 服务已重启（pid %s），版本：见中心侧节点列表\n' "$(ip_pids | tr '\n' ',' | sed 's/,$//')"
      exit 0
    fi
    die_ip "restart 之后没看到在跑的桩：查 systemctl status $IPS_UNIT"
  fi

  # 后台进程形态（没 systemd 的容器 / LXC / WSL，或用户自己 nohup 起的）：
  # 先把旧的停干净（含看门狗起的、没有 pid 文件的那些），再按**同一条路径 + 同一份配置**拉起。

  # 特例：这条桩就是 PID 1 —— 容器里 CMD 直接跑桩最常见。不杀它：杀了容器就没了，
  # 我们自己也跟着没，升级反而变成一次事故；也不另起一份（同一个 link_secret 起两条
  # 隧道会互相抢中心侧的连接）。文件已在原位换好，容器按自己的重启策略重开就是新版本。
  _init=0
  for _p in $IPS_PIDS; do
    if [ "$_p" = "1" ]; then _init=1; fi
  done
  if [ "$_init" = "1" ]; then
    printf '[i ] 这条桩是容器里的 PID 1：不杀它（杀了容器就没了），也不另起一份\n'
    printf '[ok] 新版本已在原位 %s：容器重开（docker restart / 重建部署）就是新版本\n' "$INPLACE_BIN"
    exit 0
  fi

  if [ -n "$IPS_PIDS" ]; then
    for _p in $IPS_PIDS; do
      printf '[i ] 停掉旧的桩进程：pid %s\n' "$_p"
      kill "$_p" 2>/dev/null || true
    done
    _wait=0
    while [ "$_wait" -lt 10 ]; do
      _wait=$((_wait + 1))
      sleep 1
      # 写成 if 而不是 `[ -z "$(ip_pids)" ] && break`：脚本开头是 set -eu，条件不成立时
      # 那条顶层 AND 语句返回非零，errexit 会在还没停干净的时候就把脚本打死。
      if [ -z "$(ip_pids)" ]; then break; fi
    done
    _left="$(ip_pids)"
    if [ -n "$_left" ]; then
      for _p in $_left; do kill -9 "$_p" 2>/dev/null || true; done
      sleep 1
    fi
  fi

  # 停完之后再看一眼：外部看门狗可能已经抢先把新的拉起来了 —— 那就别再另起一份。
  _now="$(ip_pids)"
  if [ -n "$_now" ]; then
    printf '[ok] 已经有桩在跑（pid %s）：多半是这台的看门狗先一步按原路径拉起来的，不再另起一份\n' "$(printf '%s' "$_now" | tr ' ' ',')"
    exit 0
  fi

  mkdir -p "$IP_STATE" 2>/dev/null || true
  IP_LOG="$IP_STATE/stubd.log"; IP_PID="$IP_STATE/stubd.pid"
  if command -v setsid >/dev/null 2>&1; then
    setsid nohup "$INPLACE_BIN" --config "$INPLACE_CFG" >>"$IP_LOG" 2>&1 &
  else
    nohup "$INPLACE_BIN" --config "$INPLACE_CFG" >>"$IP_LOG" 2>&1 &
  fi
  # 确认「按原路径拉起来了」用命令行而不是 $!：setsid 在某些情况下会先 fork 一次，
  # $! 那个 pid 当场就没了、进程却活得好好的 —— 只盯 $! 会把成功报成失败。
  _run=""; _i=0
  while [ "$_i" -lt 4 ]; do
    _i=$((_i + 1))
    sleep 1
    _run=$(ip_pids | tr '\n' ' ' | sed 's/[[:space:]]*$//')
    if [ -n "$_run" ]; then break; fi
  done
  if [ -n "$_run" ]; then
    _ip_first=$(printf '%s' "$_run" | cut -d' ' -f1)
    if ! echo "$_ip_first" > "$IP_PID" 2>/dev/null; then
      printf '[!] pid 文件写不进 %s：这次的进程没人记账，重启这台得自己再拉一次\n' "$IP_PID" >&2
    fi
    printf '[ok] 已按原路径后台拉起（pid %s）：%s --config %s；日志：%s\n' \
      "$(printf '%s' "$_run" | tr ' ' ',')" "$INPLACE_BIN" "$INPLACE_CFG" "$IP_LOG"
    _n=0
    for _p in $_run; do _n=$((_n + 1)); done
    if [ "$_n" -gt 1 ]; then
      printf '[!] 注意：现在同时有 %d 个桩进程在跑（%s）——这台上有别的拉起方式，去查一下，同一条 link_secret 会互相顶隧道\n' "$_n" "$(printf '%s' "$_run" | tr ' ' ',')" >&2
    fi
    exit 0
  fi
  printf '[err] 新的起来又退了（pid %s 不在了）——这台现在没有桩在跑。%s 最后几行：\n' "$_newpid" "$IP_LOG" >&2
  if [ -s "$IP_LOG" ]; then tail -n 8 "$IP_LOG" >&2; else echo "[err] （日志是空的）" >&2; fi
  rm -f "$IP_PID" 2>/dev/null || true
  exit 1
fi

OTH_PRESENT=0
for _f in "$OTH_CFG" "$OTH_BIN" "$OTH_UNIT"; do
  if [ -e "$_f" ]; then OTH_PRESENT=1; fi
done
if [ "$(uname -s)" = "Darwin" ] && [ -e "$INST_PLIST" ] && [ "$SYSTEM" != "1" ]; then
  OTH_PRESENT=1
fi

OTH_SECRET=""; OTH_SECRET_ST=1
if [ "$OTH_PRESENT" = "1" ]; then
  toml_get link_secret "$OTH_CFG" || OTH_SECRET_ST=$?
  OTH_SECRET="$TOML_VAL"
  if is_placeholder_secret "$OTH_SECRET"; then OTH_SECRET=""; fi
  case "$OTH_SECRET_ST" in
    2) die_value "另一形态那份配置（${OTH_CFG}）里有不止一条 link_secret：哪条生效判定不了，也不会挑一条搬进 ${CFG}。先删掉重复的那行再装（本次没装、没改任何文件）。" ;;
    3) die_value "另一形态那份配置（${OTH_CFG}）里有 link_secret 这行但读不出取值（没引号 / 引号没闭合 / 引号后还有别的东西）。不猜、也不挪 —— 猜错等于这台换了身份。先修好那个文件（本次没装、没改任何文件）。" ;;
    *) : ;;
  esac
fi

# 该留哪条身份：正在跑的那一份赢（中心认的就是它，历史结算也接在它身上）；
# 都没跑就看配置文件谁新近改过；再平手就留目标形态这条。
# 目标那一份的 link_secret 要在这里自己读一遍，不能等下面第 1 步：第 1 步排在 0.5) 后面，
# 到那一步 CFG_SECRET 才被填上，probe 拿到的一直是空值 —— 于是「两份各有一枚、挑该留的那枚」
# 这条判断根本走不到，留下的会是另一形态那条（gpu-dev 那种：把 0.1.25 的旧身份留下、把正在跑的
# 那条扔了，正好反了）。读不出 / 重复留给第 1 步去 die（那边话术完整），这里只当「认不出」。
PRB_SECRET=""; _pr_st=1
if [ -f "$CFG" ]; then
  toml_get link_secret "$CFG" || _pr_st=$?
  PRB_SECRET="$TOML_VAL"
  if is_placeholder_secret "$PRB_SECRET"; then PRB_SECRET=""; fi
fi
case "$_pr_st" in 2|3) PRB_SECRET="" ;; esac
unset _pr_st

SAME_IDENTITY=0; DUAL_CONFLICT=0; KEEP_SECRET=""; KEEP_WHY=""
LOSE_SECRET=""
OTH_PIDS=$(scope_pids "$OTH_CFG" "$OTH_STATE")
TGT_PIDS=$(scope_pids "$CFG" "$STATE_DIR")
if [ "$OTH_PRESENT" = "1" ]; then
  if [ -n "$PRB_SECRET" ] && [ -n "$OTH_SECRET" ]; then
    if [ "$PRB_SECRET" = "$OTH_SECRET" ]; then
      SAME_IDENTITY=1
    else
      DUAL_CONFLICT=1
      if [ -n "$OTH_PIDS" ] && [ -z "$TGT_PIDS" ]; then
        KEEP_SECRET="$OTH_SECRET"; KEEP_WHY="正在跑的那一份（另一形态）"
      elif [ -n "$TGT_PIDS" ] && [ -z "$OTH_PIDS" ]; then
        KEEP_SECRET="$CFG_SECRET"; KEEP_WHY="正在跑的那一份（本次要装的位置）"
      elif [ "$OTH_CFG" -nt "$CFG" ]; then
        KEEP_SECRET="$OTH_SECRET"; KEEP_WHY="配置文件更新近的一份（两边都没在跑）"
      else
        KEEP_SECRET="$PRB_SECRET"; KEEP_WHY="配置文件更新近的一份（两边都没在跑）"
      fi
      if [ "$KEEP_SECRET" = "$OTH_SECRET" ]; then LOSE_SECRET="$PRB_SECRET"; else LOSE_SECRET="$OTH_SECRET"; fi
    fi
  elif [ -z "$PRB_SECRET" ] && [ -n "$OTH_SECRET" ]; then
    KEEP_SECRET="$OTH_SECRET"; KEEP_WHY="只有另一形态那份有身份"
  fi
fi

if [ "$OTH_PRESENT" = "1" ]; then
  {
    printf '[!!] 这台已经有桩了：%s 形态装过一份，本次要装的是%s形态。\n' "$OTH_SCOPE" "$TGT_SCOPE"
    printf '     %s：可执行 %s，配置 %s（%s）\n' "$OTH_SCOPE" "$OTH_BIN" "$OTH_CFG" "$(alive_desc "$OTH_CFG" "$OTH_STATE")"
    if [ -n "$OTH_UNIT" ] && [ -f "$OTH_UNIT" ]; then
      printf '       还挂着服务单元：%s\n' "$OTH_UNIT"
    fi
    printf '     %s：可执行 %s，配置 %s（%s）\n' "$TGT_SCOPE" "$DEST_BIN" "$CFG" "$(alive_desc "$CFG" "$STATE_DIR")"
  }
  if [ "$DUAL_CONFLICT" = "1" ]; then
    {
      printf '[!!] 两份的 link_secret 不是同一条 —— 中心那边这就是两台机器。\n'
      printf '     %s那条开头 %s…，%s那条开头 %s…\n' "$OTH_SCOPE" "$(sec_prefix "$OTH_SECRET")" "$TGT_SCOPE" "$(sec_prefix "$PRB_SECRET")"
      printf '     留的是开头 %s… 那条，判据：%s。\n' "$(sec_prefix "$KEEP_SECRET")" "$KEEP_WHY"
      printf '     另一条（开头 %s…）在中心那边会留在离线节点里：要清就在中心的节点页删掉它，\n' "$(sec_prefix "$LOSE_SECRET")"
      printf '     留着也只是历史记录，不会再有结算（它不再连中心）。\n'
    } >&2
  elif [ "$SAME_IDENTITY" = "1" ]; then
    printf '[i ] 另一形态那份用的是同一条 link_secret（同一个节点）：停掉它、挪走它的可执行文件与单元，不留两个进程。\n'
  elif [ -z "$PRB_SECRET" ] && [ -n "$OTH_SECRET" ]; then
    # 本次这个位置全新、身份在另一形态那儿：沿用那枚，不在新位置现生成第二枚。
    # 现生成的后果是中心那边多一台（旧那份的渠道、历史结算、逐模型供给选择全接不上）。
    printf '[i ] 只有另一形态那枚有身份：本次沿用开头 %s… 那条，不在新位置现生成第二枚。\n' "$(sec_prefix "$OTH_SECRET")"
  elif [ -z "$OTH_SECRET" ]; then
    printf '[i ] 另一形态那份没有 link_secret（没登记过的残留）：一并停掉挪走。\n'
  fi
fi

# 非 root 撞上「另一形态是系统级、这份没登记过」：这份要现生成一枚 link_secret，
# 中心那边就会多出一台机器，而系统级那份还带着它自己的身份在跑 —— 这时候装成功
# 比装失败更坏。硬停，给出路。
if [ "$OTH_PRESENT" = "1" ] && [ "$NO_TAKEOVER" = "0" ] && [ "$OTH_SCOPE" = "系统级" ] && [ "$(id -u)" != "0" ]; then
  {
    printf '[err] 这台已经有系统级的桩（%s / %s），而这次不带 root：那一份摘不掉。\n' "$OTH_CFG" "$SYS_BIN" >&2
    printf '      接着装下去 = 中心那边多出一台机器（两份各自一枚 link_secret），所以本次停手。\n' >&2
    printf '      要把它接过来（沿用它那枚 link_secret，只换程序）：sudo 重跑本脚本，不带 --run。\n' >&2
    printf '      确实要两台并存（少见）：再加 --no-takeover。\n' >&2
    printf '      本次没装、没改任何文件。\n' >&2
  }
  exit 2
fi

# 只读探测到此为止。真动手（停进程 / 摘单元 / 挪配置）在 5) 落盘之前，见 takeover_apply。
takeover_apply() {
  if [ "$OTH_PRESENT" = "1" ] && [ "$NO_TAKEOVER" = "0" ]; then
    _op=$(scope_pids "$OTH_CFG" "$OTH_STATE")
    if [ -n "$_op" ]; then
      printf '[i ] 先停掉%s形态还在跑的桩进程：%s\n' "$OTH_SCOPE" "$(printf '%s' "$_op" | tr ' ' ',')"
      for _p in $_op; do kill "$_p" 2>/dev/null || true; done
      _i=0
      while [ "$_i" -lt 5 ]; do
        _i=$((_i + 1)); _left=""
        for _p in $_op; do
          if kill -0 "$_p" 2>/dev/null; then _left="$_left $_p"; fi
        done
        if [ -z "$_left" ]; then break; fi
        sleep 1
      done
      if [ -n "$_left" ]; then
        printf '[!] 收到 TERM 还没退的：%s —— 本次对它 kill -9。\n' "$(printf '%s' "$_left" | tr ' ' ',')" >&2
        for _p in $_left; do kill -9 "$_p" 2>/dev/null || true; done
      fi
    fi
    if [ "$OTH_SCOPE" = "系统级" ] && [ "$(id -u)" = "0" ]; then
      if have_systemd; then
        systemctl disable --now satnet-stubd >/dev/null 2>&1 || true
        rm -f "$INST_UNIT" 2>/dev/null || true
        systemctl daemon-reload >/dev/null 2>&1 || true
        printf '[i ] 已摘掉系统级单元（%s）。\n' "$INST_UNIT"
        if [ -d "$ROOT_PREFIX/etc/systemd/system/satnet-stubd.service.d" ]; then
          printf '[!] 还有个 drop-in 目录没动：%s（要留就留着，要清就 rm -rf 它）\n' "$ROOT_PREFIX/etc/systemd/system/satnet-stubd.service.d" >&2
        fi
      elif [ "$(uname -s)" = "Darwin" ] && [ -e "$INST_PLIST" ]; then
        launchctl bootout system/com.satnet.stubd 2>/dev/null || launchctl remove com.satnet.stubd 2>/dev/null || true
        rm -f "$INST_PLIST" 2>/dev/null || true
        printf '[i ] 已摘掉 LaunchDaemon（%s）。\n' "$INST_PLIST"
      fi
      rm -f "$SYS_BIN" 2>/dev/null || true
      printf '[i ] 已删掉%s的可执行文件：%s\n' "$OTH_SCOPE" "$SYS_BIN"
    elif [ "$OTH_SCOPE" = "系统级" ]; then
      printf '[!] 摘不掉系统级那一份（不是 root）：%s / %s —— 手动：sudo systemctl disable --now satnet-stubd && sudo rm -f %s %s\n' "$OTH_CFG" "$SYS_BIN" "$INST_UNIT" "$SYS_BIN" >&2
    else
      if [ -e "$OTH_BIN" ]; then
        if rm -f "$OTH_BIN" 2>/dev/null; then
          printf '[i ] 已删掉%s的可执行文件：%s\n' "$OTH_SCOPE" "$OTH_BIN"
        else
          printf '[!] 删不掉 %s（不是这个目录的主人？）：sudo rm -f %s\n' "$OTH_BIN" "$OTH_BIN" >&2
        fi
      fi
    fi
    rm -f "$OTH_STATE/stubd.pid" 2>/dev/null || true
    if [ -f "$OTH_CFG" ]; then
      _moved="$OTH_CFG.takeover-$(date +%Y%m%d-%H%M%S)"
      if mv "$OTH_CFG" "$_moved" 2>/dev/null; then
        printf '[i ] 那份配置挪开了（没删，里面那条 link_secret 还在）：%s\n' "$_moved"
        # 挪开的是**整份**配置：link_secret 我们已经接手，但 [[channels]]（引擎 base + key）、
        # name、models 这些本次新写的配置里没有。不吭声就等于让用户第二天发现「引擎没了」。
        if grep -q '^\[\[channels\]\]' "$_moved" 2>/dev/null \
           && ! { [ -f "$CFG" ] && grep -q '^\[\[channels\]\]' "$CFG"; }; then
          printf '[i ] 那份里还有 [[channels]]（上游引擎那条），本次写的配置里没有 —— 照这条抄过去：\n'
          # sed 那段程序文本走参数，不走格式串：写在一起时单引号提前闭合，$p 就被当成变量
          # （set -u 底下直接 p: parameter not set，整条安装在接管中途 exit 2）。
          printf "     sed -n '%s' %s >> %s\n" '/^\[\[channels\]\]/,$p' "$_moved" "$CFG"
        fi
      else
        printf '[!] 那份配置挪不动：%s —— 本次仍以%s的配置为准；要清就手动 mv 它。\n' "$OTH_CFG" "$CFG" >&2
      fi
    fi
    printf '[i ] 两边的状态目录都留着（账本与链路证据在这儿）：%s / %s\n' "$OTH_STATE" "$STATE_DIR"
  elif [ "$OTH_PRESENT" = "1" ]; then
    {
      printf '[!] --no-takeover：%s形态那份没动（%s / %s）。\n' "$OTH_SCOPE" "$OTH_CFG" "$OTH_BIN" >&2
      if [ -n "$OTH_SECRET" ]; then
        printf '[!]   本次这份沿用的是它那枚 link_secret（开头 %s…）：两边同一枚 = 中心那边同一个节点接两次，\n' "$(sec_prefix "$OTH_SECRET")" >&2
        printf '[!]   只能有一份在跑。真要两台并存，本次这份得带自己的 --secret（中心那边先给这台建好档案）。\n' >&2
      else
        printf '[!]   那份没有 link_secret（没登记过的残留），中心那边看不到它；留着只是一份没人用的文件。\n' >&2
      fi
    }
  fi
  # 同一形态的后台进程也要停：start_background 看见 pid 文件在就直接报「已经在跑」，
  # 于是升级完跑着的还是旧二进制 —— 磁盘新的、进程旧的，这种最容易被当成「升级没用」。
  if [ "$RUN" = "1" ] && [ "$NO_START" = "0" ] && [ "$SYSTEM" != "1" ]; then
    _tp=$(scope_pids "$CFG" "$STATE_DIR")
    if [ -n "$_tp" ]; then
      printf '[i ] 停掉本形态还在跑的桩进程（换完二进制重新起）：%s\n' "$(printf '%s' "$_tp" | tr ' ' ',')"
      for _p in $_tp; do kill "$_p" 2>/dev/null || true; done
      _i=0
      while [ "$_i" -lt 5 ]; do
        _i=$((_i + 1)); _left=""
        for _p in $_tp; do
          if kill -0 "$_p" 2>/dev/null; then _left="$_left $_p"; fi
        done
        if [ -z "$_left" ]; then break; fi
        sleep 1
      done
      if [ -n "$_left" ]; then
        for _p in $_left; do kill -9 "$_p" 2>/dev/null || true; done
      fi
      rm -f "$STATE_DIR/stubd.pid" 2>/dev/null || true
    fi
  elif [ "$NO_START" = "1" ]; then
    _tp=$(scope_pids "$CFG" "$STATE_DIR")
    if [ -n "$_tp" ]; then
      printf '[i ] --no-start：只落文件，没停还在跑的桩（pid %s）—— 进程里跑的还是换掉之前那份二进制。\n' "$(printf '%s' "$_tp" | tr ' ' ',')"
    fi
  fi
  return 0
}

# 沿用另一形态那条身份：下面 1) 里的 SECRET 走这条路，不现生成第二枚。
if [ -n "$KEEP_SECRET" ] && [ "$KEEP_SECRET" != "$PRB_SECRET" ]; then
  SECRET="$KEEP_SECRET"
  ADOPTED=1
  SECRET_SRC="沿用另一形态那条身份（${OTH_CFG}，${KEEP_WHY}）"
fi

# ---------------- 1) 先把身份凑齐：account + link_secret ----------------
# 这一步在任何安装动作之前：缺参数时不装文件、不建用户、不注册单元、不 enable、不启动。
# 读已有配置一律走 toml_get：单引号/双引号/行首空白都认；键重复或值读不出直接非 0 退出，
# 绝不「当成没有」然后现场生成一个 —— 换 link_secret 等于换一台节点。
CFG_ACCOUNT=""; CFG_ACCOUNT_ST=1
CFG_SECRET=""; CFG_SECRET_ST=1
toml_get account "$CFG" || CFG_ACCOUNT_ST=$?
CFG_ACCOUNT="$TOML_VAL"
toml_get link_secret "$CFG" || CFG_SECRET_ST=$?
CFG_SECRET="$TOML_VAL"
case "$CFG_ACCOUNT_ST" in
  2) die_value "$CFG 里 account 出现了不止一次：哪条生效判定不了。先人工删掉多余的一行再重跑（本次没装、没改任何文件）。" ;;
  3) die_value "$CFG 里的 account 读不出（TOML 的值要用引号包住，一行一个键）。人工修好再重跑（本次没装、没改任何文件）。" ;;
esac
case "$CFG_SECRET_ST" in
  2) die_value "$CFG 里 link_secret 出现了不止一次：哪条生效判定不了，不敢猜。先人工删掉多余的一行再重跑（本次没装、没改任何文件、不会换身份）。" ;;
  3) die_value "$CFG 里已有 link_secret，但这一行读不出（TOML 的值要用引号包住，一行一个键）。人工改好这一行再重跑：本次不会覆盖它、不会换身份。" ;;
esac
if is_placeholder_account "$CFG_ACCOUNT"; then CFG_ACCOUNT=""; fi
if is_placeholder_secret "$CFG_SECRET"; then CFG_SECRET=""; fi

# 「这一行被注释掉了」不等于「这台机器没有身份」。toml_get 按 TOML 的语义把注释行排除
# （对的：注释行确实不赋值），但对 link_secret 来说后果是另一头的：值还留在文件里，
# 说明这台机器有过档案，往下走会现场生成一枚新的 —— 中心眼里那就是一台新节点，
# 旧档案（历史结算、渠道行、逐模型的供给选择）接不上，而它在中心侧只是软删、还在。
# 2026-12-30 实测：本机 link_secret 那行被注释掉（0ef3b113…），重跑安装器现生成了
# 一枚新令牌，桩连中心吃 401「不在中心签发的 roster 里」，node-db55d9df1ef3 那份档案
# 留在归档里。同一枚 secret 去登记会把归档接回来（中心 satnet/nodes.go reviveArchivedNode），
# 所以这里停下来指那条路，而不是替人决定弃档。
COMMENTED_SECRET=$(LC_ALL=C awk -v sq="'" '
    { line = $0; sub(/^[ \t\r]+/, "", line) }
    # 只看节点级那一段：段头（含注释里的）之后的 #link_secret 是某条渠道自己的注释。
    # 这条写成**正则字面量**是有原因的：先前写的是字符串 "^#?[[:space:]]*\["，那个 \[
    # 在 awk 字符串里是未定义转义 —— gawk 警告一声当成 [ ，于是动态正则里剩下一个**没闭合的
    # 字符类**：gawk 直接 fatal、busybox awk 报 bad regex，只有 mawk 宽容放过。
    # 2026-12-31 gpu-dev（Ubuntu，awk = gawk 5.2.1）实测：装到改配置那步整个中断，
    # 报的是「[err] 读 ~/.config/stubd/config.toml 失败（权限 / 磁盘）」，其实是 awk 死了。
    # 这里不插值变量，写正则字面量零代价。packaging/tests/awk-flavour.sh 三种 awk 各跑一遍。
    !sec && line ~ /^#?[[:space:]]*\[/ { sec = 1 }
    sec { next }
    line ~ "^#[[:space:]]*link_secret[[:space:]]*=" {
      v = line; sub(/^#[[:space:]]*link_secret[[:space:]]*=[[:space:]]*/, "", v)
      q = substr(v, 1, 1)
      if (q == "\"" || q == sq) {
        p = index(substr(v, 2), q)
        if (p > 0) { print substr(v, 2, p - 1); exit }
      }
    }
  ' "$CFG" 2>/dev/null || true)
if [ -n "$COMMENTED_SECRET" ] && is_placeholder_secret "$COMMENTED_SECRET"; then
  # 示例配置里那句「请替换成中心发给你的节点令牌」也是注释，但它不是令牌：走第一台机器
  # 的人手上就有这句，把它当成旧身份等于把自己的第一次安装卡住。
  COMMENTED_SECRET=""
fi
if [ -n "$COMMENTED_SECRET" ] && [ -z "$CFG_SECRET" ]; then
  # 认不准形状就退回去：只有「整串像个密钥」（无空格 / 无 CJK / 够长）才算旧身份。
  # 抄了半句话、填了个 hostname 当占位（长度够但形状不对）都不该拦人。
  case "$COMMENTED_SECRET" in
    *[!0-9a-zA-Z._-]*) COMMENTED_SECRET="" ;;
  esac
  [ "${#COMMENTED_SECRET}" -lt "$SECRET_MIN_CHARS" ] && COMMENTED_SECRET=""
fi
if [ -n "$COMMENTED_SECRET" ] && [ "$NEW_IDENTITY" != "1" ]; then
  {
    printf '[err] %s 里 link_secret 那行被注释掉了，但那枚令牌还在文件里（长度 %s，开头 %s…）。\n' \
      "$CFG" "${#COMMENTED_SECRET}" "$(printf '%s' "$COMMENTED_SECRET" | cut -c1-8)" >&2
    printf '      注释掉不等于这台机器没有身份：中心认的就是 link_secret 本身，换一枚 = 另起一台节点。\n' >&2
    printf '      接回原来那份档案（档案被删过也算，同一枚 secret 去登记会把它接回来）：\n' >&2
    printf '        去掉那一行行首的 #，或 --secret '"'"'那一枚值'"'"'，再重跑本脚本\n' >&2
    printf '      确实要弃旧档案、换一枚新的：加 --new-identity 重跑。\n' >&2
    printf '      本次没改配置文件、没装、没启动。\n' >&2
  }
  exit 2
fi

ACCOUNT_SRC="命令行"
if [ -z "$ACCOUNT" ]; then
  ACCOUNT="$CFG_ACCOUNT"
  if [ -n "$ACCOUNT" ]; then ACCOUNT_SRC="已有配置"; fi
fi
if [ -n "$CFG_ACCOUNT" ] && [ -n "$ACCOUNT" ] && [ "$ACCOUNT" != "$CFG_ACCOUNT" ]; then
  # 换账号但 token 不变：中心按「token 属于哪个账号」认收益归属，这种组合会被拒。
  # 与其装完让日志里刷一串 401，不如在这里停下并说清楚下一步。
  if [ -z "$SECRET" ] || [ "$SECRET" = "$CFG_SECRET" ]; then
    {
      printf '[err] %s 里已有 account=%s，这次传的却是 --account %s。\n' "$CFG" "$CFG_ACCOUNT" "$ACCOUNT" >&2
      printf '      换账号但保留旧 link_secret 不算「重新归属」：中心按 token 的归属认收益，会直接拒掉。\n' >&2
      printf '      --account 早已废弃，它改不了归属：归属只由 --setup-key（中心 API 密钥）决定。\n' >&2
      printf '      要把这台机器挪到别的账号：先在中心把这个节点删掉，再用新账号的密钥**加一把新\n' >&2
      printf '      link_secret**重跑 —— 删节点不换身份，同一枚 secret 接回来还是原账号那份档案，\n' >&2
      printf '      新账号的密钥撞上会被直接拒：\n' >&2
      printf '          sudo ./install.sh --system --setup-key <新账号的 sk-…> --secret <新的 64 位十六进制>\n' >&2
      printf '      想保留原账号就别带 --account（配置文件里那条会自动复用）。本次没装、没改任何文件。\n' >&2
    }
    exit 2
  fi
  # 换账号 + 中心为新账号新签的 token：这是「新节点接入」，不是原节点改归属 —— 能做，
  # 但旧账号名下的渠道、历史结算不会跟过来，必须让用户知道自己在做哪件事。
  {
    printf '[!] %s 里已有 account=%s，这次换成 --account %s，并同时换了 link_secret。\n' "$CFG" "$CFG_ACCOUNT" "$ACCOUNT" >&2
    printf '    中心会把它当成%s名下的新节点：旧账号的渠道和历史结算不会跟过来，需要在新账号下重新建渠道。\n' "$ACCOUNT" >&2
  }
fi
if is_placeholder_account "$ACCOUNT"; then
  # 示例配置里那句「你的中心用户名」不是账号；照它装上去中心只会 401，
  # 日志里只有一串请求，用户根本看不出是账号没填。
  ACCOUNT=""
fi
if [ -n "$ACCOUNT" ]; then
  # account 已废弃：中心不再按账号名定归属（归属只来自 setup-key）。老脚本还带着它，
  # 不能报错（否则升级变成重装），但要说清楚它不再起作用，免得有人以为改了它就能换归属。
  echo "[i ] --account 已废弃并被忽略：归属由 --setup-key（中心 API 密钥）决定，不在这里改。" >&2
fi
if [ -n "$ACCOUNT" ]; then
  is_safe_value "$ACCOUNT" || die_value "account 不能含双引号、反斜杠或控制字符（当前值会写坏 ${CFG}）"
fi

# 这次是系统级装，但 /etc/stubd 那边没有可读的 link_secret、用户级那份里却有：
# 把那条接过来，绝不在新位置现生成第二条。中心认的是 link_secret 本身，不是文件在
# 哪儿 —— 现生成等于这台机器在中心那边多出一台节点，旧档案的渠道、历史结算、健康
# 记录全接不上（以前「先在容器里用户级跑、后来想装成服务」就是这么堆出重复节点的）。
if [ -z "$SECRET" ] && [ -z "$CFG_SECRET" ] && [ "$SYSTEM" = "1" ] && [ "$CFG" != "$USER_CFG" ] && [ -f "$USER_CFG" ] \
   && { [ "$SCOPED_BY_PREFIX" = "0" ] || case "$USER_CFG" in "$ROOT_PREFIX"/*) true ;; *) false ;; esac; }; then
  _uc_st=0
  toml_get link_secret "$USER_CFG" || _uc_st=$TOML_ST
  case "$_uc_st" in
    0)
      if ! is_placeholder_secret "$TOML_VAL"; then
        SECRET="$TOML_VAL"
        SECRET_SRC="沿用用户级配置（${USER_CFG}）"
        printf '[i ] %s 里没有 link_secret，%s 里有：把它接到 %s，不在新位置现生成第二条身份。\n' "$CFG" "$USER_CFG" "$CFG"
        printf '[i ]   中心认的是 link_secret 本身，不是文件位置 —— 同一条秘密还是同一个节点；\n'
        printf '[i ]   %s 里那行照旧留着（两边同一条，不会拆成两台）。这台还没登记过的话，\n' "$USER_CFG"
        printf '[i ]   重跑时带上 --setup-key（登记用的凭据不跟着搬，它只该待在一处）。\n'
      fi ;;
    2) die_value "用户级配置（${USER_CFG}）里有不止一条 link_secret：判定不了哪条生效，也不会挑一条搬进 ${CFG}。先把那个文件里重复的行删掉（本次没装、没改任何文件）。" ;;
    3) die_value "用户级配置（${USER_CFG}）里有 link_secret 这行但读不出取值（没引号 / 引号没闭合 / 引号后还有别的东西）。不猜、也不搬 —— 猜错等于这台机器换了身份。修好那个文件再装（本次没装、没改任何文件）。" ;;
    *) : ;;   # 1 = 用户级那份也确实没有身份：走下面的现生成
  esac
  unset _uc_st
fi

# 来源标签：0.5) 里沿用另一形态那条身份时已经写好了，别在这儿盖成「命令行」——
# 结尾那句「link_secret 来源：…」是排查「这台怎么换了身份」的第一条线索。
if [ "$ADOPTED" != "1" ]; then SECRET_SRC="命令行"; else SECRET_SRC="${SECRET_SRC:-沿用另一形态那条身份}"; fi
if [ -z "$SECRET" ]; then
  # 只有「配置文件里确实没有可用的 link_secret」才走下面的现场生成；
  # 读不出 / 重复已经在上面非 0 退出了，不会掉到这里。
  SECRET="$CFG_SECRET"
  if [ -n "$SECRET" ]; then SECRET_SRC="已有配置"; fi
elif [ "$ADOPTED" != "1" ] && [ -n "$CFG_SECRET" ] && [ "$SECRET" != "$CFG_SECRET" ]; then
  # 显式传了不同的令牌：只有「中心侧给同一节点 rotate 过令牌」这种情形是对的。
  # 若这个新令牌是中心签给别的账号的，中心按 token 归属会拒掉握手。不猜、不拦，
  # 但把后果说清楚：覆盖之后本机不留旧令牌副本，除非你自己备份过这个文件。
  printf '[warn] %s 里已有 link_secret，这次要用 --secret 传进来的值覆盖它。\n' "$CFG" >&2
  printf '[warn] 只有「管理员在中心侧给同一节点 rotate 了令牌」才是对的；新令牌若属于别的账号，中心会拒掉握手。\n' >&2
  printf '[warn] 覆盖后本机不留旧令牌副本（要留就先 cp %s 到别处）；想保留原身份就重跑并去掉 --secret。\n' "$CFG" >&2
  SECRET_SRC="命令行（覆盖已有）"
fi
GENERATED=0
if [ -z "$SECRET" ]; then
  # 密码学随机源：优先 python3 的 secrets（底层 getrandom(2)，会等熵池就绪而不是返回弱值），
  # 退回 /dev/urandom（Linux / macOS 都有）。两条都是密码学安全源，绝不用时间戳 / PID。
  SECRET="$(python3 -c 'import secrets; print(secrets.token_hex(32))' 2>/dev/null || true)"
  if [ "${#SECRET}" -ne 64 ] && [ -r /dev/urandom ]; then
    SECRET="$(od -An -N32 -v -tx1 /dev/urandom 2>/dev/null | tr -d ' \n\t')"
  fi
  [ "${#SECRET}" -eq 64 ] || die "生成 link_secret 失败：这台机器既没有 python3 也读不到 /dev/urandom。请自己准备一个 32 字节随机值（十六进制 64 个字符），用 --secret <hex> 传进来。"
  SECRET_SRC="本机生成"
  GENERATED=1
fi
# 显式给过短 / 带引号 / 带控制字符的值：报错退出，绝不「顺手换一个」。
# 换 secret 等于换一台节点：静默换会让这台机器在中心变成新节点，旧渠道和历史结算就接不上了。
[ "${#SECRET}" -ge "$SECRET_MIN_CHARS" ] || die_value "link_secret 太短（当前 ${#SECRET} 个字符，至少 ${SECRET_MIN_CHARS}；中心发的是 32 字节 / 十六进制 64 个字符）。安装器不会擅自换掉它 —— 换 secret 等于换一台节点。请粘贴中心给的那一串；确实是管理员在中心 rotate 过，就把新令牌用 --secret <新令牌> 传进来。"
is_safe_value "$SECRET" || die_value "link_secret 不能含双引号、反斜杠或控制字符（当前值会写坏 ${CFG}）"
if [ "$UPDATE" = "1" ]; then
  # --update 的全部含义是「这台的身份不动，只换程序」。现场生成新 link_secret 恰好违背
  # 这一条：中心会把它当另一台节点，旧渠道、历史结算、逐模型供给选择都接不上。所以这里
  # 停手，而不是「顺手生成一枚」—— 上面 GENERATED=1 只有「配置里没有可用身份」才会成立。
  if [ "$GENERATED" = "1" ]; then
    {
      printf '[err] --update 但 %s 里没有可用的 link_secret：升级不现场生成新令牌。\n' "$CFG" >&2
      printf '      换一枚 link_secret = 中心眼里另起一台节点：旧渠道行、历史结算、逐模型的供给选择都接不上。\n' >&2
      printf '      这台是第一次装：去掉 --update 重跑（新机要带 --setup-key）。\n' >&2
      printf '      这台以前装过、配置被清掉了：从别处恢复 %s，或 --secret <中心给过这台的哪枚令牌>。\n' "$CFG" >&2
      printf '      本次没装、没改任何文件。\n' >&2
    }
    exit 1
  fi
  if [ "$NEW_IDENTITY" = "1" ]; then
    die_value "--update 与 --new-identity 互相矛盾：一个要沿用这台的身份，一个要一枚新令牌。要换身份就别带 --update。"
  fi
  # --update 时缺 setup_key 不算错：这台已在中心有档案（配置里就是 link_secret），
  # 桩重连不需要再登记一次。这也是「删掉这台桩再上线」只要一条命令的原因。
  if [ -z "$SETUP_KEY" ]; then
    echo "[i ] --update：不带 --setup-key 也对。这台的 link_secret 就是身份，中心认它；"
    echo "[i ]   节点档案就算在中心被删过，重连也会被接回去（中心 satnet/nodes.go reviveArchivedNode）。"
  fi
fi

if [ "$GENERATED" = "1" ] && [ -z "$SETUP_KEY" ]; then
  # 现场生成 link_secret = 这是一台**新**机器，中心那边还没有它的档案。而直连隧道默认是关的
  # （satnet.direct_tunnel_enabled=false）：没档案的 link_secret 拨中心只吃 503，卫星名单也
  # 取不到 —— 装上去就是一台连不上网的常驻服务。所以新身份一律拒装（非 0 退出、零副作用），
  # 让人当场补 --setup-key，而不是几周后从日志里翻出「中心不认这条 link_secret」。
  # 已经有档案的机器不受这条约束：配置里带着 link_secret，或 --secret 传了中心签发的令牌。
  {
    printf '[err] 缺 setup-key / Missing setup-key\n'
    printf '      这台机器要生成新的 link_secret（中心还没有它的档案），但没带 --setup-key。\n'
    printf '      没档案的 link_secret 拨不进中心：直连隧道默认关闭，取卫星名单也要先有档案。\n'
    printf '      setup-key = 你在 %s 「API 密钥」页里的那条密钥（sk-…）。带上它重跑：\n' "$CENTER_WEB"
    printf '          sudo ./install.sh --system --setup-key sk-xxxxxxxxxxxxxxxxxxxx\n'
    printf '      装完这一步安装器拿它替这台机器登记一次（凭据只活在那条命令里），\n'
    printf '      配置里从头到尾不写这枚 key：那是你在 web 上花钱的 API 密钥，不该落在盘上。\n'
    printf '      已经有档案的机器：从别处恢复 %s（那行 link_secret 就是这台机器的身份），\n' "$CFG"
    printf '      或者用 --secret <中心为该节点重新签发的新令牌>。本次没装、没注册、没启动。\n'
  } >&2
  exit 1
fi
if LC_ALL=C printf '%s' "$SECRET" | LC_ALL=C grep -q '[^0-9a-fA-F]'; then
  printf '[warn] link_secret 不是纯十六进制：中心发的是 32 字节的十六进制串。带其它字符多半是粘贴时串了字符 —— 能装，但中心可能不认。\n' >&2
fi
# --center / --engine-base 合不合法必须在动手写文件之前判掉：带引号或控制字符会把配置写坏，
# 而写坏配置等于丢令牌 = 丢这台机器在中心的身份。
if [ -n "$CENTER" ]; then
  is_safe_value "$CENTER" || die_value "center_url 不能含双引号、反斜杠或控制字符（当前值会写坏 ${CFG}）"
  case "$CENTER" in wss://* | ws://*) : ;; *) printf '[warn] center_url 不像 wss://…/satnet/tunnel：%s（自建中心才这样）\n' "$CENTER" >&2 ;; esac
fi
if [ -n "$ENGINE" ]; then
  is_safe_value "$ENGINE" || die_value "engine_base 不能含双引号、反斜杠或控制字符（当前值会写坏 ${CFG}）"
fi
if [ -n "$API_KEY" ]; then
  is_safe_value "$API_KEY" || die_value "api-key 不能含双引号、反斜杠或控制字符（当前值会写坏 ${CFG}）"
  # 粘密钥最常见的错是把 "Bearer " 一起粘进来。桩加载时会自己摘掉，这里先说一句，
  # 免得配置文件里留下一条「看起来带前缀」的值，下次被人手工复制到别处就用错了。
  case "$API_KEY" in
    [Bb][Ee][Aa][Rr][Ee][rR][[:space:]]*) echo "[i ] --api-key 里带了 "Bearer " 前缀，桩加载时会摘掉（它自己会加）；这里按原样写入。" ;;
  esac
fi

# name / device 也要过一遍：它们同样是写进 toml 的字符串，带引号会把那一行写断，
# 而写断的这份文件里装着这台机器的身份（link_secret）—— 等于凭空换一台节点。
if [ -n "$NAME" ]; then
  is_safe_value "$NAME" || die_value "name 不能含双引号、反斜杠或控制字符（当前值会写坏 ${CFG}）"
fi
if [ -n "$DEVICE" ]; then
  is_safe_value "$DEVICE" || die_value "device 不能含双引号、反斜杠或控制字符（当前值会写坏 ${CFG}）"
fi

TMPCFG=""
cleanup_tmp() { if [ -n "$TMPCFG" ] && [ -f "$TMPCFG" ]; then rm -f "$TMPCFG"; fi; }
trap cleanup_tmp EXIT INT TERM

# ---------------- 2) 卸掉开机常驻（故意留着配置与状态：删了等于丢身份）----------------

# ---------------- 3) 参数齐了才装文件 ----------------
if [ "$SYSTEM" = "1" ]; then
  if [ "$(id -u)" != "0" ]; then echo "[err] --system 需要 root（要装系统级单元）。改用不带 --system 的用户级安装，或 sudo" >&2; exit 1; fi
  # 用 dirname "$CFG" 而不是写死 /etc/stubd：--root-prefix 时配置落在
  # $ROOT_PREFIX/etc/stubd/config.toml，写死就等于「只建了宿主的目录，然后 install 扑空」。
  mkdir -p "$(dirname "$CFG")" "$(dirname "$DEST_BIN")"
  # 上一行顺手把可执行那个目录也建了：真机上 /usr/local/bin 当然在，可 --root-prefix
  # 落到一个空前缀时它就**不在**——0.1.32 之前这里就是「配置建好了、二进制 install 扑空」，
  # 报的还是一句「磁盘满？只读挂载？」。
  ensure_user() {
    # 专用用户 + 配置目录组可读：root 写的 0600 配置才能让服务进程读到，
    # 同时不放空成 0644（含令牌，别的本地用户不该读得到）。
    if id stubd >/dev/null 2>&1; then return 0; fi
    if command -v useradd >/dev/null 2>&1; then
      useradd --system --no-create-home --shell /usr/sbin/nologin --user-group stubd 2>/dev/null \
        || adduser --system --no-create-home --group stubd 2>/dev/null \
        || { echo "[warn] 建 stubd 用户失败；服务以 root 跑仍能读配置，但权限没收窄" >&2; return 0; }
    else
      if [ "$(uname -s)" = "Darwin" ]; then
        # macOS 本来就没有 useradd，也没有「服务账号」这回事：LaunchDaemon 以 root 跑，
        # 配置/状态收成 root 独占就对了。这条不是警告，别让它看起来像装坏了。
        echo "[i ] macOS：不建专用服务账号，常驻以 root 跑（配置与状态目录 root 独占）" >&2
      else
        echo "[warn] 没有 useradd/adduser，跳过建用户（权限收窄没做成）" >&2
      fi
    fi
  }
  if [ "$SCOPED_BY_PREFIX" = "1" ]; then
    # --root-prefix 是往镜像里落文件：useradd 改的是**宿主**的 /etc/passwd，
    # 而镜像里那个 stubd 用户该由镜像自己建。这里不建，只把为什么不建说出口。
    printf '[i ] --root-prefix：不在宿主上建 stubd 用户（镜像里的账户由镜像自己建）\n'
  else
    ensure_user
  fi
  own_path() {
    # $1 = owner:group，$2 = 组存在时的 mode，$3 = 组不存在时的降级 mode，$4 = 路径。
    # 为什么不直接 chown：脚本开头是 set -eu，chown 非 0 退出会把整个安装打死在这一行。
    # macOS 上没有 useradd（上面刚打「跳过建用户」的 warn），也就没有 stubd 组，BSD 的
    # chown 对不存在的组报「illegal group name」并非 0 退出 —— 用户的 Mac 实测就死在这里：
    # /etc/stubd 建出来了，配置、二进制、plist 一个都没装，屏幕上只有一行 chown 报错。
    # 组不存在不是错误，是这台机器的形态（LaunchDaemon 本来就以 root 跑）：退化成
    # owner-only 并把原因说出来，继续装完。
    if chown "$1" "$4" 2>/dev/null; then chmod "$2" "$4"; return 0; fi
    chmod "$3" "$4"
    printf '[warn] 这台机器上没有 %s 组：%s 收成 %s（root 独占，服务以 root 跑，功能不受影响）\n' "${1#*:}" "$4" "$3" >&2
    return 0
  }
  ensure_config_dir() {
    # 目录本身也要让服务账号进得去：文件设成 0640 root:stubd 没用，
    # /etc/stubd 是 0700 root:root 时 stubd 连 stat 都失败（exists() 直接返回 false）。
    # 实测这样装完：服务 5 秒一次一直重启，日志只说「link_secret 未设置或过短」，
    # 看不出真正原因是目录权限 —— 所以这里显式钉死 0750 root:stubd。
    # （脚本开头 umask 077，mkdir 出来的正是 0700，不钉就一定踩。）
    if id stubd >/dev/null 2>&1; then
      own_path root:stubd 0750 0700 "$PROTECT_DIR"
    else
      chmod 0700 "$PROTECT_DIR"   # 没有 stubd 用户：配置只能 root:root 0600，服务得以 root 跑
    fi
  }
  ensure_config_dir
  [ -f "$CFG" ] || install -m 600 "$EXAMPLE" "$CFG"
  ensure_state_dir() {
    # 账本目录：单元里 Environment=HOME 与 STUB_STATE_DIR 都指向它。
    # 不提前建的话 stubd 启动时才建，权限由 umask 决定，容易开成 0777。
    mkdir -p "$STATE_DIR"
    chmod 750 "$STATE_DIR"
    if id stubd >/dev/null 2>&1; then own_path stubd:stubd 750 700 "$STATE_DIR"; fi
  }
  ensure_state_dir
  protect_config() {
    # 含 link_secret（= 这台机器在中心的身份）：root:stubd 0640。
    # 比 0644 严（别的本地用户读不到），又比 0600+root 可用（User=stubd 才读得到）。
    # 机器上没有 stubd 用户时退回 0600 root:root —— 服务就得用 root 跑，会提示。
    if id stubd >/dev/null 2>&1; then own_path root:stubd 0640 0600 "$CFG"
    # 组名不能写死 root：macOS 上 gid 0 的组叫 wheel，根本没有叫 root 的组，
    # chown root:root 在 BSD 上报「chown: root: illegal group name」并非 0 退出，
    # set -eu 之下整个安装就在这行中止（用户 Mac 实测：配置建了、二进制和 plist 没装）。
    # 用 root 的主组名；查不到就交给 own_path 降级成只 chmod（文件本来就是 root 建的 0600）。
    else own_path "root:$(id -gn root 2>/dev/null || echo root)" 0600 0600 "$CFG"; fi
  }
else
  mkdir -p "$(dirname "$DEST_BIN")" "$PROTECT_DIR"
  # 用户态也提前建状态目录：账本目录不该由 stubd 在启动时按当时的 umask 随手建
  # （历史上出过 0777 的账本目录）。这里 umask 077 → 0700。
  mkdir -p "$STATE_DIR"; chmod 700 "$STATE_DIR"
  [ -f "$CFG" ] || install -m 600 "$EXAMPLE" "$CFG"
fi

# ---------------- 4) 把身份参数写进配置（CLI 覆盖必须落盘）----------------
set_toml() {
  st_key="$1"; st_val="$2"
  # 原子写：同目录临时文件 + mv（同分区 rename）。中途断电 / 被杀不会留下半截配置，
  # 而半截配置等于丢令牌 = 丢这台机器在中心的身份。
  if [ ! -f "$CFG" ]; then
    # 配置文件不存在 = 安装 / 升级被中断过。在没基线的文件上补一行，缺的 key 只能靠
    # stubd 默认值填 —— 宁可报错让人去看。
    echo "[err] 配置文件不存在：$CFG" >&2
    echo "[err] 安装可能被中断过。要么重跑安装，要么从 $EXAMPLE 复制一份再改" >&2
    exit 1
  fi
  TMPCFG="$CFG.tmp.$$"
  umask 077
  # 同名键要按位置分开数：段头（[[channels]] / [foo]，含被注释掉那行）之后的同名键是那条
  # 渠道自己的（api_key / max_concurrency / model_allow 在渠道段里都是合法键），数进来会把
  # 「多频道配置」误判成重复键而拒装；节点级那一段里的重复才是真重复（改一条留一条会让
  # 配置文件变成「后写的生效」甚至直接解析失败，那时候令牌还在文件里、但程序读不出来）。
  key_lines=$(LC_ALL=C awk -v key="$st_key" '
    { line = $0; sub(/^[ \t\r]+/, "", line) }
    # 第一个段头（包括注释里的）标志着节点级那一段结束：之后的同名键不是这一个。
    # 这条写成**正则字面量**是有原因的：先前写的是字符串 "^#?[[:space:]]*\["，那个 \[
    # 在 awk 字符串里是未定义转义 —— gawk 警告一声当成 [ ，于是动态正则里剩下一个**没闭合的
    # 字符类**：gawk 直接 fatal、busybox awk 报 bad regex，只有 mawk 宽容放过。
    # 2026-12-31 gpu-dev（Ubuntu，awk = gawk 5.2.1）实测：装到改配置那步整个中断，
    # 报的是「[err] 读 ~/.config/stubd/config.toml 失败（权限 / 磁盘）」，其实是 awk 死了。
    # 这里不插值变量，写正则字面量零代价。packaging/tests/awk-flavour.sh 三种 awk 各跑一遍。
    !sec && line ~ /^#?[[:space:]]*\[/ { sec = 1 }
    line ~ "^#" { next }
    !sec && line ~ ("^" key "[[:space:]]*=") { n++ }
    END { print n + 0 }
  ' "$CFG") || { echo "[err] 读 $CFG 失败（权限 / 磁盘），没有改配置文件。" >&2; exit 1; }
  if [ "${key_lines:-0}" -gt 1 ]; then
    echo "[err] $CFG 里 $st_key 出现了 $key_lines 次：先人工删掉多余的一行再重跑（本次没改配置文件）。" >&2
    TMPCFG=""
    restore_cfg      # 这次调用没写任何东西，但前面几次调用可能已经写过：退回改动前那份
    exit 2
  fi
  # 键不存在时补在哪：第一个段头之前（= 节点级那一段的末尾），**不是文件末尾**。
  # 补到文件末尾在多频道配置里是致命的：那份文件的末尾正是最后一条 [[channels]]，
  # 于是 link_secret / setup_key 变成「渠道自带的键」，桩直接拒启（渠道不带身份：
  # link_secret 认的是桩，一台桩一份；渠道只是这条节点档案下面的一路上游）。
  # 2026-12-30 实测：中心 401 之后重跑安装器，补的两行落在 channels[4] 里，桩起不来。
  LC_ALL=C awk -v key="$st_key" -v val="$st_val" '
    !sec && /^[[:space:]]*#?[[:space:]]*\[/ {
      if (!done) { printf "%s = \"%s\"\n", key, val; done = 1 }   # 补在节点级那一段的末尾
      sec = 1
    }
    !done && !sec && match($0, "^[[:space:]]*" key "[[:space:]]*=") {
      printf "%s = \"%s\"\n", key, val; done = 1; next            # 替换节点级那一条
    }
    { print }
    END { if (!done) printf "%s = \"%s\"\n", key, val }           # 整份文件没有段头：追加到末尾就是节点级
  ' "$CFG" > "$TMPCFG"
  chmod 600 "$TMPCFG"
  mv -f "$TMPCFG" "$CFG"
  TMPCFG=""
}
# 改配置之前先留一份原样：下面任何一步失败（含「装完用真二进制验一遍读不通」）都把它还原。
# 否则失败现场是「配置文件被改坏 + 桩起不来」，而这份文件里唯一不能丢的就是那枚身份令牌。
# 2026-12-30 实测就是这样卡住的：补错位置 → 桩拒启 → 没有任何东西把它退回改动前。
CFG_BAK="$CFG.bak-before-install-$(date +%Y%m%d-%H%M%S)"
cp -p "$CFG" "$CFG_BAK" 2>/dev/null && chmod 600 "$CFG_BAK" || CFG_BAK=""
restore_cfg() {
  # 只在「已经动过配置文件」之后调用：还原 + 说清楚还原到哪一份。
  [ -n "$CFG_BAK" ] || return 0
  if cp -p "$CFG_BAK" "$CFG" 2>/dev/null; then
    echo "[err] 已把 $CFG 还原到改动前那份（${CFG_BAK}）：令牌不会被留在坏位置，桩照旧起得来。" >&2
  else
    echo "[err] 还原失败，$CFG_BAK 里是改动前的原样，请手工拷回去。" >&2
  fi
}

# ---------------- 4b) --engine-base / --api-key 写到 [[channels]] 段里 ----------------
# 一段 = 一路上游 = 中心一条渠道。为什么默认写段而不是节点级 engine_base：这台以后加第二路
# （本地 Ollama + 一家第三方 API）时，节点级那行会变成「两处都给」，桩警告以段为准 —— 一开始
# 就用段形，升级/重装时不用改形状。
#
# 为什么绝不把 link_secret / setup_key 写进段里（0.1.30 实测踩过）：渠道不带身份，
# link_secret 认的是这台桩（一台桩一份），中心那边是「一条节点档案挂 N 条渠道」；
# 补到文件末尾正好落进最后一条 [[channels]]，桩直接拒启。见 src/config.rs ChannelFile。
#
# id 由地址推出来（ch-127-0-0-1-11434 这种）：中心按渠道 id 认渠道，台账文件名、
# 逐模型供给的 label 都跟它绑 —— 同一地址每次重跑必须推出同一个 id，否则中心那条渠道
# 等于换了一代，页面上点过的供给开关接不上。
chan_id_for() {
  _u="$1"
  _u="${_u#*://}"
  case "$_u" in */*) _u="${_u%%/*}" ;; esac
  case "$_u" in *\?*) _u="${_u%%\?*}" ;; esac
  # 只留 host[:port]，非字母数字换成 -，转小写：macOS 那个 bash 3.2 没有大写字母转换
  # 这种展开，只能靠 tr
  _id=$(printf '%s' "$_u" | LC_ALL=C tr 'A-Z' 'a-z' | LC_ALL=C sed -e 's/[^a-z0-9]/-/g' -e 's/-\{2,\}/-/g' -e 's/^-//' -e 's/-$//')
  [ -n "$_id" ] || _id="chan"
  printf 'ch-%s' "$_id"
}

# 扫配置：几条 [[channels]]、有没有 base 等于目标地址的那条、那条里 api_key 在第几行。
# 注释掉的段头不算一条渠道（[[channels]] 被注释 = 这一路已经撤掉，不能当现存的段来更新）。
CHAN_BLOCKS=0; CHAN_HIT=0; CHAN_HIT_BASE=0; CHAN_HIT_API=0; CHAN_ONE=0; CHAN_ONE_API=0
chan_scan() { # $1 = 目标 base（空串 = 只关心 api_key 该写哪）
  CHAN_BLOCKS=0; CHAN_HIT=0; CHAN_HIT_BASE=0; CHAN_HIT_API=0; CHAN_ONE=0; CHAN_ONE_API=0
  [ -f "$CFG" ] || return 0
  eval "$(LC_ALL=C awk -v want="$1" -v sq="'" '
    function closeblk() {
      if (!inchan) return
      if (bhit) { HITHDR = bhdr; HITBASE = bhitline; HITAPI = bapi }
      LASTHDR = bhdr; LASTAPI = bapi
      inchan = 0
    }
    {
      t = $0; sub(/^[ \t\r]+/, "", t); sub(/[ \t\r]+$/, "", t)
      if (t ~ /^#/) next                          # 注释行不改段落状态
      if (t ~ /^\[/) {
        closeblk()
        if (t == "[[channels]]") { inchan = 1; blocks++; bhdr = NR; bhit = 0; bhitline = 0; bapi = 0 }
        next
      }
      if (!inchan) next
      if (t ~ /^base[ \t]*=/) {
        v = t; sub(/^base[ \t]*=[ \t]*/, "", v)
        q = substr(v, 1, 1)
        if ((q == "\"" || q == sq) && index(substr(v, 2), q) > 0) {
          val = substr(v, 2, index(substr(v, 2), q) - 1)
          if (want != "" && val == want && !bhit) { bhit = 1; bhitline = NR }
        }
      }
      if (t ~ /^api_key[ \t]*=/) bapi = NR
    }
    END {
      closeblk()
      print "CHAN_BLOCKS=" blocks + 0
      print "CHAN_HIT=" HITHDR + 0
      print "CHAN_HIT_BASE=" HITBASE + 0
      print "CHAN_HIT_API=" HITAPI + 0
      if (blocks == 1) { print "CHAN_ONE=" LASTHDR + 0; print "CHAN_ONE_API=" LASTAPI + 0 }
    }
  ' "$CFG")"
}

# 在某一段里换/补一行 api_key（行号由 chan_scan 给出）。和 set_toml 一样：同目录临时文件 + mv，
# 中途断电不会留下半截配置 —— 那半截里存着这台的 link_secret。
chan_set_api() { # $1 = replace|insert，$2 = 行号
  [ "$2" -gt 0 ] 2>/dev/null || { echo "[err] 内部错误：渠道行号没定出来（$1 $2）" >&2; exit 1; }
  TMPCFG="$CFG.tmp.$$"; umask 077
  LC_ALL=C awk -v mode="$1" -v at="$2" -v api="$API_KEY" '
    NR == at && mode == "replace" { printf "api_key = \"%s\"\n", api; next }
    { print }
    NR == at && mode == "insert" { printf "api_key = \"%s\"\n", api }
  ' "$CFG" > "$TMPCFG" || {
    echo "[err] 读 $CFG 失败（权限 / 磁盘），这一路的 api_key 没写进去。" >&2
    TMPCFG=""; restore_cfg; exit 1
  }
  chmod 600 "$TMPCFG"
  mv -f "$TMPCFG" "$CFG"
  TMPCFG=""
}

# 末尾追加一条新渠道，并把节点级 engine / engine_base / api_key 那几行注释掉（只在第一个段头之前生效：
# 段里的同名字段是那条渠道自己的，不能动）。
chan_append() { # $1 = 渠道 id，$2 = base
  TMPCFG="$CFG.tmp.$$"; umask 077
  LC_ALL=C awk -v id="$1" -v base="$2" -v api="$API_KEY" -v withkey="$([ -n "$API_KEY" ] && echo 1 || echo 0)" '
    {
      t = $0; sub(/^[ \t\r]+/, "", t)
      if (!sec && t ~ /^\[/) { sec = 1; print; next }        # 节点级那一段到此结束
      if (!sec && !cmt1 && t ~ /^engine_base[ \t]*=/) {
        print "# " $0 "   # 已由下面的 [[channels]] 段接管（--engine-base 写的）"; cmt1 = 1; next
      }
      if (!sec && !cmt2 && t ~ /^api_key[ \t]*=/) {
        print "# " $0 "   # 已挪到下面的 [[channels]] 段：渠道不继承节点级 api_key"; cmt2 = 1; next
      }
      if (!sec && !cmt3 && t ~ /^engine[ \t]*=/) {
        # 节点级 engine 只是老键的 kind。上面把 engine_base 注释了，这行留着就一路孤零零的
        # ——桩会拿它合成一路 base 空的幽灵渠道（0.1.31 起不再合成，但老桩会），每次启动一句
        # 警告。装机写出来的配置不该留这种行。
        print "# " $0 "   # 老键的 kind：这一路的引擎已经在下面的 [[channels]] 段里"; cmt3 = 1; next
      }
      print
    }
    END {
      printf "\n# 安装器追加的一路（--engine-base）：一段 = 一路上游 = 中心一条渠道。\n"
      printf "[[channels]]\n"
      printf "id = \"%s\"\n", id
      printf "base = \"%s\"\n", base
      if (withkey == 1) printf "api_key = \"%s\"\n", api
    }
  ' "$CFG" > "$TMPCFG" || {
    echo "[err] 读 $CFG 失败（权限 / 磁盘），这一路渠道没写进去。" >&2
    TMPCFG=""; restore_cfg; exit 1
  }
  chmod 600 "$TMPCFG"
  mv -f "$TMPCFG" "$CFG"
  TMPCFG=""
}

apply_channel_args() {
  chan_scan "$ENGINE"
  if [ -n "$ENGINE" ] && [ "$CHAN_HIT" -gt 0 ]; then
    # 这一路已经在了：只换/补它的 api_key，base 与 id 都不动（中心那条渠道不换代，
    # 页面上点过的逐模型供给选择接着用）。
    if [ -z "$API_KEY" ]; then
      echo "[i ] --engine-base：$CFG 里已有 base=${ENGINE} 的 [[channels]] 段，这一路没改动。"
    elif [ "$CHAN_HIT_API" -gt 0 ]; then
      chan_set_api replace "$CHAN_HIT_API"
      echo "[i ] 命中已有渠道（id 沿用）：段内 api_key 已更新（${#API_KEY} 个字符，值不回显）。"
    else
      chan_set_api insert "$CHAN_HIT_BASE"
      echo "[i ] 命中已有渠道（id 沿用）：段内补了一行 api_key（这一路不继承节点级 api_key）。"
    fi
    return 0
  fi
  if [ -z "$ENGINE" ] && [ -n "$API_KEY" ]; then
    # 只给密钥没给地址：只有一条渠道 → 写进那一条；没有渠道 → 写节点级（单路老写法）；
    # 多条渠道 → 不猜，猜错等于把这枚密钥发到别的上游去。
    case "$CHAN_BLOCKS" in
      0)
        set_toml api_key "$API_KEY"
        echo "[i ] --api-key 写入节点级 api_key：$CFG 里没有 [[channels]] 段（单路写法）。"
        ;;
      1)
        if [ "$CHAN_ONE_API" -gt 0 ]; then chan_set_api replace "$CHAN_ONE_API"; else chan_set_api insert "$CHAN_ONE"; fi
        echo "[i ] --api-key 写入配置里那条唯一的 [[channels]] 段（只给密钥没给 --engine-base 时唯一确定的去处）。"
        ;;
      *)
        die_value "配置里有 $CHAN_BLOCKS 条 [[channels]] 段，--api-key 不知道该给哪一路：再带上 --engine-base <这一路的地址> 指名（猜错等于把密钥发给别的上游）。"
        ;;
    esac
    return 0
  fi
  # 新渠道：追加一段 + 注释掉节点级那两行
  CHAN_ID="$(chan_id_for "$ENGINE")"
  if LC_ALL=C grep -qF "id = \"${CHAN_ID}\"" "$CFG"; then
    # 同地址正常会命中上面「已有这一路」；走到这儿说明有人手写过同 id 的段，让一位不覆盖。
    CHAN_ID="$CHAN_ID-2"
  fi
  chan_append "$CHAN_ID" "$ENGINE"
  echo "[i ] 已追加一路渠道到 ${CFG} 末尾：[[channels]] id=${CHAN_ID} base=${ENGINE}$([ -n "$API_KEY" ] && printf ' api_key=（%s 个字符，值不回显）' "${#API_KEY}")"
  echo "[i ]   这一段的身份字段一个都没写：link_secret / setup_key 只在节点级（渠道不带身份）。"
  echo "[i ]   中心那边对应一条渠道，页面「供应哪些模型」默认不开：点一下才对外供应。"
  if [ -z "$API_KEY" ]; then
    echo "[i ]   没带 --api-key：这一路不会继承节点级 api_key（防本地引擎密钥被发给第三方域名）。"
    echo "[i ]   那一路引擎开了鉴权的话，重跑时加 --api-key <引擎密钥> 即可（只更新这一段）。"
  fi
}

set_toml link_secret "$SECRET"
if [ -n "$ACCOUNT" ]; then
  # 只有显式给了才写：中心已不按 account 定归属，空值写进去只是多一条没人读的键。
  set_toml account "$ACCOUNT"
fi
if [ -n "$SETUP_KEY" ]; then
  # 装机登记凭据**不写进配置**：那是用户在中心 web 上花钱的那枚 API key，落盘等于把它交给
  # 这台机器上所有读得到配置的人，而「写进去、等桩登记成功后自己删」有两个洞 —— 登记没成
  # （key 打错 / 中心不可达 / 档案被拒）它就一直在盘上，系统级安装下配置属于 root 时桩还删不掉。
  # 用法：装完这一段后由本脚本拿它打一次 /satnet/enroll（见 5.5 步），凭据只活在这条命令的
  # 环境里，进程退出就没了。之后这台机器的身份只有 link_secret。
  :
fi
if [ -n "$CENTER" ]; then
  # key 名要跟 stubd 读的字段一致：配置里是 center_url（config.rs 的字段表），
  # 写成 center 就等于没写，还多出一条看不懂的键。
  set_toml center_url "$CENTER"
fi
if [ -n "$ENGINE" ] || [ -n "$API_KEY" ]; then
  # 这两项落在 [[channels]] 段里（见 4b）；link_secret / setup_key 不会出现在那一段里。
  apply_channel_args
fi
if [ -n "$NAME" ]; then
  # 中心在建节点那一刻读一次 name/device，之后再改不刷新已建档的显示名 —— 所以
  # 只能由安装器在这一次写进去。
  set_toml name "$NAME"
fi
if [ -n "$DEVICE" ]; then
  set_toml device "$DEVICE"
fi
if [ "$SYSTEM" = "1" ]; then protect_config; fi
if [ -n "$SETUP_KEY" ]; then
  echo "[i ] 身份参数已写入 ${CFG}（link_secret 来源：${SECRET_SRC}；setup_key 不写入配置，只用于下面那一次登记）"
  echo "[i ] 登记走的是 ${CENTER_WEB}/satnet/enroll：不占隧道、不计量，只把这台机器的 link_secret 落成档案"
else
  echo "[i ] 身份参数已写入 ${CFG}（account 来源：${ACCOUNT_SRC}；link_secret 来源：${SECRET_SRC}）"
fi
if [ -n "$NAME" ] || [ -n "$DEVICE" ]; then
  echo "[i ] 中心侧显示：name=${NAME:-（未设，中心按 node_id 显示）} device=${DEVICE:-（未设，中心看不到硬件）}"
else
  # 桩不编名字、中心也不兜底组名：没名字这台就按 node_id 显示。升级前的中心会写一个
  # 「账号 · 设备」，三台机器分不清谁是谁就是这么来的 —— 那种旧名字中心不改写。这一句
  # 说错了，用户就会以为不传 --name 也能在界面上认出机器。
  echo "[i ] 没带 --name：新中心按 node_id 显示这台（升级前的中心按「账号 · 设备」写一个名字）。"
  echo "     一台一个名字：--name office-4090 --device \"RTX 4090 24GB\"。名字在中心建档那一刻"
  echo "     取一次，之后改配置不会刷新已建档的名字，所以这次带上最省事。"
  echo "     已经接入过的机器想换个好认的名字：补一次 --name 重跑本脚本即可（中心只给还"
  echo "     没有名字的档案补名），不用重装、不换接入密钥、供应选择也不丢。"
fi
if [ -n "$API_KEY" ]; then
  echo "[i ] 引擎密钥已写入 ${CFG}（${#API_KEY} 个字符，值不回显）。只有「桩 → 引擎」这一跳会带上它。"
elif [ -n "$ENGINE" ]; then
  toml_get api_key "$CFG" >/dev/null 2>&1 || true
  if [ -z "${TOML_VAL:-}" ]; then
    echo "[i ] 换了引擎地址但没带 --api-key，配置里也没有 api_key：引擎若开了鉴权会 401。"
    echo "     那种情况加一个 --api-key <引擎密钥> 重跑本脚本即可（或 export STUB_API_KEY）。"
  fi
fi

# 用包里这个刚解出来的二进制验一遍配置（用的是 ${BIN}，不是还没装的 DEST_BIN）：
# 验的是「这台机器起不起得来」，不是「我手写猜的 key 对不对」—— 两边共用同一份解析器，
# 脚本自己再校验一遍迟早和真代码分叉。这里失败就退出：仍然没有注册、没有 enable、没有启动。
if [ -x "$BIN" ]; then
  if ! "$BIN" --config "$CFG" --print-paths >/dev/null; then
    echo "[err] 配置写完了，但 $BIN 读不通它（见上面它自己的报错）。没有注册、没有 enable、没有启动任何服务。" >&2
    restore_cfg
    echo "[err] 要看改动前那份：$( [ -n "$CFG_BAK" ] && printf '%s' "$CFG_BAK" || printf '（这次没能留下备份）' )；也可以从 $EXAMPLE 重新复制一份，或用 --secret <中心给这个节点的新令牌> 重跑。" >&2
    exit 1
  fi
fi

# ---------------- 5) 装可执行文件与开机常驻 ----------------
# 包内二进制的隔离位在最开头就清了（那时才轮得到执行它），这里不再重复。
# 升级前后各是什么版本：优先看二进制自己打印的那行 banner —— 中心节点列表里那列
# stub_version 就是它，用户对着页面能核。二进制换过、跑不起来、或装的是没有 --print-paths
# 的老桩时才退到包里的 VERSION：它只兜「别整个读不出版本」，因为 VERSION 里没有 target 和
# 构建时间，跟 banner 不是同一个字符串，拿它比对会出现「版本相同」误报。
OLD_VER=""
NEW_VER=""
if [ -x "$DEST_BIN" ]; then
  OLD_VER="$("$DEST_BIN" --config "$CFG" --print-paths 2>/dev/null | sed -n '1p')"
fi
if [ -x "$BIN" ]; then
  NEW_VER="$("$BIN" --config "$CFG" --print-paths 2>/dev/null | sed -n '1p')"
fi
if [ -z "$NEW_VER" ] && [ -f "$HERE/VERSION" ]; then
  NEW_VER="stubd $(tr -d '[:space:]' < "$HERE/VERSION")"
fi
if [ -n "$NEW_VER" ] && [ -n "$OLD_VER" ] && [ "$NEW_VER" = "$OLD_VER" ]; then
  echo "[i ] 版本相同：${NEW_VER}（同一版本重装：换二进制 + 重启，link_secret 与本地状态不动）"
elif [ -n "$OLD_VER" ] && [ -n "$NEW_VER" ]; then
  echo "[i ] 版本替换：$OLD_VER"
  echo "[i ]           -> $NEW_VER"
elif [ -n "$NEW_VER" ]; then
  echo "[i ] 新装：$NEW_VER"
else
  echo "[warn] 读不出包内二进制版本（$BIN --print-paths 没输出）：不挡安装，但版本得自己核。" >&2
fi

# 到这儿才开始动这台机器：停掉另一形态那份、摘它的单元、挪它的配置，然后把二进制换掉。
# 放在身份闸门之后是有意的 —— 缺 setup-key / secret 读不出那类情况必须「本次没装、没改任何文件」。
takeover_apply

# 先删再装：直接覆盖正在运行的文件会 ETXTBSY（装一半失败），而重装本来就该是安全的。
rm -f "$DEST_BIN" 2>/dev/null || true
if ! install -m 755 "$BIN" "$DEST_BIN"; then
  echo "[err] 写 $DEST_BIN 失败（磁盘满？只读挂载？）。身份参数没问题，是落盘这一步断的。" >&2
  exit 1
fi
if [ "$(uname -s)" = "Darwin" ]; then
  # launchd / 终端起的进程都受 Gatekeeper 检查，装到 /usr/local/bin 的那份也要清隔离位。
  command -v xattr >/dev/null 2>&1 && xattr -d com.apple.quarantine "$DEST_BIN" 2>/dev/null || true
fi
# 用「服务真正会用的那个账号」再自检一遍：root 装的时候什么都读得到，User=stubd 起不来
# 只有这一步才暴露（实测 /etc/stubd 被 umask 077 建成 0700 root:root，服务一直重启）。
# 放在 enable/start 之前 —— 失败就不留一个开机自启的坏服务；配置与二进制都已落盘，修好重跑即可。
if [ "$SYSTEM" = "1" ] && [ "$(id -u)" = "0" ] && [ -z "$ROOT_PREFIX" ] && id stubd >/dev/null 2>&1; then
  if ! su -s /bin/sh stubd -c "\"$DEST_BIN\" --config \"$CFG\" --print-paths" >/dev/null 2>&1; then
    echo "[err] 以服务账号 stubd 自检失败（systemd 单元里就是用它跑的）：" >&2
    su -s /bin/sh stubd -c "\"$DEST_BIN\" --config \"$CFG\" --print-paths" 2>&1 | sed 's/^/[err]   /' >&2
    echo "[err] 权限先照这个修（目录本身要能让属组进入，只改文件不够）：" >&2
    echo "[err]   chown root:stubd $PROTECT_DIR && chmod 750 $PROTECT_DIR" >&2
    echo "[err]   当前：$(ls -ld "$PROTECT_DIR" 2>/dev/null | awk '{print $1, $3, $4}') / $(ls -l "$CFG" 2>/dev/null | awk '{print $1, $3, $4}')" >&2
    echo "[err] 没有 enable、没有启动服务。" >&2
    exit 1
  fi
fi
if [ "$SYSTEM" = "1" ] && [ "$(uname -s)" = "Darwin" ]; then
  if [ -f "$PLIST" ]; then
    mkdir -p "$(dirname "$INST_PLIST")" 2>/dev/null || true
    install -m 644 "$PLIST" "$INST_PLIST"
    echo "[ok] 已安装 LaunchDaemon 到 $INST_PLIST"
  fi
elif [ "$SYSTEM" = "1" ] && [ -f "$UNIT" ]; then
  mkdir -p "$(dirname "$INST_UNIT")" 2>/dev/null || true
  install -m 644 "$UNIT" "$INST_UNIT"
  if [ -f "$INST_UNIT.d/local.conf" ]; then
    echo "[i ] 检测到 drop-in 覆盖：$INST_UNIT.d/local.conf"
  fi
  # daemon-reload 只在真有 systemd 在跑时调：没有 systemd 的机器上这条命令必然失败，
  # 失败信息还会把上面「文件已就位」的说明盖掉，让人以为装坏了。
  if [ -n "$ROOT_PREFIX" ]; then
    echo "[ok] systemd 单元已落到 ${INST_UNIT}（--root-prefix：不 daemon-reload、不 enable、不启动 —— 那个前缀是将来才成为根的目录）"
  elif have_systemd; then
    systemctl daemon-reload 2>/dev/null || true
    echo "[ok] systemd 单元已安装到 $INST_UNIT"
  else
    echo "[warn] 这台机器上没有跑着的 systemd（容器 / 早期 WSL / init 不是 systemd）：" >&2
    echo "[warn] 单元文件已就位，但不 enable、不启动 —— 否则就在这里报错退出，像是装坏了。" >&2
    echo "[warn] 前台跑：$DEST_BIN --config $CFG" >&2
    echo "[warn] 本次就后台拉起来：重跑本脚本，加 --run（日志与 pid 写在状态目录）" >&2
    echo "[warn] 容器里更稳的是让桩当 PID 1：容器 CMD 写 $DEST_BIN --config $CFG" >&2
    echo "[warn] 要开机自启（如 WSL）先启用 systemd，再重跑本脚本" >&2
  fi
fi

# ---------------- 5.5) 登记：setup-key 只活在这一条命令里 ----------------
# 0.1.35 及以前的安装器把 setup_key 写进配置，指望桩登记成功后自己删那一行。两个洞：
#   · 登记没成（key 打错 / 中心不可达 / 档案被拒）它就一直在盘上 —— 那是一枚能花钱的 API key；
#   · 系统级安装下配置是 root:stubd 0640，桩以 stubd 身份跑，删不动属于 root 的那一行，
#     于是「用后即焚」在最常见的安装形态下从来没发生过。
# 改法：安装器自己拿它打一次 /satnet/enroll，打完即忘；配置里从头到尾不出现这一行。
# 老配置里已经写着的，这里顺手删掉（桩那边也留了「读到就烧」的兼容路径，两边谁先删都行）。
strip_cfg_key() { # $1 = 键名；只删节点级那一段，段头之后的同名键属于渠道/引擎，不碰
  sk_n=$(LC_ALL=C awk -v key="$1" '
    !sec && /^[[:space:]]*#?[[:space:]]*\[/ { sec = 1 }
    !sec && $0 ~ ("^[[:space:]]*" key "[[:space:]]*=") { n++ }
    END { print n + 0 }
  ' "$CFG" 2>/dev/null)
  [ "${sk_n:-0}" -gt 0 ] || return 0
  sk_tmp="$CFG.tmp.$$"
  LC_ALL=C awk -v key="$1" '
    !sec && /^[[:space:]]*#?[[:space:]]*\[/ { sec = 1 }
    !sec && $0 ~ ("^[[:space:]]*" key "[[:space:]]*=") { next }
    { print }
  ' "$CFG" > "$sk_tmp" && chmod 600 "$sk_tmp" && mv -f "$sk_tmp" "$CFG"
  sk_rc=$?
  [ "$sk_rc" = 0 ] || rm -f "$sk_tmp"
  return "$sk_rc"
}
if [ -n "$SETUP_KEY" ]; then
  strip_cfg_key setup_key || true   # 上一版安装器留下的那一行（本次不该再写， defensively 清一次）
fi

enroll_once() {
  # 登记这一步交给桩自己做（stubd --enroll），安装器只负责把那枚凭据递进去：
  # 清单（models[]）、name/device/vram 这批事实、以及「作废就换身份重试」这条路都在桩那边，
  # 安装器另写一份 JSON 迟早跟 config.rs / 中心字段对不上号。
  # 凭据走环境变量，不走命令行：/proc/<pid>/cmdline 是本机任何用户都读得到的。
  if [ ! -x "$DEST_BIN" ]; then
    echo "[warn] 没找到可执行文件 ${DEST_BIN}，登记这一步跳过了。" >&2
    return 1
  fi
  if [ -n "$ROOT_PREFIX" ]; then
    # --root-prefix 那个前缀是「将来才成为根的目录」，中心地址、证书、引擎都不在眼前：
    # 这里不打中心，登记留给第一次真启动（装机凭据届时用 SATNET_SETUP_KEY 再给一次）。
    echo "[i ] --root-prefix：不替这台机器登记（那是要将来才成立的环境）。第一次真启动时："
    echo "     SATNET_SETUP_KEY='<装机凭据>' $DEST_BIN --config $CFG --enroll"
    return 1
  fi
  if [ "$SYSTEM" = "1" ] && [ "$(id -u)" = "0" ] && id stubd >/dev/null 2>&1; then
    # 系统级安装：桩是以 stubd 身份跑的，登记标记（state_dir 下的 enroll.ok）必须落在服务那个
    # 状态目录里、属于服务自己 —— systemd 单元钉了 Environment=STUB_STATE_DIR=/var/lib/stubd
    # 与 HOME=/var/lib/stubd，这里就照着钉。root 直接跑的话 enroll.ok 归 root、模式跟着 umask
    # 收紧，服务那边读不到，等于每次开机多打一次中心。
    # 路径与凭据都不拼进那条命令行：`su ... -c '...$VAR...'` 这种写法一旦被 shell 再解析一遍，
    # 一个带引号的值就能改写这条命令。这里把值放进环境、把路径作为位置参数交给 sh。
    en_out=$(SATNET_SETUP_KEY="$SETUP_KEY" STUB_STATE_DIR=/var/lib/stubd HOME=/var/lib/stubd \
      su -s /bin/sh stubd -c '"$0" --config "$1" --enroll' "$DEST_BIN" "$CFG" 2>&1)
  else
    en_out=$(SATNET_SETUP_KEY="$SETUP_KEY" "$DEST_BIN" --config "$CFG" --enroll 2>&1)
  fi
  en_rc=$?
  if [ "$en_rc" = 0 ]; then
    printf '%s\n' "$en_out" | sed 's/^/[i ] /'
    echo "[ok] 已向中心登记本机：这台机器的身份只剩 link_secret（$CFG 里没有、也不会有装机凭据）"
    return 0
  fi
  # 登记没成不算装坏：桩照起、链路照连，被拒的原因中心已经在上面几行里说清了。
  printf '%s\n' "$en_out" | sed 's/^/[warn] /' >&2
  echo "[warn] 登记这一步没走通：桩照起、隧道照连，桩下次启动会再试；急着接上可重跑：" >&2
  echo "[warn]   SATNET_SETUP_KEY='<装机凭据>' $DEST_BIN --config $CFG --enroll" >&2
  return 1
}
ENROLL_NOTE=""
# 带了 --setup-key 就在这里登记，哪怕 --no-start：登记只是打中心一次，不是拉起常驻进程，
# 而「等下次启动再说」等于把那枚凭据再要一遍 —— 正是要避免的事。
if [ -n "$SETUP_KEY" ]; then
  if enroll_once; then ENROLL_NOTE="ok"; else ENROLL_NOTE="warn"; fi
  if [ "$NO_START" = "1" ]; then
    echo "[i ] 凭据只用了一次：${CFG} 里没有它，桩下次启动拿 link_secret 直接接上。"
  fi
else
  # 没带 --setup-key：可能这台早就登记过（配置里有 link_secret 且桩已在跑），也可能第一次装。
  # 桩自己会在启动时按 need_setup_key 提示，安装器在这里不替用户猜。
  strip_cfg_key setup_key >/dev/null 2>&1 && echo "[i ] 清掉了配置里上一版安装器留下的 setup_key（登记凭据不该落在盘上）"
fi

# ---------------- 6) 按安装模式把常驻起来（身份已校验，这里只管起）----------------
STARTED=0
STARTED_BG=0
start_background() {
  # 没有 systemd/launchd 的机器（最常见就是容器）只能自己拉进程。这里刻意做三件事：
  # 幂等（已经在跑就不再拉第二个）、脱离安装脚本的控制端（nohup/setsid，curl|bash 也不会
  # 被 SIGHUP 带走）、以及「起来又立刻死」的确认 —— 否则脚本报 [ok] 而机器上根本没有桩。
  mkdir -p "$STATE_DIR" 2>/dev/null || true
  LOGF="$STATE_DIR/stubd.log"
  PIDF="$STATE_DIR/stubd.pid"
  if [ -f "$PIDF" ]; then
    OLD="$(cat "$PIDF" 2>/dev/null || true)"
    if [ -n "$OLD" ] && kill -0 "$OLD" 2>/dev/null; then
      echo "[ok] 已经在跑（pid ${OLD}），没有拉第二个；日志：$LOGF"
      return 0
    fi
    rm -f "$PIDF" 2>/dev/null || true   # 上次留下的死 pid 文件
  fi
  if command -v setsid >/dev/null 2>&1; then
    setsid nohup "$DEST_BIN" --config "$CFG" >>"$LOGF" 2>&1 &
  else
    nohup "$DEST_BIN" --config "$CFG" >>"$LOGF" 2>&1 &
  fi
  echo $! > "$PIDF"
  i=0
  while [ "$i" -lt 2 ]; do
    sleep 1
    i=$((i + 1))
    kill -0 "$(cat "$PIDF" 2>/dev/null)" 2>/dev/null || break
  done
  if kill -0 "$(cat "$PIDF" 2>/dev/null)" 2>/dev/null; then
    echo "[ok] 已后台启动（pid $(cat "$PIDF")）；日志：$LOGF"
    return 0
  fi
  echo "[err] 进程起来又退了（pid 文件已清）——这台机器上桩没在跑。$LOGF 最后几行：" >&2
  if [ -s "$LOGF" ]; then tail -n 8 "$LOGF" >&2; else echo "[err] （日志是空的）" >&2; fi
  rm -f "$PIDF" 2>/dev/null || true
  return 1
}

INSTALLED=1
# 服务这条路走不通时怎么办，取决于形态是谁选的：
#   明确 --system（CI、镜像构建、就是要开机自启）→ 大声失败，别悄悄换形态；
#   默认自动选的 → 退成后台进程。撞到这个的多半是容器/WSL，用户抄的是首页那一行
#   sudo ./install.sh；在这儿 exit 1 只会让人以为「装坏了」，而桩本来还能以进程方式跑起来。
service_failed() {
  # 两种情况允许退级：形态是自动选的；或用户自己同时给了 --run（0.1.19 起文档里
  # 「容器就这一条」写的就是 --system --run）。只给 --system 的人要的是硬失败。
  if [ "$MODE_EXPLICIT" = "1" ] && [ "$RUN" = "0" ]; then return 1; fi
  echo "[warn] 常驻服务这条路在这台机器上没走通（原因见上）：本次改走后台进程，桩照样跑起来。" >&2
  if have_systemd; then
    # 到这儿还能走到 service_failed，说明这台**有** systemd（service_possible 才选的这条路），
    # 再劝人「去有 systemd 的机器上 sudo 重跑」就是废话，得指回上面那条 systemctl 报错。
    echo "[warn] 这不是开机自启：机器或容器重启后得再拉一次。上面那条报错修好再 sudo 重跑本脚本，" >&2
    echo "[warn]   就是开机自启 + 崩溃自拉起（这台有 systemd，缺的不是 sudo 也不是 systemd）。" >&2
  else
    echo "[warn] 这不是开机自启：机器或容器重启后得再拉一次；想要开机自启就在有 systemd 的机器上 sudo 重跑。" >&2
  fi
  return 0
}
if [ "$SYSTEM" = "1" ] && [ "$NO_START" = "1" ]; then
  # 单元文件已在第 5 步就位，但不 enable、不启动：拼镜像的人自己决定谁当 PID 1。
  MODE_NOTE="只落文件、不启动（--no-start）"
  echo "[i ] --no-start：文件与单元就位，没有 enable、没有启动。要开机自启：systemctl enable --now satnet-stubd"
elif [ "$SYSTEM" = "1" ]; then
  if [ "$(uname -s)" = "Darwin" ]; then
    # 新键 bootstrap（老系统退回 load -w），再 kickstart -k 强制立刻起一次：
    # 不然改了配置要等到下次开机才生效，用户以为没装好。
    if ! launchctl bootstrap system /Library/LaunchDaemons/com.satnet.stubd.plist 2>/dev/null; then
      launchctl load -w /Library/LaunchDaemons/com.satnet.stubd.plist 2>/dev/null || true
    fi
    # bootstrap / load -w 的返回码不可信（已加载过会报 already loaded），直接问 launchd 现在有没有这个 label。
    if ! launchctl print system/com.satnet.stubd >/dev/null 2>&1; then
      rm -f /Library/LaunchDaemons/com.satnet.stubd.plist 2>/dev/null || true
      echo "[err] launchd 没能装载 com.satnet.stubd：已把刚拷的 plist 撤掉，" >&2
      echo "[err] 不留一个下次开机才生效的半注册状态（KeepAlive=true 起不来会一直重试）。" >&2
      echo "[err] 配置和二进制都在，手动装载试一次：" >&2
      echo "[err]   sudo launchctl bootstrap system /Library/LaunchDaemons/com.satnet.stubd.plist" >&2
      if service_failed; then STARTED_BG=1; else exit 1; fi
    fi
    if [ "$STARTED_BG" = "1" ]; then
      start_background || exit 1
      STARTED=1; SYSTEM=0
      MODE_NOTE="后台进程（launchd 装载失败，自动退的）"
    else
      # 改了配置要立刻生效，不然得等下次开机，用户以为没装好。
      launchctl kickstart -k system/com.satnet.stubd 2>/dev/null || true
      echo "[ok] 已让 launchd 常驻（日志：/var/log/satnet-stubd.log）"
    fi
  elif have_systemd; then
    SERVICE_OK=1
    if ! systemctl enable satnet-stubd >/dev/null 2>&1; then
      # enable 都做不到就别把 unit 留在那儿：下一次开机它可能被别的 trigger 拉起来，
      # 而这次安装实际上没配成。
      rm -f /etc/systemd/system/satnet-stubd.service 2>/dev/null || true
      systemctl daemon-reload >/dev/null 2>&1 || true
      echo "[err] systemctl enable 失败：已把刚装的单元撤掉（配置与二进制留着，没动身份）。" >&2
      echo "[err] 手动试一次看细节：systemctl enable --now satnet-stubd" >&2
      SERVICE_OK=0
    fi
    if [ "$SERVICE_OK" = "1" ] && ! systemctl restart satnet-stubd 2>/dev/null; then
      # 起不来就 disable：单测里这台机器现在就在 crash loop（RestartSec=5 会一直拉），
      # 而且用户完全看不出来。
      systemctl disable satnet-stubd >/dev/null 2>&1 || true
      rm -f /etc/systemd/system/satnet-stubd.service 2>/dev/null || true
      systemctl daemon-reload >/dev/null 2>&1 || true
      echo "[err] 服务起不来：已 disable 并撤掉单元，不留一个开机自启的坏服务。" >&2
      echo "[err] 先手动跑一次看真实报错：$(basename "$DEST_BIN") --config $CFG" >&2
      SERVICE_OK=0
    fi
    if [ "$SERVICE_OK" = "1" ]; then
      echo "[ok] 已 enable + start（开机自启，崩溃 5 秒后自动重试）"
    elif service_failed; then
      # 单元已经撤干净，这里只补一个进程：桩照样在线干活，代价是重启后不会自己回来。
      start_background || exit 1
      STARTED=1; SYSTEM=0
      MODE_NOTE="后台进程（systemd 服务起不来，自动退的）"
    else
      exit 1
    fi
  else
    # 没有可跑的 systemd：--system 这条路起不了常驻服务。加了 --run 就退一步用后台进程，
    # 没加就照旧判失败 —— 不能既不 enable 也不启动还报成功。
    if [ "$RUN" = "1" ]; then
      start_background || exit 1
      STARTED=1
    else
      INSTALLED=0
    fi
  fi
else
  # --no-start 在两种形态下都不启动：单元文件照样就位，启动交给调用方（容器 CMD 等）。
  if [ "$RUN" = "1" ] && [ "$NO_START" = "0" ]; then
    start_background || exit 1
    STARTED=1
  fi
fi

# ---------------- 7) 说明结果，并把「换 secret 等于换机器」这条讲清楚 ----------------
if [ "$GENERATED" = "1" ]; then
  # 不打印明文：终端回滚缓冲、截图、CI 日志都留得住明文，而这就是一台机器的身份。
  echo "[ok] 已现场生成 link_secret 并写入 ${CFG}（不打印明文；要自己确认就 cat 这个文件）"
  {
    echo "[i ] link_secret 代表「一个推理引擎」这一个节点的身份，不是这台机器的硬件指纹："
    echo "[i ]   * 本机再生成一个新的 secret，中心就把它当成新节点接入、要重新开渠道；"
    echo "[i ]     旧渠道、历史结算、健康记录不再和这台机器关联（中心不会删它们，只是接不上）。"
    echo "[i ]   * 管理员在中心侧对同一个节点做 rotate 是另一回事：节点本身保留，只是换令牌 —— "
    echo "[i ]     那种情况把新令牌用 --secret <新令牌> 传进来就行。"
    echo "[i ] A link_secret identifies one inference engine (one node), not this machine's hardware:"
    echo "[i ]   * generating a different secret locally makes the center see a brand-new node with a"
    echo "[i ]     brand-new channel. The old channel, settlement history and health records are kept"
    echo "[i ]     on the center but are no longer linked to this machine (they are not deleted)."
    echo "[i ]   * an admin rotating the token of the same node on the center is a different operation:"
    echo "[i ]     the node itself is kept, only its token changes - pass that new token with --secret."
    echo "[i ] 所以备份 = 备份 ${CFG}（外加状态目录 ${STATE_DIR}），别弄丢。"
  }
fi
if [ "$INSTALLED" = "1" ]; then
  # 形态必须写在结尾：服务用 systemctl/launchctl 停，进程用 kill + pid 文件停，
  # 搞错的人只会对着一个不存在的 service 名敲命令。
  echo "[i ] 本次形态：${MODE_NOTE}"
  if [ "$STARTED" = "1" ]; then
    # 进程在跑，但没有任何服务注册过：这两句必须说清楚，否则机器一重启就会发现
    # 「昨天还在的桩今天没了」，而用户以为装的是开机自启。
    echo "[!] 桩已在后台运行（pid $(cat "$STATE_DIR/stubd.pid" 2>/dev/null)），但**没有注册任何服务**：机器或容器重启后不会自动拉起。"
    echo "[next] 看日志：tail -f $STATE_DIR/stubd.log"
    echo "[next] 停掉：kill $(cat "$STATE_DIR/stubd.pid" 2>/dev/null)（--uninstall 也会顺手停它）"
    echo "[next] 容器里更稳的做法：把「$DEST_BIN --config ${CFG}」写成容器 CMD，让它当 PID 1"
    if [ "$SYSTEM" = "1" ]; then
      echo "[next] 这台机器哪天有了 systemd（比如 WSL 开启 systemd），重跑 sudo $HERE/install.sh --system 就是开机自启 + 崩溃自拉起"
    fi
  elif [ "$SYSTEM" = "1" ]; then
    echo "[ok] stubd 已开机常驻：配置 ${CFG}（权限 $(stat -c '%a %U:%G' "$CFG" 2>/dev/null || stat -f '%Sp %Su:%Sg' "$CFG")，含 link_secret，备份它）"
    if [ "$(uname -s)" = "Darwin" ]; then
      # macOS 上没有 systemctl / journalctl：把用户指挥到不存在的命令上，只会让人以为没装好。
      echo "[next] 看服务真实状态：sudo launchctl print system/com.satnet.stubd | grep -E 'state|last exit code|pid'"
      echo "[next] 看日志：sudo tail -f /var/log/satnet-stubd.log"
      echo "[next] 改了配置想立刻生效：sudo launchctl kickstart -k system/com.satnet.stubd"
    else
      echo "[next] 看服务真实状态：systemctl status satnet-stubd --no-pager"
      if command -v journalctl >/dev/null 2>&1; then
        echo "[next] 看日志：journalctl -u satnet-stubd -f   （macOS：tail -f /var/log/satnet-stubd.log）"
      else
        echo "[next] 看日志：tail -f /var/log/satnet-stubd.log"
      fi
      echo "[next] 停一次：sudo systemctl stop satnet-stubd；彻底撤掉：sudo $0 --uninstall"
    fi
  else
    echo "[!] 用户级安装：没有注册任何服务，也没有起后台进程（本次按 --no-start 只落文件）。"
    echo "[!] 前台试跑（看日志最直接，Ctrl-C 就停）：$DEST_BIN --config $CFG"
    echo "[!] 本次就要它在后台跑：去掉 --no-start 重跑（默认形态会自动选服务或后台进程）"
    if [ -n "$SERVICE_WHY" ]; then
      echo "[!] 开机常驻：${SERVICE_WAY}（这次没走服务，原因：${SERVICE_WHY}）"
    else
      echo "[!] 开机常驻：在有 systemd 的机器上 sudo $HERE/install.sh --setup-key <中心 API 密钥>"
      echo "[!] 没有 systemd 的机器（容器常见）：直接重跑本脚本就会退成后台进程；更稳的是让容器把桩当 CMD"
    fi
  fi
  # 配置文件已被真二进制验过：改动前那份就没必要留着（留着只会让人分不清现在生效的是哪份）。
  [ -n "$CFG_BAK" ] && rm -f "$CFG_BAK"
  echo "[i ] 生效配置（版本 / 配置路径 / account / 由 link_secret 派生的 node_id / 引擎，不含令牌）："
  "$BIN" --config "$CFG" --print-paths
  echo "[i ] 装完后中心侧还要新建 / 编辑渠道才能用（中心文档「接入推理资源」）。"
  # 卸载该敲哪条命令：从自解压包进来时 $0 是 /tmp/stubd-selfextract.XXXX 里的临时路径，
  # 外壳解完就删，照这条抄会得到「文件不存在」。所以外壳传 STUB_SELFEXTRACT（用户手上那个
  # 文件的实际路径），有它就用它 —— 卸载这件事必须是用户真能照着敲出来的。
  UNINSTALL_HINT="${STUB_SELFEXTRACT:-$0}"
  if [ "$SYSTEM" = "1" ]; then
    echo "[i ] 卸载：sudo $UNINSTALL_HINT --uninstall（停服务 + 删 systemd 单元/LaunchDaemon，故意保留配置与状态）"
  else
    echo "[i ] 卸载：sudo $UNINSTALL_HINT --uninstall（顺手停掉本次的后台进程，故意保留配置与状态）"
  fi
else
  echo "[err] 文件已就位，但这台机器起不起来常驻服务（见上面的 [warn]）：退出码非 0。" >&2
  echo "[err] 容器 / LXC / 没开 systemd 的 WSL：重跑本脚本加 --run；或把 $DEST_BIN --config ${CFG} 写成容器 CMD。" >&2
  exit 1
fi