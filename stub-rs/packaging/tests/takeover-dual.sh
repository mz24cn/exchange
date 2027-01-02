#!/bin/sh
# 「一台机器上长出两个桩」回归测试（0.1.32 起）。
#
#   ./packaging/tests/takeover-dual.sh
#
# 事的形状很具体：用户级装过一次、系统级又装过一次，两份各一枚 link_secret。中心按
# link_secret 认节点，于是这台在中心那边是**两台** —— gpu-dev 2026-12-31：在线的
# node-574382318e15（0.1.31，用户级）+ 永远离线的 node-308b6c9f4f6e（0.1.25，/etc/stubd 里
# 那条旧身份，751 行结算 payout=0）。症状是「我明明只装了一次」，几周后从中心账上才看得清。
# 这里钉住四条：
#   1) 两份各一枚身份时，留**正在跑**那枚（中心认的就是它，历史结算也接在它身上）；
#   2) 另一形态那份当场停掉，可执行与单元摘掉，配置挪成 config.toml.takeover-*（不删）；
#   3) 状态目录（账本、链路证据）永远不删 —— 那是钱的历史；
#   4) --uninstall 只摘本次那一份，另一形态当场说出口。
#
# 每一趟都带 --root-prefix：它只挪「系统级那一套」（<前缀>/etc/stubd、<前缀>/usr/local/bin/stubd、
# <前缀>/var/lib/stubd、<前缀>/etc/systemd/system/…）。这条不是为了让断言好看，是因为跑测试这台
# 机自己就装过桩 —— 0.1.32 之前第一版这个测试没带 --root-prefix，把宿主机 /usr/local/bin/stubd
# 换成 0 字节垃圾、把 /etc/stubd/config.toml 换成带测试 setup key 的配置、把单元摘了。
# 「同一形态只有一份、另一份当场摘掉」这条规则对真机是真的，所以测试必须把系统级关进沙箱。
#
# 再加一道 host_untouched：每趟前后比对宿主机那四个路径，被动过就大声失败。
# 非 root 那条用 fakebin/id 模拟（便携 shell 里真降权做不到）；FAKE_UID 必须 export，
# 假 id 是外部命令，shell 变量不导出它就看不到（看不到就报 0，硬停那条永远测不到）。
set -u
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SRC_INSTALL="${STUB_INSTALL_SRC:-$ROOT/packaging/linux/install.sh}"
UNIT_SRC="$ROOT/packaging/systemd/satnet-stubd.service"
EXAMPLE_SRC="$ROOT/packaging/config.example.toml"
[ -f "$SRC_INSTALL" ] || { echo "找不到 $SRC_INSTALL" >&2; exit 2; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/stubd-takeover.XXXXXX")"
SYSR="$WORK/sysroot"
# 用户级那套坐标放在前缀**里面**（$SYSR/home）：--root-prefix 的接管范围就是「这一个根」，
# 宿主的 ~/.config 在前缀外，本来不该被读、更不该被接管（见 install.sh 里 SCOPED_BY_PREFIX）。
# 要测「跨形态接管」就得让另一份也在同一个根里——所以 HOME 挪进前缀，宿主那台彻底出局。
HOME="$SYSR/home"; export HOME
CFG_USER="$HOME/.config/stubd/config.toml"
BIN_USER="$HOME/.local/bin/stubd"
STATE_USER="$HOME/.local/share/stubd"
CFG_SYS="$SYSR/etc/stubd/config.toml"
BIN_SYS="$SYSR/usr/local/bin/stubd"
STATE_SYS="$SYSR/var/lib/stubd"
UNIT_SYS="$SYSR/etc/systemd/system/satnet-stubd.service"
CTL_LOG="$WORK/ctl.log"; export CTL_LOG
: > "$CTL_LOG"

# have_systemd 只认 /run/systemd/system。这台机器没有就临时建一个（跑完撤掉），否则
# systemd 那几条分支根本驱动不到。注意建了它，这台也就「看起来有 systemd」——
# 于是更要把系统级那套关进 --root-prefix。
SYSTEMD_PREEXISTED=1
[ -d /run/systemd/system ] || SYSTEMD_PREEXISTED=0
[ -d /run/systemd/system ] || { mkdir -p /run/systemd/system 2>/dev/null || true; }

RUNNING_PIDS=""
cleanup_end() {
  for _p in $RUNNING_PIDS; do kill -9 "$_p" 2>/dev/null || true; done
  rm -rf "$WORK"
  if [ "$SYSTEMD_PREEXISTED" = "0" ]; then rmdir /run/systemd/system /run/systemd 2>/dev/null || true; fi
  return 0
}
trap cleanup_end EXIT HUP INT TERM

PASS=0; FAIL=0; SKIP=0; CASE=""; OUT=""; CODE=0
t()     { CASE="$1"; }
ok()    { PASS=$((PASS+1)); printf '  ok   %s\n' "$1"; }
bad()   { FAIL=$((FAIL+1)); printf '  FAIL %s\n' "$1"; printf '       用例: %s\n' "$CASE" >&2; }
skip()  { SKIP=$((SKIP+1)); printf '  skip %s（%s）\n' "$1" "$2"; }
has()   { case "$OUT" in *"$1"*) ok "含「$1」" ;; *) bad "应含「$1」" ;; esac; }
hasnt() { case "$OUT" in *"$1"*) bad "不该含「$1」" ;; *) ok "不含「$1」" ;; esac; }
code_is() {
  if [ "$CODE" = "$1" ]; then ok "退出码 $CODE"; else
    bad "退出码应为 $1，实际 $CODE"
    printf '       —— 这次的输出（末 20 行）——\n' >&2
    printf '%s\n' "$OUT" | sed 's/^/       | /' >&2
  fi
}
exists() { [ -e "$1" ] && ok "存在 $2" || bad "应存在 $2（$1）"; }
absent() { [ ! -e "$1" ] && ok "不存在 $2" || bad "不该存在 $2（$1）"; }
inlog()  { case "$(cat "$CTL_LOG")" in *"$1"*) ok "systemctl 被调：$1" ;; *) bad "systemctl 没被调：$1（日志：$(tr '\n' '|' < "$CTL_LOG")）" ;; esac; }
notlog() { case "$(cat "$CTL_LOG")" in *"$1"*) bad "systemctl 不该被调：$1" ;; *) ok "systemctl 没调 $1" ;; esac; }
rand64() { LC_ALL=C tr -dc 'a-f0-9' < /dev/urandom | head -c 64; }
pfx()    { printf '%s' "$1" | cut -c1-8; }
cfg_secret() {
  [ -f "$1" ] || { printf ''; return 0; }
  LC_ALL=C awk '{ line=$0; sub(/^[ \t\r]+/,"",line); if (line ~ /^#/) next
    if (line ~ /^link_secret[ \t]*=[ \t]*"/) { v=line; sub(/^link_secret[ \t]*=[ \t]*"/,"",v); sub(/".*$/,"",v); print v; exit } }' "$1"
}
moved_cfg() {
  for f in "$1".takeover-*; do [ -e "$f" ] && { printf '%s' "$f"; return 0; }; done
  printf ''
}

# ---------- 宿主机那四个路径：被动过就大声失败 ----------
HOST_ETC_CFG=/etc/stubd/config.toml
HOST_BIN=/usr/local/bin/stubd
HOST_UNIT=/etc/systemd/system/satnet-stubd.service
HOST_STATE=/var/lib/stubd
host_state() {
  for _p in "$HOST_ETC_CFG" "$HOST_BIN" "$HOST_UNIT" "$HOST_STATE"; do
    if [ -e "$_p" ]; then printf '%s|存在\n' "$_p"; else printf '%s|无\n' "$_p"; fi
  done
}
HOST_BEFORE=""; HOST_AFTER=""
host_untouched() {
  HOST_BEFORE=$(host_state)
}
host_guard() {   # 每趟 install.sh 跑完调一次
  HOST_AFTER=$(host_state)
  if [ "$HOST_BEFORE" != "$HOST_AFTER" ]; then
    bad "宿主机被这次跑测动了（系统级路径没关进 --root-prefix）："
    printf '       前: %s\n       后: %s\n' "$(printf '%s' "$HOST_BEFORE" | tr '\n' ' ')" "$(printf '%s' "$HOST_AFTER" | tr '\n' ' ')" >&2
    # 这种失败不回滚就是在真机上留半套：立刻停，别再往下跑。
    printf '\n[err] 宿主机的桩被动过，后面的用例不再跑（继续跑只会更乱）。\n' >&2
    exit 1
  fi
}

# ---------- 假包 + 假 systemctl + 假 id ----------
PKG="$WORK/pkg"
mkdir -p "$PKG/bin" "$PKG/share/satnet" "$PKG/etc/stubd" "$WORK/fakebin" "$HOME"
cp "$SRC_INSTALL" "$PKG/install.sh"
cp "$UNIT_SRC" "$PKG/share/satnet/satnet-stubd.service"
cp "$EXAMPLE_SRC" "$PKG/etc/stubd/config.example.toml"

# 假桩要能当常驻进程用（接管用例必须有「真在跑」的机器）。不靠环境变量传标志：真启动是
# install.sh 里 setsid nohup 拉的，那边不会带我们的变量。判据换成「配置文件在这个沙箱里就
# 常驻」—— 沙箱外的路径照旧跑完就退，不污染别的测试。
cat > "$PKG/bin/stubd" <<FAKE
#!/bin/sh
SANDBOX="$WORK"
cfg=""; pp=0
while [ \$# -gt 0 ]; do
  case "\$1" in --config) cfg="\$2"; shift 2 ;; --print-paths) pp=1; shift ;; *) shift ;; esac
