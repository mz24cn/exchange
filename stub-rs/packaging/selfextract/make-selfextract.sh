#!/usr/bin/env bash
# packaging/selfextract/make-selfextract.sh —— 把 tar.gz/zip 载荷裹成一份自解压安装器。
# 只被 build.sh 调用（CI 与本地出包同一条路），不是给人手敲的。
#
#   bash packaging/selfextract/make-selfextract.sh \
#        --payload dist/0.1.31/payload/stubd-0.1.31-linux-x86_64.tar.gz \
#        --out     dist/0.1.31/stubd-0.1.31-linux-x86_64-install.sh \
#        --version 0.1.31 --target linux-x86_64 --root stubd-0.1.31-linux-x86_64
#
# 格式、模板、内层安装脚本都从载荷后缀推：.tar.gz → unix-wrapper.sh + install.sh，
# .zip → win-wrapper.ps1 + install-service.ps1。少一个能填错的参数，就少一种「Linux 包
# 套了 Windows 外壳」这种只有跑起来才发现的错。
#
# 外壳不做任何安装判断：校验载荷 → 解到临时目录 → 参数原样转交内层。规则只在内层那份。
set -eu

TEMPLATE=""
PAYLOAD=""
OUT=""
VER=""
VERSION=""
TARGET=""
ROOT=""
INNER=""
FMT=""

while [ $# -gt 0 ]; do
  case "$1" in
    --template) TEMPLATE="$2"; shift ;;
    --payload) PAYLOAD="$2"; shift ;;
    --out) OUT="$2"; shift ;;
    # --version 是 build.sh 用的写法；--ver 是手工调试时顺手写的，两个都收，
    # 但报错信息里只提 --version（对外只有那一个）。
    --version) VERSION="$2"; shift ;;
    --ver) VER="$2"; shift ;;
    --target) TARGET="$2"; shift ;;
    --root) ROOT="$2"; shift ;;
    --inner) INNER="$2"; shift ;;
    --fmt) FMT="$2"; shift ;;
    -h|--help) sed -n '2,14p' "$0"; exit 0 ;;
    *) echo "[err] 未知参数 $1" >&2; exit 2 ;;
  esac
  shift
done

VER="${VERSION:-$VER}"
command -v python3 >/dev/null 2>&1 || {
  echo "[err] 出包需要 python3（载荷 base64 与占位符替换都走它，逐字节读写）" >&2
  exit 1
}
[ -n "$PAYLOAD" ] || { echo "[err] 缺少 --payload" >&2; exit 2; }
[ -n "$OUT" ] || { echo "[err] 缺少 --out" >&2; exit 2; }
[ -n "$VER" ] || { echo "[err] 缺少 --version" >&2; exit 2; }
[ -n "$TARGET" ] || { echo "[err] 缺少 --target" >&2; exit 2; }
[ -f "$PAYLOAD" ] || { echo "[err] 载荷不存在：$PAYLOAD" >&2; exit 2; }

# 载荷格式只从后缀判：build.sh 那边 tar.gz 给 unix、zip 给 windows，这里再推一遍，
# 两边不一致就直接停 —— 而不是出一个「用 bash 跑 .ps1」的包。
if [ -z "$FMT" ]; then
  case "$PAYLOAD" in
    *.tar.gz) FMT=tar.gz ;;
    *.zip) FMT=zip ;;
    *) echo "[err] 载荷后缀不是 .tar.gz / .zip：$PAYLOAD" >&2; exit 2 ;;
  esac
fi
case "$FMT" in
  tar.gz) EXT=sh; TPL_DEFAULT="unix-wrapper.sh"; INNER_DEFAULT="install.sh" ;;
  zip) EXT=ps1; TPL_DEFAULT="win-wrapper.ps1"; INNER_DEFAULT="install-service.ps1" ;;
  *) echo "[err] 载荷格式只支持 tar.gz / zip，收到 $FMT" >&2; exit 2 ;;
esac
[ -n "$INNER" ] || INNER="$INNER_DEFAULT"
# 顶层目录名：tar 侧 build.sh 传的是 stubd-<ver>-<平台>；zip 侧包内是**铺平的**（不带顶层
# 目录，0.1.7 用户实测「资源管理器全部提取会多套一层」），所以这里留空也合法。
: "${ROOT:=}"

