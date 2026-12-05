#!/usr/bin/env bash
# 把发布清单（以及可选的安装包本身）同步到中心的静态目录，首页才能显示
# 「现在有哪些包 / 校验和 / 下载」。
#
#   # 只发布清单，包放外部 CDN/nginx：
#   STUB_DOWNLOAD_BASE=https://dl.example.com/stubd ./packaging/publish-manifest.sh
#
#   # 包也跟着中心走（单一二进制直接提供下载）：
#   STUB_PUBLISH_DIST=1 ./packaging/publish-manifest.sh
#
#   # 只想带上当前机器架构的包：
#   STUB_PUBLISH_DIST=1 STUB_PUBLISH_TARGETS="linux-x86_64 windows-x86_64" ./packaging/publish-manifest.sh
#
# download_base 没设且没开 STUB_PUBLISH_DIST 时**不生成下载链接**：首页会显示
# 「向管理员索取安装包」，而不是指向一个不存在的路径。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
VERSION="${STUB_VERSION:-$(cat "$ROOT/dist/VERSION" 2>/dev/null || sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)}"
SRC="$ROOT/dist/$VERSION/MANIFEST.json"
WEB_PUBLIC="${STUB_WEB_DIST:-$ROOT/../new-api/web/public}"
DEST="${STUB_MANIFEST_DEST:-$WEB_PUBLIC/satnet-stub-manifest.json}"
PUBLISH_DIST="${STUB_PUBLISH_DIST:-0}"
PUBLISH_TARGETS="${STUB_PUBLISH_TARGETS:-}"   # 空 = 全部
BASE="${STUB_DOWNLOAD_BASE:-}"

[ -f "$SRC" ] || { echo "找不到 ${SRC}（先跑 build.sh）" >&2; exit 1; }

SUBDIR="satnet-stub-dist"

if [ "$PUBLISH_DIST" = "1" ]; then
  DSTDIR="$WEB_PUBLIC/$SUBDIR"
  mkdir -p "$DSTDIR"
  have=""
  for f in "$ROOT/dist/$VERSION"/*; do
    base="$(basename "$f")"
    [ "$base" = "MANIFEST.json" ] && continue
    case "$base" in *.tar.gz|*.deb|*.zip|SHA256SUMS.txt) ;; *) continue ;; esac
    if [ -n "$PUBLISH_TARGETS" ]; then
      matched=0
      for t in $PUBLISH_TARGETS; do
        case "$base" in *"${t}"*) matched=1 ;; esac
      done
      [ "$matched" = "1" ] || continue
    fi
    cp -f "$f" "$DSTDIR/$base"
    have="$have $base"
  done
  # 本地发布时下载基址就是中心自身的一个子路径
  [ -n "$BASE" ] || BASE="/$SUBDIR"
  echo "  已复制安装包 -> $DSTDIR:$have"
  du -sh "$DSTDIR" | awk '{print "  体积: "$1}'
fi

python3 - "$SRC" "$DEST" "$BASE" <<'PY'
import json, os, sys
src, dst, base = sys.argv[1], sys.argv[2], sys.argv[3].strip()
m = json.load(open(src, encoding="utf-8"))
m["download_base"] = base
os.makedirs(os.path.dirname(dst), exist_ok=True)
with open(dst, "w", encoding="utf-8") as f:
    json.dump(m, f, ensure_ascii=False, indent=2)
print(f"  已写入首页清单: {dst}")
print("  下载地址: " + (base if base else "（未设 STUB_DOWNLOAD_BASE —— 首页不显示下载链接）"))
PY