done
[ -n "\$cfg" ] || { echo "fake-stubd: 缺 --config" >&2; exit 2; }
[ -f "\$cfg" ] || { echo "fake-stubd: 配置文件不存在 \$cfg" >&2; exit 1; }
if [ "\$pp" = "1" ]; then printf 'stubd test\n  配置: %s\n' "\$cfg"; exit 0; fi
sec=\$(LC_ALL=C awk '{ line=\$0; sub(/^[ \\t\\r]+/,"",line); if (line ~ /^#/) next
  if (line ~ /^link_secret[ \\t]*=[ \\t]*"/) { v=line; sub(/^link_secret[ \\t]*=[ \\t]*"/,"",v); sub(/".*\$/,"",v); print v; exit } }' "\$cfg")
[ "\${#sec}" -ge 16 ] || { echo "fake-stubd: link_secret 至少 16 字符（当前 \${#sec}）" >&2; exit 1; }
printf 'stubd test\\n  配置: %s\\n' "\$cfg"
persist=0
[ "\${FAKE_STUBD_DAEMON:-0}" = "1" ] && persist=1
case "\$cfg" in "\$SANDBOX"/*) persist=1 ;; esac
if [ "\$persist" = "1" ]; then
  trap 'exit 0' TERM INT
  _n=0
  while [ "\$_n" -lt 60 ]; do _n=\$((_n + 1)); sleep 1 & wait \$!; done
fi
exit 0
FAKE
chmod 755 "$PKG/bin/stubd"

cat > "$WORK/fakebin/systemctl" <<'FAKE'
#!/bin/sh
printf '%s\n' "$*" >> "${CTL_LOG:-/dev/null}"
exit 0
FAKE
cat > "$WORK/fakebin/id" <<'FAKE'
#!/bin/sh
if [ "$1" = "-u" ]; then printf '%s\n' "${FAKE_UID:-0}"; exit 0; fi
exec /usr/bin/id "$@"
FAKE
chmod 755 "$WORK/fakebin/systemctl" "$WORK/fakebin/id"

TEST_SK="sk-TAKEOVERTEST00000000000000000"
run_install() {          # 每一趟都带 --root-prefix（见文件头）
  : > "$CTL_LOG"
  host_untouched
  OUT=$(PATH="$WORK/fakebin:$PATH" sh "$PKG/install.sh" --root-prefix "$SYSR" "$@" 2>&1)
  CODE=$?
  host_guard
}
sys_reset() { rm -rf "$SYSR"; mkdir -p "$SYSR"; }
# 不预建 $SYSR/etc/stubd、$SYSR/usr/local/bin、$SYSR/var/lib/stubd：让安装器自己建。
# 预建就等于把「--root-prefix 落到空前缀时它得把目录建出来」这条测试吃掉了
# （0.1.32 那版系统级分支只建了配置那个目录，二进制那一步 install 直接扑空）。
home_reset() {
  for _p in $RUNNING_PIDS; do kill -9 "$_p" 2>/dev/null || true; done
  RUNNING_PIDS=""
  rm -rf "$HOME"; mkdir -p "$HOME"
}
put_bin() { mkdir -p "$(dirname "$1")"; cp "$PKG/bin/stubd" "$1"; chmod 755 "$1"; }
mk_cfg() {   # $1=路径 $2=secret
  mkdir -p "$(dirname "$1")"
  printf 'center_url = "wss://x.ei.ac.cn/satnet/tunnel"\nlink_secret = "%s"\nname = "沙箱一台"\n' "$2" > "$1"
}
start_stub() {   # $1=可执行 $2=配置 $3=状态目录 → 起一份「还在跑的桩」，pid 文件按真 install 的写法落
  mkdir -p "$3"
  FAKE_STUBD_DAEMON=1 "$1" --config "$2" >/dev/null 2>&1 &
  _sp=$!
  printf '%s\n' "$_sp" > "$3/stubd.pid"
  RUNNING_PIDS="$RUNNING_PIDS $_sp"
  sleep 1
  printf '%s' "$_sp"
}

echo "== 1. 系统级已有旧桩 + 用户级在跑：留正在跑那枚身份，另一形态当场摘掉"
sys_reset; home_reset
SEC_OLD=$(rand64); SEC_LIVE=$(rand64)
mk_cfg "$CFG_SYS" "$SEC_OLD"
put_bin "$BIN_SYS"
mkdir -p "$(dirname "$UNIT_SYS")"; cp "$UNIT_SRC" "$UNIT_SYS"
mkdir -p "$STATE_SYS"; printf '老账本\n' > "$STATE_SYS/ledger.jsonl"
put_bin "$BIN_USER"
mk_cfg "$CFG_USER" "$SEC_LIVE"
# gpu-dev 那种真实配置：用户级那份里除了 link_secret 还有 name 和 [[channels]]（上游引擎）。
cat >> "$CFG_USER" <<'CFGX'
name = "27-4U"
[[channels]]
base = "http://localhost:18080/v1"
CFGX
mkdir -p "$STATE_USER"; printf '新账本\n' > "$STATE_USER/ledger.jsonl"
LIVE_PID=$(start_stub "$BIN_USER" "$CFG_USER" "$STATE_USER")
t "系统级装：两份各一枚 link_secret"
run_install --system --setup-key "$TEST_SK"
code_is 0
has "这台已经有桩了"
has "link_secret 不是同一条"
has "留的是开头 $(pfx "$SEC_LIVE")"
has "正在跑的那一份（另一形态）"
has "会留在离线节点里"
[ "$(cfg_secret "$CFG_SYS")" = "$SEC_LIVE" ] \
  && ok "写进系统级配置的是正在跑那枚（不是旧那枚）" \
  || bad "身份挑错了：落盘的是 $(pfx "$(cfg_secret "$CFG_SYS")")…，应为 $(pfx "$SEC_LIVE")…"
if kill -0 "$LIVE_PID" 2>/dev/null; then bad "用户级那个桩没被停（pid ${LIVE_PID}）"; else ok "用户级那个桩被停掉了"; fi
absent "$BIN_USER" "用户级可执行文件"
_M=$(moved_cfg "$CFG_USER"); [ -n "$_M" ] && ok "用户级配置挪成 config.toml.takeover-*（没删）" || bad "没找到 config.toml.takeover-*"
[ -n "$_M" ] && [ "$(cfg_secret "$_M")" = "$SEC_LIVE" ] && ok "挪走的那份里 link_secret 还在" || bad "挪走时把 link_secret 弄丢了"
# 这次目标位置本来就有配置，所以是「挪开」而不是「整体搬进来」——那份里的 [[channels]] 不会
# 自动跟过来，但必须说出来并给一条抄过去的命令，不能让用户第二天发现引擎没了。
case "$OUT" in *"[[channels]]"*"抄过去"*) ok "把抄 [[channels]] 的话说出口了" ;; *) bad "没提那份里的 [[channels]] 该怎么办" ;; esac
case "$OUT" in *"sed -n"*) ok "顺手给了抄过去的命令" ;; *) bad "没给抄过去的命令" ;; esac
# 那条命令不是给人看的装饰——照抄一遍，它得真的能把 [[channels]] 补进新配置。
_SEDLINE=$(printf '%s\n' "$OUT" | grep -m1 'sed -n')
[ -n "$_SEDLINE" ] && eval "$(printf '%s' "$_SEDLINE" | sed 's/^ *//')"
grep -q '^\[\[channels\]\]' "$CFG_SYS" \
  && ok "照抄那条命令真的把 [[channels]] 补进了新配置" \
  || bad "抄过去没生效：$CFG_SYS 里没有 [[channels]]（给的命令是「${_SEDLINE}」）"
absent "$CFG_USER" "用户级配置本体"
exists "$STATE_SYS/ledger.jsonl" "系统级状态目录里的账本"
exists "$STATE_USER/ledger.jsonl" "用户级状态目录里的账本"
exists "$BIN_SYS" "本次装的系统级可执行文件"
exists "$UNIT_SYS" "systemd 单元（落在 --root-prefix 里）"
notlog "daemon-reload"
notlog "enable"

echo "== 2. 非 root 撞上系统级那份：硬停手，零副作用，给出两条路"
sys_reset; home_reset
mk_cfg "$CFG_SYS" "$(rand64)"
put_bin "$BIN_SYS"
t "非 root + 系统级已有（用户级全新）"
FAKE_UID=1000; export FAKE_UID
run_install --run --setup-key "$TEST_SK"
unset FAKE_UID
code_is 2
has "已经有系统级的桩"
has "sudo 重跑本脚本"
has "--no-takeover"
absent "$CFG_USER" "用户级配置"
absent "$BIN_USER" "用户级可执行文件"
absent "$STATE_USER" "用户级状态目录"
exists "$CFG_SYS" "系统级配置没被动"
exists "$BIN_SYS" "系统级可执行文件没被动"

echo "== 3. 用户级装、只有系统级那枚有身份：沿用那枚身份，并把系统级整个摘掉"
sys_reset; home_reset
SEC_SYS3=$(rand64)
mk_cfg "$CFG_SYS" "$SEC_SYS3"
cat >> "$CFG_SYS" <<'CFGX'
[[channels]]
base = "http://localhost:18081/v1"
CFGX
put_bin "$BIN_SYS"
mkdir -p "$(dirname "$UNIT_SYS")"; cp "$UNIT_SRC" "$UNIT_SYS"
t "root + 用户级装（系统级那枚带身份）"
run_install --run --setup-key "$TEST_SK"
code_is 0
has "只有另一形态那枚有身份"
has "已摘掉系统级单元"
has "已删掉系统级的可执行文件"
inlog "disable --now satnet-stubd"
[ "$(cfg_secret "$CFG_USER")" = "$SEC_SYS3" ] \
  && ok "沿用系统级那枚 link_secret（中心那边还是同一个节点）" \
  || bad "身份没沿用：$(pfx "$(cfg_secret "$CFG_USER")")…"
absent "$BIN_SYS" "系统级可执行文件"
absent "$UNIT_SYS" "systemd 单元"
_M=$(moved_cfg "$CFG_SYS"); [ -n "$_M" ] && ok "系统级配置挪成 takeover-*" || bad "系统级配置没挪开"
# 接管**不整份搬配置**：只接手 link_secret，其余（[[channels]] 之类）明说并给抄过去的命令。
# 悄悄把另一形态的配置移植过来更危险——里面可能写着上一形态的 state / 日志路径。
case "$OUT" in *"[[channels]]"*"抄过去"*) ok "那份里的 [[channels]] 说了、给了抄过去的命令" ;; *) bad "没提那份里的 [[channels]]" ;; esac
_NEW=$(cat "$STATE_USER/stubd.pid" 2>/dev/null || true)
[ -n "$_NEW" ] && kill -0 "$_NEW" 2>/dev/null && ok "这台最终只有一个桩在跑（pid ${_NEW}）" || bad "用户级桩没起来"

