#!/bin/sh
# 安装脚本的身份参数回归测试（Linux；POSIX sh，跑得快，无网络、无真服务）。
#
#   ./packaging/tests/install-identity.sh
#
# 思路：造一个假包目录（bin/stubd 是假二进制）+ 假 HOME + 假 systemctl/launchctl，
# 把 install.sh 的每条身份规则都跑一遍。为什么值得单测：这些规则一旦写错，症状是
# 「中心 401」或「这台机器在中心变成新节点、旧渠道和历史结算接不上」—— 都是装完当天
# 看不出来、几周后才炸的事故。
#
# 覆盖：
#   缺 setup-key → 中英双语提示含中心地址、非 0 退出、且没有任何副作用（不装文件、不注册、
#   不 enable、不启动）；已有配置里的 account 有效（不静默套默认值）；CLI --account 覆盖并落盘；
#   缺 secret → 用 /dev/urandom 或 python3 现场生成 64 位十六进制、不打印明文；
#   已有合法 secret 一律保留（含「装第二次 = 重装」）；占位值只按整串精确识别；
#   含 replace / 请替换 子串的合法值不被误杀；过短 / 带引号 / 带反斜杠的值报错且不改动原配置；
#   --system 且 systemd 在跑 → 真的 enable + restart，配置权限 0640 root:stubd；
#   配置读不通（假 stubd 失败）→ 不 enable、不装单元；--help 覆盖整段头部注释。
#
# --system 那一组需要 root（要写 /etc 与 /usr/local/bin）。非 root 时明确 SKIP，
# 不拿用户级结果冒充。macOS / Windows 的实机路径这里跑不了：macOS 用 --system 分支的
# 静态审阅 + 前台路径手测，Windows 的 install-service.ps1 没有 pwsh 就只能静态审阅，
# 都写进 REPORT，不在这里假称跑过。
set -u

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"     # stub-rs/
# STUB_INSTALL_SRC：发版时把**包里那份** install.sh 拿来跑同一套用例，而不是仓库里的。
# 两者理论上相同，但「中心正在提供的那个包」才是用户真正会跑的（0.1.4 的 macOS 包就是
# 仓库修好之前出的）。用法：STUB_INSTALL_SRC=/path/to/unpacked/install.sh ./install-identity.sh
SRC_INSTALL="${STUB_INSTALL_SRC:-$ROOT/packaging/linux/install.sh}"
UNIT_SRC="$ROOT/packaging/systemd/satnet-stubd.service"
EXAMPLE_SRC="$ROOT/packaging/config.example.toml"
[ -f "$SRC_INSTALL" ] || { echo "找不到 $SRC_INSTALL"; exit 2; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/stubd-installer-test.XXXXXX")"

# HOME 钉在沙箱里：安装器会看「用户级配置里有没有 link_secret」（把桩从用户级改成常驻
# 服务时沿用同一条身份），不钉住就会被跑测试这台机器自己的 ~/.config/stubd 影响 ——
# 报出来像脚本坏了，其实是宿主状态。
HOME="$WORK/home"; export HOME
# have_systemd 的判据是 /run/systemd/system。这台机器上没有（容器 / WSL）就临时建一个来
# 驱动 systemd 分支，退出时一定撤掉 —— 留着它，下一次跑就会把「没有 systemd」那条分支
# 悄悄 skip 掉，测试就再也盖不住这条路径了。
SYSTEMD_PREEXISTED=1
[ -d /run/systemd/system ] || SYSTEMD_PREEXISTED=0
# --system 那组会像真安装一样建 stubd 系统用户；测试自己建的自己在退出时删掉，
# 免得在 CI / 开发机上留下一个来历不明的账号。
STUBD_USER_CREATED=0
# 系统级残留：每个用例开头都 sys_reset，但最后一个用例跑完没人收 —— 留下一份 /etc/stubd
# 和一个注册过的 systemd 单元（ExecStart 指着早已删掉的测试二进制）比留 bug 更难查。
# 原本就存在的东西不动：测试不该把人家真装好的桩删了。
PRE_ETC=0; [ -d /etc/stubd ] && PRE_ETC=1
PRE_UNIT=0; [ -f /etc/systemd/system/satnet-stubd.service ] && PRE_UNIT=1
PRE_BIN=0; [ -e /usr/local/bin/stubd ] && PRE_BIN=1
PRE_STATE=0; [ -d /var/lib/stubd ] && PRE_STATE=1
PRE_USER=0; getent passwd stubd >/dev/null 2>&1 && PRE_USER=1
cleanup_end() {
  rm -rf "$WORK"
  [ "$PRE_UNIT" = 0 ] && rm -f /etc/systemd/system/satnet-stubd.service
  [ "$PRE_BIN" = 0 ] && rm -f /usr/local/bin/stubd
  [ "$PRE_ETC" = 0 ] && rm -rf /etc/stubd
  if [ "$SYSTEMD_PREEXISTED" = "0" ]; then rmdir /run/systemd/system /run/systemd 2>/dev/null || true; fi
  # 状态目录与系统用户：开闸跑过就得收干净。判据用「跑之前有没有」而不是「哪一步建的」——
  # 建用户的入口不止一处（install.sh 自己 useradd、组内 useradd、macOS 模拟分支也 mkdir），
  # 数漏一个就在开发机上留一个 uid 995 的账号和一个空的 /var/lib/stubd。
  [ "$PRE_STATE" = 0 ] && rm -rf /var/lib/stubd
  if [ "$PRE_USER" = 0 ] || [ "$STUBD_USER_CREATED" = "1" ]; then
    userdel stubd >/dev/null 2>&1 || true
    groupdel stubd >/dev/null 2>&1 || true
  fi
}
trap cleanup_end EXIT HUP INT TERM

# root 只是必要条件之一。这一组用例会**真刀真枪**写本机：/etc/stubd/config.toml、
# /usr/local/bin/stubd、/var/lib/stubd、/etc/systemd/system/satnet-stubd.service，还建 stubd
# 系统用户。一次性容器里无所谓，在**跑着真桩的开发机**上就是事故（2027-01-02 本机踩过：
# 测试造的假二进制装进了 /usr/local/bin，系统用户留下了，卸载用例还把在跑的用户级桩连
# pid 一起收走 —— 上面的 cleanup 只收尾文件，收尾不了被杀掉的进程）。所以除了 root，
# 还要显式开闸：STUB_TEST_ALLOW_SYSTEM_WRITES=1（CI 的容器 job 里设）。
SYSTEM_TESTS=0
if [ "$(id -u)" = "0" ] && [ "${STUB_TEST_ALLOW_SYSTEM_WRITES:-0}" = "1" ]; then SYSTEM_TESTS=1; fi
SYS_WHY="需要 root，且需要 STUB_TEST_ALLOW_SYSTEM_WRITES=1（这组会写 /etc、/usr/local/bin、/var/lib 并建系统用户，只在一次性容器里开）"
NO_SYS="${SYS_WHY}；且本机原本没有 systemd"

PASS=0; FAIL=0; SKIP=0
CASE=""
t()     { CASE="$1"; }
ok()    { PASS=$((PASS+1)); printf '  ok   %s\n' "$1"; }
bad()   { FAIL=$((FAIL+1)); printf '  FAIL %s\n' "$1"; printf '       用例: %s\n' "$CASE" >&2; }
skip()  { SKIP=$((SKIP+1)); printf '  skip %s（%s）\n' "$1" "$2"; }
has()   { case "$OUT" in *"$1"*) ok "含「$1」" ;; *) bad "应含「$1」" ;; esac; }
hasnt() { case "$OUT" in *"$1"*) bad "不该含「$1」" ;; *) ok "不含「$1」" ;; esac; }
code_is() { [ "$CODE" = "$1" ] && ok "退出码 $CODE" || bad "退出码应为 $1，实际 $CODE"; }
code_ne() { [ "$CODE" != "$1" ] && ok "退出码非 $1" || bad "退出码不该是 $1"; }
absent() { [ ! -e "$1" ] && ok "不存在 $2" || bad "不该存在 $2（$1）"; }
exists() { [ -e "$1" ] && ok "存在 $2" || bad "应存在 $2（$1）"; }

# ---------- 假包 ----------
PKG="$WORK/pkg"
mkdir -p "$PKG/bin" "$PKG/share/satnet" "$PKG/etc/stubd" "$WORK/fakebin" "$WORK/home"
cp "$SRC_INSTALL" "$PKG/install.sh"
cp "$UNIT_SRC" "$PKG/share/satnet/satnet-stubd.service"
cp "$ROOT/packaging/macos/com.satnet.stubd.plist" "$PKG/share/satnet/"   # macOS 形态的用例要装它
cp "$EXAMPLE_SRC" "$PKG/etc/stubd/config.example.toml"

# 假 stubd：只验「配置读不读得通」，口径跟真 stubd 一致（link_secret 至少 16 字符）。
# account 已经不参与身份（归属由 setup-key 在中心侧定），这里绝不能再要求它非空 ——
# 要求了就会把「不带 account 的正常安装」误判成坏包。真二进制行为由 verify.sh 与 harness 覆盖。
# 版本从「写死在脚本里的那一行」取，而不是从环境变量取：--update 的用例要比「已装的那份」
# 和「包内那份」两个版本号，而已装的那份就是这份脚本的副本。用 env 的话两边同时变，
# 「版本替换」那条消息永远测不到。
cat > "$PKG/bin/stubd" <<'FAKE'
#!/bin/sh
BAKED_VER=test
cfg=""; pp=0; enr=0
while [ $# -gt 0 ]; do
  case "$1" in --config) cfg="$2"; shift 2 ;; --print-paths) pp=1; shift ;; --enroll) enr=1; shift ;; *) shift ;; esac
done
[ -n "$cfg" ] || { echo "fake-stubd: 缺 --config" >&2; exit 2; }
[ -f "$cfg" ] || { echo "fake-stubd: 配置文件不存在 $cfg" >&2; exit 1; }
[ "${FAKE_STUBD_FAIL:-0}" = "1" ] && { echo "fake-stubd: 故意失败（模拟配置读不通）" >&2; exit 1; }
# 身份判定要跟真 stubd 一样只认「节点级那一段」：真 stubd 见 link_secret 落在 [[channels]]
# 里是硬报错（渠道不带身份），而这里如果只问「文件里任何位置有没有 link_secret」，
# 安装器把键补进渠道段这类缺陷就永远测不出来（2026-12-30 真实翻车正是这一条）。
sec=$(LC_ALL=C awk '
  { line = $0; sub(/^[ \t\r]+/, "", line) }
  !sec && line ~ /^#?[[:space:]]*\[/ { sec = 1 }
  line ~ "^#" { next }
  !sec && match(line, "^link_secret[[:space:]]*=[[:space:]]*\"") {
    t = substr(line, RSTART + RLENGTH); q = index(t, "\"")
    if (q > 0) { print substr(t, 1, q - 1); exit }
  }
' "$cfg")
inchan=$(LC_ALL=C awk '
  { line = $0; sub(/^[ \t\r]+/, "", line) }
  line ~ /^#?[[:space:]]*\[\[/ { inch = 1 }
  line ~ /^#?[[:space:]]*\[/ { insec = 1 }
  inch && line ~ "^(link_secret|setup_key)[[:space:]]*=" { n++ }
  END { print n + 0 }
' "$cfg")
[ "${inchan:-0}" = "0" ] || { echo "fake-stubd: 渠道不带身份：link_secret/setup_key 写在引擎/渠道段里了" >&2; exit 1; }
# 安装器现在把登记这一步交给桩（0.1.36 起不再把装机凭据写进配置）。--enroll 时只该从
# 环境里拿到那枚 key：把「拿到的是什么、配置里有几行 setup_key」记下来，让测试断言
# 「key 走环境变量、没落盘」。FAKE_ENROLL_FAIL=1 模拟中心不可达 / key 打错。
if [ "$enr" = "1" ]; then
  if [ -n "${FAKE_ENROLL_LOG:-}" ]; then
    _incfg=$(LC_ALL=C grep -c '^[[:space:]]*setup_key[[:space:]]*=' "$cfg" 2>/dev/null)
    printf 'enroll key=%s cfg_setup_key_lines=%s\n' "${SATNET_SETUP_KEY:-}" "${_incfg:-0}" >> "$FAKE_ENROLL_LOG"
  fi
  [ "${FAKE_ENROLL_FAIL:-0}" = "1" ] && { echo "fake-stubd: 模拟中心不可达，登记没走通" >&2; exit 1; }
  printf '已向中心登记本机（fake）\n'
  exit 0
fi
acc=$(LC_ALL=C awk 'match($0,/^[[:space:]]*account[[:space:]]*=[[:space:]]*"/){t=substr($0,RSTART+RLENGTH);q=index(t,"\"");if(q>0){print substr(t,1,q-1);exit}}' "$cfg")
[ "${#sec}" -ge 16 ] || { echo "fake-stubd: link_secret 至少 16 字符（当前 ${#sec}）" >&2; exit 1; }
LC_ALL=C printf '%s' "$sec" | LC_ALL=C grep -q '[[:cntrl:]]' && { echo "fake-stubd: link_secret 含控制字符" >&2; exit 1; }
printf 'stubd %s\n  配置: %s\n  account: %s\n  node_id: %s\n' "${FAKE_STUBD_VER:-$BAKED_VER}" "$cfg" "$acc" "nd_$(printf '%s' "$sec" | LC_ALL=C cksum | awk '{print $1}')"
# --run 用例要的是「进程活着 / 起来就退」两种形态。--print-paths 是安装前的配置校验，
# 不能一起常驻，否则脚本自己等自己 sleep。
if [ "$pp" = "1" ]; then exit 0; fi
if [ "${FAKE_STUBD_DIE:-0}" = "1" ]; then echo "fake-stubd: 模拟引擎地址错了，起来就退" >&2; exit 3; fi
if [ "${FAKE_STUBD_DAEMON:-0}" = "1" ]; then
  if [ -n "${FAKE_ENROLL_LOG:-}" ]; then
    printf 'daemon key=%s\n' "${SATNET_SETUP_KEY:-}" >> "$FAKE_ENROLL_LOG"
  fi
  printf 'fake-stubd: 常驻中\n'; sleep 120
fi
FAKE
chmod 755 "$PKG/bin/stubd"

# fake_ver <版本>：只改**包内**那份假二进制的版本号。已装到 ~/.local/bin（或 /usr/local/bin）
# 的那份是上一次 install 拷走的副本，不会被这次改动碰到 —— 这正是「旧版已装、包是新版」，
# install.sh 的「版本替换：旧 -> 新」才有东西可比。
fake_ver() {
  _tmp="$PKG/bin/stubd.tmp.$$"
  LC_ALL=C sed "s/^BAKED_VER=.*/BAKED_VER=$1/" "$PKG/bin/stubd" > "$_tmp" && mv -f "$_tmp" "$PKG/bin/stubd"
  chmod 755 "$PKG/bin/stubd"
}

# 假 systemctl / launchctl：把调用记到日志，好断言「校验没过之前绝不 enable / 绝不启动」。
cat > "$WORK/fakebin/systemctl" <<'FAKE'
#!/bin/sh
printf '%s\n' "$*" >> "${SYSCCTL_LOG:-/dev/null}"
# 用例开关：模拟「文件装好了但服务配不起来」。脚本必须回滚，
# 不能留一个开机自启、一直重试的坏服务。
case "$*" in
  restart\ *|start\ *) [ "${FAIL_START:-0}" = "1" ] && exit 1 ;;
esac
case "$*" in
  enable\ *) [ "${FAIL_ENABLE:-0}" = "1" ] && exit 1 ;;
