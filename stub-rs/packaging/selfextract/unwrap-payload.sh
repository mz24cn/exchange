#!/usr/bin/env bash
# packaging/selfextract/unwrap-payload.sh —— 从自解压安装器里把载荷还原出来，打印载荷路径。
# 存在的理由只有一个：verify.sh 和几个测试脚本要看「包里面是什么」（bin/stubd、install.sh 的
# 权限位、.ps1 的 BOM……），而对外产物现在是一层外壳。还原方式分两条，故意不对称：
#
#   *-install.sh   → 真跑一次外壳的 --unpack。这顺带就把「外壳能不能解包」测了 —— 外壳坏了
#                    这里就红，不用另写一套解码逻辑去和外壳互相抄。
#   *-install.ps1  → 只能按同样的标记规则解 base64：本机没有 PowerShell 可跑（Linux runner /
#                    macOS 都是），这条是唯一可行的路。
#
# 用法：bash unwrap-payload.sh <自解压文件> <工作目录>
set -eu

[ $# -ge 1 ] || { echo "用法: bash unwrap-payload.sh <自解压安装器> [工作目录]" >&2; exit 2; }
SRC="$1"
WORK="${2:-$(mktemp -d)}"
[ -f "$SRC" ] || { echo "[err] 文件不存在：$SRC" >&2; exit 1; }
mkdir -p "$WORK"
base="$(basename "$SRC")"

case "$base" in
  *-install.sh)
    stem="${base%-install.sh}"
    tree="$WORK/$stem"
    rm -rf "$tree"
    bash "$SRC" --unpack "$tree" >/dev/null
    [ -f "$tree/install.sh" ] || { echo "[err] 外壳解出来了但里面没有 install.sh：$SRC" >&2; exit 1; }
    # 重打成 tar.gz 只为复用 verify.sh 里那些 tar 检查；-h 保留权限位（文档不该带执行位
    # 这条也靠它）。顶层目录名用同一个 stem，和 build.sh 打出来的一模一样。
    tar czfh "$WORK/$stem.tar.gz" -C "$WORK" "$stem"
    printf '%s\n' "$WORK/$stem.tar.gz"
    ;;
  *-install.ps1)
    stem="${base%-install.ps1}"
    python3 - "$SRC" "$WORK/$stem.zip" <<'PY'
import base64, re, sys
src, dst = sys.argv[1], sys.argv[2]
# 标记按两段拼：这个脚本自己不该含完整串，否则「恰好出现一次」的判据会被它自己污染。
begin = "__STUBD_" + "PAYLOAD_BEGIN__"
end = "__STUBD_" + "PAYLOAD_END__"
raw = open(src, "rb").read().decode("utf-8", "replace")
if raw.count(begin) != 1 or raw.count(end) != 1:
    sys.exit(f"标记数量不对（begin={raw.count(begin)} end={raw.count(end)}）：{src}")
body = "".join(raw[raw.index(begin) + len(begin):raw.index(end)].split())
if re.search(r"[^0-9A-Za-z+/=]", body):
    sys.exit(f"载荷区混进非 base64 字符：{src}")
data = base64.b64decode(body)
open(dst, "wb").write(data)
print(dst)
PY
    ;;
  *)
    echo "[err] 不是自解压安装器（要 -install.sh / -install.ps1）：$SRC" >&2
    exit 1
    ;;
esac
