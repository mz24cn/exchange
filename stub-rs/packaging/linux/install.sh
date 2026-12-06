#!/bin/sh
# tar.gz 安装脚本（在解压目录里跑）。Linux 只发 musl 全静态包，所以这一个脚本
# 就是 Debian/Ubuntu/CentOS/RHEL/Alma/Rocky/Alpine 的统一安装入口；macOS 用同一个
# 脚本，但常驻交给 launchd（LaunchDaemon），不是 systemd。
#
#   ./install.sh                           # 当前用户：~/.local/bin/stubd + ~/.config/stubd/config.toml
#   sudo ./install.sh --system             # root：/usr/local/bin/stubd + /etc/stubd/config.toml + 服务
#   sudo ./install.sh --system \
#        --secret <节点令牌> --account <中心用户名>
#                                          # 顺手把配置写好，装完直接开机自启并启动。
#                                          # --center 可省：不传就用包里烘的默认中心
#                                          # （wss://x.ei.ac.cn/satnet/tunnel）；自建中心才传
#   sudo ./install.sh --system --uninstall  # 停服 + 取消自启 + 删二进制/服务；保留配置与账本
#
# 节点令牌（link_secret）不是调模型用的那个 key：它往「供给」方向走，一台机器一个。
# 自己生成一个就行（中心首次见到会自动建档，归属看 --account）：openssl rand -hex 16
#
# --system 默认「开机自启 + 立即启动」（刻意激进）：令牌都给了就直连中心。
# 只有一种情况不立即启动：配置里 link_secret 还是示例占位符 —— 那样进程会立刻退出、
# 被 Restart=always / KeepAlive 反复拉起，中心侧还多一台「连不上」的机器；这时服务已
# 设为自启，脚本会打印一条手动 start 的提示。
set -eu

BIN=./bin/stubd
UNIT=./share/satnet/satnet-stubd.service
PLIST=./share/satnet/com.satnet.stubd.plist
EXAMPLE=./etc/stubd/config.example.toml
SYSTEM=0
UNINSTALL=0
CENTER=""
SECRET=""
ACCOUNT=""
ENGINE=""

while [ $# -gt 0 ]; do
  case "$1" in
    --system) SYSTEM=1; shift ;;
    --uninstall) SYSTEM=1; UNINSTALL=1; shift ;;
    --center) CENTER="$2"; shift 2 ;;
    --secret) SECRET="$2"; shift 2 ;;
    --account) ACCOUNT="$2"; shift 2 ;;
    --engine-base) ENGINE="$2"; shift 2 ;;
    -h|--help) sed -n '2,17p' "$0"; exit 0 ;;
    *) echo "未知参数: $1" >&2; exit 2 ;;
  esac
done

OS="$(uname -s)"
CFG_SYSTEM=/etc/stubd/config.toml
UNIT_SYSTEM=/etc/systemd/system/satnet-stubd.service
PLIST_SYSTEM=/Library/LaunchDaemons/com.satnet.stubd.plist
LAUNCHD_LABEL=com.satnet.stubd      # launchctl 用 label 寻址，不是文件路径
TMPFILES=/usr/lib/tmpfiles.d/stubd.conf
STATE_DIR=/var/lib/stubd
LOG_MAC=/var/log/satnet-stubd.log   # plist 里 StandardOut/ErrorPath 指到这里

