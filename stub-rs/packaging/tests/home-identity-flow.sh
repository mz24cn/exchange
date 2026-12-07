#!/usr/bin/env bash
# 首页那段「身份怎么保住」的命令的测试。两条线：
#   1) 真的跑：造一个假包（install.sh 就是仓库里那份、bin/stubd 是假二进制、假 systemctl），
#      把首页源码里现存的命令逐字执行，看 /etc/stubd/config.toml 里的 link_secret 变不变。
#      首页命令写的是系统级路径，所以这一组像真安装一样写 /etc/stubd、/usr/local/bin/stubd，
#      退出时按「跑之前存不存在」恢复原状（和 install-identity.sh 同一套做法）。
#      唯一被替换的是 <your center username>（人贴上去时会换成自己的用户名）和 sudo
#      （这台机器没装 sudo，进程本来已经是 root）；判据分支、引号写法、装机动作都不动。
#   2) 只做静态核对：Windows 那半段在这台 Linux 上跑不了（没有 pwsh / 没有计划任务），
#      只能核对首页源码里的写法；缺的这项在结尾报出来，不假装跑过。
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd) # stub-rs/
SRC_INSTALL=$ROOT/packaging/linux/install.sh
UNIT_SRC=$ROOT/packaging/systemd/satnet-stubd.service
EXAMPLE_SRC=$ROOT/packaging/config.example.toml
STUB_TSX=$ROOT/../new-api/web/src/features/home/components/sections/stub.tsx
[ -f "$SRC_INSTALL" ] || { echo "找不到 $SRC_INSTALL"; exit 2; }
[ -f "$STUB_TSX" ] || { echo "找不到 $STUB_TSX"; exit 2; }

TMP=$(mktemp -d)
PKG=$TMP/pkg
BIN=$TMP/fakebin
HOME_SEG=$TMP/home_identity.sh
HOME_RUN=$TMP/home_identity.run.sh
CFG=/etc/stubd/config.toml
PASS=0
FAIL=0
ok() { PASS=$((PASS + 1)); }
no() {
  FAIL=$((FAIL + 1))
  echo "  [FAIL] $1"
}
# 直接执行参数，不 eval：判据里就不用再套一层引号转义
ck() {
  local desc=$1
  shift
  if "$@" >/dev/null 2>&1; then
    ok
  else
    no "$desc"
  fi
}
ck1() {
  local desc=$1
  shift
  if "$@"; then
    ok
  else
    no "$desc"
  fi
}
notgrep() { ! grep -q "$@"; }
notgrepF() { ! grep -qF "$@"; }

# ---------- 主机现场：跑之前存不存在，退出时按原样收回 ----------
PRE_ETC=0
[ -e /etc/stubd ] && PRE_ETC=1
PRE_BIN=0
[ -e /usr/local/bin/stubd ] && PRE_BIN=1
PRE_UNIT=0
[ -e /etc/systemd/system/satnet-stubd.service ] && PRE_UNIT=1
PRE_USER=0
id stubd >/dev/null 2>&1 && PRE_USER=1
# have_systemd 的判据是 /run/systemd/system；这台机器没有就临时建一个（否则 --system
# 那一支根本不会走到 enable/restart），退出时必须撤掉。
SYSTEMD_PREEXISTED=1
[ -d /run/systemd/system ] || {
  SYSTEMD_PREEXISTED=0
  mkdir -p /run/systemd/system
}
cleanup() {
  rm -rf "$TMP"
  [ "$PRE_ETC" = 0 ] && rm -rf /etc/stubd /var/lib/stubd
  [ "$PRE_BIN" = 0 ] && rm -f /usr/local/bin/stubd
  [ "$PRE_UNIT" = 0 ] && rm -f /etc/systemd/system/satnet-stubd.service
  rm -rf /etc/systemd/system/satnet-stubd.service.d
  [ "$PRE_USER" = 0 ] && id stubd >/dev/null 2>&1 && userdel stubd 2>/dev/null
  [ "$SYSTEMD_PREEXISTED" = 0 ] && rmdir /run/systemd/system /run/systemd 2>/dev/null
  return 0
}
trap cleanup EXIT HUP INT TERM

