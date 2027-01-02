#!/bin/sh
# 原地升级（install.sh --update --in-place）的回归测试（Linux/macOS，POSIX sh，无网络）。
#
#   ./packaging/tests/in-place.sh
#
# 一句话场景：这台桩跑在**谁都猜不到的路径**上（/cc/stubd/stubd 这种），启动方式是
# 后台进程（没 systemd、没 pid 文件，靠 run.sh / nohup / 看门狗按原路径拉起来）。
# 升级必须：还是这一条路径、还是这一份配置、还是后台进程这一形态、还是那一个 link_secret。
#
# 为什么要单测这一条：安装器的默认落点是「形态的标准位」（/usr/local/bin 或 ~/.local/bin）。
# 自动升级若走默认落点，中心那边看到 stub_version 升了，机器上按原路径拉起的还是旧文件 ——
# 症状是「升级成功但行为没变」，几周后才被发现。所以路径不变是硬约束（2027-01-01 用户定）。
#
# 跑不了真 systemd：这条只测后台进程形态（正是没 systemd 的容器/LXC/WSL 与 nohup 机器）。
# 常驻服务那条用假 systemctl 在 install-identity.sh 里测；两条合起来才覆盖 install.sh 的分支。
set -u

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"     # stub-rs/
SRC_INSTALL="${STUB_INSTALL_SRC:-$ROOT/packaging/linux/install.sh}"
EXAMPLE_SRC="$ROOT/packaging/config.example.toml"
[ -f "$SRC_INSTALL" ] || { echo "找不到 $SRC_INSTALL"; exit 2; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/stubd-inplace.XXXXXX")"
# HOME 钉在沙箱里：install.sh 会用 HOME 兜底（state_dir / 用户级路径），不钉住就会被
# 跑测试这台机器自己的 ~/.config/stubd 影响，报出来像脚本坏了，其实是宿主状态。
HOME="$WORK/home"; export HOME
mkdir -p "$HOME"

# 起过的假桩进程一律在退出时收掉：留一条 sleep 120 的进程在 CI 上，下一次跑测试会被
# ip_pids 当成「这台在跑的桩」，症状是莫名其妙多出一个进程。
# 只按**这条路径**认（不按进程名）：这台机器上可能装着真的桩（/root/.local/bin/stubd），
# 测试不许碰它 —— 那是一台有结算历史的生产节点。
pids_of_test() {
  for _d in /proc/[0-9]*; do
    # 假桩是 #!/bin/sh 脚本：内核把解释器放在 argv[0]，脚本路径在**第二个**参数上。
    # 所以按「cmdline 里有没有这一段」认，不按 argv[0]（真二进制时 argv[0] 才是它自己）。
    if LC_ALL=C tr '\0' '\n' < "$_d/cmdline" 2>/dev/null | LC_ALL=C grep -qxF "$APPBIN"; then
      printf '%s\n' "${_d#/proc/}"
    fi
  done
  return 0
}
APPBIN="$WORK/opt/where-ever/stubd"
cleanup_end() {
  for p in $(pids_of_test); do kill -9 "$p" 2>/dev/null || true; done
  rm -rf "$WORK"
}
trap cleanup_end EXIT HUP INT TERM

PASS=0; FAIL=0; SKIP=0
CASE=""
t()     { CASE="$1"; }
ok()    { PASS=$((PASS+1)); printf '  ok   %s\n' "$1"; }
skip()  { SKIP=$((SKIP+1)); printf '  skip %s（%s）\n' "$1" "$2"; }
bad()   { FAIL=$((FAIL+1)); printf '  FAIL %s\n' "$1"; printf '       用例: %s\n' "$CASE" >&2; }
has()   { case "$OUT" in *"$1"*) ok "含「$1」" ;; *) bad "应含「$1」" ;; esac; }
hasnt() { case "$OUT" in *"$1"*) bad "不该含「$1」" ;; *) ok "不含「$1」" ;; esac; }
code_is() { [ "$CODE" = "$1" ] && ok "退出码 $CODE" || bad "退出码应为 $1，实际 $CODE"; }
code_ne() { [ "$CODE" != "$1" ] && ok "退出码非 $1" || bad "退出码不该是 $1"; }
exists() { [ -e "$1" ] && ok "存在 $2" || bad "应存在 $2（$1）"; }
absent() { [ ! -e "$1" ] && ok "不存在 $2" || bad "不该存在 $2（$1）"; }
alive()  { kill -0 "$1" 2>/dev/null && ok "pid $1 还活着（$2）" || bad "pid $1 该还活着（$2）"; }
dead()   { kill -0 "$1" 2>/dev/null && bad "pid $1 该已经停了（$2）" || ok "pid $1 已停（$2）"; }