have_systemd() { [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; }

# 服务身份与配置权限要配套：Linux 上 unit 里写 User=stubd，属组只有 stubd + 0640 才是
# 「凭据只给这个服务读」，0600 + 属主 root 等于让节点起不来、只报一句 Permission denied
# （实测踩过）。macOS 的 LaunchDaemon 默认以 root 跑，没有 stubd 这个用户可降，所以
# 改成 root:wheel + 0600 —— 别照抄 Linux 那套 0640，那在 mac 上没有任何组能读。
protect_config() { # $1 = 配置文件路径
  if [ "$OS" = Darwin ]; then
    chown root:wheel "$1"; chmod 600 "$1"
    return 0
  fi
  chmod 640 "$1"
  if id stubd >/dev/null 2>&1; then
    chown root:stubd "$1"
    if command -v su >/dev/null 2>&1; then
      su -s /bin/sh stubd -c "test -r $1" 2>/dev/null || {
        echo "警告：stubd 用户读不到 $1，服务起不来。" >&2
        echo "      修：chown root:stubd $1 && chmod 640 $1" >&2
      }
    fi
  else
    chown root:root "$1"
  fi
}

# mac 上没有 useradd/groupadd/getent；建一个 daemon 用户要走 sysadminctl/dscl，那是另一套
# 故事。当前 LaunchDaemon 以 root 常驻，先不建用户（少一个「建不出来还以为建好了」的坑）。
ensure_user() {
  [ "$OS" = Darwin ] && return 1
  if ! getent group stubd >/dev/null 2>&1; then
    groupadd -r stubd 2>/dev/null || addgroup --system stubd 2>/dev/null || true
  fi
  if ! id stubd >/dev/null 2>&1; then
    useradd -r -g stubd -d "$STATE_DIR" -s /sbin/nologin stubd 2>/dev/null ||
      adduser --system --ingroup stubd --no-create-home --home "$STATE_DIR" \
        --shell /usr/sbin/nologin stubd 2>/dev/null || true
  fi
  id stubd >/dev/null 2>&1
}

# ---------------------------------------------------------------- 卸载
if [ "$UNINSTALL" = "1" ]; then
  [ "$(id -u)" = 0 ] || { echo "--uninstall 需要 root（或用 sudo）" >&2; exit 1; }
  removed=""
  if [ "$OS" = Darwin ]; then
    # label 寻址，plist 已经删掉也先 bootout，免得 launchd 里留个孤儿定义。
    launchctl bootout "system/$LAUNCHD_LABEL" >/dev/null 2>&1 ||
      launchctl unload -w "$PLIST_SYSTEM" >/dev/null 2>&1 || true
    rm -f "$PLIST_SYSTEM"
    removed="/usr/local/bin/stubd、LaunchDaemon $PLIST_SYSTEM"
  elif have_systemd; then
    systemctl disable --now satnet-stubd >/dev/null 2>&1 || true
    systemctl stop satnet-stubd >/dev/null 2>&1 || true
    rm -f "$UNIT_SYSTEM"
    systemctl daemon-reload || true
    removed="/usr/local/bin/stubd、systemd 单元、tmpfiles.d 条目"
  else
    echo "本机没有 systemd：先手动停掉 stubd 进程再删二进制。" >&2
    removed="/usr/local/bin/stubd"
  fi
  rm -f /usr/local/bin/stubd "$TMPFILES" "$UNIT_SYSTEM"
  echo "已卸载：$removed"
  echo "保留（升级/重装还要用）："
  echo "  $CFG_SYSTEM                 # link_secret + account，这台机器的身份"
  echo "  $STATE_DIR                  # 本地留底账本"
  echo "彻底清掉：rm -f $CFG_SYSTEM && rm -rf $STATE_DIR"
  echo "注意：删了 link_secret 就等于换一台节点，中心侧的渠道与历史结算不会跟着走。"
  exit 0
fi

[ -f "$BIN" ] || { echo "找不到 ${BIN}（请在解压目录里运行）" >&2; exit 1; }

# ---------------------------------------------------------------- 系统安装
if [ "$SYSTEM" = 1 ]; then
  [ "$(id -u)" = 0 ] || { echo "--system 需要 root（或用 sudo）" >&2; exit 1; }
  install -m 755 "$BIN" /usr/local/bin/stubd
  mkdir -p /etc/stubd
  [ -f "$CFG_SYSTEM" ] || install -m 644 "$EXAMPLE" "$CFG_SYSTEM"
  install -m 644 "$EXAMPLE" /etc/stubd/config.example.toml
  ensure_user || [ "$OS" = Darwin ] || echo "（建不了 stubd 用户：服务会以 root 跑，建议手动 useradd stubd）" >&2
  protect_config "$CFG_SYSTEM"
  if [ "$OS" = Darwin ]; then
    [ -f "$PLIST" ] || { echo "包里缺 ${PLIST}（这份包不带 launchd 定义）" >&2; exit 1; }
    # launchd 只认 /Library/LaunchDaemons 下 root:wheel、无写组权限的 plist，且文件名必须
    # 与 Label 一致；否则 bootstrap 会静默不生效（或拒绝加载）。
    mkdir -p /Library/LaunchDaemons
    install -m 644 -o root -g wheel "$PLIST" "$PLIST_SYSTEM"
    mkdir -p "$STATE_DIR"
    chown root:wheel "$STATE_DIR"; chmod 755 "$STATE_DIR"
  elif have_systemd; then
    install -m 644 "$UNIT" "$UNIT_SYSTEM"
    printf 'd %s 0750 stubd stubd -\n' "$STATE_DIR" > "$TMPFILES"
    systemd-tmpfiles --create "$TMPFILES" 2>/dev/null || mkdir -p "$STATE_DIR"
    if id stubd >/dev/null 2>&1; then chown stubd:stubd "$STATE_DIR"; chmod 750 "$STATE_DIR"; fi
  else
    echo "本机没有 systemd：直接用前台或你的进程管理器启动 /usr/local/bin/stubd"
  fi
  CFG="$CFG_SYSTEM"
  DEST_BIN=/usr/local/bin/stubd
else
  DEST_BIN="$HOME/.local/bin/stubd"
  CFG="$HOME/.config/stubd/config.toml"
  mkdir -p "$HOME/.local/bin" "$(dirname "$CFG")"
  install -m 755 "$BIN" "$DEST_BIN"
  [ -f "$CFG" ] || install -m 600 "$EXAMPLE" "$CFG"
  chmod 600 "$CFG"   # 用户级安装：只有你自己可读，够了
  echo "已安装到 ${DEST_BIN}（确认 PATH 里有 ~/.local/bin）"
fi

# macOS：浏览器下载的 tar 带 com.apple.quarantine，解包时会传到每个文件；launchd 拉这种
# 二进制会被 Gatekeeper 拦（症状是服务一直重启）。这里只清刚装上的这一个文件。
if [ "$OS" = Darwin ]; then
  xattr -d com.apple.quarantine "$DEST_BIN" 2>/dev/null || true
fi

# ---------------------------------------------------------------- 写配置
if [ -n "$CENTER" ] || [ -n "$SECRET" ] || [ -n "$ACCOUNT" ] || [ -n "$ENGINE" ]; then
  [ -f "$CFG" ] || install -m 600 "$EXAMPLE" "$CFG"

  # 只写你真给的值。没给的键保持示例里的样子 —— 示例里 center_url 是注释掉的，
  # 不传 --center 就用二进制里烘的出厂默认中心。原来那版无条件 sed 四个键，
  # 只传 --secret 时会把 center_url 写成空串：桩连不上，日志里也看不到线索。
  set_toml() { # $1=键 $2=值
    # 用 awk 而不是 sed：中心地址里有 /，改成 # 作分隔符后，模式里那个「注释掉的键」
    # 的 # 又会提前终止 s 命令（实测 sed: unknown option to `s'）。awk 传值没有
    # 分隔符问题，也不用担心值里的 & 和 \。
    key="$1"; val="$2"
    tmp="$CFG.tmp"
    if ! awk -v key="$key" -v val="$val" '
      BEGIN { done = 0 }
      # 行首空格 + 可选注释符 + key + 可选空格 + = 才算这个键的赋值行
      $0 ~ "^[[:space:]]*#?[[:space:]]*" key "[[:space:]]*=" {
        if (!done) { printf "%s = \"%s\"\n", key, val; done = 1 }
        next  # 同一个键出现多次（注释版 + 旧值）只留第一条，避免「后写的才生效」
      }
      { print }
      END { if (!done) printf "%s = \"%s\"\n", key, val }
    ' "$CFG" >"$tmp"; then
      rm -f "$tmp"
      echo "写入 $CFG 的 $key 失败" >&2
      return 1
    fi
    mv "$tmp" "$CFG"
  }

  if [ -n "$CENTER" ]; then set_toml center_url "$CENTER"; fi
  if [ -n "$SECRET" ]; then set_toml link_secret "$SECRET"; fi
  if [ -n "$ACCOUNT" ]; then set_toml account "$ACCOUNT"; fi
  if [ -n "$ENGINE" ]; then set_toml engine_base "$ENGINE"; fi
  if [ -z "$CENTER" ]; then
    echo "  中心：没传 --center，用包内烘的默认中心；要换就在 $CFG 里加一行 center_url"
  fi

  if [ "$SYSTEM" = 1 ]; then protect_config "$CFG"; else chmod 600 "$CFG"; fi
  echo "已写入配置 $CFG"
fi

# ---------------------------------------------------------------- 启用
# 激进默认：--system 一律设开机自启。配置里令牌是实值就连上，仍是占位符就先不启动。
started=0
secret_now=$(sed -n 's/^link_secret *= *"\(.*\)"$/\1/p' "$CFG" | head -1)
real_secret=0
case "$secret_now" in
  ""|*请替换*|*"your "*|*"replace"*) : ;;
  *) [ "${#secret_now}" -ge 16 ] && real_secret=1 ;;