esac
exit 0
FAKE
cat > "$WORK/fakebin/launchctl" <<'FAKE'
#!/bin/sh
printf '%s\n' "$*" >> "${LAUNCHCTL_LOG:-/dev/null}"
exit 0
FAKE
chmod 755 "$WORK/fakebin/systemctl" "$WORK/fakebin/launchctl"

CFG_USER="$WORK/home/.config/stubd/config.toml"
BIN_USER="$WORK/home/.local/bin/stubd"
SYSCCTL_LOG="$WORK/systemctl.log"
export SYSCCTL_LOG LAUNCHCTL_LOG

sys_reset() { rm -rf /etc/stubd /var/lib/stubd /usr/local/bin/stubd /etc/systemd/system/satnet-stubd.service; }
# 注意用 rm -rf + mkdir，不用 rm -rf "$HOME"/*：dotfile（.config/.local）不被 * 匹配，
# 会把上一个用例的残留带进下一个用例。
home_reset() { rm -rf "$WORK/home"; mkdir -p "$WORK/home"; }

# setup-key 是新机器的必填项（拿它在中心换 link_secret，用后即焚）。绝大多数用例关心的是
# account / secret / api-key 的落盘规则，所以默认替它们带上一个测试 setup-key；
# 只有「缺 setup-key 该拒装」那一组用 run_user_bare 原样跑。
TEST_SK="sk-IDENTITYTEST00000000000000000"
ENROLL_LOG="$WORK/enroll.log"   # 假桩把「被叫去登记时拿到了什么」记在这儿（key 明文只进这个文件）
run_user() {
  : > "$SYSCCTL_LOG"; : > "$ENROLL_LOG"
  # --run --no-start：把形态钉死成「用户级、只落文件」。0.1.21 起不带形态参数会自己选
  # （root + 有 systemd 就装成服务！），身份类用例只关心配置文件怎么写，必须钉住形态，
  # 也不能顺手拉起一个 sleep 的假进程留给下一个用例。
  OUT=$(HOME="$WORK/home" XDG_CONFIG_HOME= FAKE_ENROLL_LOG="$ENROLL_LOG" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" --run --no-start "$@" 2>&1)
  CODE=$?
  CFG_READ=$(cat "$CFG_USER" 2>/dev/null)   # 断言「值还在不在」用原始文件内容，不依赖某一种引号读法
}
run_user_bare() {
  : > "$SYSCCTL_LOG"; : > "$ENROLL_LOG"
  OUT=$(HOME="$WORK/home" XDG_CONFIG_HOME= FAKE_ENROLL_LOG="$ENROLL_LOG" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --run --no-start "$@" 2>&1)
  CODE=$?
  CFG_READ=$(cat "$CFG_USER" 2>/dev/null)
}
cfg_get() {
  LC_ALL=C awk -v k="$1" 'match($0,"^[[:space:]]*"k"[[:space:]]*=[[:space:]]*\""){t=substr($0,RSTART+RLENGTH);q=index(t,"\"");if(q>0){print substr(t,1,q-1);exit}}' "$2"
}

echo "== 1. 缺 setup-key（新身份）：中英双语 + 中心地址 + 非 0 退出 + 零副作用"
t "缺 setup-key（用户级）"
run_user_bare
code_is 1
has "缺 setup-key"
has "Missing setup-key"
has "https://x.ei.ac.cn"
hasnt "已现场生成 link_secret"
absent "$BIN_USER" "用户级可执行文件"
absent "$WORK/home/.local" "用户级 bin 目录"
absent "$CFG_USER" "用户级配置文件"
absent "$WORK/home/.local/share/stubd" "状态目录"
[ ! -s "$SYSCCTL_LOG" ] && ok "没调用过 systemctl" || bad "缺 setup-key 时不该调用 systemctl：$(cat "$SYSCCTL_LOG")"
t "缺 setup-key（--system，校验在建目录/建用户/装单元之前）"
if [ "$SYSTEM_TESTS" = "1" ]; then
  sys_reset
  : > "$SYSCCTL_LOG"
  OUT=$(PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system 2>&1); CODE=$?
  code_is 1
  has "Missing setup-key"
  has "https://x.ei.ac.cn"
  absent "/usr/local/bin/stubd" "系统级可执行文件"
  absent "/etc/stubd" "/etc/stubd"
  absent "/var/lib/stubd" "/var/lib/stubd"
  absent "/etc/systemd/system/satnet-stubd.service" "systemd 单元"
  [ ! -s "$SYSCCTL_LOG" ] && ok "没调用过 systemctl（未注册/未 enable/未启动）" || bad "缺 setup-key 时不该调用 systemctl：$(cat "$SYSCCTL_LOG")"
else
  skip "--system 缺 setup-key 副作用检查" "$SYS_WHY"
fi
t "已有 link_secret 的机器不带 setup-key：照样装（重跑 / 恢复档案不该被拦）"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
ALREADY="$(LC_ALL=C tr -dc 'a-f0-9' < /dev/urandom | head -c 64)"
printf 'center_url = "wss://x.ei.ac.cn/satnet/tunnel"\nlink_secret = "%s"\n' "$ALREADY" > "$CFG_USER"
run_user_bare
code_is 0
[ "$(cfg_get link_secret "$CFG_USER")" = "$ALREADY" ] && ok "档案带着就走原来的身份，不换 secret" || bad "已有 secret 被换了：$(cfg_get link_secret "$CFG_USER")"
[ -z "$(cfg_get setup_key "$CFG_USER")" ] && ok "没往里塞 setup_key" || bad "不带 setup-key 却写了 setup_key"

echo "== 2. 缺 secret：现场生成 64 位十六进制、不打印明文、把语义讲清楚"
t "首次安装（--setup-key + --account）"
home_reset
run_user --account alice
code_is 0
has "已现场生成 link_secret"
has "brand-new node"
has "新节点"
has "rotate"
SEC1="$(cfg_get link_secret "$CFG_USER")"
ACC1="$(cfg_get account "$CFG_USER")"
[ "$ACC1" = "alice" ] && ok "account=alice 落盘" || bad "account 应为 alice，实际 $ACC1"
# 装机凭据是一次性的：写进配置就等于把这枚能花钱的 key 交给这台机器上所有读得到配置的人，
# 而「写进去等桩自己删」在登记失败时根本不会删。所以配置里不该有它，登记由安装器现拿现用。
[ -z "$(cfg_get setup_key "$CFG_USER")" ] && ok "setup_key 不落盘（一次性，交给桩登记）" || bad "setup_key 被写进了配置"
[ "$(grep -c 'enroll key='"$TEST_SK"' cfg_setup_key_lines=0' "$ENROLL_LOG" 2>/dev/null)" -ge 1 ] \
  && ok "登记这一步真跑了，凭据走环境变量、配置里没有它" || bad "桩没被叫去登记：$(cat "$ENROLL_LOG" 2>/dev/null)"
hasnt "$TEST_SK" "终端里没有 setup-key 明文"
if [ "${#SEC1}" -eq 64 ] && ! LC_ALL=C printf '%s' "$SEC1" | LC_ALL=C grep -q '[^0-9a-f]'; then
  ok "生成的是 64 个十六进制字符"
else
  bad "生成的 secret 不合规：len=${#SEC1} $SEC1"
fi
[ "$SEC1" != "请替换成中心发给你的节点令牌" ] && ok "没有把示例占位值留在配置里" || bad "占位令牌没被替换掉"
hasnt "$SEC1" "输出里没有明文 secret"
CFG_MODE="$(stat -c '%a' "$CFG_USER")"
[ "$CFG_MODE" = "600" ] && ok "用户级配置权限 600" || bad "用户级配置权限应 600，实际 $CFG_MODE"
t "没有 python3 时退回 /dev/urandom（仍是密码学随机源）"
mkdir -p "$WORK/noopy" && printf '#!/bin/sh\nexit 1\n' > "$WORK/noopy/python3" && chmod 755 "$WORK/noopy/python3"
home_reset
: > "$SYSCCTL_LOG"
# 环境变量必须挂在替换命令里的命令上，不能挂在 OUT= 赋值上：没有命令字时赋值直接改当前
# shell，noopy（一个 exit 1 的假 python3）会漏进后面所有用例的 PATH —— 末尾的
# bash32-lint 就是这样被假 python3 顶掉、明明没问题却报失败的。
OUT=$(HOME="$WORK/home" PATH="$WORK/fakebin:$WORK/noopy:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" --account bob --run --no-start 2>&1); CODE=$?
command -v python3 | grep -q noopy && bad "noopy 漏进了 PATH（后面每个用例都在假 python3 下跑）"
code_is 0
SEC2="$(cfg_get link_secret "$CFG_USER")"
if [ "${#SEC2}" -eq 64 ] && ! LC_ALL=C printf '%s' "$SEC2" | LC_ALL=C grep -q '[^0-9a-f]'; then
  ok "/dev/urandom 兜底也生成 64 位十六进制"
else
  bad "/dev/urandom 兜底结果不合规：len=${#SEC2}"
fi
t "两次安装各自生成的 secret 不重复（随机源没退化）"
[ "$SEC1" != "$SEC2" ] && ok "两个 secret 不同" || bad "两次生成了同一个 secret"

echo "== 3. 已有 secret 保留 / 占位值精确识别 / CLI 覆盖持久化"
t "重跑不改动已有合法 secret（重装）"
home_reset
run_user --account alice
code_is 0
SEC_KEEP="$(cfg_get link_secret "$CFG_USER")"
[ "${#SEC_KEEP}" -eq 64 ] && ok "第一次装出了合规 secret" || bad "第一次装的 secret 不合规 len=${#SEC_KEEP}"
run_user --account alice
code_is 0
[ "$(cfg_get link_secret "$CFG_USER")" = "$SEC_KEEP" ] && ok "secret 保持不变" || bad "已有 secret 被换掉了"
hasnt "已现场生成 link_secret" "没再生成一次"
t "已有配置里的 account 有效（不静默套默认账号）"
run_user
code_is 0
[ "$(cfg_get account "$CFG_USER")" = "alice" ] && ok "沿用配置里的 alice" || bad "配置里的 account 没被沿用：$(cfg_get account "$CFG_USER")"
t "同一个 --account 再传一次：幂等，不产生副作用"
run_user --account alice
code_is 0
[ "$(cfg_get account "$CFG_USER")" = "alice" ] && ok "account 还是 alice" || bad "account 变了：$(cfg_get account "$CFG_USER")"
[ "$(cfg_get link_secret "$CFG_USER")" = "$SEC_KEEP" ] && ok "secret 还是那条" || bad "重复传同一账号把 secret 改了"
t "CLI --account 和已有 account 不一致：直接停手（换账号留旧 token 中心会拒，不算重新归属）"
CFG_BEFORE="$(cat "$CFG_USER")"
run_user --account carol
code_is 2
has "换账号但保留旧 link_secret"
has "没装、没改任何文件"
[ "$(cat "$CFG_USER")" = "$CFG_BEFORE" ] && ok "配置文件一字未动" || bad "拒绝换归属却改了配置文件"
t "换账号 + 中心新签的 token：这才是合法的新身份，落盘要成"
run_user --account carol --secret "$(LC_ALL=C tr -dc 'a-f0-9' < /dev/urandom | head -c 64)"
code_is 0
[ "$(cfg_get account "$CFG_USER")" = "carol" ] && ok "新账号落盘" || bad "新账号没落盘：$(cfg_get account "$CFG_USER")"
t "示例配置里的中文占位令牌：等于没填，现场生成"
printf 'center = "wss://x.ei.ac.cn/ws/provider-stub"\nlink_secret = "请替换成中心发给你的节点令牌"\naccount = "alice"\n' > "$CFG_USER"
run_user
code_is 0
SEC3="$(cfg_get link_secret "$CFG_USER")"
[ "$SEC3" != "请替换成中心发给你的节点令牌" ] && ok "占位令牌被换成新生成的" || bad "占位令牌留在配置里"
[ "${#SEC3}" -eq 64 ] && ok "新 secret 合规" || bad "新 secret 长度 ${#SEC3}"
t "占位判定只按整串：含 replace / 请替换 子串的合法值必须原样保留"
LEGIT='replace-me-not-placeholder-请替换-9f3a'
printf 'center = "wss://x.ei.ac.cn/ws/provider-stub"\nlink_secret = "%s"\naccount = "replace-user-请替换"\n' "$LEGIT" > "$CFG_USER"
run_user
code_is 0
[ "$(cfg_get link_secret "$CFG_USER")" = "$LEGIT" ] && ok "含 replace 的 secret 保留" || bad "含 replace 的合法 secret 被误判换掉了：$(cfg_get link_secret "$CFG_USER")"
[ "$(cfg_get account "$CFG_USER")" = "replace-user-请替换" ] && ok "含 replace 的 account 保留" || bad "含 replace 的 account 被误判：$(cfg_get account "$CFG_USER")"
t "显式给过短 secret：报错退出，不悄悄换身份"
home_reset
mkdir -p "$(dirname "$CFG_USER")"
printf 'center = "wss://x.ei.ac.cn/ws/provider-stub"\nlink_secret = "%s"\naccount = "alice"\n' "$LEGIT" > "$CFG_USER"
run_user --account alice --secret short
code_is 2
has "太短"
[ "$(cfg_get link_secret "$CFG_USER")" = "$LEGIT" ] && ok "配置文件没被动过（身份保住了）" || bad "过短 secret 反而改掉了原 secret"
absent "$BIN_USER" "过短 secret 时没装可执行文件"
t "显式带引号 / 反斜杠 / 控制字符：拒绝，不写坏 toml"
run_user --account 'alice"; center = "ws://evil'
code_is 2
has "不能含双引号"
run_user --secret 'bad"quote-1234567890'
code_is 2
run_user --secret 'back\slash-1234567890'
code_is 2
t "未知参数（比如把 --account 打成 --acount）：退出码 2，一个文件都不落"
home_reset
run_user --acount typo
code_is 2
absent "$BIN_USER" "未知参数时没装可执行文件"
absent "$CFG_USER" "未知参数时没写配置"
t "配置文件被中断成缺 key 时不瞎补：set_toml 走的是同一份文件，key 缺失就追加"
printf 'center = "wss://x.ei.ac.cn/ws/provider-stub"\naccount = "alice"\n' > "$CFG_USER"
run_user --account alice
code_is 0
SEC4="$(cfg_get link_secret "$CFG_USER")"
[ "${#SEC4}" -eq 64 ] && ok "缺 link_secret 时补上了合规值" || bad "缺 key 时没补对（len=${#SEC4}）"
[ "$(grep -c '^link_secret' "$CFG_USER")" = "1" ] && ok "没有重复 key" || bad "追加出重复 key：$(grep -c '^link_secret' "$CFG_USER")"

t "--center 写到 stubd 真正读的键 center_url（不是 center）"
home_reset
run_user --account alice --center wss://center.example/satnet/tunnel
code_is 0
[ "$(cfg_get center_url "$CFG_USER")" = "wss://center.example/satnet/tunnel" ] && ok "center_url 落盘" || bad "center_url 没写对：$(cfg_get center_url "$CFG_USER")"
[ "$(grep -c '^center *=' "$CFG_USER")" = "0" ] && ok "没写出没人读的 center 键" || bad "写出了 stubd 不认的 center 键"

# 引擎密钥：一条命令就能把「引擎地址 + 引擎密钥」装好，代价是它变成第三个会落盘的凭据，
# 所以规则和前两个一样——原样落盘、重跑不许抹掉、值不进终端/日志。
t "--api-key 写到 stubd 真正读的键 api_key，且值原样落盘"
home_reset
run_user --account alice --engine-base http://127.0.0.1:11434 --api-key 'sk-ENGINE-0123456789'
code_is 0
[ "$(cfg_get api_key "$CFG_USER")" = "sk-ENGINE-0123456789" ] && ok "api_key 落盘" || bad "api_key 没写对：$(cfg_get api_key "$CFG_USER")"
[ "$(grep -c '^api_key *=' "$CFG_USER")" = "1" ] && ok "只有一条 api_key" || bad "api_key 重复：$(grep -c '^api_key *=' "$CFG_USER")"
hasnt "sk-ENGINE-0123456789" "终端/日志里没有密钥明文"
t "重跑不带 --api-key：保留既有引擎密钥（和 account / link_secret 同一条「重跑不抹配置」规则）"
run_user --account alice
code_is 0
[ "$(cfg_get api_key "$CFG_USER")" = "sk-ENGINE-0123456789" ] && ok "旧 api_key 还在" || bad "重跑把 api_key 抹掉了"
t "重跑带新 --api-key：覆盖（换了引擎密钥就该生效）"
run_user --account alice --api-key 'sk-NEWHOST-abcdefgh'
code_is 0
[ "$(cfg_get api_key "$CFG_USER")" = "sk-NEWHOST-abcdefgh" ] && ok "api_key 被覆盖" || bad "新的 api_key 没生效：$(cfg_get api_key "$CFG_USER")"
t "带引号 / 换行的密钥：退 2，配置一字未动，且报错不打明文"
BEFORE=$(cat "$CFG_USER")
run_user --account alice --api-key 'bad"key'
code_is 2
[ "$(cat "$CFG_USER")" = "$BEFORE" ] && ok "含双引号时没改配置" || bad "含双引号的值还是写进去了"
hasnt 'bad"key' "报错里不回显密钥"
run_user --account alice --api-key "$(printf 'a\nb')"
code_is 2
[ "$(cat "$CFG_USER")" = "$BEFORE" ] && ok "含换行时没改配置" || bad "含换行的值写进了 toml"
# 光标在中间粘贴会把 \\r 带进来；grep 是按行匹配的，只看 \\n 会整条漏过去。
run_user --account alice --api-key "$(printf 'a\rb')"
code_is 2
[ "$(cat "$CFG_USER")" = "$BEFORE" ] && ok "含回车时没改配置" || bad "含 \\r 的值写进了 toml"
hasnt 'sk-ONLY' "回车报错里不回显既有密钥"
t "只给 --api-key 不给 --engine-base：也写进去（引擎地址用已有配置 / 默认值）"
home_reset
run_user --account alice --api-key 'sk-ONLY-KEY-999999'
code_is 0
[ "$(cfg_get api_key "$CFG_USER")" = "sk-ONLY-KEY-999999" ] && ok "api_key 落盘" || bad "只给密钥时没写：$(cfg_get api_key "$CFG_USER")"
# 名字与硬件：中心在建节点那一刻取一次 name/device，之后再改不刷新显示名。
# 缺省时中心拿 account 当节点名 —— mike 三台机器在中心全显示成 mike，出问题分不出谁是谁；
# 引擎走 OpenAI 兼容口时 stubd 自报不了显存，device 是唯一的硬件入口。
t "--name / --device 写进 config（中心建档那一刻取的就是这两个）"
home_reset
run_user --account alice --name office-4090 --device 'RTX 4090 24GB'
code_is 0
[ "$(cfg_get name "$CFG_USER")" = "office-4090" ] && ok "name 落盘" || bad "name 没写对：$(cfg_get name "$CFG_USER")"
[ "$(cfg_get device "$CFG_USER")" = "RTX 4090 24GB" ] && ok "device 落盘（带空格也要整体写）" || bad "device 没写对：$(cfg_get device "$CFG_USER")"
t "--name 后面漏值 → 停手（别把下一个参数当名字吞掉）"
home_reset
OUT=$(HOME="$WORK/home" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" --account alice --name 2>&1); CODE=$?
[ "$CODE" = "2" ] && ok "漏值退出码 2（实际 ${CODE}）" || bad "漏值应退 2，实际 ${CODE}：$(printf '%s' "$OUT" | tail -1)"
absent "$CFG_USER" "漏值时没先写配置"
t "--name 含双引号 → 拒写（TOML 会被破坏）"
home_reset
run_user --account alice --name 'bad"name'
[ "$(cfg_get name "$CFG_USER")" = "" ] && ok "含双引号的 name 没落盘" || bad "含双引号的 name 写进去了：$(cfg_get name "$CFG_USER")"
t "不传 --name/--device → 不写空键；提示按 node_id 显示，不再承诺按 account 名"
home_reset
run_user --account alice
has "按 node_id 显示" "缺 name 时的提示（新中心的兜底是编号，不是账号名）"
hasnt "显示成 account 名" "不再承诺按 account 名显示 —— 那是升级前中心的行为"
hasnt "按 account 显示" "同上：这句话只在旧中心成立，不能当通用承诺"
has "补一次 --name" "已接入的机器换个名字不用重装"
[ "$(grep -c '^name *=' "$CFG_USER")" = "0" ] && ok "没写出空的 name 键" || bad "写出了空的 name 键"
t "已有 name：不传 --name 时原样留着，不清空也不重复"
home_reset
run_user --account alice --name first-name >/dev/null 2>&1
run_user --account alice >/dev/null 2>&1
code_is 0
[ "$(cfg_get name "$CFG_USER")" = "first-name" ] && ok "name 保持不动" || bad "重跑把 name 改了：$(cfg_get name "$CFG_USER")"
[ "$(grep -c '^name *=' "$CFG_USER")" = "1" ] && ok "name 只有一条" || bad "name 重复：$(grep -c '^name *=' "$CFG_USER") 条"
t "XDG_CONFIG_HOME / XDG_STATE_HOME：脚本的口径要和 stubd 一致（否则备份只备了一半）"
home_reset
: > "$SYSCCTL_LOG"
OUT=$(HOME="$WORK/home" XDG_CONFIG_HOME="$WORK/xdgconf" XDG_STATE_HOME="$WORK/xdgstate" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" --account alice --run --no-start 2>&1); CODE=$?
code_is 0
exists "$WORK/xdgconf/stubd/config.toml" "XDG_CONFIG_HOME 下的配置"
exists "$WORK/xdgstate/stubd" "XDG_STATE_HOME 下的状态目录"
[ "$(stat -c '%a' "$WORK/xdgstate/stubd")" = "700" ] && ok "状态目录 700" || bad "状态目录应 700，实际 $(stat -c '%a' "$WORK/xdgstate/stubd")"
absent "$WORK/home/.config/stubd/config.toml" "HOME/.config 下的配置（XDG 优先）"

echo "== 3b. 取值写法：旧包双引号 / 新包单引号 / 行首空白 / 读不出 / 重复 key —— 都不许误判成「没有 secret」"
# 现场写过的机器用的是包里的 config.example.toml（0.2.x 起是单引号 + 行首空白）。
# 只认双引号的读法会把这种机器判成「没填」，当场生成新 secret：节点在中心变成新节点，
# 旧渠道、历史结算、健康记录再也接不上这台机器。所以单引号 / 空白都要认，
# 认不出来的（裸值、引号没闭合、同一个键两条）一律停手，不猜、不覆盖。
HEX_A="$(LC_ALL=C tr -dc 'a-f0-9' < /dev/urandom | head -c 64)"   # 旧包：双引号
HEX_B="$(LC_ALL=C tr -dc 'a-f0-9' < /dev/urandom | head -c 64)"   # 新包：单引号
HEX_C="$(LC_ALL=C tr -dc 'a-f0-9' < /dev/urandom | head -c 64)"   # 新包：单引号 + 行首空白
t "旧包写法：link_secret 双引号顶格 —— 复用，不生成"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
printf 'center_url = "wss://x.ei.ac.cn/satnet/tunnel"\naccount = "alice"\nlink_secret = "%s"\n' "$HEX_A" > "$CFG_USER"
run_user
code_is 0; hasnt "已现场生成 link_secret" "旧包配置没被当成没填"
case "$CFG_READ" in *"$HEX_A"*) ok "双引号 secret 原样保留" ;; *) bad "双引号 secret 被换掉了" ;; esac
t "新包写法：link_secret 单引号顶格 —— 复用，不生成"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
printf "center_url = 'wss://x.ei.ac.cn/satnet/tunnel'\naccount = 'alice'\nlink_secret = '%s'\n" "$HEX_B" > "$CFG_USER"
run_user
code_is 0; hasnt "已现场生成 link_secret" "单引号配置没被当成没填"
case "$CFG_READ" in *"$HEX_B"*) ok "单引号 secret 原样保留" ;; *) bad "单引号 secret 被换掉了（只认双引号的读法会误判）" ;; esac
t "新包写法：单引号 + 行首空白（4 空格 / Tab）—— 复用，不生成"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
printf "    account = 'alice'\n\tlink_secret = '%s'\n" "$HEX_C" > "$CFG_USER"
run_user --center wss://x.ei.ac.cn/satnet/tunnel
code_is 0; hasnt "已现场生成 link_secret" "带行首空白的配置没被当成没填"
case "$CFG_READ" in *"$HEX_C"*) ok "带空白的单引号 secret 原样保留" ;; *) bad "带空白的 secret 被换掉了" ;; esac
case "$CFG_READ" in *"account = \"alice\""*) ok "带空白的 account 也被认出来了（没另塞默认账号）" ;; *) bad "带空白的 account 没认出来：$(cat "$CFG_USER")" ;; esac
t "读不出的取值（裸值 / 引号没闭合 / 引号后跟垃圾）：退出 2，配置文件一字未动，且什么都不装"
for BADCFG in "link_secret = $HEX_A" "link_secret = \"$HEX_A" "link_secret = \"$HEX_A\" 顺手改了别的"; do
  home_reset; mkdir -p "$(dirname "$CFG_USER")"
  printf 'account = "alice"\n%s\n' "$BADCFG" > "$CFG_USER"
  CFG_SNAPSHOT="$(cat "$CFG_USER")"
  run_user
  code_is 2
  has "读不出"
  has "不会覆盖它"
  [ "$(cat "$CFG_USER")" = "$CFG_SNAPSHOT" ] && ok "读不出时配置文件没被动过（${BADCFG}）" || bad "读不出反而改了配置文件（${BADCFG}）"
  absent "$BIN_USER" "读不出时没装可执行文件"
  absent "$CFG_USER.bak" "读不出时连备份都没留（不制造第二份可疑文件）"
