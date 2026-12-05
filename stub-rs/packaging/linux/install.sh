#!/bin/sh
# tar.gz 安装脚本（在解压目录里跑）。Linux 只发 musl 全静态包，所以这一个脚本
# 就是 Debian/Ubuntu/CentOS/RHEL/Alma/Rocky/Alpine 的统一安装入口。
#
#   ./install.sh                          # 当前用户：~/.local/bin/stubd + ~/.config/stubd/config.toml
#   sudo ./install.sh --system            # root：/usr/local/bin/stubd + /etc/stubd/config.toml + systemd 单元
#   sudo ./install.sh --system \
#        --center wss://center/satnet/tunnel --secret <link_secret> \
#        --account <中心用户名> [--engine-base http://127.0.0.1:11434]
#                                         # 顺手把配置写好，装完直接开机自启并启动
#   sudo ./install.sh --system --uninstall # 停服 + 取消自启 + 删二进制/单元；保留配置与账本
#
# --system 默认 systemctl enable --now（激进）：令牌都给了就直接开机自启并连上中心。
# 只有一种情况不 --now：配置里 link_secret 还是示例占位符 —— 那样进程会立刻退出、
# 被 Restart=always 反复拉起，中心侧还多一台「连不上」的机器；这时单元已 enable，
# 脚本会打印一条 systemctl start 的提示。
set -eu

BIN=./bin/stubd
UNIT=./share/satnet/satnet-stubd.service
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
    -h|--help) sed -n '2,16p' "$0"; exit 0 ;;
    *) echo "未知参数: $1" >&2; exit 2 ;;
  esac
done

CFG_SYSTEM=/etc/stubd/config.toml
UNIT_SYSTEM=/etc/systemd/system/satnet-stubd.service
TMPFILES=/usr/lib/tmpfiles.d/stubd.conf
STATE_DIR=/var/lib/stubd

have_systemd() { [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; }

# 服务以 User=stubd 跑：属组只有 stubd + 0640 才是「凭据只给这个服务读」，
# 0600 + 属主 root 等于让节点起不来、只报一句 Permission denied（实测踩过）。
protect_config() { # $1 = 配置文件路径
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

ensure_user() {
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
  if have_systemd; then
    systemctl disable --now satnet-stubd >/dev/null 2>&1 || true
    systemctl stop satnet-stubd >/dev/null 2>&1 || true
    rm -f "$UNIT_SYSTEM"
    systemctl daemon-reload || true
  else
    echo "本机没有 systemd：先手动停掉 stubd 进程再删二进制。" >&2
  fi
  rm -f /usr/local/bin/stubd "$TMPFILES" "$UNIT_SYSTEM"
  echo "已卸载：/usr/local/bin/stubd、systemd 单元、tmpfiles.d 条目"
  echo "保留（升级/重装还要用）："
  echo "  $CFG_SYSTEM                 # link_secret + account，这台机器的身份"
  echo "  $STATE_DIR                  # 本地留底账本"
  echo "彻底清掉：rm -f $CFG_SYSTEM && rm -rf $STATE_DIR"
  echo "注意：删了 link_secret 就等于换一台节点，中心侧渠道与历史结算不会跟着走。"
  exit 0
fi

[ -f "$BIN" ] || { echo "找不到 $BIN（请在解压目录里运行）" >&2; exit 1; }

# ---------------------------------------------------------------- 系统安装
if [ "$SYSTEM" = 1 ]; then
  [ "$(id -u)" = 0 ] || { echo "--system 需要 root（或用 sudo）" >&2; exit 1; }
  install -m 755 "$BIN" /usr/local/bin/stubd
  mkdir -p /etc/stubd
  [ -f "$CFG_SYSTEM" ] || install -m 644 "$EXAMPLE" "$CFG_SYSTEM"
  install -m 644 "$EXAMPLE" /etc/stubd/config.example.toml
  ensure_user || echo "（建不了 stubd 用户：服务会以 root 跑，建议手动 useradd stubd）" >&2
  protect_config "$CFG_SYSTEM"
  if have_systemd; then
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
  echo "已安装到 $DEST_BIN（确认 PATH 里有 ~/.local/bin）"
fi

# ---------------------------------------------------------------- 写配置
if [ -n "$CENTER" ] || [ -n "$SECRET" ] || [ -n "$ACCOUNT" ] || [ -n "$ENGINE" ]; then
  [ -f "$CFG" ] || install -m 600 "$EXAMPLE" "$CFG"
  tmp="$CFG.tmp"
  sed -e "$(printf 's#^center_url = .*#center_url = "%s"#' "$CENTER")" \
      -e "$(printf 's#^link_secret = .*#link_secret = "%s"#' "$SECRET")" \
      -e "$(printf 's#^account = .*#account = "%s"#' "$ACCOUNT")" \
      -e "$(printf 's#^engine_base = .*#engine_base = "%s"#' "$ENGINE")" \
      "$CFG" > "$tmp" && mv "$tmp" "$CFG"
  if [ "$SYSTEM" = 1 ]; then protect_config "$CFG"; else chmod 600 "$CFG"; fi
  echo "已写入配置 $CFG"
fi

# ---------------------------------------------------------------- 启用
# 激进默认：--system 一律开机自启。配置里令牌是实值就连上，仍是占位符就先不启动。
started=0
if [ "$SYSTEM" = 1 ] && have_systemd; then
  systemctl daemon-reload || true
  systemctl enable satnet-stubd >/dev/null 2>&1 || true
  secret_now=$(sed -n 's/^link_secret *= *"\(.*\)"$/\1/p' "$CFG" | head -1)
  case "$secret_now" in
    ""|*请替换*|*"your "*|*"replace"*) : ;;
    *)
      if [ "${#secret_now}" -ge 16 ]; then
        systemctl restart satnet-stubd && started=1
      fi
      ;;
  esac
fi

echo
echo "下一步："
echo "  1) 检查配置：$CFG"
echo "  2) 自检引擎：$DEST_BIN --self-check --config $CFG"
if [ "$started" = "1" ]; then
  echo "  3) 已开机自启并启动：journalctl -u satnet-stubd -f   # 看到 registered 即接入"
else
  if [ "$SYSTEM" = 1 ] && have_systemd; then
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