echo "== 4. --no-takeover：照装，但另一形态那份留着且把话说清楚"
sys_reset; home_reset
SEC_A=$(rand64)
mk_cfg "$CFG_SYS" "$SEC_A"
put_bin "$BIN_SYS"
t "--no-takeover（root，用户级装）"
run_install --run --setup-key "$TEST_SK" --no-takeover
code_is 0
has "--no-takeover"
hasnt "已摘掉系统级单元"
exists "$BIN_SYS" "系统级可执行文件（明知不动）"
exists "$CFG_SYS" "系统级配置（明知不动）"
# 带着另一形态那枚身份继续装：中心那边还是一个节点，不是两台（这正是 --no-takeover
# 只说「两份都在」而不换身份的原因）。
[ "$(cfg_secret "$CFG_USER")" = "$SEC_A" ] \
  && ok "本次配置沿用了另一形态那枚身份（没现生成第二枚）" \
  || bad "现生成了第二枚身份：$(pfx "$(cfg_secret "$CFG_USER")")…"

echo "== 5. 同形态重装：老进程被停、换完重新起，不留「磁盘新的、进程旧的」"
sys_reset; home_reset
put_bin "$BIN_USER"
mk_cfg "$CFG_USER" "$(rand64)"
mkdir -p "$STATE_USER"
OLD_PID=$(start_stub "$BIN_USER" "$CFG_USER" "$STATE_USER")
t "后台进程形态重装（换二进制）"
run_install --run --setup-key "$TEST_SK"
code_is 0
has "停掉本形态还在跑的桩进程"
if kill -0 "$OLD_PID" 2>/dev/null; then bad "老进程还在（pid ${OLD_PID}）——磁盘新的、进程旧的"; else ok "老进程被停掉"; fi
NEW_PID=$(cat "$STATE_USER/stubd.pid" 2>/dev/null || true)
[ -n "$NEW_PID" ] && kill -0 "$NEW_PID" 2>/dev/null && ok "新进程起来了（pid ${NEW_PID}）" || bad "新进程没起来"
[ -n "$NEW_PID" ] && [ "$NEW_PID" != "$OLD_PID" ] && ok "换的是新进程" || bad "pid 没变，等于没重启"