done
t "同一个键出现两条（判定不了哪条生效）：退出 2，两条都留着，不挑一条写回去"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
printf 'account = "alice"\nlink_secret = "%s"\nlink_secret = "%s"\n' "$HEX_A" "$HEX_B" > "$CFG_USER"
CFG_SNAPSHOT="$(cat "$CFG_USER")"
run_user
code_is 2; has "出现了不止一次"
[ "$(cat "$CFG_USER")" = "$CFG_SNAPSHOT" ] && ok "重复 key 时配置文件一字未动" || bad "重复 key 时把配置改写了"
[ "$(grep -c "^link_secret" "$CFG_USER")" = "2" ] && ok "两条 link_secret 都还在" || bad "重复 key 时被删掉了一条"
t "只有被注释的占位句（示例配置那种）：确实没有身份 —— 生成一条，且只有一条"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
printf '# link_secret = "请替换成中心发给你的节点令牌"\naccount = "alice"\n' > "$CFG_USER"
run_user
code_is 0; has "已现场生成 link_secret"
[ "$(LC_ALL=C grep -c '^[[:space:]]*link_secret' "$CFG_USER")" = "1" ] && ok "非注释的 link_secret 只有一条" || bad "非注释的 link_secret 不止一条"
case "$(LC_ALL=C grep '^[[:space:]]*link_secret' "$CFG_USER")" in
  *"请替换成中心发给你的节点令牌"*) bad "把占位句当成了生效值" ;;
  *) ok "占位注释没被当成身份，生成的是新令牌" ;;
esac
t "注释里是一整串像密钥的值：那台机器有过档案，不能悄悄另起一枚（详见 5b 那组）"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
printf '# link_secret = "%s"\naccount = "alice"\n' "$HEX_A" > "$CFG_USER"
run_user
code_is 2; has "被注释掉了"
[ "$(LC_ALL=C grep -c '^[[:space:]]*link_secret' "$CFG_USER")" = "0" ] \
  && ok "停手时没往里补一条生效的 secret" || bad "停手却写了一条生效的 secret"