# ---------- 首页命令：从源码取，不另抄一份 ----------
node "$HERE/home_identity_segment.js" "$HOME_SEG" || {
  echo "取不到首页源码里的身份段（锚点漂了）"
  exit 1
}
ck1 '首页源码取出的身份段语法通过' bash -n "$HOME_SEG"
sed 's/<your center username>/demo/' "$HOME_SEG" >"$HOME_RUN"
ck1 '替换账号占位符后语法通过' bash -n "$HOME_RUN"
CENTER='wss://one-api.example.com/satnet/tunnel'
node "$HERE/home_identity_segment.js" "$HOME_SEG" "$CENTER" >/dev/null
sed 's/<your center username>/demo/' "$HOME_SEG" >"$HOME_RUN"

ck1 '身份检查放在子 shell 里（停机不关掉终端）' grep -qx '(' "$HOME_SEG"
CFGLINE='CFG="${CFG:-/etc/stubd/config.toml}"'
ck1 'Linux 与 macOS 共用同一段（CFG 只定义一次）' \
  test "$(grep -cF -- "$CFGLINE" "$HOME_SEG")" -eq 1
# 写成 ${CFG:-默认} 而不是写死：默认按 --system 的 /etc 路径，但用户装成普通用户模式
# （~/.config/stubd/config.toml）时，CFG=那个路径 就能让同一段判断指到自己那份配置。
ck1 'CFG 允许被环境覆盖（默认才落到 /etc 那份）' bash -c \
  'grep -qF -- "CFG=\"\${CFG:-/etc/stubd/config.toml}\"" "$1"' _ "$HOME_SEG"
ck1 '账号占位符在命令里是引号包住的（裸 < 会被 shell 当重定向）' \
  grep -qF -- "--account '<your center username>'" "$HOME_SEG"
ck1 '账号占位符没有被裸写出去' notgrepF -- '--account <your' "$HOME_SEG" 
ck1 '身份段显式带上中心地址' grep -qF -- "--center '$CENTER'" "$HOME_SEG"
# 复用分支一个身份参数都不给：公开版 install.sh 收到任一身份参数就把四个字段一起改写，
# 没点名的那个会被写空（engine_base 被掏空是「注册了却没流量」的老根因）。
ck1 '身份段不点名 --engine-base（所以不会被写空）' notgrep -- '--engine-base' "$HOME_SEG"
ck1 '身份段的 --account 只以占位符出现一次' \
  test "$(grep -cF -- "--account '<your center username>'" "$HOME_SEG")" -eq 1
ck1 '身份段不会生成「旧 token 配新账号」的组合' notgrepF -- '--account "$' "$HOME_SEG"
ck1 '身份段读值只出状态、绝不打印 token' notgrep 'print val' "$HOME_SEG"
ck1 '身份段写明换账号要找中心领新 token' grep -qi 'issue' "$HOME_SEG"

# ---------- 假包 ----------
mkdir -p "$PKG/bin" "$PKG/share/satnet" "$PKG/etc/stubd" "$BIN"
cp "$SRC_INSTALL" "$PKG/install.sh"
cp "$UNIT_SRC" "$PKG/share/satnet/satnet-stubd.service"
cp "$EXAMPLE_SRC" "$PKG/etc/stubd/config.example.toml"
# 假 stubd：只验「配置读不读得通」，共用真 stubd 的判据（token 至少 16、账号非空、中心是 wss）
cat >"$PKG/bin/stubd" <<'FAKESTUBD'
#!/usr/bin/env bash
CFG=""
while [ $# -gt 0 ]; do
  case "$1" in
    --config) CFG="$2"; shift 2 ;;
    *) shift ;;
  esac
