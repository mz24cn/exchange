#!/bin/sh
# stubd 自解压安装器（Linux / macOS）—— 由 packaging/selfextract/make-selfextract.sh
# 用 packaging/selfextract/unix-wrapper.sh 这个模板生成。这份文件 = 外壳 + base64 载荷。
#
# 外壳只干三件事：验载荷（长度 + SHA-256）、解包、把命令行参数原样交给里面的 install.sh。
# 安装规则一条都不写在这里 —— 规则只在内层 install.sh 里，两份实现早晚会说出不同的话。
#
# 用法（最常见就这一句）：
#     bash ./stubd-@VER@-@TARGET@-install.sh --setup-key <中心「API 密钥」页里那条 sk-…>
# 引擎不在默认位置时追加：--engine-base <地址> --api-key <密钥>
# 换机重新上线 / 升级：追加 --update（link_secret 不变，版本会替换）
# 不带任何参数 = 只打这段说明就退出（退出码 2），既不装也不生成 link_secret。
# 另有两个外壳自己的开关：--verify-only 只校验载荷，--unpack [目录] 只解包不装。
#
# 为什么做自解压而不是 tar.gz：① 用户只要敲一句命令，不要 curl+tar+cd+找文件；
# ② "解压出来找不到 install.sh" 这类失败在打包机上测不出来，在用户机器上却是天天见；
# ③ 载荷带 SHA-256，镜像/CDN 给错东西时当场停下，而不是把坏二进制装进 /usr/local/bin。
set -eu

PKG_NAME="@PKG@"
PKG_VER="@VER@"
PKG_TARGET="@TARGET@"
# 长度按字符串比（引号包起来是必需的：模板里这里是 @BYTES@，不带引号就是一条语法错误，
# packaging 的 bash32 / `sh -n` 门禁会把模板本身打红）。
PKG_BYTES="@BYTES@"
PKG_SHA="@SHA@"
PKG_FMT="@FMT@"      # tar.gz | zip
PKG_ROOT="@ROOT@"    # 载荷解出来的顶层目录名
PKG_INNER="@INNER@"  # 顶层目录里的安装脚本名

# 标记按两段拼出来：这样这份模板自己（以及生成出来的文件里除载荷区之外）不会出现完整的
# 标记串，"整份文件里 begin 标记恰好出现一次" 才是一条能用的自检，而不是被模板文字污染。
BEGIN="__STUBD_PAYLOAD_""BEGIN__"
END="__STUBD_PAYLOAD_""END__"

SELF="$(basename "$0")"

say() { printf '%s\n' "$*"; }
die() { printf '[err] %s\n' "$*" >&2; exit 1; }

usage() {
  # 帮助 = 文件头部这段注释（awk 到第一条非注释行就停）。写两遍必然说两种话。
  awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
}

TMP=""
cleanup() {
  [ -n "$TMP" ] && [ -d "$TMP" ] && chmod -R u+rwX "$TMP" 2>/dev/null
  rm -rf "$TMP" 2>/dev/null
  return 0
}
trap cleanup EXIT INT TERM

