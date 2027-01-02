#!/bin/sh
# 原地升级的**真二进制**验证（Linux）：换掉正在运行的可执行文件，靠的是「不能写、但能改名」
# 这条内核语义 —— 只有真 ELF 能测，用 #!/bin/sh 假桩测不到（脚本换掉不影响运行中的进程）。
#
#   ./packaging/tests/in-place-live.sh        # 没有 cc 就明确 skip（退出 0，不算失败）
#
# 场景与 install-identity.sh / in-place.sh 一致，但桩是真的 ELF：
#   桩装在猜不到的路径（不是 /usr/local/bin 也不是 ~/.local/bin），后台进程形态，没有 pid 文件
#   （外部看门狗 / run.sh / nohup 拉起的就是这种）。
# 要证的是：
#   1. 换完之后**同一条路径**上是新二进制，旧那份留成 `.old`；
#   2. 改名不打断正在跑的那台（它的 /proc/<pid>/exe 跟着走到 `.old`，进程还活着）；
#   3. 第二步重启拉起的进程，可执行文件就是**原来那条路径**（看门狗式启动方式第二天照样有效）；
#   4. 全程没在标准落点偷偷多装一份（多装一份 = 同一台机器两个 link_secret 抢隧道）。
set -u

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"     # stub-rs/
SRC_INSTALL="${STUB_INSTALL_SRC:-$ROOT/packaging/linux/install.sh}"
FIXTURE="$ROOT/packaging/tests/fixtures/fake-stubd.c"

if ! command -v cc >/dev/null 2>&1; then
  printf 'skip：这台没有 cc，原地升级的真二进制验证跑不了（in-place.sh 那条脚本级用例仍然跑）\n'
  exit 0