# 模板没传就用同目录的默认模板（SELF_DIR 在这里算，模板路径要绝对化，
# 否则从别的目录调它时就找不到）。
SELF_DIR="$(cd "$(dirname "$0")" && pwd)"
[ -n "$TEMPLATE" ] || TEMPLATE="$SELF_DIR/$TPL_DEFAULT"
[ -f "$TEMPLATE" ] || { echo "[err] 模板不存在：$TEMPLATE" >&2; exit 2; }
case "$TEMPLATE" in
  *"$TPL_DEFAULT") ;;
  *) echo "[err] 载荷格式 $FMT 和模板不配（要 ${TPL_DEFAULT}）：$TEMPLATE" >&2; exit 2 ;;
esac
case "$OUT" in
  *"-install.$EXT") ;;
  *) echo "[err] 产物名该以 -install.$EXT 结尾（载荷是 ${FMT}）：$OUT" >&2; exit 2 ;;
esac

BYTES=$(wc -c < "$PAYLOAD" | tr -d ' ')
if command -v sha256sum >/dev/null 2>&1; then
  SHA=$(sha256sum "$PAYLOAD" | awk '{print $1}')
else
  SHA=$(shasum -a 256 "$PAYLOAD" | awk '{print $1}')
fi
[ -n "$SHA" ] || { echo "[err] 算不出载荷 SHA-256" >&2; exit 1; }

mkdir -p "$(dirname "$OUT")"
TMP="${OUT}.tmp.$$"
trap 'rm -f "$TMP"' EXIT
cp "$TEMPLATE" "$TMP"
chmod +w "$TMP"

# 替换交给 python：sed 的替换文本里出现 & / 会静默改错内容，而这里要塞进去的是路径、
# 摘要这类可能带符号的串。占位符是 @NAME@ 形态，模板正文里不会自然出现。
PAYLOAD_B64="$PAYLOAD" TPL="$TMP" \
PKG_NAME="$(basename "$OUT")" VER="$VER" TARGET="$TARGET" \
ROOT="$ROOT" INNER="$INNER" FMT="$FMT" BYTES="$BYTES" SHA="$SHA" TPL_NAME="$TPL_DEFAULT" \
  python3 - <<'PY'
import base64, os, sys

tpl = open(os.environ["TPL"], "rb").read().decode("utf-8")
raw = open(os.environ["PAYLOAD_B64"], "rb").read()
body = base64.b64encode(raw).decode("ascii")
# 76 列换行：单行 base64 在终端/邮件里复制会被截，也是 .pem 那一系的既有约定。
body = "\n".join(body[i:i + 76] for i in range(0, len(body), 76))

repl = {
    "@PKG@": os.environ["PKG_NAME"],
    "@VER@": os.environ["VER"],
    "@TARGET@": os.environ["TARGET"],
    "@ROOT@": os.environ["ROOT"],
    "@INNER@": os.environ["INNER"],
    "@FMT@": os.environ["FMT"],
    "@BYTES@": os.environ["BYTES"],
    "@SHA@": os.environ["SHA"],
}
for key, val in repl.items():
    # @ROOT@ 允许替换成空串（zip 载荷是铺平的，没有顶层目录），但模板里必须有这个占位符，
    # 否则说明模板和生成器版本不配。
    if key not in tpl:
        sys.exit(f"模板 {os.environ['TPL_NAME']} 里找不到占位符 {key} —— 生成器和模板不是一版")
    tpl = tpl.replace(key, val)
left = [k for k in repl if k in tpl]
if left:
    sys.exit("模板里还剩没被替换的占位符：%s —— 拒绝出一个带 @...@ 的安装器" % " ".join(left))

# 标记串不能在替换后的正文里出现（base64 字母表没有下划线，理论上不可能；这条是给
# 「以后改成别的编码」留的护栏）。载荷区单独再查一遍：万一载荷本身是别人造的 zip，
# 里面文件的文本内容也可能含这串 —— 那不影响我们的定位（定位只看外壳读到的整份文件，
# 而标记计数必须恰好 1，多出来的一份会让校验自己失败）。
begin = "__STUBD_PAYLOAD_" + "BEGIN__"
end = "__STUBD_PAYLOAD_" + "END__"
if begin in tpl or end in tpl:
    sys.exit("外壳正文里出现了完整标记串，拒绝出包")

with open(os.environ["TPL"], "wb") as fh:
    fh.write(tpl.encode("utf-8"))
    fh.write(("\n" + begin + "\n" + body + "\n" + end + "\n").encode("ascii"))
PY

mv "$TMP" "$OUT"
chmod 755 "$OUT"
trap - EXIT
echo "      自解压 $(basename "$OUT")（载荷 $(basename "$PAYLOAD") $BYTES 字节 / ${FMT}）"