# ---------------- 1) 先把外壳自己的开关摘掉，剩下的原样留给内层 ----------------
# 这里不能用数组：macOS 自带 bash 3.2 + set -u 下空数组是「未定义变量」。
# 做法是「遇到第一个不属于外壳的参数就 break」，此时 "$@" 正好就是内层要收的参数。
VERIFY_ONLY=0
UNPACK=0
UNPACK_DIR=""
SEEN_ARG=0
if [ $# -gt 0 ]; then SEEN_ARG=1; fi

while [ $# -gt 0 ]; do
  case "$1" in
    -h|--help)       usage; exit 0 ;;
    --verify-only)   VERIFY_ONLY=1 ;;
    --unpack)
      UNPACK=1
      shift
      # --unpack 后面可以跟目录；跟的是开关（以 - 开头）就当没给，解到临时目录去。
      if [ $# -gt 0 ] && [ "${1#-}" = "$1" ]; then UNPACK_DIR="$1"; fi
      ;;
    *) break ;;
  esac
  # 收尾这次 shift 要判空：--unpack 分支自己已经 shift 掉目录参数，最后一个参数就是
  # --unpack 时这里会 shift 一个空列表 —— POSIX shift 在 $# 为 0 时返回非零，而脚本开头
  # 是 set -eu，于是外壳一声不响地以 1 退出（实测：bash installer --unpack 零输出）。
  if [ $# -gt 0 ]; then
    shift
  fi
done

# 一个参数都没有：打说明，不当场装机器。自解压包带着一颗能注册新节点的身份，误执行的
# 代价不是"装错了"而是"台账里多出一个没人认领的节点、旧档案永远接不回来"，所以宁可多一步。
if [ "$SEEN_ARG" = "0" ]; then
  usage
  exit 2
fi

say "==> $PKG_NAME  stubd $PKG_VER  目标 $PKG_TARGET"

# ---------------- 2) 取载荷 ----------------
TMP=$(mktemp -d "${TMPDIR:-/tmp}/stubd-selfextract.XXXXXX") || die "mktemp 失败"
B64="$TMP/payload.b64"
BIN="$TMP/payload.bin"

# 首选 python3：一次做完「定位标记 / 校验只出现一次 / 字符集白名单 / 解码 / SHA-256」，
# 每一步都是字面处理，不会碰载荷里的任何字节。
if command -v python3 >/dev/null 2>&1; then
  python3 - "$0" "$BEGIN" "$END" "$BIN" "$PKG_BYTES" "$PKG_SHA" <<'PY' || die "载荷校验未通过，已停止。"
import base64
import hashlib
import re
import sys

path, begin, end, out, want_bytes, want_sha = sys.argv[1:7]
raw = open(path, "rb").read().decode("utf-8", "replace")

# 标记必须恰好各出现一次，且 begin 在 end 之前。多出来的一份说明文字不算数（它是模板
# 自己拼串的写法，凑不出完整标记），所以这里的判据不会被注释/帮助信息干扰。
if raw.count(begin) != 1:
    sys.exit("标记 %s 出现 %d 次（应为 1 次）—— 文件不完整或被改动过" % (begin, raw.count(begin)))
if raw.count(end) != 1:
    sys.exit("标记 %s 出现 %d 次（应为 1 次）—— 文件不完整或被改动过" % (end, raw.count(end)))
i = raw.index(begin) + len(begin)
j = raw.index(end)
if j < i:
    sys.exit("标记顺序反了（end 在 begin 之前）—— 文件被改动过")

body = "".join(raw[i:j].split())          # 去掉换行/空白，只剩 base64 正文
if not body:
    sys.exit("标记之间没有内容 —— 打包时载荷没写进去")
if re.search(r"[^0-9A-Za-z+/=]", body):
    sys.exit("标记之间混进了非 base64 字符 —— 文件被改动过（多半是编辑器换行/缩进动了它）")

data = base64.b64decode(body)
if len(data) != int(want_bytes):
    sys.exit("载荷长度 %d，应为 %s —— 文件不完整或被改动过" % (len(data), want_bytes))
got = hashlib.sha256(data).hexdigest()
if got.lower() != want_sha.lower():
    sys.exit("载荷 SHA-256 不符\n      期望 %s\n      实际 %s" % (want_sha, got))
open(out, "wb").write(data)
print("      载荷 %d 字节  SHA-256 一致" % len(data))
PY
else
  # 没有 python3（精简容器 / 裸 VM）时的退路：sed 切片 + 系统 base64/sha256 工具。
  # 判据和上面一条不漏：出现次数、字符集、长度、摘要，四项都查。
  say "      本机没有 python3，改用 base64/sha256 命令行工具校验"
  NB=$(grep -c "^${BEGIN}$" "$0" || true)
  NE=$(grep -c "^${END}$" "$0" || true)
  [ "$NB" = "1" ] || die "载荷开始标记出现 $NB 次（应为 1 次）—— 文件不完整或被改动过"
  [ "$NE" = "1" ] || die "载荷结束标记出现 $NE 次（应为 1 次）—— 文件不完整或被改动过"
  sed -n "/^${BEGIN}$/,/^${END}$/p" "$0" | sed '1d;$d' > "$B64" \
    || die "取出载荷失败"
  if grep -q '[^0-9A-Za-z+/=]' "$B64"; then
    die "载荷区混进了非 base64 字符 —— 文件被改动过"
  fi
  if command -v base64 >/dev/null 2>&1 && base64 -d /dev/null >/dev/null 2>&1; then
    base64 -d "$B64" > "$BIN" || die "base64 解码失败"
  elif command -v base64 >/dev/null 2>&1 && base64 -D /dev/null >/dev/null 2>&1; then
    base64 -D < "$B64" > "$BIN" || die "base64 解码失败（BSD 用法）"
  elif command -v openssl >/dev/null 2>&1; then
    openssl base64 -d -A < "$B64" > "$BIN" || die "openssl base64 解码失败"
  else
    die "这台机器既没有 python3，也没有可用的 base64/openssl —— 装不了。装个 python3 再跑一次。"
  fi
  ACTUAL_BYTES=$(wc -c < "$BIN" | tr -d ' ')
  [ "$ACTUAL_BYTES" = "$PKG_BYTES" ] || die "载荷长度 ${ACTUAL_BYTES}，应为 $PKG_BYTES —— 文件不完整或被改动过"
  if command -v sha256sum >/dev/null 2>&1; then
    GOT_SHA=$(sha256sum "$BIN" | awk '{print $1}')
  elif command -v shasum >/dev/null 2>&1; then
    GOT_SHA=$(shasum -a 256 "$BIN" | awk '{print $1}')
  elif command -v openssl >/dev/null 2>&1; then
    GOT_SHA=$(openssl dgst -sha256 "$BIN" | awk '{print $NF}')
  else
    die "这台机器没有任何能算 SHA-256 的工具 —— 不敢跳过校验，装个 coreutils 再来。"
  fi
  [ "$(printf '%s' "$GOT_SHA" | tr 'A-Z' 'a-z')" = "$(printf '%s' "$PKG_SHA" | tr 'A-Z' 'a-z')" ] \
    || die "载荷 SHA-256 不符（期望 $PKG_SHA 实际 ${GOT_SHA}）—— 文件被改动过"
  say "      载荷 $ACTUAL_BYTES 字节  SHA-256 一致"
fi

if [ "$VERIFY_ONLY" = "1" ]; then
  say "==> 载荷校验通过（--verify-only，没有安装任何东西）"
  exit 0
fi

# ---------------- 3) 解包 ----------------
TREE="$TMP/tree"
mkdir -p "$TREE"
case "$PKG_FMT" in
  tar.gz) tar xzf "$BIN" -C "$TREE" || die "解 tar.gz 失败" ;;
  zip)
    command -v unzip >/dev/null 2>&1 || die "本机没有 unzip，解不开这个包"
    unzip -q "$BIN" -d "$TREE" || die "解 zip 失败"
    ;;
  *) die "未知的载荷格式 ${PKG_FMT}（打包脚本的 bug，不是你的问题）" ;;