esac

if [ "$SYSTEM" = 1 ] && [ "$OS" = Darwin ]; then
  # bootstrap = 加载并开机自启（旧的 load -w 在启动后的 mac 上已不可靠）；kickstart 立刻跑
  # 一次并复用已加载的定义，避免「已 bootout 过所以 bootstrap 报 already loaded」。
  launchctl bootout "system/$LAUNCHD_LABEL" >/dev/null 2>&1 || true
  if launchctl bootstrap system "$PLIST_SYSTEM"; then
    launchctl enable "system/$LAUNCHD_LABEL" >/dev/null 2>&1 || true
    if [ "$real_secret" = 1 ]; then
      launchctl kickstart -k "system/$LAUNCHD_LABEL" && started=1
    else
      # plist 带 RunAtLoad，bootstrap 就会拉起来；实值缺失时靠 KeepAlive 会反复重启，
      # 所以把已拉起的进程停掉，别在中心侧留一台连不上的机器。
      launchctl kill TERM "system/$LAUNCHD_LABEL" >/dev/null 2>&1 || true
    fi
  else
    echo "launchctl bootstrap 失败：${PLIST_SYSTEM}（确认 root、文件名与 Label 一致）" >&2
  fi
elif [ "$SYSTEM" = 1 ] && have_systemd; then
  systemctl daemon-reload || true
  systemctl enable satnet-stubd >/dev/null 2>&1 || true
  if [ "$real_secret" = 1 ]; then
    systemctl restart satnet-stubd && started=1
  fi