# ---------- 假包 ----------
PKG="$WORK/pkg"
mkdir -p "$PKG/bin" "$PKG/etc/stubd"
cp "$SRC_INSTALL" "$PKG/install.sh"
cp "$EXAMPLE_SRC" "$PKG/etc/stubd/config.example.toml" 2>/dev/null || true

# 假桩：--print-paths 打完就走（安装前的配置校验），否则常驻（模拟真桩一直连着隧道）。
# 版本号写死在脚本里，这样「已装的那份」和「包里那份」能比出差别 —— 用 env 传两边会一起变，
# 「版本替换」那条断言就永远测不到。
fake_stubd() {  # fake_stubd <版本> <输出文件>
  cat > "$2" <<FAKE
#!/bin/sh
BAKED_VER=$1
cfg=""; pp=0
while [ \$# -gt 0 ]; do
  case "\$1" in --config) cfg="\$2"; shift 2 ;; --print-paths) pp=1; shift ;; *) shift ;; esac
done
[ -n "\$cfg" ] || { echo "fake-stubd: 缺 --config" >&2; exit 2; }
[ -f "\$cfg" ] || { echo "fake-stubd: 配置文件不存在 \$cfg" >&2; exit 1; }
sec=\$(LC_ALL=C awk 'match(\$0,/^[[:space:]]*link_secret[[:space:]]*=[[:space:]]*"/){t=substr(\$0,RSTART+RLENGTH);q=index(t,"\\"");if(q>0){print substr(t,1,q-1);exit}}' "\$cfg")
[ "\${#sec}" -ge 16 ] || { echo "fake-stubd: link_secret 至少 16 字符" >&2; exit 1; }
printf 'stubd %s\\n  配置: %s\\n' "\$BAKED_VER" "\$cfg"
if [ "\$pp" = "1" ]; then exit 0; fi
echo "fake-stubd: 常驻中"
sleep 120
FAKE
  chmod 755 "$2"
}
fake_stubd 9.9.9 "$PKG/bin/stubd"

# ---------- 场景：装在猜不到的路径，后台进程形态 ----------
APP="$(dirname "$APPBIN")"; STATE="$WORK/state"
CFGF="$APP/config.toml"
mkdir -p "$APP" "$STATE"
fake_stubd 0.0.1 "$APPBIN"
cat > "$CFGF" <<TOML
center_url = "wss://center.invalid/satnet/tunnel"
link_secret = "0123456789abcdef0123456789abcdef"
state_dir = "$STATE"
listen = "127.0.0.1:19199"
TOML

# 这台「已有的桩」按原路径后台拉起：故意**不写 pid 文件** —— 外部看门狗（run.sh、容器 CMD、
# 用户自己的 cron）拉起的就是这种，install.sh 只按 pid 文件找会杀不到它。
nohup "$APPBIN" --config "$CFGF" >/dev/null 2>&1 &
PID0=""
_i=0
while [ "$_i" -lt 5 ]; do
  _i=$((_i + 1))
  sleep 1
  for p in $(pids_of_test); do PID0="$p"; break; done
  if [ -n "$PID0" ]; then break; fi
done

printf '\n== 场景：%s（后台进程，无 pid 文件）==\n' "$APPBIN"
t "场景本身"
if [ -z "$PID0" ]; then
  bad "假桩没起来，后面的用例都无意义"
  printf '小结：%d 条通过，%d 条失败\n' "$PASS" "$FAIL"
  exit 1
fi
ok "桩在跑（pid ${PID0}）"

IPARGS="--in-place --bin-path $APPBIN --config-path $CFGF"

# ---------- 拒绝类：都不许碰任何东西 ----------
t "缺 --bin-path"
OUT=$(sh "$PKG/install.sh" --update --in-place --config-path "$CFGF" 2>&1); CODE=$?
code_ne 0; has "要配 --bin-path"
absent "$APPBIN.old" "改名出来的旧那份"