esac

# 包内布局两种都要认：tar.gz 侧 build.sh 打的是 `stubd-<ver>-<平台>/...`（带顶层目录），
# zip 侧是**铺平的**（0.1.7 用户实测「资源管理器全部提取」会按 zip 名再建一层，包里再带
# 一层就成了两层）。所以先看顶层目录，再看直接落在 tree 根上，最后才退到「唯一目录」。
if [ -n "$PKG_ROOT" ] && [ -f "$TREE/$PKG_ROOT/$PKG_INNER" ]; then
  SRC="$TREE/$PKG_ROOT"
elif [ -f "$TREE/$PKG_INNER" ]; then
  SRC="$TREE"
else
  COUNT=$(find "$TREE" -mindepth 1 -maxdepth 1 -type d | wc -l | tr -d ' ')
  [ "$COUNT" = "1" ] || die "包里的顶层目录不是唯一的（找到 $COUNT 个），不敢猜"
  SRC=$(find "$TREE" -mindepth 1 -maxdepth 1 -type d | head -1)
fi
[ -f "$SRC/$PKG_INNER" ] || die "解出来的目录里找不到 ${PKG_INNER}：$(ls -1 "$SRC" 2>/dev/null | tr '\n' ' ')"

if [ "$UNPACK" = "1" ]; then
  # --unpack 不带目录时解到 ./<顶层目录名>；zip 载荷没有顶层目录（上面那个空串就是它），
  # 这种情况自己拼一个名字，别解成 ./ —— 那等于把包铺进当前工作目录。
  DEST="$UNPACK_DIR"
  NAME_FALLBACK="stubd-$PKG_VER-$PKG_TARGET"
  if [ -z "$DEST" ]; then
    if [ -n "$PKG_ROOT" ]; then DEST="./$PKG_ROOT"; else DEST="./$NAME_FALLBACK"; fi
  fi
  if [ -e "$DEST" ]; then die "目标目录已存在：${DEST}（换个地方，或先删掉它）"; fi
  mkdir -p "$(dirname "$DEST")" || die "建不了 $DEST 的父目录"
  cp -R "$SRC" "$DEST" || die "解包到 $DEST 失败"
  say "==> 已解包到 $DEST —— 之后到那里跑 ./${PKG_INNER}（参数同上）"
  exit 0
fi

# ---------------- 4) 交给内层，规则都在那边 ----------------
# macOS 上 Gatekeeper 只看有隔离位的可执行文件：载荷是我们自己写出来的文件，本来就不带；
# 保险起见再清一次（和 tar.gz 时代 install.sh 开头那句 xattr -d 同一个道理）。
if command -v xattr >/dev/null 2>&1; then
  xattr -dr com.apple.quarantine "$SRC" 2>/dev/null || true
fi
# 把自己（用户手上那个文件）的路径告诉内层：卸载/重装提示要写用户抄得到的路径，
# 不是 /tmp 下那个解一次就没了的临时目录。绝对路径直接用；相对路径补上当前目录
# （内层可能自己 cd 走，相对 $0 到时就对不上号了）。
case "$0" in
  /*) STUB_SELFEXTRACT="$0" ;;
  *) STUB_SELFEXTRACT="$(pwd)/${0#./}" ;;
esac
export STUB_SELFEXTRACT
say "==> 解开在 ${SRC}，下面交给 ${PKG_INNER}（它说的才算）"
# 不用 exec：exec 会替换进程，trap cleanup 就不再跑，临时目录留在 /tmp 里没人收。
sh "$SRC/$PKG_INNER" "$@"
RC=$?
exit "$RC"