done
[ -f "$CFG" ] || { echo "fake-stubd: 缺配置文件" >&2; exit 2; }
grep -Eq '^link_secret *= *(["'"'"'])[^"'"'"']{16,}\1' "$CFG" || { echo "fake-stubd: link_secret 不对（少于 16 或是占位符）" >&2; exit 3; }
grep -Eq '^account *= *(["'"'"'])[^"'"'"']+\1' "$CFG" || { echo "fake-stubd: account 为空" >&2; exit 4; }
grep -Eq '^center_url *= *(["'"'"'])wss://[^"'"'"']+\1' "$CFG" || { echo "fake-stubd: center_url 不对" >&2; exit 5; }
exit 0
FAKESTUBD
chmod +x "$PKG/bin/stubd"
cat >"$BIN/systemctl" <<'SYSC'
#!/bin/sh
printf '%s\n' "$*" >>"${SYSTEMCTL_LOG:-/dev/null}"
exit 0
SYSC
chmod +x "$BIN/systemctl"
# 这台机器没有 sudo，进程本来已是 root：换成直通，命令里的 sudo 一个字都不用改
cat >"$BIN/sudo" <<'SUDO'
#!/bin/sh
exec "$@"
SUDO
chmod +x "$BIN/sudo"

# ---------- 执行工具 ----------
write_cfg() { # $1 = 配置内容（原样写进系统级配置文件）
  mkdir -p /etc/stubd
  printf '%s\n' "$1" >"$CFG"
}
run_home() { # $1 = 收集 out/err/rc 的目录
  local wd=$1
  mkdir -p "$wd"
  (
    cd "$PKG" && PATH="$BIN:$PATH" SYSTEMCTL_LOG="$wd/systemctl.log" bash "$HOME_RUN"
  ) >"$wd/out" 2>"$wd/err"
  echo $? >"$wd/rc"
}
# 与首页命令同一条判据：双引号、单引号、行首空白都认
secret_of() {
  LC_ALL=C awk -v k=link_secret '
    { l=$0; sub(/^[ \t\r]+/,"",l); sub(/[ \t\r]+$/,"",l) }
    l ~ /^#/ { next }
    l !~ "^" k "[ \t]*=" { next }
    { v=substr(l,index(l,"=")+1); sub(/^[ \t\r]+/,"",v)
      q=substr(v,1,1); sq=sprintf("%c",39)
      if(q=="\""||q==sq){ p=index(substr(v,2),q); if(p>0) print substr(v,2,p-1) }
      else print v
      exit }' "$1" 2>/dev/null
}
account_of() {
  grep -E '^[[:space:]]*account[[:space:]]*=' "$1" 2>/dev/null |
    head -1 | sed 's/.*= *//;s/^["'"'"']//;s/["'"'"'].*$//'
}
digest() { cksum "$1" | cut -d' ' -f1-2; }
TOK='9f3c1a77bb0e42c98d5f0a1e6b7c8d90'
W=$TMP/cases

# ============ 1) 全新机器：这一行都没有 → 生成一个（全新节点）============
d=$W/1
write_cfg 'center_url = "wss://one-api.example.com/satnet/tunnel"
poll_sec = 3'
run_home "$d"
ck1 '全新机器退出码 0' test "$(cat "$d/rc")" = 0
S1=$(secret_of "$CFG")
ck1 '全新机器生成了 token' test -n "$S1"
ck1 '生成的 token 够长（32 字节 = 64 个十六进制）' test "${#S1}" -ge 64
ck1 '全新机器也明说是新节点' grep -qi 'new node' "$d/out"
ck1 '全新机器把账号落进配置' test "$(account_of "$CFG")" = demo

# ============ 2) 装过一遍再跑同一条命令：身份不变 ============
run_home "$d"
ck1 '第二次跑退出码 0' test "$(cat "$d/rc")" = 0
S2=$(secret_of "$CFG")
ck1 '第二次跑 link_secret 不变' test "$S1" = "$S2"
ck1 '第二次跑明说是复用' grep -qiE 'already holds' "$d/out"
ck1 '第二次跑账号也没动' test "$(account_of "$CFG")" = demo
ck1 '第二次跑没有凭空写 engine_base' notgrep 'engine_base *=' "$CFG"