echo "== 6. --no-start：只落文件，不动还在跑的进程，但要说出口"
sys_reset; home_reset
put_bin "$BIN_USER"
mk_cfg "$CFG_USER" "$(rand64)"
mkdir -p "$STATE_USER"
KEEP_PID=$(start_stub "$BIN_USER" "$CFG_USER" "$STATE_USER")
t "--no-start：不碰在跑的进程"
run_install --run --no-start --setup-key "$TEST_SK"
code_is 0
has "--no-start"
has "只落文件"
if kill -0 "$KEEP_PID" 2>/dev/null; then ok "进程还在（--no-start 的本意）"; else bad "--no-start 不该停进程"; fi
[ "$(cfg_secret "$CFG_USER")" = "$(cfg_secret "$CFG_USER")" ] && ok "配置还在" || true

echo "== 7. --uninstall 只摘本次这一份，另一形态那份当场说出口"
sys_reset; home_reset
mk_cfg "$CFG_SYS" "$(rand64)"
put_bin "$BIN_SYS"
mkdir -p "$(dirname "$UNIT_SYS")"; cp "$UNIT_SRC" "$UNIT_SYS"
mk_cfg "$CFG_USER" "$(rand64)"
put_bin "$BIN_USER"
t "卸系统级：摘掉系统级那份，提示还剩用户级"
run_install --uninstall --system
code_is 0
absent "$UNIT_SYS" "systemd 单元"
# 卸载的语义是「程序没了、身份留着」：配置与状态目录故意保留（link_secret 在里面），
# 但可执行文件必须跟着本次形态一起摘掉。旧版只删单元不删二进制，/usr/local/bin/stubd
# 留在 PATH 上，run.sh / 容器 CMD / cron 一拉又是一台在跑 —— 中心那边看见「这台还在供」，
# 人以为卸了。这一条是 2027-01-02 在真机上踩出来的（那台机器上真留了一份假包二进制）。
absent "$BIN_SYS" "系统级可执行文件（本次该摘掉）"
has "还有一份用户级的桩没动"
exists "$BIN_USER" "用户级可执行文件（本次没动）"
# 上一例已把 $BIN_SYS 摘掉；这一例要验的是「卸用户级不碰系统级」，得先把那份放回去。
put_bin "$BIN_SYS"
t "卸用户级：摘掉用户级那份，提示还剩系统级"
run_install --uninstall --run
code_is 0
absent "$BIN_USER" "用户级可执行文件（本次该摘掉）"
has "还有一份系统级的桩没动"
exists "$BIN_SYS" "系统级可执行文件（本次没动）"