echo "== 4. --system：参数齐了才真的注册 + enable + 启动，权限收窄"
if [ "$SYSTEM_TESTS" = "1" ]; then
  if ! id stubd >/dev/null 2>&1; then
    STUBD_USER_CREATED=1   # 之前不存在 → 这轮安装/测试建的 → 退出时删
    useradd --system --no-create-home --shell /usr/sbin/nologin --user-group stubd >/dev/null 2>&1 || true
  fi
  # 假 systemd 靠的是 PATH 里的假 systemctl（真 systemctl 被盖住，不会碰真服务）。
  # 这台机器本来没有 /run/systemd/system 时才补这个判据目录；本来有的不去动它。
  if [ "$SYSTEMD_PREEXISTED" = "0" ]; then mkdir -p /run/systemd/system; fi
  t "--system + 假 systemd：enable 与 restart 都被调用"
  sys_reset
  : > "$SYSCCTL_LOG"
  OUT=$(PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" --account sysalice 2>&1); CODE=$?
  code_is 0
  exists "/usr/local/bin/stubd" "系统级可执行文件"
  exists "/etc/systemd/system/satnet-stubd.service" "systemd 单元"
  exists "/etc/stubd/config.toml" "/etc/stubd/config.toml"
  exists "/var/lib/stubd" "状态目录"
  case "$(cat "$SYSCCTL_LOG")" in *enable\ satnet-stubd*) ok "调用了 systemctl enable" ;; *) bad "没 enable：$(tr '\n' '|' < "$SYSCCTL_LOG")" ;; esac
  case "$(cat "$SYSCCTL_LOG")" in *restart\ satnet-stubd*) ok "调用了 systemctl restart" ;; *) bad "没 restart：$(tr '\n' '|' < "$SYSCCTL_LOG")" ;; esac
  MODE="$(stat -c '%a' /etc/stubd/config.toml)"; OWNER="$(stat -c '%U:%G' /etc/stubd/config.toml)"
  [ "$MODE" = "640" ] && ok "配置权限 640" || bad "配置权限应 640，实际 $MODE"
  [ "$OWNER" = "root:stubd" ] && ok "配置属主 root:stubd" || bad "配置属主应 root:stubd，实际 $OWNER"
  DMODE="$(stat -c '%a' /etc/stubd)"; DOWNER="$(stat -c '%U:%G' /etc/stubd)"
  [ "$DMODE" = "750" ] && ok "/etc/stubd 目录 750" || bad "/etc/stubd 目录应 750（服务账号要进得去），实际 $DMODE"
  [ "$DOWNER" = "root:stubd" ] && ok "/etc/stubd 目录属主 root:stubd" || bad "/etc/stubd 目录属主应 root:stubd，实际 $DOWNER"
  su -s /bin/sh stubd -c 'test -r /etc/stubd/config.toml' 2>/dev/null \
    && ok "服务账号 stubd 读得到配置" || bad "stubd 读不到 /etc/stubd/config.toml（服务只会报 link_secret 未设置）"
  grep -q 'su -s /bin/sh stubd' "$SRC_INSTALL" \
    && ok "install.sh 会用服务账号再自检一遍" || bad "install.sh 少了服务账号自检：root 装的时候看不出目录权限问题"
  SYSCFG_SEC="$(cfg_get link_secret /etc/stubd/config.toml)"
  [ "${#SYSCFG_SEC}" -eq 64 ] && ok "系统级也自动生成了 secret" || bad "系统级 secret 不合规 len=${#SYSCFG_SEC}"
  case "$(cat "$WORK/systemctl.log")" in *status*) bad "安装脚本不该把服务状态查询当成安装步骤" ;; *) ok "没多余的状态调用" ;; esac
  t "老机器上 /etc/stubd 是 0700 root:root 时，重装要把它修回来（install.sh 自己的 umask 077 就能造出这种目录）"
  chmod 700 /etc/stubd; chown root:root /etc/stubd
  : > "$SYSCCTL_LOG"
  OUT=$(PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system 2>&1); CODE=$?
  code_is 0
  [ "$(stat -c '%a %U:%G' /etc/stubd)" = "750 root:stubd" ] && ok "目录修成 750 root:stubd" \
    || bad "目录没修：$(stat -c '%a %U:%G' /etc/stubd)"
  su -s /bin/sh stubd -c 'test -r /etc/stubd/config.toml' 2>/dev/null && ok "修完 stubd 读得到" \
    || bad "修完 stubd 还是读不到"
  t "重装不带 --account：secret 与 account 都原样保留"
  : > "$SYSCCTL_LOG"
  OUT=$(PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system 2>&1); CODE=$?
  code_is 0
  [ "$(cfg_get link_secret /etc/stubd/config.toml)" = "$SYSCFG_SEC" ] && ok "重装没换 secret" || bad "重装换掉了 secret"
  [ "$(cfg_get account /etc/stubd/config.toml)" = "sysalice" ] && ok "重装沿用配置文件里的 account" || bad "重装没沿用 account：$(cfg_get account /etc/stubd/config.toml)"
  t "重装传了别的 --account：停手，不换归属、不动配置"
  : > "$SYSCCTL_LOG"
  SYSCFG_BEFORE="$(cat /etc/stubd/config.toml)"
  OUT=$(PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" --account sysbob 2>&1); CODE=$?
  code_is 2
  has "换账号但保留旧 link_secret"
  [ "$(cat /etc/stubd/config.toml)" = "$SYSCFG_BEFORE" ] && ok "系统级配置文件一字未动" || bad "拒绝换归属却改了 /etc/stubd/config.toml"
  t "配置读不通（假 stubd 失败）→ 不装单元、不 enable"
  sys_reset
  : > "$SYSCCTL_LOG"
  OUT=$(FAKE_STUBD_FAIL=1 PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" --account sysalice 2>&1); CODE=$?
  code_ne 0
  has "没有注册"
  absent "/etc/systemd/system/satnet-stubd.service" "systemd 单元（校验失败时）"
  [ ! -s "$SYSCCTL_LOG" ] && ok "没调用 systemctl（未注册/未 enable/未启动）" || bad "校验失败仍调用了 systemctl：$(tr '\n' '|' < "$SYSCCTL_LOG")"
  t "enable 失败：撤掉刚装的单元、退出非零（不留半配成的自启）"
  sys_reset
  : > "$SYSCCTL_LOG"
  OUT=$(FAIL_ENABLE=1 PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" --account sysalice 2>&1); CODE=$?
  code_ne 0
  has "systemctl enable 失败"
  absent "/etc/systemd/system/satnet-stubd.service" "systemd 单元（enable 失败后要撤掉）"
  exists "/usr/local/bin/stubd" "二进制留着（断的是服务注册，不是落盘）"
  exists "/etc/stubd/config.toml" "配置留着（身份没被动过，secret 还在）"
  t "服务起不来：先 disable 再撤单元，退出非零（不进 RestartSec 循环）"
  sys_reset
  : > "$SYSCCTL_LOG"
  OUT=$(FAIL_START=1 PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" --account sysalice 2>&1); CODE=$?
  code_ne 0
  has "已 disable 并撤掉单元"
  absent "/etc/systemd/system/satnet-stubd.service" "systemd 单元（起不来后要撤掉）"
  exists "/etc/stubd/config.toml" "配置留着（备份没丢）"
  case "$(cat "$SYSCCTL_LOG")" in *disable\ satnet-stubd*) ok "调用了 systemctl disable" ;; *) bad "没 disable：$(tr '\n' '|' < "$SYSCCTL_LOG")" ;; esac
  t "没有跑着的 systemd：单元就位但不 enable，并给出可执行的前台命令"
  sys_reset
  if [ "$SYSTEMD_PREEXISTED" = "0" ]; then
    # have_systemd 的判据就是 /run/systemd/system；只有我们自己建的那个才敢撤掉，
    # 真跑着 systemd 的机器上不动它（宁可 SKIP，不去动别人的运行时目录）。
    rmdir /run/systemd/system
    : > "$SYSCCTL_LOG"
    OUT=$(PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" --account sysalice 2>&1); CODE=$?
    code_ne 0
    has "没有跑着的 systemd"
    has "/usr/local/bin/stubd --config /etc/stubd/config.toml"
    [ ! -s "$SYSCCTL_LOG" ] && ok "没有 systemd 时不硬调 systemctl（避免装到一半卡死）" || bad "不该调用 systemctl：$(tr '\n' '|' < "$SYSCCTL_LOG")"
    mkdir -p /run/systemd/system   # 复原给后面的用例；退出时由 cleanup_end 撤掉
  else
    skip "没有 systemd 的分支" "这台机器真跑着 systemd，不能撤 /run/systemd/system"
  fi
  sys_reset
else
  skip "--system 全组（enable/restart、权限 640、重装保留、校验失败不注册）" "$SYS_WHY"
fi

echo "== 4b. 没有 systemd/launchd 的机器（容器是最常见的一种）与 --run"
# 为什么单独测：不带 --system 时装完「跑完了却没有实例」是脚本本意（不偷偷常驻），但用户
# 在容器里按首页那条 --system 命令跑就是失败。这条路径必须做到三件事：失败时把容器能走的
# 路讲清楚；加 --run 就真把进程拉起来并确认真的活着；起来又退时不能报成功。
STATE_USER="$WORK/home/.local/share/stubd"
if [ "$SYSTEM_TESTS" = "1" ]; then
  t "--system 但这台机器没有跑着的 systemd：非 0 退出，并把容器路径说清楚"
  sys_reset
  rm -rf /run/systemd/system           # 本组就是要没有 systemd；退出时 cleanup 会照原样处理
  OUT=$(PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" 2>&1); CODE=$?
  [ "$CODE" != 0 ] && ok "退出码非 0（${CODE}）：没常驻成功就不报成功" || bad "没有 systemd 却报了成功"
  has "没有跑着的 systemd"
  has "加 --run"
  has "容器 CMD"
  hasnt "--account"
  if [ "$SYSTEMD_PREEXISTED" = "1" ]; then mkdir -p /run/systemd/system; fi

  t "--system + --run（容器的形态）：单元起不了，就用后台进程拉起来"
  sys_reset
  rm -rf /run/systemd/system
  OUT=$(FAKE_STUBD_DAEMON=1 PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" --run 2>&1); CODE=$?
  mkdir -p /run/systemd/system 2>/dev/null || true
  if [ "$SYSTEMD_PREEXISTED" = "0" ]; then rmdir /run/systemd/system /run/systemd 2>/dev/null || true; fi
  [ "$CODE" = "0" ] && ok "退出码 0（--run 把桩拉起来了）" || bad "退出码 $CODE"
  has "已后台启动"
  has "没有注册任何服务"
  hasnt "[err]"
  if [ -f /var/lib/stubd/stubd.pid ] && kill -0 "$(cat /var/lib/stubd/stubd.pid 2>/dev/null)" 2>/dev/null; then
    ok "进程真的在跑（pid $(cat /var/lib/stubd/stubd.pid)）"
    kill "$(cat /var/lib/stubd/stubd.pid)" 2>/dev/null || true
  else
    bad "报成功但进程不在"
  fi
  [ -s "/var/lib/stubd/stubd.log" ] && ok "日志落在 /var/lib/stubd/stubd.log" || bad "日志没写"
  [ -f "/var/lib/stubd/stubd.pid" ] && ok "pid 文件留着（卸载时据此停进程）" || bad "没有 pid 文件"

  t "--uninstall 要把 --run 起的后台进程一起停掉"
  # 这条要的是「已有身份的机器上重跑 --run，再卸载」。两件事都得钉住，否则报的是假故障：
  #   ① 形态 —— 上面那组用例把 /run/systemd/system 补回来了，root + 有 systemd 时脚本会
  #      自动选常驻服务，进程就不落在 ~/.local/share/stubd，断言会误报「没把进程拉起来」；
  #   ② 身份 —— 不带 --setup-key 只在「本机已有 link_secret」时才该放行，所以先写一份带
  #      身份的配置（正是「中心删过档、拿旧 secret 重连」那台机器的样子）。
  home_reset; mkdir -p "$(dirname "$CFG_USER")"
  printf 'center_url = "wss://x.ei.ac.cn/satnet/tunnel"\nlink_secret = "%s"\n' "$HEX_A" > "$CFG_USER"
  rm -rf /run/systemd/system
  OUT=$(FAKE_STUBD_DAEMON=1 HOME="$WORK/home" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --run 2>&1); CODE=$?
  PIDS_BEFORE="$(cat "$STATE_USER/stubd.pid" 2>/dev/null || true)"
  if [ -n "$PIDS_BEFORE" ] && kill -0 "$PIDS_BEFORE" 2>/dev/null; then
    ok "用户级 --run 也在跑（pid ${PIDS_BEFORE}）"
  else
    bad "用户级 --run 没把进程拉起来：$(printf '%s' "$OUT" | tail -2 | tr '\n' ' ')"
  fi
  OUT=$(HOME="$WORK/home" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --uninstall 2>&1); CODE=$?
  mkdir -p /run/systemd/system 2>/dev/null || true
  if [ "$SYSTEMD_PREEXISTED" = "0" ]; then rmdir /run/systemd/system /run/systemd 2>/dev/null || true; fi
  has "停掉 --run 起的后台进程"
  if [ -n "$PIDS_BEFORE" ] && kill -0 "$PIDS_BEFORE" 2>/dev/null; then bad "卸载后进程还在跑"; else ok "卸载把后台进程停了"; fi
else
  skip "--system + --run / 无 systemd / 卸载停进程 三条" "$SYS_WHY"
fi

t "用户级 --run：进程真的在跑，日志与 pid 都在状态目录"
home_reset
OUT=$(FAKE_STUBD_DAEMON=1 HOME="$WORK/home" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" --run 2>&1); CODE=$?
[ "$CODE" = "0" ] && ok "退出码 0" || bad "退出码 $CODE"
case "$OUT" in *"已后台启动"*) ok "含「已后台启动」" ;; *) bad "没有「已后台启动」：$OUT" ;; esac
case "$OUT" in *"[err]"*) bad "成功路径里打出了 [err]" ;; *) ok "成功路径没有 [err]" ;; esac
case "$OUT" in *"--account"*) bad "提示里还出现废弃参数 --account" ;; *) ok "提示里没有 --account" ;; esac
UPID="$(cat "$STATE_USER/stubd.pid" 2>/dev/null || true)"
if [ -n "$UPID" ] && kill -0 "$UPID" 2>/dev/null; then ok "pid $UPID 活着"; else bad "pid 文件里的进程不在"; fi
[ -s "$STATE_USER/stubd.log" ] && ok "日志写进状态目录" || bad "日志没写"
t "同一台再跑一次 --run：一台只留一个进程（换完二进制重新起）"
# 0.1.32 起这条改了：以前 start_background 看见 pid 文件就报「已经在跑」直接返回，于是升级
# 完跑着的还是换掉之前那份二进制 —— 磁盘新的、进程旧的，最容易被当成「升级没用」。
# 现在先把本形态那个停掉再拉新的。这里钉的是：老进程没了、最终只有一个活着的进程
# （pid 该变，因为那是新起的一个，不是「拉了第二个」）。
OUT=$(FAKE_STUBD_DAEMON=1 HOME="$WORK/home" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" --run 2>&1); CODE=$?
code_is 0
has "停掉本形态还在跑的桩进程"
UPID2="$(cat "$STATE_USER/stubd.pid" 2>/dev/null || true)"
if [ -n "$UPID2" ] && kill -0 "$UPID2" 2>/dev/null; then ok "换成了新进程（pid $UPID2 活着）"; else bad "新进程没起来（pid 文件：${UPID2}）：$(printf '%s' "$OUT" | tail -3 | tr '\n' ' ')"; fi
if [ -n "$UPID" ] && kill -0 "$UPID" 2>/dev/null; then bad "老进程还在（pid ${UPID}）——这台同时跑着两个桩"; else ok "老进程被停掉了"; fi
[ -n "$UPID2" ] && kill "$UPID2" 2>/dev/null || true
sleep 1
t "进程起来又退：--run 必须失败、贴日志尾巴、不留 pid 文件"
home_reset
OUT=$(FAKE_STUBD_DIE=1 HOME="$WORK/home" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" --run 2>&1); CODE=$?
[ "$CODE" != 0 ] && ok "退出码非 0（${CODE}）" || bad "进程秒退却报了成功"
case "$OUT" in *"进程起来又退了"*) ok "说清了「起来又退了」" ;; *) bad "没说明进程退出：$OUT" ;; esac
case "$OUT" in *"模拟引擎地址错了"*) ok "把日志尾巴贴出来了" ;; *) bad "没有贴日志尾巴" ;; esac
[ ! -f "$STATE_USER/stubd.pid" ] && ok "没留下 pid 文件" || bad "留下了死 pid 文件"

echo "== 4c. 形态是自动选的：默认先试常驻服务，撑不起就退成后台进程"
# 为什么单独测：这一条决定「装完到底有没有东西在跑」。用户抄的是首页那行命令，
# 在容器里 --system 硬失败 = 「装坏了」；反过来在正常机器上默认不起进程 = 「装完了但没上线」。
# 两种都得被钉住，还要保证结尾把选的路和卸载命令写清楚。
stop_fake_stubd() {
  for pf in "$WORK/home/.local/share/stubd/stubd.pid" "$WORK/home/.local/state/stubd/stubd.pid"; do
    if [ -f "$pf" ]; then
      _p=$(cat "$pf" 2>/dev/null)
      if [ -n "$_p" ]; then kill "$_p" 2>/dev/null || true; fi
      rm -f "$pf" 2>/dev/null || true
    fi
  done
  unset pf _p
}