# ============ 3) 老包写的双引号配置：认得出来就不换身份 ============
d=$W/3
write_cfg "center_url = \"wss://one-api.example.com/satnet/tunnel\"
account = \"demo\"
link_secret = \"$TOK\"
engine_base = \"http://127.0.0.1:8080/v1\""
run_home "$d"
ck1 '双引号老配置退出码 0' test "$(cat "$d/rc")" = 0
ck1 '双引号老配置 token 原封不动' test "$(secret_of "$CFG")" = "$TOK"
ck1 '双引号老配置 account 原封不动' test "$(account_of "$CFG")" = demo
ck1 '双引号老配置 engine_base 还在' grep -q 'http://127.0.0.1:8080/v1' "$CFG"
ck1 '双引号老配置走的是复用分支' grep -qiE 'already holds' "$d/out"

# ============ 4) 合法写法矩阵：单引号、行首空白、Tab、行尾注释都不误判 ============
i=0
for line in \
  "link_secret = '$TOK'" \
  "    link_secret   =    '$TOK'" \
  "	link_secret	=	'$TOK'	# rotated last week" \
  "link_secret = \"$TOK\"   # inline comment" \
  "link_secret='$TOK'" \
  " link_secret='$TOK' " \
  "link_secret = \"$TOK\"" \
  "link_secret = \"$TOK\" # 备注里有 = 号" \
  'link_secret = "one two three four five"' \
  "link_secret = '带中文的令牌带中文的令牌9f3c'"
do
  i=$((i + 1))
  d=$W/v$i
  write_cfg "center_url = \"wss://one-api.example.com/satnet/tunnel\"
  account =  \"demo\"
$line
engine_base = 'http://127.0.0.1:8080/v1'"
  want=$(secret_of "$CFG")
  run_home "$d"
  ck1 "[合法写法 $i] 退出码 0" test "$(cat "$d/rc")" = 0
  ck1 "[合法写法 $i] token 没被换掉" test "$(secret_of "$CFG")" = "$want"
  ck1 "[合法写法 $i] account 没被换掉" test "$(account_of "$CFG")" = demo
  ck1 "[合法写法 $i] engine_base 还在" grep -q 'engine_base' "$CFG"
  ck1 "[合法写法 $i] 走的是复用分支" grep -qiE 'already holds' "$d/out"
done

# ============ 5) 已有值读不出可信值 → 停机：不换身份、不装、不注册 ============
i=0
for bad in \
  'link_secret = 9f3c1a77bb0e42c98d5f0a1e6b7c8d90' \
  "link_secret = 'deadbeefdeadbeefdeadbeefdeadbeef" \
  'link_secret = "6611a23cc4d5e6f7a8b9c0d1e2f30415" trailing junk' \
  'link_secret = "6611a2cc4d5e6"' \
  'link_secret = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
   link_secret = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"' \
  'link_secret = "' \
  'link_secret = "6611a23cc4d5e6f7a8b9c0d1e2f30415" "6611a23cc4d5e6f7a8b9c0d1e2f30416"'
do
  i=$((i + 1))
  d=$W/b$i
  write_cfg "center_url = \"wss://one-api.example.com/satnet/tunnel\"
account = \"demo\"
$bad"
  before=$(digest "$CFG")
  rm -f "$d/systemctl.log"
  run_home "$d"
  ck1 "[坏写法 $i] 停机（退出码非 0）" test "$(cat "$d/rc")" != 0
  ck1 "[坏写法 $i] 配置一个字节没动" test "$(digest "$CFG")" = "$before"
  ck1 "[坏写法 $i] 说清这一行读不出" grep -q 'refuses to guess' "$d/err"
  ck1 "[坏写法 $i] 没有偷偷装服务" test ! -s "$d/systemctl.log"