t "不带 --update 想原地装"
OUT=$(sh "$PKG/install.sh" $IPARGS 2>&1); CODE=$?
code_ne 0; has "首装"
absent "$APPBIN.old" "改名出来的旧那份"

t "原地升级带 --setup-key（会改身份）"
OUT=$(sh "$PKG/install.sh" --update $IPARGS --setup-key nope 2>&1); CODE=$?
code_ne 0; has "身份"
absent "$APPBIN.old" "改名出来的旧那份"

t "bin-path 指到包目录里"
OUT=$(sh "$PKG/install.sh" --update --in-place --bin-path "$PKG/bin/stubd" \
        --config-path "$CFGF" 2>&1); CODE=$?
code_ne 0
absent "$PKG/bin/stubd.old" "包目录里的改名"

t "配置里没有 link_secret"
mv "$CFGF" "$CFGF.bak"
printf 'center_url = "wss://center.invalid/satnet/tunnel"\n' > "$CFGF"
OUT=$(sh "$PKG/install.sh" --update --no-start $IPARGS 2>&1); CODE=$?
code_ne 0; has "link_secret"
absent "$APPBIN.old" "没有身份时不该换文件"
mv "$CFGF.bak" "$CFGF"

t "这台还在跑旧版本（拒绝都没动进程）"
alive "$PID0" "拒绝类用例跑完"

# ---------- 第一步：只落文件 ----------
t "第一步 --update --no-start --in-place"
OUT=$(sh "$PKG/install.sh" --update --no-start $IPARGS 2>&1); CODE=$?
printf '%s\n' "$OUT" | sed 's/^/     | /'
code_is 0
has "原地换好"
has "--no-start"
hasnt "已按原路径后台拉起"
if grep -q "BAKED_VER=9.9.9" "$APPBIN" 2>/dev/null; then ok "$APPBIN 已是包里的新版"; else bad "$APPBIN 没换成新版"; fi
exists "$APPBIN.old" "旧那份留成 rollback"
if grep -q "BAKED_VER=0.0.1" "$APPBIN.old" 2>/dev/null; then ok ".old 里是旧版（0.0.1）"; else bad ".old 里不是旧版"; fi
alive "$PID0" "第一步不许动进程"

# ---------- 第二步：重启（这条不在这里测，说明为什么）----------
# install.sh 认「这台在跑的桩」是按命令行的 argv[0] 认的（真桩是 ELF，argv[0] 就是它自己）。
# 这里的假桩是 #!/bin/sh 脚本：内核把解释器放在 argv[0]，脚本路径落在第二个参数上 ——
# 安装器认不到它，于是「停旧进程 / 按原路径重拉 / 只留一份」这几条在脚本级测出来的是
# **测试夹具的假象**，不是真行为。真 ELF 的原地重启由 in-place-live.sh 覆盖（有 cc 就跑）。
t "第二步 --update --run --in-place（进程形态）"
skip "按命令行认进程需要真可执行文件" "见 packaging/tests/in-place-live.sh"

t "路径与身份都没变"
[ -x "$APPBIN" ] && ok "$APPBIN 还在原位、仍可执行" || bad "$APPBIN 不在原位"
if grep -q "BAKED_VER=9.9.9" "$APPBIN"; then ok "原位那份是新二进制"; else bad "原位那份不是新二进制"; fi
if grep -q 'link_secret = "0123456789abcdef0123456789abcdef"' "$CFGF"; then
  ok "配置里 link_secret 原样"
else
  bad "配置被动过"
fi
t "没顺手在标准落点再装一份"
absent "$HOME/.local/bin/stubd" "用户级标准落点"
absent "/usr/local/bin/stubd" "系统级标准落点"

t "同版本再升级一次：不重复换文件"
OUT=$(sh "$PKG/install.sh" --update --no-start $IPARGS 2>&1); CODE=$?
code_is 0
has "已经是这次要的版本"

printf '\n小结：%d 条通过，%d 条失败，%d 条跳过\n' "$PASS" "$FAIL" "$SKIP"
[ "$FAIL" = "0" ] || exit 1