t "默认（不带形态参数）+ 没有 systemd：自动退成后台进程，并把选的路写在结尾"
home_reset; stop_fake_stubd
SYS_BEFORE=$(cat "$SYSCCTL_LOG" 2>/dev/null)
OUT=$(FAKE_STUBD_DAEMON=1 HOME="$WORK/home" XDG_CONFIG_HOME= PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" 2>&1); CODE=$?
code_is 0
has "本次退成后台进程"
has "本次形态：后台进程（本次自动选的"
has "已后台启动"
has "没有注册任何服务"
hasnt "[err]"
hasnt "--account"
# 退成后台进程的**原因**要说中这台机器的实情。两种原因出路完全不同（加 sudo / 先给这台启用
# systemd），以前写成「没有跑着的 systemd/launchd，或不是 root」两头都占：gpu-dev 那台 PID 1
# 就是 systemd，用户看得见，读到那句只会认为脚本在骗人，也不知道该 sudo 重跑。
# 这条断言跟着机器走：有 systemd 的机器上不许说「没有跑着的 systemd」，反过来也一样。
if [ "$(uname -s)" = "Linux" ]; then
  # 口径要和 install.sh 的 have_systemd 一样：它也看 /run/systemd/system + PATH 里有没有
  # systemctl，而测试给它的 PATH 里塞了 fakebin（假 systemctl）。测试进程自己查 PATH 会看不到，
  # 两边判的就不是同一台机器了。
  if [ -d /run/systemd/system ] && PATH="$WORK/fakebin:$PATH" command -v systemctl >/dev/null 2>&1; then
    t "这台有 systemd：原因只说「不是 root」，不许说「没有跑着的 systemd」"
    if [ "$(id -u)" != "0" ]; then
      has "原因：不是 root"
      has "sudo 重跑本脚本"
    else
      skip "有 systemd 且是 root：这一台本来就该走服务形态，退不到这条" ""
    fi
    hasnt "这台没有跑着的 systemd"
  else
    t "这台没有跑着的 systemd：原因说这一条，不许甩锅给 root"
    has "原因：这台没有跑着的 systemd"
    hasnt "原因：不是 root"
  fi
fi
if [ -f "$WORK/home/.local/share/stubd/stubd.pid" ] && kill -0 "$(cat "$WORK/home/.local/share/stubd/stubd.pid" 2>/dev/null)" 2>/dev/null; then
  ok "进程真的在跑（pid 文件里那个还活着）"
else
  bad "自动退成后台进程却没有把进程拉起来"
fi
[ ! -s "$SYSCCTL_LOG" ] && ok "没有 systemd 时不去碰 systemctl" || bad "不该调用 systemctl：$(cat "$SYSCCTL_LOG")"
stop_fake_stubd

t "默认 + 这台机器有 systemd 且是 root：直接装成开机常驻服务，不留后台进程"
if [ "$SYSTEM_TESTS" = "1" ] && [ ! -d /run/systemd/system ]; then
  mkdir -p /run/systemd/system
  sys_reset; home_reset
  OUT=$(HOME="$WORK/home" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" 2>&1); CODE=$?
  mkdir -p /run/systemd/system 2>/dev/null || true
  code_is 0
  has "默认装成开机常驻服务"
  has "本次形态：常驻服务（本次自动选的"
  has "已 enable + start"
  grep -q 'enable' "$SYSCCTL_LOG" && ok "真的 enable 了（开机自启）" || bad "默认选了服务形态却没 enable"
  [ ! -f /var/lib/stubd/stubd.pid ] && ok "服务形态没有 --run 那种 pid 文件" || bad "服务形态却落了 pid 文件"
  if [ "$SYSTEMD_PREEXISTED" = "0" ]; then rmdir /run/systemd/system /run/systemd 2>/dev/null || true; fi
else
  skip "默认 + 有 systemd → 服务形态" "$NO_SYS"
fi

t "服务装得上但起不来：默认自动退成后台进程，不留一个开机自启的坏服务"
if [ "$SYSTEM_TESTS" = "1" ] && [ ! -d /run/systemd/system ]; then
  mkdir -p /run/systemd/system
  sys_reset; home_reset
  OUT=$(FAKE_STUBD_DAEMON=1 FAIL_START=1 HOME="$WORK/home" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" 2>&1); CODE=$?
  code_is 0
  has "服务起不来"
  has "改走后台进程"
  has "本次形态：后台进程（systemd 服务起不来，自动退的）"
  has "已后台启动"
  [ ! -f /etc/systemd/system/satnet-stubd.service ] && ok "坏单元已撤掉" || bad "留下了一个起不来的开机自启单元"
  if [ -f /var/lib/stubd/stubd.pid ]; then _p=$(cat /var/lib/stubd/stubd.pid); kill "$_p" 2>/dev/null || true; rm -f /var/lib/stubd/stubd.pid; fi
  if [ "$SYSTEMD_PREEXISTED" = "0" ]; then rmdir /run/systemd/system /run/systemd 2>/dev/null || true; fi
else
  skip "服务起不来自动退级" "$NO_SYS"
fi

t "明确 --system 但服务起不来：照样非 0，不悄悄换个形态交付（CI / 镜像构建要的是这个）"
if [ "$SYSTEM_TESTS" = "1" ] && [ ! -d /run/systemd/system ]; then
  mkdir -p /run/systemd/system
  sys_reset; home_reset
  OUT=$(FAIL_START=1 HOME="$WORK/home" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" 2>&1); CODE=$?
  [ "$CODE" != 0 ] && ok "退出码非 0（${CODE}）" || bad "明确要服务却起不来，还报了成功"
  hasnt "改走后台进程"
  [ ! -f /etc/systemd/system/satnet-stubd.service ] && ok "没留下半注册的坏单元" || bad "留下了半注册的坏单元"
  if [ "$SYSTEMD_PREEXISTED" = "0" ]; then rmdir /run/systemd/system /run/systemd 2>/dev/null || true; fi
else
  skip "--system 硬失败" "$NO_SYS"
fi

t "以前按用户级装过：改成常驻服务时沿用那条 link_secret，不在 /etc/stubd 现生成第二条"
if [ "$SYSTEM_TESTS" = "1" ] && [ ! -d /run/systemd/system ]; then
  mkdir -p /run/systemd/system        # 这台机器本来没有 systemd；给它一个，看的是「装服务时身份跟不跟着走」
  sys_reset; home_reset; stop_fake_stubd
  mkdir -p "$(dirname "$CFG_USER")"
  KEEP="$(LC_ALL=C tr -dc 'a-f0-9' < /dev/urandom | head -c 64)"
  printf 'center_url = "wss://x.ei.ac.cn/satnet/tunnel"\nlink_secret = "%s"\n' "$KEEP" > "$CFG_USER"
  OUT=$(PATH="$WORK/fakebin:$PATH" HOME="$WORK/home" sh "$PKG/install.sh" --setup-key "$TEST_SK" 2>&1); CODE=$?
  code_is 0
  has "本次形态：常驻服务（本次自动选的"
  has "只有另一形态那枚有身份"
  exists "/etc/stubd/config.toml" "系统级配置"
  [ "$(cfg_get link_secret /etc/stubd/config.toml)" = "$KEEP" ] \
    && ok "系统级配置里就是原来那条 link_secret（中心那边还是同一个节点）" \
    || bad "系统级配置里的 secret 不是原来那条：$(cfg_get link_secret /etc/stubd/config.toml)"
  # 0.1.32 起这里不再是「两边都留着同一条」：另一形态那份当场停掉、可执行摘掉、配置挪成
  # config.toml.takeover-*（不删，那枚 secret 还在里面）。留着它 = 第二台还在原地，能被启动、
  # 能连中心，中心那边同一个节点接两次。
  [ ! -e "$CFG_USER" ] && ok "用户级那份不在原地了（挪成 takeover-*）" || bad "用户级那份还在原地（一台不留两份）"
  _mv=""
  for _f in "$CFG_USER".takeover-*; do [ -e "$_f" ] && _mv="$_f"; done
  [ -n "$_mv" ] && [ "$(cfg_get link_secret "$_mv")" = "$KEEP" ] \
    && ok "挪走的那份里 link_secret 还在（没删）" || bad "没找到挪走的那份，或里面的 secret 丢了"
  [ ! -x "$WORK/home/.local/bin/stubd" ] && ok "用户级那个可执行被摘掉了" || bad "用户级可执行还在（一台两个桩）"
  grep -q '本机生成' /dev/null || true
  hasnt "已现场生成 link_secret" "没有偷偷生成第二条身份"
  if [ "$SYSTEMD_PREEXISTED" = "0" ]; then rmdir /run/systemd/system /run/systemd 2>/dev/null || true; fi
else
  skip "装服务时沿用用户级 link_secret" "$NO_SYS"
fi

t "用户级那份里 link_secret 读不出（重复 key）：停手，不挑一条搬进 /etc/stubd"
if [ "$SYSTEM_TESTS" = "1" ]; then
  sys_reset; home_reset
  mkdir -p "$(dirname "$CFG_USER")"
  printf 'account = "alice"\nlink_secret = "%s"\nlink_secret = "%s"\n' "$HEX_A" "$HEX_B" > "$CFG_USER"
  OUT=$(PATH="$WORK/fakebin:$PATH" HOME="$WORK/home" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" 2>&1); CODE=$?
  code_is 2
  has "不止一条 link_secret"
  [ ! -f /etc/stubd/config.toml ] && ok "判定不了就没装（没在 /etc/stubd 落一份）" || bad "判定不了却还是装了"
else
  skip "用户级配置重复 key → 停手" "需要 root"
fi

t "系统级已有 link_secret：用户级那条不会覆盖它（哪边生效按装的位置算）"
if [ "$SYSTEM_TESTS" = "1" ] && [ ! -d /run/systemd/system ]; then
  mkdir -p /run/systemd/system
  sys_reset; home_reset
  mkdir -p "$(dirname "$CFG_USER")" /etc/stubd
  printf 'link_secret = "%s"\n' "$HEX_A" > "$CFG_USER"
  printf 'link_secret = "%s"\n' "$HEX_B" > /etc/stubd/config.toml
  OUT=$(PATH="$WORK/fakebin:$PATH" HOME="$WORK/home" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" 2>&1); CODE=$?
  code_is 0
  [ "$(cfg_get link_secret /etc/stubd/config.toml)" = "$HEX_B" ] && ok "系统级那条留着" || bad "系统级 secret 被用户级那条覆盖了"
  hasnt "把它接到 /etc/stubd" "系统级有身份时不提沿用"
  if [ "$SYSTEMD_PREEXISTED" = "0" ]; then rmdir /run/systemd/system /run/systemd 2>/dev/null || true; fi
else
  skip "系统级已有身份不被覆盖" "$NO_SYS"
fi

t "--no-start：文件就位，没有服务也没有进程（自己拼镜像 / 让桩当容器 PID 1）"
home_reset; stop_fake_stubd
: > "$SYSCCTL_LOG"
OUT=$(FAKE_STUBD_DAEMON=1 HOME="$WORK/home" XDG_CONFIG_HOME= PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" --run --no-start 2>&1); CODE=$?
code_is 0
has "本次形态：只落文件、不启动（--no-start）"
has "前台试跑"
has "本次就要它在后台跑"
[ ! -f "$WORK/home/.local/share/stubd/stubd.pid" ] && ok "没有 pid 文件，也没有后台进程" || bad "--no-start 却还是把进程拉起来了"
[ ! -s "$SYSCCTL_LOG" ] && ok "没有碰 systemctl" || bad "--no-start 却调了 systemctl"

t "--system 与 --run 同时给不是参数错误：那是「服务优先、失败退进程」的老写法"
if [ "$SYSTEM_TESTS" = "1" ]; then
  home_reset; sys_reset
  OUT=$(FAKE_STUBD_DAEMON=1 HOME="$WORK/home" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system --run --setup-key "$TEST_SK" 2>&1); CODE=$?
  [ "$CODE" != 2 ] && ok "退出码不是 2（不是参数错误，实际 ${CODE}）" || bad "--system --run 被当成互斥参数拒了"
  has "本次形态：常驻服务（--system 指定"
  if [ -f /var/lib/stubd/stubd.pid ]; then _p=$(cat /var/lib/stubd/stubd.pid); kill "$_p" 2>/dev/null || true; rm -f /var/lib/stubd/stubd.pid; fi
  unset _p
else
  OUT=$(HOME="$WORK/home" XDG_CONFIG_HOME= PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system --run --setup-key "$TEST_SK" 2>&1)
  case "$OUT" in *"不能同时给"*) bad "--system --run 被当成互斥参数拒了" ;; *) ok "非 root 下也没把它当参数错误" ;; esac
fi

echo "== 5. 用户级不塞后台进程；--help 覆盖整段头部"
t "用户级安装：不注册服务，只给可执行的启动命令"
home_reset
run_user --account alice
code_is 0
has "没有注册任何服务"
has "$BIN_USER --config $CFG_USER"
hasnt "[err]"            # 成功路径的输出里不该出现 [err]
has "也没有起后台进程"
has "去掉 --no-start 重跑"
has "已废弃并被忽略"   # 传了 --account 就该明确说它被忽略
hasnt "--account <"    # 但绝不能再把废弃参数当可用写法教给用户
hasnt "already running" "输出里没有「已在运行」这类误导"
[ ! -f "$WORK/home/.local/share/stubd/stubd.pid" ] \
  && ok "不带 --run：没有 pid 文件，也没有后台进程" || bad "不带 --run 却留下了 pid 文件"
[ ! -s "$SYSCCTL_LOG" ] && ok "用户级没调用 systemctl" || bad "用户级不该调 systemctl"
t "install.sh 里不得出现『教人用 --account』的示例（废弃参数只保留被忽略的提示）"
for _pat in "--account <" "install.sh --system --account"; do
  case "$(cat "$PKG/install.sh")" in
    *"$_pat"*) bad "install.sh 里还有示例：$_pat" ;;
    *) ok "没有示例：$_pat" ;;
  esac
done
t "--help：整段头部注释都在，且不把代码行漏出来"
OUT=$(sh "$PKG/install.sh" --help 2>&1); CODE=$?
code_is 0
has "参数从哪来"
has "/etc/stubd/config.toml"
has "LaunchDaemon"
has "退出码"  # 帮助里就把 1/2 两个码讲清楚，脚本外的人不必读源码
has "未知参数"
hasnt "set -eu" "帮助没有截到代码行"
t "同一个包用 bash 跑也能过（脚本只声明 #!/bin/sh）"
home_reset
OUT=$(HOME="$WORK/home" PATH="$WORK/fakebin:$PATH" bash "$PKG/install.sh" --setup-key "$TEST_SK" --account alice --run --no-start 2>&1); CODE=$?
code_is 0
exists "$CFG_USER" "bash 下也写出了配置"

echo "== 5b. 节点级的键只能落在节点级那一段（多频道配置的末尾正是最后一条 [[channels]]）"
# 2026-12-30 现场：config.toml 末尾是 [[channels]]，安装器「键不存在就追加到文件末尾」
# 把 link_secret / setup_key 补进了最后那条渠道段，真 stubd 报「渠道不带身份」拒启，
# 中心 401 之后想重登记反而把桩彻底锁死。这一组盯的就是那条追加路径。
line_of_first_section() { LC_ALL=C awk '/^[[:space:]]*\[/{print NR; exit}' "$1"; }
line_of_key() { LC_ALL=C awk -v k="$1" '$0 ~ ("^[[:space:]]*" k "[[:space:]]*=") {print NR; exit}' "$2"; }
t "多频道配置 + --setup-key：link_secret / setup_key 补在渠道段之前，桩读得通"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
cat > "$CFG_USER" <<'CFGIN'
center_url = "wss://x.ei.ac.cn/satnet/tunnel"
name = "box-a"

[[channels]]
id = "local"
kind = "openai"
base = "http://127.0.0.1:11434/v1"
api_key = "keep-me-local"
max_concurrency = 2

[[channels]]
id = "vendor"
kind = "openai"
base = "https://api.vendor.invalid/v1"
api_key = "keep-me-vendor"
CFGIN
run_user
code_is 0
FIRSTCH=$(line_of_first_section "$CFG_USER")
SEC_LINE=$(line_of_key link_secret "$CFG_USER")
SK_LINE=$(line_of_key setup_key "$CFG_USER")
if [ -n "$FIRSTCH" ] && [ -n "$SEC_LINE" ] && [ "$SEC_LINE" -lt "$FIRSTCH" ]; then
  ok "link_secret 落在第一个渠道段之前（第 $SEC_LINE 行 < 第 $FIRSTCH 行）"
else
  bad "link_secret 位置错：line=${SEC_LINE:-无} 第一个渠道段=${FIRSTCH:-无}（真 stubd 会拒启）"
fi
[ -z "$SK_LINE" ] && ok "setup_key 一行都没有（一次性凭据不写进配置，也就谈不上落在哪一段）" \
  || bad "setup_key 又落盘了（第 $SK_LINE 行）"
[ "$(grep -c 'cfg_setup_key_lines=0' "$ENROLL_LOG" 2>/dev/null)" -ge 1 ] \
  && ok "桩被叫去登记时，配置里没有装机凭据" || bad "桩登记时配置里还留着装机凭据"
if grep -qF 'api_key = "keep-me-local"' "$CFG_USER" && grep -qF 'api_key = "keep-me-vendor"' "$CFG_USER"; then
  ok "两条渠道自带的 api_key 一字未动"
else
  bad "安装器把渠道段里的 api_key 改了（节点级的写入串到了渠道上）"
fi
[ "$(grep -cE '^[[:space:]]*api_key' "$CFG_USER")" = "2" ] && ok "没凭空多出一条节点级 api_key" \
  || bad "节点级多出了 api_key：$(grep -nE '^[[:space:]]*api_key' "$CFG_USER" | tr '\n' ' ')"
# 两条渠道时只给 --api-key：不猜给哪一路（猜错等于把这枚密钥发到别的上游去）—— 这一条
# 单独验，所以放在「补密钥」那组之前跑，跑完配置得是原样。
_BEF=$(cat "$CFG_USER")
run_user --api-key CLIKEY-AMBIGUOUS
code_is 2
has "不知道该给哪一路"
[ "$(cat "$CFG_USER")" = "$_BEF" ] && ok "拒绝时配置一字未改" || bad "拒绝时仍改了配置"
t "两条渠道时补密钥：只改指名的那一路，另一路不动、也不另起一段"
run_user --engine-base http://127.0.0.1:11434/v1 --api-key CLIKEY
code_is 0
[ "$(grep -cF 'api_key = "CLIKEY"' "$CFG_USER")" = "1" ] && ok "CLIKEY 只出现一次（写进了那一路段里）" \
  || bad "CLIKEY 条数不对：$(grep -cF 'api_key = "CLIKEY"' "$CFG_USER")"
grep -qF 'api_key = "keep-me-vendor"' "$CFG_USER" && ok "没指名的那一路密钥没被顺手改" \
  || bad "另一路的 api_key 被改了"
hasnt_in "$CFG_USER" 'api_key = "keep-me-local"' "配置（被指那一路的旧密钥就地换掉，不留两条）"
[ "$(grep -cE '^[[:space:]]*\[\[channels\]\]$' "$CFG_USER")" = "2" ] && ok "没有新增渠道段（同地址命中已有那段）" \
  || bad "多出了一段：现有 $(grep -cE '^[[:space:]]*\[\[channels\]\]$' "$CFG_USER") 段"
t "渠道段里各自的 api_key 不算「重复键」，不该因此拒装"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
cat > "$CFG_USER" <<'CFGIN'
center_url = "wss://x.ei.ac.cn/satnet/tunnel"
link_secret = "0123456789abcdef0123456789abcdef"

[[channels]]
id = "a"
base = "http://127.0.0.1:11434/v1"
api_key = "k1"

[[channels]]
id = "b"
base = "http://127.0.0.1:11435/v1"
api_key = "k2"
CFGIN
run_user --engine-base http://127.0.0.1:11435/v1 --api-key CLIKEY2
code_is 0
hasnt "出现了 2 次"
grep -qF 'api_key = "k1"' "$CFG_USER" && ok "没指名的那一路一字未动" || bad "k1 被改了"
has_in "$CFG_USER" 'api_key = "CLIKEY2"' "配置"
[ "$(grep -cE '^[[:space:]]*\[\[channels\]\]$' "$CFG_USER")" = "2" ] && ok "还是两段，没多出一段" \
  || bad "段数变了：$(grep -cE '^[[:space:]]*\[\[channels\]\]$' "$CFG_USER")"
t "校验读不通时把配置还原到改动前那份（令牌不会被留在坏位置）"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
KEEP_SECRET="0123456789abcdef0123456789abcdef"
printf 'center_url = "wss://x.ei.ac.cn/satnet/tunnel"\nlink_secret = "%s"\n\n[[channels]]\nid = "a"\nbase = "http://127.0.0.1:11434/v1"\n' "$KEEP_SECRET" > "$CFG_USER"
ORIG_CFG=$(cat "$CFG_USER")
: > "$SYSCCTL_LOG"
OUT=$(FAKE_STUBD_FAIL=1 HOME="$WORK/home" XDG_CONFIG_HOME= PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" --run --no-start 2>&1); CODE=$?
code_is 1
has "还原到改动前那份"
if [ "$(cat "$CFG_USER")" = "$ORIG_CFG" ]; then
  ok "配置文件回到改动前那份（原有 secret 与渠道段一字未动）"
else
  bad "校验失败后配置被留在改坏的状态：$(tr '\n' '|' < "$CFG_USER" | cut -c1-200)"
fi
t "被注释掉的 link_secret：不等于「这台机器没身份」，停下来指接回旧档案那条路"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
OLD_SECRET="abcdef0123456789abcdef0123456789"
printf 'center_url = "wss://x.ei.ac.cn/satnet/tunnel"\n#link_secret = "%s"\n\n[[channels]]\nid = "a"\nbase = "http://127.0.0.1:11434/v1"\n' "$OLD_SECRET" > "$CFG_USER"
BEFORE_CFG=$(cat "$CFG_USER")
run_user
code_is 2
has "被注释掉了"
has "--new-identity"
if [ "$(cat "$CFG_USER")" = "$BEFORE_CFG" ]; then
  ok "没改配置文件（旧令牌还在那行里，档案没被悄悄弃掉）"
else
  bad "被注释的 secret 被换掉了：$(cfg_get link_secret "$CFG_USER")"
fi
t "确实要换一枚新的：--new-identity 放行，换完桩读得通且落在节点级"
run_user --new-identity
code_is 0
NEW_SECRET=$(cfg_get link_secret "$CFG_USER")
if [ "$NEW_SECRET" != "$OLD_SECRET" ] && [ "${#NEW_SECRET}" = 64 ]; then
  ok "换了一枚新的（64 位十六进制）"
else
  bad "--new-identity 没生效：len=${#NEW_SECRET}"
fi
[ "$(line_of_key link_secret "$CFG_USER")" -lt "$(line_of_first_section "$CFG_USER")" ] \
  && ok "新 secret 在渠道段之前" || bad "--new-identity 那次把 secret 补进了渠道段"
t "示例配置里那句被注释的占位令牌不算旧身份（第一次安装不该被这道闸卡住）"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
sed 's/^link_secret = .*/#link_secret = "请替换成中心发给你的节点令牌"/' "$EXAMPLE_SRC" > "$CFG_USER"
run_user
code_is 0
EX_SECRET=$(cfg_get link_secret "$CFG_USER")
[ "${#EX_SECRET}" = 64 ] && ok "占位注释没被误判成旧身份，正常生成新令牌" \
  || bad "占位注释被误判或没生成：len=${#EX_SECRET}"

echo "== 6. 静态审阅：macOS 与 Windows 这两条路径本机跑不了，只能读代码核对"
# 诚实边界：这台 Linux 机器上没有 launchd，也没有 pwsh。所以下面这两组是 grep 级别的
# 核对（规则有没有写、顺序对不对），不是实机跑过，也不是 PowerShell AST 解析。
# 有 pwsh 的机器上会顺手做一次语法解析；没有就明确 SKIP，不假称跑过。
PS1="$ROOT/packaging/windows/install-service.ps1"
line_of() { grep -nF -m1 -- "$1" "$2" | cut -d: -f1; }
before() {
  _a="$(line_of "$1" "$3")"; _b="$(line_of "$2" "$3")"
  if [ -n "$_a" ] && [ -n "$_b" ] && [ "$_a" -lt "$_b" ]; then ok "$4（行 $_a 在行 $_b 之前）"
  else bad "$4（找不到或顺序不对：'$1'=$_a '$2'=${_b}）"; fi
}
has_in() { grep -qF -- "$2" "$1" && ok "$3 含「$2」" || bad "$3 应含「$2」"; }
hasnt_in() { grep -qF -- "$2" "$1" && bad "$3 不该含「$2」" || ok "$3 不含「$2」"; }

t "install-service.ps1：身份规则与 install.sh 同口径"
has_in "$PS1" '$PlaceholderAccounts -contains $Account' "ps1"
has_in "$PS1" '$PlaceholderSecrets -contains $Secret' "ps1"
hasnt_in "$PS1" "your |replace" "ps1（旧的子串误判已去掉）"
has_in "$PS1" "Missing setup-key" "ps1"
has_in "$PS1" "缺 setup-key" "ps1"
has_in "$PS1" "https://x.ei.ac.cn" "ps1"
has_in "$PS1" "RandomNumberGenerator" "ps1"
hasnt_in "$PS1" "New-Guid" "ps1（不用 GUID/时间戳当随机源）"
# Windows PowerShell 5.1（.NET Framework）上必须有可用的强随机源：Fill 是 .NET Core /
# PS7 才有的 API，5.1 上调它会直接报错 —— 缺 -Secret 的用户就会装不上。
has_in "$PS1" "RandomNumberGenerator]::Create(" "ps1（5.1 也有的 API）"
has_in "$PS1" ".GetBytes(" "ps1（配合 Create 取字节）"
has_in "$PS1" ".Dispose()" "ps1（RNG 要释放）"
hasnt_in "$PS1" "RandomNumberGenerator]::Fill" "ps1（Fill 在 5.1 上不存在）"
has_in "$PS1" 'Move-Item -Force -Path $tmp' "ps1（配置原子写）"
has_in "$PS1" "function FailValue"   "值不合法走独立的一条路（不是笼统 Fail）"
has_in "$PS1" "exit 2"                "退出码 2 写死在脚本里：Write-Error 在 -File 调用下不保证退出码"
has_in "$PS1" "exit 1"                "身份没凑齐走 exit 1，和 install.sh 对齐"
has_in "$SRC_INSTALL" "launchctl print system/com.satnet.stubd" "macOS：问 launchd 到底装载了没有（bootstrap / load 的返回码不可信）"
before "launchctl print system/com.satnet.stubd" "已让 launchd 常驻" "$SRC_INSTALL" "macOS：先确认装载再说成功（本机是 Linux，这条只能静态核对）"
has_in "$SRC_INSTALL" "systemctl disable satnet-stubd" "Linux：起不来先 disable，不进 RestartSec 循环"
has_in "$PS1" "link_secret 太短" "ps1（过短不静默换）"
has_in "$PS1" "brand-new node" "ps1（生成后把语义讲清楚）"
has_in "$PS1" '中心按 node_id 显示'          "ps1（不给 -Name 就按编号显示，不承诺 account 名）"
hasnt_in "$PS1" '中心按 account 名'           "ps1（旧口径去掉：中心不会拿 account 名兜底）"
has_in "$PS1" '补一次 -Name 重跑本脚本即可'    "ps1（已建档的机器补名字：不用重装、不换接入密钥）"
has_in "$PS1" 'Set-TomlValue "center_url"' "ps1（键名跟 config.rs 一致）"
has_in "$PS1" '[string]$ApiKey'            "ps1（-ApiKey 参数存在：Windows 也要一条命令装完）"
has_in "$PS1" 'Set-TomlValue "api_key"'    "ps1（引擎密钥写的是 config.rs 认的 api_key）"
has_in "$PS1" '$Account, $SetupKey, $Secret, $Center, $EngineBase, $ApiKey' "ps1（setup-key 和其余值走同一道校验门）"
# 自解压外壳把 --update 转交内部脚本，内部脚本原来没有这个参数 —— 真跑就是
# 「找不到参数」，用户手里那句升级命令直接废掉。下面几条钉住 -Update 这条路径。
t "install-service.ps1：-Update（升级换二进制、不换身份）"
has_in "$PS1" '[switch]$Update' "ps1（-Update 参数存在：外壳转交的不是空头支票）"
has_in "$PS1" 'function Installed-Version' "ps1（版本从已装二进制的 --print-paths 头一行读）"
has_in "$PS1" 'Join-Path $PSScriptRoot "VERSION"' "ps1（二进制读不出版本时退回包内 VERSION）"
has_in "$PS1" '($pkgVer -eq $haveVer)' "ps1（同版本直接退出：不 stop 任务、不改配置、不重启）"
has_in "$PS1" '-Update 要求本机已有 link_secret' "ps1（没有身份可恢复时拒绝升级，不造新档案）"
has_in "$PS1" 'Remove-Item -Force -ErrorAction SilentlyContinue $installedExe' "ps1（先删旧 exe 再放新的）"
before '$Update' 'New-Item -ItemType Directory -Force -Path $InstallDir' "$PS1" "升级判定在动安装目录之前"
before 'schtasks /End /TN $TaskName' 'Copy-Item $exe $installedExe' "$PS1" "先停正在跑的进程再覆盖（运行中的 exe 覆盖不掉）"
t "install-service.ps1：校验在写文件 / 注册任务 / 启动之前"
before "Missing setup-key" 'New-Item -ItemType Directory -Force -Path $InstallDir' "$PS1" "缺 setup-key 的退出在动安装目录之前"
before 'link_secret 太短' 'icacls $InstallDir' "$PS1" "secret 校验在改 ACL 之前"
before '--print-paths' "Register-ScheduledTask" "$PS1" "配置校验在注册计划任务之前"
before "Register-ScheduledTask" "Start-ScheduledTask" "$PS1" "注册之后才起跑"
if command -v pwsh >/dev/null 2>&1; then
  if pwsh -NoProfile -Command '$t=[System.Management.Automation.Language.Parser]::ParseFile($args[0],[ref]$null,[ref]$e); if($e){$e|ForEach-Object{$_.ToString()};exit 1}' "$PS1" 2>/dev/null; then
    ok "pwsh 语法解析通过"
  else
    bad "pwsh 语法解析失败"
  fi
else
  skip "install-service.ps1 的 PowerShell 语法解析" "这台机器没有 pwsh；只做了上面的 grep 级核对，没执行过脚本"
fi

t "install.sh 的 macOS 分支：launchd 常驻 + quarantine 处理都还在"
# 用的就是前面那一路一直在测的同一份脚本：Linux 与 macOS 共用 packaging/linux/install.sh
has_in "$SRC_INSTALL" 'com.apple.quarantine' "install.sh（清隔离位的处理没被删）"
# 光数「清了几处」不够：0.1.1 清了两处，但两处都排在「执行包里的二进制」之后 ——
# 浏览器下载的包上第一个撞上 Gatekeeper 的是 --print-paths 自检，脚本报的是「读不通配置」，
# 用户去查 config 什么都查不到。真正的闸门是顺序，不是次数。
strip=$(grep -n 'xattr.*com\.apple\.quarantine' "$SRC_INSTALL" | head -1 | cut -d: -f1)
first=$(grep -n '"\$BIN" --' "$SRC_INSTALL" | head -1 | cut -d: -f1)
if [ -n "${strip:-}" ] && [ -n "${first:-}" ] && [ "$strip" -lt "$first" ]; then
  ok "清隔离位（第 $strip 行）早于第一次执行包内二进制（第 $first 行）"
else
  bad "清隔离位（第 ${strip:-无} 行）没排在第一次执行包内二进制（第 ${first:-无} 行）之前：浏览器下载的包会误报成配置读不通"
fi
grep -q 'xattr -d com.apple.quarantine "\$DEST_BIN"' "$SRC_INSTALL" \
  && ok "装到 DEST_BIN 的那份也清隔离位（launchd 常驻起的是它）" \
  || bad "装到 DEST_BIN 的那份没清隔离位：launchd 起的进程会被 Gatekeeper 拦"
has_in "$SRC_INSTALL" "launchctl bootstrap system" "install.sh"
has_in "$SRC_INSTALL" "launchctl kickstart -k" "install.sh（改完配置立刻起，不用等重启）"
has_in "$SRC_INSTALL" "launchctl bootout system/com.satnet.stubd" "install.sh（--uninstall 走新键）"
has_in "$SRC_INSTALL" 'elif [ "$SYSTEM" = "1" ] && [ -f "$UNIT" ]' "install.sh（Darwin 分支在前且互斥：macOS 不会去装 systemd 单元）"
before "launchctl bootstrap system" "systemctl enable satnet-stubd" "$SRC_INSTALL" "起常驻时 macOS 走 launchd，Linux 才走 systemctl"
has_in "$SRC_INSTALL" "前台试跑" "install.sh（非 system 模式给出可执行的前台命令，不塞后台进程）"
t "没有真机 macOS：只核对脚本，不声称跑过 launchd"
skip "macOS 实机（launchctl bootstrap / Gatekeeper 拦截 / ad-hoc 签名事实）" "这台 Linux 上没有 launchd，也没有 Mach-O 可跑"

# ---------- macOS 形态的 --system（真机第一次跑就死在这里）----------
# 用户的 Mac 上实跑：脚本走到 protect_config 的 `chown root:root` —— macOS 上 gid 0 的组叫
# wheel，没有叫 root 的组，BSD chown 报「chown: root: illegal group name」并非 0 退出，
# 而脚本开头 set -eu，于是安装就在这行中止：/etc/stubd 建了、身份写进去了，但二进制和
# LaunchDaemon 一个都没装，屏幕上只有一行 chown 报错。这里假冒 macOS 三件套把它钉住：
# uname→Darwin、PATH 里没有 useradd/adduser、chown 拒绝 root 组、launchctl 记账。
echo; t "macOS 形态：没有 useradd、chown 不认 root 组 —— --system 仍要装完并常驻"
if [ "$(id -u)" != "0" ]; then
  skip "macOS 形态安装" "要写 /etc、/usr/local/bin、/Library，需要 root"
else
  MACBIN="$WORK/fakebin-mac"
  mkdir -p "$MACBIN"
  cat > "$MACBIN/uname" <<'FAKE'
#!/bin/sh
case "${1:-}" in -s) echo Darwin; exit 0 ;; -m) echo arm64; exit 0 ;; esac
exec /usr/bin/uname "$@"
FAKE
  cat > "$MACBIN/id" <<'FAKE'
#!/bin/sh
if [ "$1" = "-gn" ] && [ "$2" = "root" ]; then echo wheel; exit 0; fi
if [ "$1" = "stubd" ]; then echo "id: stubd: no such user" >&2; exit 1; fi
exec /usr/bin/id "$@"
FAKE
  cat > "$MACBIN/chown" <<'FAKE'
#!/bin/sh
spec="$1"; shift
case "$spec" in
  *:root|root:root) echo "chown: root: illegal group name" >&2; exit 1 ;;
esac
exec /bin/chown "$spec" "$@"
FAKE
  chmod 755 "$MACBIN/uname" "$MACBIN/id" "$MACBIN/chown"

  LIB_PREEXISTED=1; [ -d /Library ] || LIB_PREEXISTED=0
  mkdir -p /Library/LaunchDaemons
  rm -rf /etc/stubd /var/lib/stubd /usr/local/bin/stubd /Library/LaunchDaemons/com.satnet.stubd.plist
  LAUNCHCTL_LOG="$WORK/launchctl-mac.log"; export LAUNCHCTL_LOG
  : > "$LAUNCHCTL_LOG"
  # PATH 里不给 /usr/sbin：useradd/adduser 在那儿，macOS 上没有这两个命令
  MACOUT="$(HOME="$WORK/home" PATH="$MACBIN:$WORK/fakebin:/usr/bin:/bin" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" --account macalice 2>&1)"
  MACCODE=$?
  [ "$MACCODE" = "0" ] && ok "macOS 形态下退出 0（不再死在 chown root:root）" \
    || bad "退出 $MACCODE —— 安装被 chown 打死了：$(printf '%s' "$MACOUT" | tail -3)"
  printf '%s' "$MACOUT" | grep -q '已让 launchd 常驻' && ok "launchd 那步走到了" \
    || bad "没走到 launchd 常驻：$(printf '%s' "$MACOUT" | tail -3)"
  exists /Library/LaunchDaemons/com.satnet.stubd.plist "LaunchDaemon 装到了 /Library/LaunchDaemons"
  exists /usr/local/bin/stubd "二进制装到了 /usr/local/bin"
  exists /etc/stubd/config.toml "配置在 /etc/stubd/config.toml"
  if [ -f /etc/stubd/config.toml ]; then
    [ "$(stat -c '%a' /etc/stubd/config.toml)" = "600" ] && ok "配置收成 0600（没有服务账号时 root 独占）" \
      || bad "配置权限应为 600，实际 $(stat -c '%a' /etc/stubd/config.toml)"
    [ "$(cfg_get account /etc/stubd/config.toml)" = "macalice" ] && ok "account 落盘" || bad "account 没落盘"
    MACSEC="$(cfg_get link_secret /etc/stubd/config.toml)"
    [ "${#MACSEC}" = "64" ] && ok "link_secret 现场生成为 64 位十六进制" || bad "link_secret 长度异常：${#MACSEC}"
  fi
  printf '%s' "$MACOUT" | grep -q 'systemctl status' \
    && bad "给 macOS 用户指挥 systemctl（那台机器上没有这个命令）" \
    || ok "收尾提示说的是 launchctl 而不是 systemctl"
  grep -q 'bootstrap system' "$LAUNCHCTL_LOG" && ok "真的调了 launchctl bootstrap system" \
    || bad "没调 bootstrap：$(cat "$LAUNCHCTL_LOG")"

  rm -f /Library/LaunchDaemons/com.satnet.stubd.plist
  rmdir /Library/LaunchDaemons 2>/dev/null || true
  [ "$LIB_PREEXISTED" = "0" ] && rmdir /Library 2>/dev/null || true
  rm -rf /etc/stubd /var/lib/stubd /usr/local/bin/stubd