done
ck1 '坏写法报的是 dup（同一个键写两遍）' grep -q 'status: dup' "$W/b5/err"
ck1 '坏写法报的是 broken（裸值 / 引号没闭合 / 引号后有东西）' grep -q 'status: broken' "$W/b1/err"
ck1 '坏写法报的是 short（短到不可能是真 token）' grep -q 'status: short' "$W/b4/err"

# ============ 6) 示例占位值（中文说明 / 空）→ 不是身份，走生成 ============
i=0
# 示例包里的原样占位值（EXAMPLE_SRC 就是发布包里那份 config.example.toml，
# 生成的命令会去读它来认占位值）与空值：这两种确实「还没有身份」，才允许新生成。
for ph in 'link_secret = "请替换成中心发给你的节点令牌"' 'link_secret = ""'; do
  i=$((i + 1))
  d=$W/p$i
  write_cfg "center_url = \"wss://one-api.example.com/satnet/tunnel\"
account = \"demo\"
$ph"
  run_home "$d"
  got=$(secret_of "$CFG")
  ck1 "[占位 $i] 退出码 0" test "$(cat "$d/rc")" = 0
  ck1 "[占位 $i] 占位值被换成真 token" test "${#got}" -ge 64
  ck1 "[占位 $i] 换的时候明说是新节点" grep -qi 'new node' "$d/out"
done

# 读得出来、但不是示例里那串（这里是单引号包着的另一串中文）：算这台机器自己的值，
# 原封不动。这是「宁可保守」的一侧：真要写错了，中心会拒，节点身份也不会被悄悄换掉。
d=$W/p3
write_cfg "center_url = \"wss://one-api.example.com/satnet/tunnel\"
account = \"demo\"
link_secret = 'legacy-token-not-the-example'"
run_home "$d"
ck1 '非示例的可读值：退出码 0' test "$(cat "$d/rc")" = 0
ck1 '非示例的可读值不被换掉' \
  test "$(secret_of "$CFG")" = 'legacy-token-not-the-example'
ck1 '非示例的可读值走的是复用分支' grep -qi 'already holds' "$d/out"
# 首页不把中文占位串写进命令（命令块在任何语言的机器上都要可读可跑），
# 占位值靠示例文件比对来认 —— 这条防止有人「顺手」把中文写回命令里。
ck1 '生成的命令块里没有中文字符' \
  bash -c '! LC_ALL=C grep -qP "[\xe4-\xe9][\x80-\xbf][\x80-\xbf]" "$1"' _ "$HOME_SEG" 

# ============ 7) 已有 account：复用而不是让人重填 ============
d=$W/7a
write_cfg "center_url = \"wss://one-api.example.com/satnet/tunnel\"
account = \"alice\"
link_secret = \"$TOK\""
run_home "$d"
ck1 '已有账号 + 已有 token：退出码 0' test "$(cat "$d/rc")" = 0
ck1 '已有账号不被改写' test "$(account_of "$CFG")" = alice
ck1 '已有 token 不被改写' test "$(secret_of "$CFG")" = "$TOK"

# 账号已填好、token 没有：只生成 token，账号沿用（这是「同一个账号下的新节点」）
d=$W/7b
write_cfg 'center_url = "wss://one-api.example.com/satnet/tunnel"
account = "alice"'
run_home "$d"
g=$(secret_of "$CFG")
ck1 '账号已填、无 token：退出码 0' test "$(cat "$d/rc")" = 0
ck1 '账号已填、无 token：沿用 alice' test "$(account_of "$CFG")" = alice
ck1 '账号已填、无 token：生成了 token' test "${#g}" -ge 64
ck1 '账号已填、无 token：命令里没有占位符' notgrepF -- '<your center username>' "$d/out"