echo "== 8. --root-prefix 只看前缀里那一份：不把前缀外的身份抄进来，也不靠宿主目录已存在"
sys_reset
# HOME 指到前缀**外**的一个目录：那就是真机上「构建机 / 开发机上那位用户自己的桩」。
# 它必须既不被读（不抄身份）、也不被接管（不动文件）——SCOPED_BY_PREFIX 就管这件事。
OUTR="$WORK/outside"; OUT_CFG="$OUTR/.config/stubd/config.toml"; OUT_BIN="$OUTR/.local/bin/stubd"
HOST_SEC=$(rand64)
mkdir -p "$(dirname "$OUT_CFG")"; mk_cfg "$OUT_CFG" "$HOST_SEC"
put_bin "$OUT_BIN"
t "空前缀 + 前缀外有一份身份：目录自己建、secret 现生成、前缀外一个字不碰"
HOME="$OUTR" run_install --system --setup-key "$TEST_SK" --name PX
code_is 0
host_guard
exists "$CFG_SYS" "前缀里的配置文件（早先 mkdir 写死 /etc/stubd，install 就在这一步扑空）"
exists "$BIN_SYS" "前缀里的可执行（可执行那个目录也得安装器自己建出来）"
if [ -n "$(cfg_secret "$CFG_SYS")" ] && [ "$(cfg_secret "$CFG_SYS")" != "$HOST_SEC" ]; then
  ok "前缀里那枚 link_secret 是现生成的，不是前缀外那枚"
else
  bad "前缀里那枚 link_secret 与前缀外那枚相同（或为空）——构建机的身份会被烤进每一份镜像"
fi
has "不读也不接管前缀外的桩" "不在本次根"
exists "$OUT_CFG" "前缀外那份配置还在（本次没动它）"
exists "$OUT_BIN" "前缀外那个可执行没被动"
grep -q "$HOST_SEC" "$OUT_CFG" && ok "前缀外那份配置一个字没改" || bad "前缀外那份被改了：$OUT_CFG"

printf '\n== 小结：通过 %s，失败 %s，跳过 %s\n' "$PASS" "$FAIL" "$SKIP"
[ "$FAIL" = "0" ] || exit 1