fi

# own_path：组不存在时必须降级，不能中止安装。macOS 上没有 useradd → 没有 stubd 组 →
# BSD chown 报「illegal group name」并非 0 退出，而脚本开头是 set -eu。用户的 Mac 实测就
# 死在这一行：/etc/stubd 建出来了，二进制 / 配置 / plist 一个都没装，屏幕上只有一行 chown
# 报错。这里把函数从 install.sh 里抽出来直接跑两个分支，免得只有真机才暴露。
echo; t "own_path：组不存在 → 降级并继续，而不是中止安装（macOS 的形态）"
if grep -qE '^[[:space:]]*chown[[:space:]]+(root|stubd):stubd' "$SRC_INSTALL"; then
  bad "install.sh 里还有裸的 chown ...:stubd —— set -eu 下组不存在就会把安装打死"
else
  ok "install.sh 里对 stubd 组的 chown 都走 own_path（失败可降级）"
fi
OWN_PATH_SRC="$(sed -n '/^  own_path() {/,/^  }$/p' "$SRC_INSTALL")"
if [ -z "$OWN_PATH_SRC" ]; then
  bad "没从 install.sh 抽到 own_path（函数名/缩进变了，这个测试要跟改）"
else
  eval "$(printf '%s\n' "$OWN_PATH_SRC" | sed 's/^  //')"
  OPD="$(mktemp -d "$WORK/op-absent.XXXXXX")"
  own_path root:stubd-no-such-group 0750 0700 "$OPD" 2>"$WORK/op.err"; OP_RC=$?
  [ "$OP_RC" = "0" ] && ok "组不存在时返回 0（安装继续）" || bad "组不存在时返回 ${OP_RC}：set -eu 会把安装打死"
  [ "$(stat -c '%a' "$OPD")" = "700" ] && ok "降级成 0700（root 独占）" \
    || bad "降级 mode 应为 700，实际 $(stat -c '%a' "$OPD")"
  grep -q '这台机器上没有' "$WORK/op.err" && ok "把「没有这个组」说出来了" \
    || bad "降级时一声不吭：$(cat "$WORK/op.err")"

  if [ "$SYSTEM_TESTS" = "1" ]; then
    OPD2="$(mktemp -d "$WORK/op-present.XXXXXX")"
    own_path "root:$(id -gn)" 0750 0700 "$OPD2" 2>/dev/null
    [ "$(stat -c '%a' "$OPD2")" = "750" ] && ok "组存在时按目标 mode 收窄（正向分支没被改坏）" \
      || bad "组存在时应为 750，实际 $(stat -c '%a' "$OPD2")"
  else
    skip "own_path 正向分支" "非 root 下 chown 本来就会被拒，测不出组存在时的行为"
  fi