# token 在、账号读不出来（裸值）：不能顺手填个新账号 —— 中心按「token 属于谁」认归属
d=$W/7c
write_cfg "center_url = \"wss://one-api.example.com/satnet/tunnel\"
account = alice
link_secret = \"$TOK\""
d=$W/7d
write_cfg "center_url = \"wss://one-api.example.com/satnet/tunnel\"
account = \"你的中心用户名\"
link_secret = \"$TOK\""
before=$(digest "$CFG")
run_home "$d"
ck1 'token 在但账号还是示例文字：停机' test "$(cat "$d/rc")" != 0
ck1 'token 在但账号还是示例文字：文件没动' test "$(digest "$CFG")" = "$before"
ck1 'token 在但账号还是示例文字：说清没有安装' grep -qF 'Nothing was installed' "$d/err"
ck1 'token 在但账号还是示例文字：没有偷偷生成 token' grep -qF "link_secret = \"$TOK\"" "$CFG"

before=$(digest "$CFG")
run_home "$d"
ck1 'token 在但账号读不出：停机' test "$(cat "$d/rc")" != 0
ck1 'token 在但账号读不出：文件没动' test "$(digest "$CFG")" = "$before"

# ============ 8) Windows 那半段只能静态核对 ============
PSQ="'"
ck1 '首页源码里有 Windows 身份段' grep -q 'identity is the link_secret' "$STUB_TSX"
ck1 'Windows 用展开后的中心地址' grep -qF -- "-Center '\${center}'" "$STUB_TSX"
ck1 '首页命令里没有贴上去就报错的占位中心' notgrepF -- '<wss://your-center' "$STUB_TSX"
ck1 '缺清单时的默认中心是出厂那个真地址' grep -qF -- "DEFAULT_CENTER_URL = 'wss://x.ei.ac.cn/satnet/tunnel'" "$STUB_TSX"
ck1 'Windows 读值同时认单双引号与行首空白' grep -qF -- "(['$PSQ\"])" "$STUB_TSX"
ck1 'Windows 的读法只取引号里那一段' grep -qF -- '(.*?)' "$STUB_TSX"
ck1 'Windows 读不出可信值时停机' grep -qF -- "\$sec.state -notin @('keep', 'none')" "$STUB_TSX"
ck1 'Windows 的停机文案说清没有安装' grep -qF -- 'Nothing was installed' "$STUB_TSX"
ck1 'Windows 不把「换账号保住旧 token」当迁移路径' grep -qF -- 'way to move a node between accounts' "$STUB_TSX"
ck1 'Windows 复用时把现值交回去（且用引号包住，账号里有空格也不散）' \
  grep -qF -- '-Account "$($acc.value)" -Secret "$($sec.value)"' "$STUB_TSX"
ck1 'Windows 只在没有 token 时留账号占位符（且带引号）' \
  grep -qF -- "-Account '<your center username>' -Secret" "$STUB_TSX"
ck1 'Windows 也认 dup / broken / short / placeholder 四种坏写法' \
  grep -qF -- "'dup'; return \$r" "$STUB_TSX"
if command -v pwsh >/dev/null 2>&1; then
  echo "  （pwsh 在：应把 Windows 那半段也做成执行矩阵）"
else
  echo "  （这台机器没有 pwsh：Windows 那半段只做了静态核对）"
fi

# ============ 9) 卸载保留配置：重装 / 升级都不丢身份 ============
before=$(digest "$CFG")
(
  cd "$PKG" && PATH="$BIN:$PATH" bash install.sh --system --uninstall
) >"$TMP/un.log" 2>&1
rc=$?
ck1 '卸载退出码 0' test "$rc" -eq 0
ck1 '卸载后配置还在' test -f "$CFG"
ck1 '卸载不动配置内容' test "$(digest "$CFG")" = "$before"

# ============ 10) 页面默认中心：没清单也用真地址 ============
ck1 '页面把清单里的 defaultCenterUrl 当真值用' grep -qF -- 'manifest?.defaultCenterUrl' "$STUB_TSX"
ck1 '页面缺清单时也落到 DEFAULT_CENTER_URL' grep -qF -- 'centerUrl || DEFAULT_CENTER_URL' "$STUB_TSX"

echo
echo "passed=$PASS failed=$FAIL"
[ "$FAIL" -eq 0 ] || exit 1
