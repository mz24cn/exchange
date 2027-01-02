#!/usr/bin/env bash
# 首页那三块安装命令的回归测试（Linux 上跑）。
#
#   ./packaging/tests/home-install-flow.sh
#
# 两条线：
#   1) 逐字跑：命令从 new-api 的 stub.tsx 源码里取（home_install_commands.js），不在测试里重抄。
#      造假包：真 install.sh + 假 stubd，按 build.sh 的布局打成 tar.gz，再套上自解压外壳
#      （dist/stubd-V-linux-x86_64-install.sh），然后把页面上的 curl / bash 原样喂给 bash 执行，
#      看 /etc/stubd/config.toml 里到底剩下什么。这一组像真安装一样写 /etc 与 /usr/local/bin，
#      退出时按「跑之前存不存在」恢复原状。
#   2) 只静态核对：macOS 与 Windows 那两块在这台 Linux 上跑不了（没有 launchd、没有 pwsh），
#      只核对页面里写的参数名和 install.sh / install-service.ps1 真认的参数名一不一致。
#
# 为什么值得单测：首页是给人复制的那一份，安装器是真正执行的那一份。两边一旦说不一样的话，
# 症状是「照首页装的装不起来」或者「密钥写到了没人读的地方」——都发生在别人机器上，我们这边看不境不见。
# 上一版首页把身份判断段（awk + PowerShell）搬回安装器时，本仓库的旧测试因为锚点
# const shIdentityLines 消失而当场报错，就是这种漂移被抓住了；这个文件是它的新版本。
set -u

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)                      # stub-rs/
SRC_INSTALL=$ROOT/packaging/linux/install.sh
UNIT_SRC=$ROOT/packaging/systemd/satnet-stubd.service
EXAMPLE_SRC=$ROOT/packaging/config.example.toml
JS=$HERE/home_install_commands.js
STUB_TSX=$ROOT/../new-api/web/src/features/home/components/sections/stub.tsx
PS1_SRC=$ROOT/packaging/windows/install-service.ps1
for f in "$SRC_INSTALL" "$UNIT_SRC" "$EXAMPLE_SRC" "$JS" "$STUB_TSX" "$PS1_SRC"; do
  [ -f "$f" ] || { echo "找不到 $f" >&2; exit 2; }
done

VERSION="9.9.9-hometest"
SETUP_KEY='sk-HOMETEST-SETUP-KEY-0123456789'
ENGINE_KEY='sk-HOMETEST-0123456789'
TMP=$(mktemp -d "${TMPDIR:-/tmp}/stubd-home-flow.XXXXXX")
DIST=$TMP/dist
WORK=$TMP/work
BIN=$TMP/fakebin
CFG=/etc/stubd/config.toml

# HOME 钉在沙箱里。这套是「主机现场」测试，/etc 那份是故意真装真删的；但用户级那份
# （~/.config/stubd、~/.local/bin/stubd）不是 —— 0.1.21 起不带形态参数会自己选，
# 用户级路径就会被走到。实测教训：跑完这套之后，开发机自己的
# ~/.config/stubd/config.toml 尾巴上多了两行 sk-HOMETEST-*，可执行文件被换成假桩，
# 而进程还在跑旧的那个 —— 看起来像「中心不收我的节点」，其实是测试吃了宿主。
REAL_HOME=$HOME
HOME="$TMP/home"; mkdir -p "$HOME"; export HOME

PASS=0
FAIL=0
SKIP=0
ok()   { PASS=$((PASS + 1)); }
no()   { FAIL=$((FAIL + 1)); echo "  [FAIL] $1" >&2; }
sk()   { SKIP=$((SKIP + 1)); echo "  [skip] $1" >&2; }
ck1()  { local d=$1; shift; if "$@" >/dev/null 2>&1; then ok; else no "$d"; fi; }
# 两种写法都在用：grepF 文件 模式 / notgrepF -- 模式 文件。老写法下 $1 是 "--"，
# 于是真的去 grep 一个叫 "--" 的文件 —— 每次必然"没找到"，断言恒真（秘密有没有回显根本没看）。
# 现在认下这个形态，并且在文件不存在时判失败：文件都没有，不能算"没回显"。
_grepf() {
  if [ "$1" = "--" ]; then grep -qF -- "$2" "$3"; else grep -qF -- "$2" "$1"; fi
}
grepF() { _grepf "$@"; }
notgrepF() {
  local _f
  if [ "$1" = "--" ]; then _f="$3"; else _f="$1"; fi
  [ -f "$_f" ] || return 1
  if _grepf "$@"; then return 1; else return 0; fi
}