fi
[ -f "$SRC_INSTALL" ] || { echo "找不到 $SRC_INSTALL"; exit 2; }
[ -f "$FIXTURE" ]     || { echo "找不到 $FIXTURE"; exit 2; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/stubd-inplace-live.XXXXXX")"
HOME="$WORK/home"; export HOME; mkdir -p "$HOME"

APP="$WORK/opt/where-ever"          # 故意既不是系统级也不是用户级的标准落点
BIN="$APP/stubd"
CFG="$APP/config.toml"
STATE="$WORK/state"
PKG="$WORK/pkg"

# 只杀**这台测试自己**起的那几条：按可执行文件路径认，不按进程名（同名进程可能是别人的桩）。
pids_here() {
  for _d in /proc/[0-9]*; do
    _e=$(LC_ALL=C readlink "$_d/exe" 2>/dev/null || true)
    case "$_e" in
      "$BIN"|"$BIN.old"|"$APP"/*|"$PKG"/bin/*) printf '%s\n' "${_d#/proc/}" ;;
    esac
  done
  return 0
}
cleanup_end() {
  for p in $(pids_here); do kill -9 "$p" 2>/dev/null || true; done
  rm -rf "$WORK"
}
trap cleanup_end EXIT HUP INT TERM

PASS=0; FAIL=0; CASE=""
t()     { CASE="$1"; }
ok()    { PASS=$((PASS+1)); printf '  ok   %s\n' "$1"; }
bad()   { FAIL=$((FAIL+1)); printf '  FAIL %s\n' "$1"; printf '       用例: %s\n' "$CASE" >&2; }
has()   { case "$OUT" in *"$1"*) ok "含「$1」" ;; *) bad "应含「$1」" ;; esac; }
hasnt() { case "$OUT" in *"$1"*) bad "不该含「$1」" ;; *) ok "不含「$1」" ;; esac; }
code_is() { [ "$CODE" = "$1" ] && ok "退出码 $CODE" || bad "退出码应为 $1，实际 $CODE"; }
exists() { [ -e "$1" ] && ok "存在 $2" || bad "应存在 $2（$1）"; }
absent() { [ ! -e "$1" ] && ok "不存在 $2" || bad "不该存在 $2（$1）"; }
ver_of() {  # ver_of <可执行文件> → 它自报的版本号（读不到打空）
  [ -x "$1" ] || { printf ''; return; }
  "$1" --config "$CFG" --print-paths 2>/dev/null | LC_ALL=C sed -n '1p' | awk '{print $2}'
}
exe_of() { LC_ALL=C readlink "/proc/$1/exe" 2>/dev/null || printf ''; }

build() {  # build <版本> <输出>
  cc -DFAKE_VER="\"$1\"" -o "$2" "$FIXTURE" || { echo "编译假桩失败：$2"; exit 2; }
}

mkdir -p "$APP" "$STATE" "$PKG/bin" "$HOME"
build 0.0.1 "$BIN"
build 9.9.9 "$PKG/bin/stubd"
cp "$SRC_INSTALL" "$PKG/install.sh"
cat > "$CFG" <<TOML
center_url = "wss://center.invalid/satnet/tunnel"
link_secret = "0123456789abcdef0123456789abcdef"
state_dir = "$STATE"
TOML

printf '\n== 真二进制原地升级：%s ==\n' "$BIN"

# 起「这台已有的桩」：后台、没有 pid 文件（看门狗拉起的就是这样）
setsid nohup "$BIN" --config "$CFG" >/dev/null 2>&1 &
PID0=""; _i=0
while [ "$_i" -lt 6 ]; do
  _i=$((_i + 1)); sleep 1
  PID0=$(pids_here | LC_ALL=C sed -n '1p')
  [ -n "$PID0" ] && break
done
t "场景本身"
[ -n "$PID0" ] && ok "桩在跑（pid ${PID0}）" || bad "假桩没起来，后面无意义"
if [ -n "$PID0" ]; then
  [ "$(exe_of "$PID0")" = "$BIN" ] && ok "它的可执行文件就是这条路径" || bad "exe 不是 ${BIN}（$(exe_of "$PID0")）"
fi

IPARGS="--in-place --bin-path $BIN --config-path $CFG"

t "第一步：--update --no-start --in-place（只换文件，不动进程）"
OUT=$(sh "$PKG/install.sh" --update --no-start $IPARGS 2>&1); CODE=$?
printf '%s\n' "$OUT" | sed 's/^/     | /'
code_is 0
has "原地换好"
[ "$(ver_of "$BIN")" = "9.9.9" ] && ok "原位那条已是新版" || bad "原位那条版本是 $(ver_of "$BIN")，应为 9.9.9"
exists "$BIN.old" "旧那份留成 rollback"
[ "$(ver_of "$BIN.old")" = "0.0.1" ] && ok ".old 里是旧版" || bad ".old 版本是 $(ver_of "$BIN.old")，应为 0.0.1"

t "改名没打断正在跑的那台（旧进程跟着 inode 走到 .old）"
if [ -n "$PID0" ] && kill -0 "$PID0" 2>/dev/null; then
  ok "旧进程还活着（pid ${PID0}）"
  case "$(exe_of "$PID0")" in
    *"$BIN.old"*) ok "它的 exe 变成 $BIN.old（rename 跟着走，不是「已删除」）" ;;
    *) bad "旧进程 exe = $(exe_of "$PID0")，应跟着改名到 .old" ;;
  esac
else
  bad "第一步不该动进程，但 pid $PID0 没了"
fi

t "第二步：--update --run --in-place（后台进程形态重启这一条）"
OUT=$(sh "$PKG/install.sh" --update --run $IPARGS 2>&1); CODE=$?
printf '%s\n' "$OUT" | sed 's/^/     | /'
code_is 0
has "已按原路径后台拉起"
has "$BIN --config $CFG"
if [ -n "$PID0" ]; then
  kill -0 "$PID0" 2>/dev/null && bad "旧进程（${PID0}）还在 —— 会出现两个同 link_secret 的隧道" || ok "旧进程已停"
fi
PID1=""; _i=0
while [ "$_i" -lt 6 ]; do
  _i=$((_i + 1)); sleep 1
  PID1=$(pids_here | LC_ALL=C sed -n '1p')
  [ -n "$PID1" ] && break
done
t "重启后跑的是**原来那条路径**上的新二进制"
if [ -n "$PID1" ]; then
  ok "有桩在跑（pid ${PID1}）"
  [ "$(exe_of "$PID1")" = "$BIN" ] \
    && ok "exe = ${BIN}（不是 .old、不是「已删除」、不是标准落点）" \
    || bad "exe = $(exe_of "$PID1")，应为 $BIN"
else
  bad "没按原路径把桩拉起来"
fi
N=$(pids_here | grep -c . || true)
[ "$N" = "1" ] && ok "恰好一个桩进程" || bad "应有 1 个桩进程，实际 $N"
[ "$(ver_of "$BIN")" = "9.9.9" ] && ok "原位那份是新二进制" || bad "原位那份不是新二进制"

t "没在标准落点多装一份"
absent "$HOME/.local/bin/stubd" "用户级标准落点"
absent "/usr/local/bin/stubd" "系统级标准落点"
t "身份与配置原样"
grep -q 'link_secret = "0123456789abcdef0123456789abcdef"' "$CFG" && ok "link_secret 未改" || bad "配置被动过"

printf '\n小结：%d 条通过，%d 条失败\n' "$PASS" "$FAIL"
[ "$FAIL" = "0" ] || exit 1