fi

echo
echo "下一步："
echo "  1) 检查配置：$CFG"
echo "  2) 自检引擎：$DEST_BIN --self-check --config $CFG"
if [ "$started" = "1" ]; then
  if [ "$OS" = Darwin ]; then
    echo "  3) 已设开机常驻并启动：sudo tail -f $LOG_MAC   # 看到 registered 即接入"
  else
    echo "  3) 已开机自启并启动：journalctl -u satnet-stubd -f   # 看到 registered 即接入"
  fi
else
  if [ "$SYSTEM" = 1 ] && [ "$OS" = Darwin ]; then
    echo "  3) 已设开机常驻，但未启动（$CFG 里 link_secret 还是占位符/太短）："
    echo "       sudo launchctl kickstart -k system/$LAUNCHD_LABEL"
  elif [ "$SYSTEM" = 1 ] && have_systemd; then
    echo "  3) 已设开机自启，但未启动（$CFG 里 link_secret 还是占位符/太短）："
    echo "       sudo systemctl start satnet-stubd"
  else
    echo "  3) 前台试跑（看日志最直接）：$DEST_BIN --config $CFG"
  fi
fi
if [ "$SYSTEM" = 1 ]; then
  echo "  卸载：sudo $0 --system --uninstall   # 保留配置与本地账本"
fi
echo
echo "注意：这台机器的身份是配置里的 link_secret + account（供应商账号名），"
echo "      不是某个本地文件。换 link_secret 等于换一台节点，"
echo "      中心侧的渠道与历史结算不会跟着走 —— 重装/迁移前请备份配置文件。"