fi

# ---------------- 渠道形状：--engine-base / --api-key 落在 [[channels]] 里 ----------------
# 0.1.31 起安装器把引擎地址写进 [[channels]] 段（一段 = 一路上游 = 中心一条渠道），
# 两条红线都得钉住：
#   ① 身份只在节点级：link_secret / setup_key 写进段里，真 stubd 直接拒启（0.1.30 实测
#      补到文件末尾正好落进最后一条渠道，桩起不来）—— 假 stubd 里那条 inchan 检查兜着；
#   ② 同一地址重跑必须命中同一段：重复渠道 = 中心那条渠道换一代，页面上点过的
#      逐模型供给选择接不上（这就是 id 由地址推出来、而不是随机生成的原因）。
echo; echo "== 渠道形状：--engine-base / --api-key 写进 [[channels]]"
chan_count() { grep -cE '^[[:space:]]*\[\[channels\]\]$' "$1"; }

t "首次带 --engine-base + --api-key：段里齐、节点级那行注释保留"
home_reset
fake_ver 0.1.30
run_user --engine-base http://127.0.0.1:11434 --api-key KEY-ONE
code_is 0
has "id=ch-127-0-0-1-11434"
has_in "$CFG_USER" 'base = "http://127.0.0.1:11434"' "配置"
has_in "$CFG_USER" 'api_key = "KEY-ONE"' "配置"
[ "$(cfg_get id "$CFG_USER")" = "ch-127-0-0-1-11434" ] \
  && ok "渠道 id 由地址推出：ch-127-0-0-1-11434（同地址重跑必然同一个）" \
  || bad "渠道 id 不是地址推出来的那个：$(cfg_get id "$CFG_USER")"
grep -qE '^[[:space:]]*#[[:space:]]*engine_base[[:space:]]*=' "$CFG_USER" \
  && ok "节点级 engine_base 被注释保留（值还在，不会两处都给）" \
  || bad "节点级 engine_base 没按「注释保留」处理：$(grep -n 'engine_base' "$CFG_USER" | tr '\n' ' ')"
# 节点级 engine（老键的 kind）也要一起注释：base 已经挪进渠道段了，这行留着就成了
# 「只有 kind 没有 base」的一路 —— 0.1.30 及更早的桩会拿它合成一路空 base 的幽灵渠道，
# 每次启动先刷两句警告再把它丢掉；0.1.31 起桩不再合成，但装机配置也不该留这种行。
grep -qE '^[[:space:]]*#[[:space:]]*engine[[:space:]]*=' "$CFG_USER" \
  && ok "节点级 engine 也注释掉了（装机配置里没有孤零零的 kind 行）" \
  || bad "节点级 engine 还活着：$(grep -nE '^[[:space:]]*engine[[:space:]]*=' "$CFG_USER" | tr '\n' ' ')"
# 身份必须在段外：link_secret 的行号早于第一个真段头
_L_SEC=$(LC_ALL=C awk '$0 ~ /^[[:space:]]*link_secret[[:space:]]*=/ {print NR; exit}' "$CFG_USER")
_L_CH=$(LC_ALL=C awk '$0 ~ /^[[:space:]]*\[\[channels\]\][[:space:]]*$/ {print NR; exit}' "$CFG_USER")
if [ -n "$_L_SEC" ] && [ -n "$_L_CH" ] && [ "$_L_SEC" -lt "$_L_CH" ]; then
  ok "link_secret 在节点级那一段（第 ${_L_SEC} 行 < 渠道段 ${_L_CH} 行）"
else
  bad "link_secret 与渠道段的相对位置不对：secret=${_L_SEC:-无} channels=${_L_CH:-无}"
fi

t "同一地址再跑一次：不产生第二条渠道，id 不变，api_key 就地换"
_SEC_KEEP=$(cfg_get link_secret "$CFG_USER")
run_user --engine-base http://127.0.0.1:11434 --api-key KEY-TWO
code_is 0
[ "$(chan_count "$CFG_USER")" = "1" ] && ok "还是一条渠道（没重复追加）" \
  || bad "重复渠道：现有 $(chan_count "$CFG_USER") 条 [[channels]] 段"
[ "$(cfg_get id "$CFG_USER")" = "ch-127-0-0-1-11434" ] && ok "渠道 id 沿用（中心那条渠道不换代）" \
  || bad "渠道 id 变了：$(cfg_get id "$CFG_USER")"
has_in "$CFG_USER" 'api_key = "KEY-TWO"' "配置"
hasnt_in "$CFG_USER" 'api_key = "KEY-ONE"' "配置（旧密钥就地替换，不留两条）"
[ "$(cfg_get link_secret "$CFG_USER")" = "$_SEC_KEEP" ] && ok "换引擎参数不动 link_secret" \
  || bad "换引擎参数把身份换了"

t "换地址：另起一段，老那段留着（两段各自一条中心渠道）"
run_user --engine-base https://api.deepseek.com/v1
code_is 0
[ "$(chan_count "$CFG_USER")" = "2" ] && ok "追加成两条渠道" || bad "条数应为 2，实际 $(chan_count "$CFG_USER")"
has_in "$CFG_USER" 'id = "ch-api-deepseek-com"' "配置"

