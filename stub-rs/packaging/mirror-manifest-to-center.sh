#!/usr/bin/env bash
# 把首页清单的下载地址改成「中心自己带包」，不重新联网抓 release。
#
#   ./packaging/mirror-manifest-to-center.sh                      # 默认 https://x.ei.ac.cn/satnet-stub-dist/
#   STUB_DOWNLOAD_BASE=https://mine.example.com/satnet-stub-dist/ ./packaging/mirror-manifest-to-center.sh
#   STUB_DOWNLOAD_BASE=  ./packaging/mirror-manifest-to-center.sh  # 清空下载链接（首页改成「向管理员索取」）
#
# 为什么要有这个脚本：清单里的 download_base 决定首页那些 curl 命令指向谁。
# 默认指向 GitHub release，国内机器经常 000；而中心二进制里已经嵌了同一批包
# （web/public/satnet-stub-dist/，由 router 的 /satnet-stub-dist/ 提供，缺文件时是 404
# 而不是 SPA 的 index.html）。改成中心自己，用户和 provider 都不必翻墙。
#
# 它绝不写「没核对过」的清单：清单里每个包都必须已经躺在镜像目录里、
# 且 sha256 与清单一致，否则直接失败退出，让清单停在上一版而不是半改状态。
# 注意 download_base 必须是**带 scheme 的绝对地址**：首页会把它拼进
# `curl -LO <url>`，写成 /satnet-stub-dist/... 这种相对路径用户复制过去是 curl (3)。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
WEB_PUBLIC="${STUB_WEB_DIST:-$ROOT/../new-api/web/public}"
MANIFEST="${STUB_MANIFEST_DEST:-$WEB_PUBLIC/satnet-stub-manifest.json}"
MIRROR="$WEB_PUBLIC/satnet-stub-dist"
BASE="${STUB_DOWNLOAD_BASE-https://x.ei.ac.cn/satnet-stub-dist/}"

[ -f "$MANIFEST" ] || { echo "找不到清单 $MANIFEST（先跑 publish-manifest-from-github.sh 或 publish-manifest.sh）" >&2; exit 1; }
[ -d "$MIRROR" ] || { echo "找不到镜像目录 $MIRROR：中心二进制里没有这批包，改了下载链接也是 404" >&2; exit 1; }

if [ -n "$BASE" ] && ! printf '%s' "$BASE" | grep -Eq '^https?://'; then
  echo "STUB_DOWNLOAD_BASE 必须是 http(s):// 开头的绝对地址，现在是：$BASE" >&2
  echo "（首页把它直接拼进 curl -LO，相对路径用户复制过去跑不通）" >&2
  exit 1
fi

python3 - "$MANIFEST" "$MIRROR" "$BASE" <<'PY'
import hashlib, json, os, sys, time

manifest_path, mirror, base = sys.argv[1], sys.argv[2], sys.argv[3].strip()
m = json.load(open(manifest_path, encoding="utf-8"))
arts = m.get("artifacts") or m.get("targets") or []
if not arts:
    sys.exit("清单里没有任何 artifacts，不改。")

bad = []
for a in arts:
    f = a.get("file") or a.get("artifact") or ""
    want = (a.get("sha256") or "").lower()
    path = os.path.join(mirror, f)
    if not f:
        bad.append("有条记录没有文件名")
        continue
    if not os.path.isfile(path):
        bad.append(f"{f}：镜像目录里没有这个文件")
        continue
    if len(want) != 64:
        bad.append(f"{f}：清单里缺少 sha256，无法核对")
        continue
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    got = h.hexdigest()
    if got != want:
        bad.append(f"{f}：镜像里的字节 {got[:16]}… ≠ 清单 {want[:16]}…")
    else:
        print(f"  核对通过: {f}  {a.get('bytes', '?')} bytes")

if bad:
    sys.exit("镜像与清单对不上，不改 download_base：\n  " + "\n  ".join(bad))

before = m.get("download_base", "")
m["download_base"] = base
m["generated_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
tmp = manifest_path + ".tmp"
with open(tmp, "w", encoding="utf-8") as fh:
    json.dump(m, fh, ensure_ascii=False, indent=2)
os.replace(tmp, manifest_path)
print(f"  下载地址: {before or '（无）'}\n     -> {base or '（清空：首页显示「向管理员索取安装包」）'}")
print(f"  已写入: {manifest_path}")
PY