# ---------- 主机现场：跑之前存不存在，退出时按原样收回 ----------
PRE_ETC=0; [ -e /etc/stubd ] && PRE_ETC=1
PRE_BIN=0; [ -e /usr/local/bin/stubd ] && PRE_BIN=1
PRE_UNIT=0; [ -e /etc/systemd/system/satnet-stubd.service ] && PRE_UNIT=1
PRE_USER=0; id stubd >/dev/null 2>&1 && PRE_USER=1
PRE_RC=0; [ -e "$REAL_HOME/.config/stubd" ] && PRE_RC=1
PRE_RBIN=0; [ -e "$REAL_HOME/.local/bin/stubd" ] && PRE_RBIN=1
SYSTEMD_PREEXISTED=1
[ -d /run/systemd/system ] || { SYSTEMD_PREEXISTED=0; mkdir -p /run/systemd/system; }
cleanup() {
  rm -rf "$TMP"
  [ "$PRE_ETC" = 0 ] && rm -rf /etc/stubd /var/lib/stubd
  [ "$PRE_BIN" = 0 ] && rm -f /usr/local/bin/stubd
  [ "$PRE_UNIT" = 0 ] && rm -f /etc/systemd/system/satnet-stubd.service
  rm -rf /etc/systemd/system/satnet-stubd.service.d
  [ "$PRE_USER" = 0 ] && id stubd >/dev/null 2>&1 && userdel stubd 2>/dev/null
  [ "$SYSTEMD_PREEXISTED" = 0 ] && rmdir /run/systemd/system /run/systemd 2>/dev/null
  # 兜底：万一哪天有用例把 HOME 又放回去，这里至少把宿主还原，并大声报出来。
  if [ "$PRE_RC" = 0 ] && [ -e "$REAL_HOME/.config/stubd" ]; then
    echo "  [污染] 测试写到了宿主 $REAL_HOME/.config/stubd —— HOME 没钉住，已删掉" >&2
    rm -rf "$REAL_HOME/.config/stubd"
  fi
  if [ "$PRE_RBIN" = 0 ] && [ -e "$REAL_HOME/.local/bin/stubd" ]; then
    echo "  [污染] 测试写到了宿主 $REAL_HOME/.local/bin/stubd —— 已删掉" >&2
    rm -f "$REAL_HOME/.local/bin/stubd"
  fi
  return 0
}
trap cleanup EXIT HUP INT TERM

# ---------- 取首页命令（取不到就非 0 退出，绝不退回去测抄件）----------
DUMP_LINUX=$TMP/dump.linux.sh
DUMP_MACOS=$TMP/dump.macos.sh
DUMP_WINDOWS=$TMP/dump.ps1
node "$JS" --dump "$DUMP_LINUX" --platform linux --version "$VERSION" || { echo "首页 linux 块取不出来" >&2; exit 1; }
node "$JS" --dump "$DUMP_MACOS" --platform macos --version "$VERSION" || { echo "首页 macos 块取不出来" >&2; exit 1; }
node "$JS" --dump "$DUMP_WINDOWS" --platform windows --version "$VERSION" || { echo "首页 windows 块取不出来" >&2; exit 1; }
RUN_BASE=$TMP/run.sh
RUN_ENGINE=$TMP/run.engine.sh
node "$JS" --run "$RUN_BASE"   --platform linux --version "$VERSION" --base "file://$DIST" --setup-key "$SETUP_KEY" || exit 1
node "$JS" --run "$RUN_ENGINE" --platform linux --version "$VERSION" --base "file://$DIST" --setup-key "$SETUP_KEY" --engine --key "$ENGINE_KEY" || exit 1
ck1 '页面命令语法过得去' bash -n "$RUN_BASE"
ck1 '页面命令（带引擎参数那版）语法过得去' bash -n "$RUN_ENGINE"