t "两条渠道时只给 --api-key：拒绝，不猜给哪一路"
_BEF=$(cat "$CFG_USER")
run_user --api-key KEY-GUESS
code_is 2
has "不知道该给哪一路"
[ "$(cat "$CFG_USER")" = "$_BEF" ] && ok "配置一字未改" || bad "拒绝时仍改了配置"
hasnt_in "$CFG_USER" "KEY-GUESS" "配置"

t "没有渠道段时只给 --api-key：写节点级（单路老写法）"
home_reset
run_user --api-key KEY-SOLO
code_is 0
[ "$(chan_count "$CFG_USER")" = "0" ] && ok "没凭空造出渠道段" || bad "不该造段，实际 $(chan_count "$CFG_USER")"
grep -qE '^[[:space:]]*api_key[[:space:]]*=[[:space:]]*"KEY-SOLO"' "$CFG_USER" \
  && ok "api_key 落在节点级" || bad "api_key 没落在节点级"

# ---------------- --update：换版本不换身份 ----------------
# 「删掉这台桩再上线」以前要四五条命令（找到旧 secret、删档案、重登记）。0.1.31 起
# 一条：install.sh --update。它的全部含义 = 换二进制 + 重启，身份沿用；所以
# 「本机没身份」时必须停手 —— 现场生成一枚新令牌等于另起一台节点。
echo; echo "== --update：升级/重上线沿用 link_secret"
t "先装 0.1.30，再 --update 到 0.1.31：身份不动、版本换了"
home_reset
fake_ver 0.1.30
run_user --engine-base http://127.0.0.1:11434
code_is 0
_SEC_KEEP=$(cfg_get link_secret "$CFG_USER")
[ -x "$BIN_USER" ] && ok "0.1.30 已装成用户级进程形态" || bad "第一次没装上"
# 只换包内那份的版本号：已装的副本仍是 0.1.30，这才叫「升级」而不是「重装同一版」。
fake_ver 0.1.31
run_user_bare --update
code_is 0
has "版本替换"
has "0.1.30"
has "0.1.31"
hasnt "缺 setup-key"
[ "$(cfg_get link_secret "$CFG_USER")" = "$_SEC_KEEP" ] \
  && ok "--update 后 link_secret 一字未改（中心还是那台节点）" || bad "--update 换了身份"
# setup_key 一行都不该有：装机那份不落盘，--update 也不补
_n_sk=$(grep -cE '^[[:space:]]*setup_key[[:space:]]*=' "$CFG_USER")
[ "$_n_sk" = "0" ] && ok "setup_key 一行都没有" || bad "setup_key 出现 ${_n_sk} 行"

t "同一版本再 --update：说清是重装而不是升级"
run_user_bare --update
code_is 0
has "版本相同"

t "本机没有身份时 --update：拒绝，且零副作用"
home_reset
fake_ver 0.1.32
run_user_bare --update
code_is 1
has "没有可用的 link_secret"
hasnt "已现场生成 link_secret"
absent "$BIN_USER" "用户级可执行文件"
absent "$CFG_USER" "用户级配置文件"

t "--update 与 --new-identity 同时给：拒绝（一个要留一个要换）"
home_reset
run_user --engine-base http://127.0.0.1:11434
code_is 0
run_user_bare --update --new-identity
code_is 2
has "互相矛盾"

t "--update 带着 --setup-key 也不换身份（中心删过档案要靠旧 secret 接回去）"
_SEC_KEEP=$(cfg_get link_secret "$CFG_USER")
fake_ver 0.1.33
run_user --update --setup-key sk-ANOTHERKEYVALUE0000000000000000
code_is 0
[ "$(cfg_get link_secret "$CFG_USER")" = "$_SEC_KEEP" ] && ok "带 setup-key 也不换 link_secret" \
  || bad "带 setup-key 的 --update 把身份换了"

# ============ 6) 装机凭据不落盘：新写法 + 老遗留 ============
# 旧规矩是「把 setup_key 写进配置，桩登记成功后自己删」。这条链子有三个断点：登记没成
# （key 打错 / 中心不可达 / 档案被拒）它就一直在盘上；系统级安装下配置属 root、桩以 stubd
# 跑，删不动那一行；别人复制配置时顺手把能花钱的 key 也复制走。新规矩是一次性凭据只活在
# 一条命令里。下面几条盯的是新规矩，以及**老配置里已经写着的**那份要被谁删掉。

t "带 --setup-key 装机：配置里没有 setup_key，登记用环境变量喂给桩"
home_reset
run_user --account alice
code_is 0
[ -z "$(cfg_get setup_key "$CFG_USER")" ] && ok "配置里没有 setup_key" || bad "setup_key 被写进了配置"
hasnt "$TEST_SK" "终端里没有 setup-key 明文"

t "老配置里残留的 setup_key：不带 --setup-key 也被清掉，身份一字未改"
home_reset
run_user --account alice
SEC_BEFORE=$(cfg_get link_secret "$CFG_USER")
# 模拟 0.1.35 那次装机留下的那一行
LC_ALL=C awk '{print} NR==1 {print "setup_key = \"sk-STALELEFTOVER0000000000000\""}' "$CFG_USER" > "$CFG_USER.new" \
  && mv "$CFG_USER.new" "$CFG_USER"
[ "$(grep -cE '^[[:space:]]*setup_key[[:space:]]*=' "$CFG_USER")" = "1" ] || bad "预置遗留行没写进去"
run_user_bare
code_is 0
[ "$(grep -cE '^[[:space:]]*setup_key[[:space:]]*=' "$CFG_USER")" = "0" ] && ok "残留的 setup_key 被清掉了" \
  || bad "重跑一次安装器，残留的 setup_key 还在"
[ "$(cfg_get link_secret "$CFG_USER")" = "$SEC_BEFORE" ] && ok "清凭据不顺手动 link_secret（中心还是那台节点）" \
  || bad "清 setup_key 把身份也改了"
has "清掉了配置里上一版安装器留下的 setup_key"

t "带 --setup-key 重跑：先把残留删掉，再把新 key 一次性递进登记"
LC_ALL=C awk '{print} NR==1 {print "setup_key = \"sk-STALELEFTOVER0000000000000\""}' "$CFG_USER" > "$CFG_USER.new" \
  && mv "$CFG_USER.new" "$CFG_USER"
run_user --account alice
code_is 0
[ "$(grep -cE '^[[:space:]]*setup_key[[:space:]]*=' "$CFG_USER")" = "0" ] && ok "旧残留 + 新 key 都没留在配置里" \
  || bad "配置里还有 setup_key：$(grep -nE '^[[:space:]]*setup_key' "$CFG_USER")"
[ "$(grep -c 'enroll key='"$TEST_SK"' cfg_setup_key_lines=0' "$ENROLL_LOG" 2>/dev/null)" -ge 1 ] \
  && ok "登记时拿到的是命令行上那枚 key（配置里此时已清空）" || bad "登记没拿到 key：$(cat "$ENROLL_LOG" 2>/dev/null)"

t "登记失败（中心不可达 / key 打错）：装机照完，配置里没有凭据，桩下次启动会再试"
home_reset
OUT=$(HOME="$WORK/home" XDG_CONFIG_HOME= FAKE_ENROLL_LOG="$ENROLL_LOG" FAKE_ENROLL_FAIL=1 \
      PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --setup-key "$TEST_SK" --run --no-start 2>&1); CODE=$?
[ "$CODE" = "0" ] && ok "登记没走通也不把装机判失败（装完的东西是对的）" || bad "登记失败导致装机退出 $CODE"
[ -f "$CFG_USER" ] && ok "配置文件在（link_secret 已生成）" || bad "登记失败时连配置都没写出来"
[ "$(grep -cE '^[[:space:]]*setup_key[[:space:]]*=' "$CFG_USER")" = "0" ] && ok "失败也不留凭据：配置里没有 setup_key" \
  || bad "登记失败，凭据就躺在配置里了 —— 正是要修的那个洞"
case "$OUT" in *"登记这一步没走通"*) ok "说清登记没走通、下次启动会再试" ;; *) bad "登记失败却没说清：应提示下次启动会再试" ;; esac
hasnt "$TEST_SK" "登记失败的输出里也不回显 key"

t "渠道段里同名的 setup_key 不碰（那是引擎自己的键）"
home_reset; mkdir -p "$(dirname "$CFG_USER")"
cat > "$CFG_USER" <<'CFGIN'
center_url = "wss://x.ei.ac.cn/satnet/tunnel"
link_secret = "0000000000000000000000000000000000000000000000000000000000000000"

[[channels]]
id = "engine-a"
base = "http://127.0.0.1:11434/v1"
setup_key = "do-not-touch-me"
CFGIN
# 这里刻意让桩报错（渠道段带身份键 = 桩硬拒），要盯的是安装器**没有**顺手删用户的键来"修好"
# 它：安装器只删节点级那一条，段里的同名键属于引擎自己，删了就是把用户的配置改了。
run_user_bare
code_is 1
grep -qF 'setup_key = "do-not-touch-me"' "$CFG_USER" && ok "渠道段里的同名键一字未动（安装器不越权改用户配置）" \
  || bad "安装器把渠道段里的 setup_key 也删了（那是引擎自己的配置）"
has "渠道不带身份"

t "凭据也可以走环境变量 SATNET_SETUP_KEY（命令行上不留这枚 key）"
home_reset
OUT=$(HOME="$WORK/home" XDG_CONFIG_HOME= FAKE_ENROLL_LOG="$ENROLL_LOG" FAKE_STUBD_DAEMON=1 \
      SATNET_SETUP_KEY="$TEST_SK" PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --run 2>&1); CODE=$?
[ "$CODE" = "0" ] && ok "退出码 0" || bad "环境变量交凭据时装机失败：$CODE"
[ "$(grep -c 'enroll key='"$TEST_SK" "$ENROLL_LOG" 2>/dev/null)" -ge 1 ] \
  && ok "登记照样跑了" || bad "环境变量里的凭据没被用来登记：$(cat "$ENROLL_LOG" 2>/dev/null)"
[ -z "$(cfg_get setup_key "$CFG_USER")" ] && ok "配置里没有 setup_key" || bad "环境变量交进来的凭据被写进了配置"
hasnt "$TEST_SK" "输出里没有 key 明文"
# 安装器 --run 是直接把桩 nohup 起来的：桩继承了这份环境。安装器必须在接住凭据后立刻
# 从自己的环境里抹掉，否则那枚 key 常驻在桩的 /proc/<pid>/environ 里，本机任何用户读得到。
if grep -q '^daemon key=$' "$ENROLL_LOG" 2>/dev/null; then
  ok "起起来的桩没有继承这枚 key（不在常驻进程的 environ 里）"
else
  bad "起起来的桩继承了 SATNET_SETUP_KEY：$(grep -a '^daemon ' "$ENROLL_LOG" 2>/dev/null)"
fi
pkill -f "$WORK/home/.local/bin/stubd" >/dev/null 2>&1 || true

t "系统级安装：登记以服务账号跑（标记归服务），凭据与环境钉在服务那套目录上"
# 本机没有 su / 没有 systemd，真跑不了 --system；这里用假的 id + su 盯**调用契约**：
# 以哪个账号跑、状态目录钉没钉成单元里那个（enroll.ok 落在服务读得到的位置）、凭据是不是
# 走环境而不是拼进命令行（拼进去的话一个带引号的值就能改写这条命令）。账号切换本身由
# home-install-flow.sh 那套真建用户、真写 /etc 的用例覆盖。
mkdir -p "$WORK/subin"
cat > "$WORK/subin/id" <<'FAKEID'
#!/bin/sh
case "$1" in
  stubd) exit 0 ;;
  *) exec /usr/bin/id "$@" ;;
esac
FAKEID
cat > "$WORK/subin/su" <<'FAKESU'
#!/bin/sh
# 只演 su 的调用契约：不带 - 时环境照带（真 su 也是），命令交给 -s 指定的 shell，
# -c 后面的参数按位置参数传下去。契约不对就直接失败，别让断言去猜。
user=""; sh_path=""; cmd=""; args=""
while [ $# -gt 0 ]; do
  case "$1" in
    -s) sh_path="$2"; shift 2 ;;
    -c) cmd="$2"; shift 2 ;;
    *) if [ -z "$user" ]; then user="$1"; else args="$args $1"; fi; shift ;;
  esac
done
printf 'user=%s sh=%s key=[%s] state=[%s] home=[%s] cmd=%s args=%s\n' \
  "$user" "$sh_path" "${SATNET_SETUP_KEY:-}" "${STUB_STATE_DIR:-}" "${HOME:-}" "$cmd" "$args" \
  >> "${SU_CALL_LOG:-/dev/stdout}"
[ "$user" = "stubd" ] && [ "$sh_path" = "/bin/sh" ] && [ -n "$cmd" ] || exit 8
exec "$sh_path" -c "$cmd" $args
FAKESU
chmod 755 "$WORK/subin/id" "$WORK/subin/su"
home_reset
SU_LOG="$WORK/su-call.log"; : > "$SU_LOG"
OUT=$(HOME="$WORK/home" XDG_CONFIG_HOME= FAKE_ENROLL_LOG="$ENROLL_LOG" SU_CALL_LOG="$SU_LOG" \
      PATH="$WORK/subin:$WORK/fakebin:$PATH" sh "$PKG/install.sh" --system --setup-key "$TEST_SK" --no-start 2>&1); CODE=$?
[ "$CODE" = "0" ] && ok "退出码 0" || bad "系统级形态装机失败：$CODE / $OUT"
if grep -q 'user=stubd sh=/bin/sh' "$SU_LOG"; then ok "登记以 stubd 身份跑（标记归服务自己）"; else bad "没以服务账号登记：$(cat "$SU_LOG")"; fi
grep -q "key=\[$TEST_SK\]" "$SU_LOG" && ok "凭据走环境递给桩" || bad "凭据没通过环境递进去：$(cat "$SU_LOG")"
grep -qF 'state=[/var/lib/stubd]' "$SU_LOG" && grep -qF 'home=[/var/lib/stubd]' "$SU_LOG" \
  && ok "状态目录钉成单元里那个（enroll.ok 落在服务读得到的位置）" || bad "没钉状态目录：$(cat "$SU_LOG")"
grep -q -- '--enroll' "$SU_LOG" && ok "叫的是 stubd --enroll（登记逻辑只有一份）" || bad "没走 stubd --enroll：$(cat "$SU_LOG")"
[ -z "$(cfg_get setup_key "$CFG_USER")" ] && ok "配置里没有 setup_key" || bad "系统级形态把凭据写进了配置"

# —— bash 3.2 兼容（macOS 自带的那只 bash）——
# 0.1.5 的 macOS 首装死在「变量名紧跟全角括号」：3.2 把 >=0x80 的字节当成变量名的一部分，
# set -u 下当场 unbound variable。bash -n 和本机的 bash 5 都看不出来，只能静态扫。
if [ -f "$ROOT/packaging/bash32-lint.sh" ]; then
  if bash "$ROOT/packaging/bash32-lint.sh" "$SRC_INSTALL" >"$WORK/b32.out" 2>&1; then
    ok "install.sh 兼容 macOS 自带的 bash 3.2"
  else
    bad "install.sh 有 bash 3.2 跑不了的写法：$(tr '\n' ' ' <"$WORK/b32.out" | cut -c1-200)"
  fi
else
  skip "bash 3.2 兼容扫描" "找不到 packaging/bash32-lint.sh"
fi

printf '\n通过 %d，失败 %d，跳过 %d\n' "$PASS" "$FAIL" "$SKIP"
[ "$FAIL" = "0" ] || exit 1