# ---------- 假包：布局照 build.sh 的 stage 树 ----------
mkdir -p "$DIST" "$BIN" "$WORK"
STAGE=$TMP/stage
ROOTDIR="stubd-$VERSION-linux-x86_64"
mkdir -p "$STAGE/$ROOTDIR/bin" "$STAGE/$ROOTDIR/etc/stubd" "$STAGE/$ROOTDIR/share/satnet"
cp "$SRC_INSTALL" "$STAGE/$ROOTDIR/install.sh"; chmod 755 "$STAGE/$ROOTDIR/install.sh"
cp "$UNIT_SRC"    "$STAGE/$ROOTDIR/share/satnet/satnet-stubd.service"; chmod 644 "$STAGE/$ROOTDIR/share/satnet/satnet-stubd.service"
cp "$EXAMPLE_SRC" "$STAGE/$ROOTDIR/etc/stubd/config.example.toml"; chmod 644 "$STAGE/$ROOTDIR/etc/stubd/config.example.toml"
# 假 stubd：只验「配置读不读得通」，口径跟真 stubd 一样（link_secret ≥16、；
# center_url 只在写了的时候验）。
# account 已不参与身份（归属由 setup-key 在中心侧定），这里绝不能再要求它非空。真二进制能不能连上中心由 packaging/verify.sh 与 harness 覆盖。
cat >"$STAGE/$ROOTDIR/bin/stubd" <<'FAKESTUBD'
#!/usr/bin/env bash
CFG=""
while [ $# -gt 0 ]; do
  case "$1" in
    --config) CFG="$2"; shift 2 ;;
    *) shift ;;
  esac
done
[ -f "$CFG" ] || { echo "fake-stubd: 缺配置文件" >&2; exit 2; }
get() {
  LC_ALL=C awk -v k="$1" '
    { l=$0; sub(/^[ \t\r]+/,"",l); sub(/[ \t\r]+$/,"",l) }
    l ~ /^#/ { next }
    l !~ "^" k "[ \t]*=" { next }
    { v=substr(l,index(l,"=")+1); sub(/^[ \t\r]+/,"",v)
      q=substr(v,1,1); sq=sprintf("%c",39)
      if(q=="\""||q==sq){ p=index(substr(v,2),q); if(p>0) print substr(v,2,p-1) }
      else print v
      exit }' "$CFG" 2>/dev/null
}
sec=$(get link_secret); acc=$(get account); cen=$(get center_url)
[ "${#sec}" -ge 16 ] || { echo "fake-stubd: link_secret 不对（少于 16 或没写）" >&2; exit 3; }
if [ -n "$cen" ]; then
  case "$cen" in ws://*|wss://*) : ;; *) echo "fake-stubd: center_url 不像 ws(s):// （${cen}）" >&2; exit 5 ;; esac
fi
printf 'stubd test\n  配置: %s\n  account: %s\n' "$CFG" "${acc:-（未设，身份只认 link_secret）}"
FAKESTUBD
chmod 755 "$STAGE/$ROOTDIR/bin/stubd"
( cd "$STAGE" && tar czf "$DIST/$ROOTDIR.tar.gz" "$ROOTDIR" )
# 再套上自解压外壳。页面上那一条命令跑的是外壳，不套壳测的就只是「解出来的 install.sh 能用」，
# 而用户实际碰到的是外壳（验载荷 → 解包 → 把参数原样转交）：外壳把参数名写错照样装不上。
bash "$ROOT/packaging/selfextract/make-selfextract.sh" \
  --payload "$DIST/$ROOTDIR.tar.gz" --out "$DIST/$ROOTDIR-install.sh" \
  --version "$VERSION" --target "linux-x86_64" --root "$ROOTDIR" >/dev/null \
  || { echo "造不出自解压包" >&2; exit 1; }
[ -s "$DIST/$ROOTDIR-install.sh" ] || { echo "自解压包没生成" >&2; exit 1; }
cat >"$BIN/sudo" <<'SUDO'
#!/bin/sh
exec "$@"
SUDO
cat >"$BIN/systemctl" <<'SYSC'
#!/bin/sh
printf '%s\n' "$*" >>"${SYSTEMCTL_LOG:-/dev/null}"
exit 0
SYSC
chmod 755 "$BIN/sudo" "$BIN/systemctl"
command -v curl >/dev/null 2>&1 || { echo "这一组要用 curl 执行页面里的下载命令；这台机器没有 curl" >&2; exit 1; }

# ---------- 执行工具 ----------
run_page() {                      # $1 = 收集 out/err/rc 的目录；$2 = 要跑的脚本
  local wd=$1 scr=$2
  mkdir -p "$wd"
  (
    cd "$WORK" && rm -f "$ROOTDIR.tar.gz" "$ROOTDIR-install.sh" && rm -rf "$ROOTDIR"
    PATH="$BIN:$PATH" SYSTEMCTL_LOG="$wd/systemctl.log" bash "$scr"
  ) >"$wd/out" 2>"$wd/err"
  echo $? >"$wd/rc"
}
# 0.1.31 起 --engine-base / --api-key 落到 [[channels]] 段里。只看第一个 TOML 段之前的键会读到
# 空，于是「页面写的引擎参数到底进没进 stubd 读的地方」这条判断假失败。
# 取值顺序跟 stubd 一样：节点级优先，没有再看第一个 [[channels]] 段。
get_cfg() {
  LC_ALL=C awk -v k="$1" '
    { l=$0; sub(/^[ \t\r]+/,"",l); sub(/[ \t\r]+$/,"",l) }
    l ~ /^\[/ { section=1; inchan=(l ~ /^\[\[channels\]\]/) }
    l ~ /^#/ { next }
    l !~ "^" k "[ \t]*=" { next }
    { v=substr(l,index(l,"=")+1); sub(/^[ \t\r]+/,"",v)
      q=substr(v,1,1); sq=sprintf("%c",39)
      if(q=="\""||q==sq){ p=index(substr(v,2),q); val=(p>0 ? substr(v,2,p-1) : "") }
      else val=v
      if (!section) { print val; exit }              # 节点级优先
      if (inchan && !havelow) { low=val; havelow=1 } # 第一个 [[channels]] 段兜底
    }
    END { if (havelow) print low }' "$CFG" 2>/dev/null
}
# grep -c 没匹配时也打印 0 并以 1 退出，直接 `|| echo 0` 会输出两个 0，比较就永远不成立
count_key() {
  local n
  n=$(LC_ALL=C grep -cE "^[[:space:]]*$1[[:space:]]*=" "$CFG" 2>/dev/null) || n=0
  printf '%s' "${n:-0}"
}
TOK='9f3c1a77bb0e42c98d5f0a1e6b7c8d90'

# ============ 1) 全新机器：页面那几行原样跑通 ============
rm -rf /etc/stubd
d=$TMP/c1
run_page "$d" "$RUN_BASE"
ck1 '全新机器跑页面命令退出码 0' test "$(cat "$d/rc")" = 0
ck1 '装完有配置文件' test -f "$CFG"
S1=$(get_cfg link_secret)
ck1 '安装器自己生成了 link_secret' test -n "$S1"
ck1 '生成的 link_secret 够长（32 字节 = 64 个十六进制）' test "${#S1}" -ge 64
ck1 'setup_key 不落进配置（装机凭据一次性，登记由安装器现拿现用）' test -z "$(get_cfg setup_key)"
ck1 '没让人手填 token：配置里只有一条 link_secret' test "$(count_key link_secret)" = 1
ck1 '凭据条数：配置里一条 setup_key 都没有' test "$(count_key setup_key)" = 0
ck1 '终端输出不回显 setup-key' notgrepF -- "$SETUP_KEY" "$d/out"
ck1 'stderr 也不回显 setup-key' notgrepF -- "$SETUP_KEY" "$d/err"
ck1 '默认命令不写 center_url（出厂中心在包里）' test "$(count_key center_url)" = 0
ck1 '装了 systemd 单元' test -f /etc/systemd/system/satnet-stubd.service
ck1 '跑的是 --system：装了常驻（systemctl enable 被调过）' grep -q 'enable' "$d/systemctl.log"
ck1 '终端输出里没有 link_secret 明文' notgrepF -- "$S1" "$d/out"

# ============ 2) 同一条命令再跑一遍：身份不变 ============
run_page "$d" "$RUN_BASE"
ck1 '第二次跑退出码 0' test "$(cat "$d/rc")" = 0
ck1 '第二次跑 link_secret 不变' test "$(get_cfg link_secret)" = "$S1"
ck1 '第二次跑也不补 setup_key（安装器从来就不写它）' test "$(count_key setup_key)" = 0
ck1 '第二次跑也没凭空写 api_key' test "$(count_key api_key)" = 0

# ============ 3) 已有身份与引擎设置：重跑不许抹掉 ============
mkdir -p /etc/stubd
printf 'center_url = "wss://center.example/satnet/tunnel"\naccount = "demo"\nlink_secret = "%s"\nengine_base = "http://127.0.0.1:8080/v1"\napi_key = "sk-OLDBUTVALID-12345"\n' "$TOK" >"$CFG"
chmod 640 "$CFG"
run_page "$d" "$RUN_BASE"
ck1 '复用现场退出码 0' test "$(cat "$d/rc")" = 0
ck1 '既有 link_secret 原封不动' test "$(get_cfg link_secret)" = "$TOK"
ck1 '既有 engine_base 还在' test "$(get_cfg engine_base)" = "http://127.0.0.1:8080/v1"
ck1 '既有 api_key 还在' test "$(get_cfg api_key)" = "sk-OLDBUTVALID-12345"
ck1 '既有 center_url 没被默认值盖掉' test "$(get_cfg center_url)" = "wss://center.example/satnet/tunnel"

# ============ 4) 页面注释里的引擎参数：取消注释后真能被安装器吃下 ============
# 这一段是这条测试的目的本身：首页把 --engine-base / --api-key 写在注释里（默认那条命令要短），
# 注释里的参数名一改，这里就红。
rm -rf /etc/stubd
run_page "$d" "$RUN_ENGINE"
ck1 '带引擎参数退出码 0' test "$(cat "$d/rc")" = 0
# 渠道段里的键叫 base（config.example.toml 的形状），engine_base 是节点级的老写法：
# 页面传 --engine-base，落盘要落到 base 上，判据跟着写死的那个键名走才有意义。
ck1 '引擎地址落到 stubd 读的键（渠道 base）' test "$(get_cfg base)" = "http://127.0.0.1:8080"
ck1 'api_key 落到 stubd 读的键' test "$(get_cfg api_key)" = "$ENGINE_KEY"
ck1 '只有一条 api_key' test "$(count_key api_key)" = 1
ck1 '密钥没进服务命令行（unit 里不该出现）' notgrepF -- "$ENGINE_KEY" /etc/systemd/system/satnet-stubd.service
ck1 '终端输出不回显密钥' notgrepF -- "$ENGINE_KEY" "$d/out"
ck1 '终端输出不回显密钥（stderr 也不）' notgrepF -- "$ENGINE_KEY" "$d/err"
ck1 '配置权限收紧到 0640' test "$(stat -c '%a' "$CFG")" = "640"
ck1 '引擎密钥那条只说长度、不说值' grep -qF '个字符，值不回显' "$d/out"
# 重跑不带引擎参数：既有密钥留着（和 account / link_secret 同一条规则）
run_page "$d" "$RUN_BASE"
ck1 '重跑不带 --api-key：旧密钥还在' test "$(get_cfg api_key)" = "$ENGINE_KEY"

# ============ 5) 清单里那几段：线上真正渲出来的那份也照字跑一遍 ============
# 上面四段跑的是**前端内置**那套命令。首页现在优先渲的是清单里的 install 块
# （install-block.py 生成、跟包一起落在中心的数据目录里），那才是用户实际粘的一份：
# 它要是指着一个不存在的包、或者参数名写错，只有照字跑一遍才会红。
# 内置那套留在 1)~4) 里跑，是因为老清单（没有 install 键）还在中心上躺着。
MANI=$TMP/manifest.json
cat >"$TMP/manifest.src.json" <<JSON
{
  "version": "$VERSION",
  "download_base": "file://$DIST",
  "default_center_url": "wss://center.test/satnet/tunnel",
  "artifacts": [
    {"target": "linux-x86_64", "file": "$ROOTDIR-install.sh"}
  ]
}
JSON
ROOT="$ROOT" python3 - "$TMP/manifest.src.json" "$MANI" <<'PY' || { echo "造不出带 install 的清单" >&2; exit 1; }
import json, os, subprocess, sys
src, dst = sys.argv[1], sys.argv[2]
gen = os.path.join(os.environ["ROOT"], "packaging", "install-block.py")
mf = json.load(open(src, encoding="utf-8"))
mf["install"] = json.loads(subprocess.check_output(["python3", gen, src]))
json.dump(mf, open(dst, "w", encoding="utf-8"), ensure_ascii=False)
PY
ck1 '清单里有 linux 的 install 块（生成器接上了）' test -s "$MANI"
ck1 '清单文案下载的就是这个假包' grepF "$MANI" "$ROOTDIR-install.sh"
RUN_MANI=$TMP/run.manifest.sh
RUN_MANI_ENG=$TMP/run.manifest.engine.sh
node "$JS" --run "$RUN_MANI" --platform linux --from-manifest "$MANI" --setup-key "$SETUP_KEY" \
  || { echo "清单里那段命令取不出来" >&2; exit 1; }
node "$JS" --run "$RUN_MANI_ENG" --platform linux --from-manifest "$MANI" \
             --setup-key "$SETUP_KEY" --engine --key "$ENGINE_KEY" \
  || { echo "清单里那段（带引擎参数）取不出来" >&2; exit 1; }
ck1 '清单文案语法过得去' bash -n "$RUN_MANI"
ck1 '清单文案也不再教人自己解包' notgrepF -- 'tar xzf' "$RUN_MANI"
d=$TMP/c5
rm -rf /etc/stubd
run_page "$d" "$RUN_MANI"
ck1 '清单那几行在全新机器上退出码 0' test "$(cat "$d/rc")" = 0
ck1 '清单那几行装完有配置文件' test -f "$CFG"
S5=$(get_cfg link_secret)
ck1 '清单那几行也生成了 link_secret' test -n "$S5"
ck1 '清单那几行没回显 setup-key' notgrepF -- "$SETUP_KEY" "$d/out"
ck1 '清单那几行默认不写 center_url（出厂中心在包里）' test "$(count_key center_url)" = 0
run_page "$d" "$RUN_MANI_ENG"
ck1 '清单注释里的引擎参数也真能被安装器吃下' test "$(get_cfg base)" = "http://127.0.0.1:8080"
ck1 '清单那版引擎密钥落到 api_key' test "$(get_cfg api_key)" = "$ENGINE_KEY"
ck1 '清单那几行重跑一遍身份不变' test "$(get_cfg link_secret)" = "$S5"

# ============ 6) 静态核对：三块命令与安装器口径一致 ============
# 形态不用人在页面上选：0.1.21 起安装器自己挑（能装常驻服务就装，装不了退后台进程）。
# 页面再写 --system，容器 / WSL 上照抄的人就又撞一次「没有跑着的 systemd」。
# 0.1.31 起对外是一个自解压 .sh：页面上不该再有 tar xzf / cd 解出来的目录 / sudo ./install.sh。
ck1 'linux 块一条命令跑自解压安装器（不带 --system：形态由安装器自己选）' grepF "$DUMP_LINUX" "bash ./stubd-"
ck1 'linux 块不再让人自己解包' notgrepF -- 'tar xzf' "$DUMP_LINUX"
ck1 'linux 块不再让人 cd 到解出来的目录' notgrepF -- "cd stubd-" "$DUMP_LINUX"
ck1 'linux 块不再写 --system' notgrepF -- 'install.sh --system' "$DUMP_LINUX"
ck1 'linux 块说了会自动退成后台进程' grepF "$DUMP_LINUX" 'falls back to a background process'
ck1 'linux 块的 setup-key 占位符带引号（裸 < 会被 shell 当重定向）' grepF "$DUMP_LINUX" "--setup-key '<your center API key>'"
ck1 'linux 块不再让人填账号名' notgrepF -- "--account" "$DUMP_LINUX"
ck1 'linux 块写了引擎地址参数' grepF "$DUMP_LINUX" '--engine-base http://127.0.0.1:8080'
ck1 'linux 块写了引擎密钥参数' grepF "$DUMP_LINUX" "--api-key '<engine key>'"
ck1 'macos 块同样一条自解压安装器（带 setup-key，不带 --system）' grepF "$DUMP_MACOS" "bash ./stubd-"
ck1 'macos 块也不再让人自己解包' notgrepF -- 'tar xzf' "$DUMP_MACOS"
ck1 'macos 块也不写 --system' notgrepF -- 'install.sh --system' "$DUMP_MACOS"
ck1 'macos 块也写了引擎参数' grepF "$DUMP_MACOS" "--api-key '<engine key>'"
# Windows 的开关名跟 Linux 页对齐（--setup-key / --engine-base / --api-key），老的 -SetupKey
# 拼法在包装器里仍然收，但页面上不该再出现两套名字——复制粘贴时最容易挑错那一套。
ck1 'windows 块写了 --engine-base' grepF "$DUMP_WINDOWS" '--engine-base http://127.0.0.1:8080'
ck1 'windows 块写了 --api-key' grepF "$DUMP_WINDOWS" "--api-key '<engine key>'"
ck1 'windows 块只让填 setup-key' grepF "$DUMP_WINDOWS" "--setup-key '<your center API key>'"
ck1 'windows 块是一条自解压 .ps1' grepF "$DUMP_WINDOWS" "-install.ps1 --setup-key"
ck1 'windows 块不再教 Expand-Archive' notgrepF -- 'Expand-Archive' "$DUMP_WINDOWS"
ck1 'windows 块不再让人填账号名' notgrepF -- "-Account" "$DUMP_WINDOWS"
# 页面写的参数名必须在安装器里真存在（改名 = 首页命令装不上）
ck1 'install.sh 认 --engine-base' grepF "$SRC_INSTALL" '--engine-base)'
ck1 'install.sh 认 --api-key' grepF "$SRC_INSTALL" '--api-key)'
ck1 'install.sh 认 --setup-key' grepF "$SRC_INSTALL" '--setup-key)'
ck1 'install.sh 认 --no-start（只落文件、不起服务也不起进程）' grepF "$SRC_INSTALL" '--no-start)'
ck1 'install.sh 认 --update（升级/重新上线一条命令，link_secret 不动）' grepF "$SRC_INSTALL" '--update)'
# 自解压外壳自己也要认页面会传的那几个开关，并且裸调用只打印用法
SE_WRAP=$ROOT/packaging/selfextract/unix-wrapper.sh
SE_WIN=$ROOT/packaging/selfextract/win-wrapper.ps1
ck1 '自解压外壳把参数原样转交里面的 install.sh' grepF "$SE_WRAP" '"$@"'
ck1 '自解压外壳有 usage（裸调用只打印用法）' grepF "$SE_WRAP" 'usage()'
ck1 '自解压外壳认 --verify-only / --unpack' grepF "$SE_WRAP" '--verify-only'
ck1 'Windows 自解压外壳收 GNU 开关名' grepF "$SE_WIN" '"--setup-key"'
ck1 'Windows 自解压外壳把 --update 翻成 -Update' grepF "$SE_WIN" '"--update"'
ck1 'install.sh 不把 setup-key 写进配置' notgrepF "$SRC_INSTALL" 'set_toml setup_key'
ck1 'install.sh 拿 --setup-key 现登记一次（把凭据交给桩，走环境变量）' grepF "$SRC_INSTALL" 'SATNET_SETUP_KEY="$SETUP_KEY" "$DEST_BIN" --config "$CFG" --enroll'
ck1 'ps1 有 -SetupKey 参数' grepF "$PS1_SRC" '[string]$SetupKey'
ck1 'ps1 不把 setup-key 写进配置' notgrepF "$PS1_SRC" 'Set-TomlValue "setup_key"'
ck1 'ps1 拿 -SetupKey 现登记一次（走环境变量 + stubd --enroll）' grepF "$PS1_SRC" '$env:SATNET_SETUP_KEY = $SetupKey'
ck1 '新机器没有 setup-key 就拒装（linux）' grepF "$SRC_INSTALL" '缺 setup-key / Missing setup-key'
ck1 '新机器没有 setup-key 就拒装（windows）' grepF "$PS1_SRC" '缺 setup-key / Missing setup-key'
ck1 'install.sh 把密钥写成 stubd 认的 api_key' grepF "$SRC_INSTALL" 'set_toml api_key'
ck1 'ps1 有 -ApiKey 参数' grepF "$PS1_SRC" '[string]$ApiKey'
ck1 'ps1 把密钥写成 stubd 认的 api_key' grepF "$PS1_SRC" 'Set-TomlValue "api_key"'
ck1 'ps1 有 -EngineBase 参数' grepF "$PS1_SRC" '[string]$EngineBase'
# 首页不该再让人手改配置文件（身份判断在安装器里）
ck1 '页面不叫人手改 config.toml' notgrepF -- 'config.toml' "$DUMP_LINUX"
ck1 '页面不叫人手改 config.toml（windows 也一样）' notgrepF -- 'config.toml' "$DUMP_WINDOWS"
ck1 '页面没有 <wss://your-center 这种占位符' notgrepF -- '<wss://your-center' "$DUMP_LINUX"
ck1 '页面不再自带身份脚本（判断只在安装器里）' notgrepF -- 'link_secret=' "$DUMP_LINUX"
ck1 '默认命令不带 --center（自建房才自己加）' notgrepF -- '--center' "$DUMP_LINUX"
# 首页的下载文件名前缀必须和 build.sh 产出一致，否则 curl 404
grepE() { grep -qE -- "$2" "$1"; }
# 包名由 build.sh 的 stubd-$VERSION-$target 决定；首页拼错就是 curl 404。
ck1 'linux 产物名跟着版本走且 target 是 linux-x86_64' grepE "$DUMP_LINUX" "stubd-[0-9][^ ]*-linux-x86_64-install\.sh"
ck1 'macos 产物名跟着版本走且 target 是 macos-arm64' grepE "$DUMP_MACOS" "stubd-[0-9][^ ]*-macos-arm64-install\.sh"
ck1 'windows 产物名跟着版本走且 target 是 windows-x86_64' grepE "$DUMP_WINDOWS" "stubd-[0-9][^ ]*-windows-x86_64-install\.ps1"
# 外壳解出来的那层目录名要跟 build.sh 打进去的一致（外壳靠它定位里面的 install.sh）
ck1 '外壳 --unpack 出来的根里有 install.sh' bash "$DIST/$ROOTDIR-install.sh" --unpack "$TMP/unpack"
ck1 '外壳 --unpack 出来的根里有可执行 install.sh' test -x "$TMP/unpack/install.sh"

# 这两条只能静态核对，写清楚，别假装跑过。
sk 'macOS 实机（launchctl bootstrap / kickstart / Gatekeeper 拦截）：这台 Linux 上没有 launchd'
sk 'Windows 计划任务（install-service.ps1 真执行）：这台机器没有 pwsh，只做了参数名核对'

echo
echo "通过 ${PASS}，失败 ${FAIL}，跳过 $SKIP"
[ "$FAIL" = 0 ] || exit 1
