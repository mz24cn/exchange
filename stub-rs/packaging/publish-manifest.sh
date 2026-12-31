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
# 同 publish-manifest-from-github.sh：Cargo.toml 比 dist/VERSION 那个「上次造了哪版」的
# 记号权威。记号是上一次构建留下的残留，排在前头会把这次发布拉回旧版本
# （0.1.18 实际踩过：记号停在 0.1.16）。
# 2>/dev/null + || true：Cargo.toml 不存在/读不动时，sed 非零 + pipefail 会把整个脚本
# 在 errexit 下打死（version-source.sh 里就是这么抓到的），而不是走到「定不出版本号」那句。
PKG_VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" 2>/dev/null | head -1 || true)"
LASTBUILT="$(cat "$ROOT/dist/VERSION" 2>/dev/null || true)"
VERSION="${STUB_VERSION:-${PKG_VERSION:-$LASTBUILT}}"
if [ -z "$VERSION" ]; then
  echo "定不出版本号：Cargo.toml 里没有 version，dist/VERSION 也不存在。显式传 STUB_VERSION=x.y.z。" >&2
  exit 1
fi
# 用 if 而不是 `a && b && echo`：脚本开头是 set -euo pipefail，条件不成立时这条顶层
# 语句返回非零，整个脚本会被 errexit 打死（这仓库为同款写法专门留了回归测试）。
if [ -n "$LASTBUILT" ] && [ "$LASTBUILT" != "$VERSION" ]; then
  # ${} 不是风格问题：裸 $LASTBUILT 紧跟中文逗号会被 bash 3.2 吞进变量名（bash32-lint 拦的就是它）。
  echo "提示：dist/VERSION 记的是 ${LASTBUILT}，本次按 ${VERSION} 发布；先跑 packaging/build.sh 覆盖记号可消除本提示。" >&2
fi
SRC="$ROOT/dist/$VERSION/MANIFEST.json"
WEB_PUBLIC="${STUB_WEB_DIST:-$ROOT/../new-api/web/public}"
DEST="${STUB_MANIFEST_DEST:-$WEB_PUBLIC/satnet-stub-manifest.json}"
PUBLISH_DIST="${STUB_PUBLISH_DIST:-0}"
PUBLISH_TARGETS="${STUB_PUBLISH_TARGETS:-}"   # 空 = 全部
BASE="${STUB_DOWNLOAD_BASE:-}"
# 同 publish-manifest-from-github.sh：中心地址写进清单，默认生产中心，STUB_CENTER_URL 可覆盖
CENTER_URL="${STUB_CENTER_URL-wss://x.ei.ac.cn/satnet/tunnel}"

[ -f "$SRC" ] || { echo "找不到 ${SRC}（先跑 build.sh）" >&2; exit 1; }

SUBDIR="satnet-stub-dist"

if [ "$PUBLISH_DIST" = "1" ]; then
  DSTDIR="$WEB_PUBLIC/$SUBDIR"
  mkdir -p "$DSTDIR"
  have=""
  for f in "$ROOT/dist/$VERSION"/*; do
    base="$(basename "$f")"
    [ "$base" = "MANIFEST.json" ] && continue
    # 0.1.31 起对外产物是 stubd-<ver>-<平台>-install.sh / -install.ps1（自解压）。
    # 后缀清单在这里、在 build.sh 的 SHA256SUMS 那段、在 verify.sh、在下面的镜像对账里各写了一遍 ——
    # 改一处必须四处一起改，漏一处的表现都是「页面/清单里没有这个包，但目录里躺着」。
    case "$base" in *-install.sh|*-install.ps1|*.deb|SHA256SUMS.txt) ;; *) continue ;; esac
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
  # 镜像里的校验和必须和镜像里的包对得上：dist/$VERSION 里可能是上一次打包的产物，
  # 而镜像目录里躺着的可能是别的时间拷进去的包（ release 拷来的），两者混在一处，
  # 用户 `sha256sum -c` 就会全线失败。对不上就删掉校验和并失败退出，别留错的。
  python3 - "$DSTDIR" <<'PYM' || exit 1
import hashlib, os, re, sys
d = sys.argv[1]
name = next((n for n in sorted(os.listdir(d)) if re.match(r"^stubd-.+-SHA256SUMS\.txt$", n)), None)
if not name:
    sys.exit(0)
sums = {}
for line in open(os.path.join(d, name), encoding="utf-8"):
    m = re.match(r"^([0-9a-f]{64})\s+\S*?([\w.+-]+)$", line.strip())
    if m:
        sums[m.group(2)] = m.group(1)
bad = []
for f in sorted(os.listdir(d)):
    if not re.match(r"^stubd-.+(-install\.(sh|ps1)|\.(deb|rpm))$", f):
        continue
    if f not in sums:
        bad.append(f"{f}：校验和文件里没有这一条")
        continue
    h = hashlib.sha256()
    with open(os.path.join(d, f), "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    if h.hexdigest() != sums[f]:
        bad.append(f"{f}：镜像里的字节 {h.hexdigest()[:16]}… ≠ 校验和 {sums[f][:16]}…")
if bad:
    os.remove(os.path.join(d, name))
    sys.exit("镜像目录里的包与校验和不一致，已删除 " + name + "：\n  " + "\n  ".join(bad) +
             "\n  （要么把 release 的包重新拷进来，要么用本地 dist 的包覆盖，别混着放）")
PYM
fi

STUB_PKG_DIR="$HERE" python3 - "$SRC" "$DEST" "$BASE" "$CENTER_URL" <<'PY'
import json, os, sys, time
src, dst, base, center = sys.argv[1], sys.argv[2], sys.argv[3].strip(), sys.argv[4]
m = json.load(open(src, encoding="utf-8"))
# 本地 build.sh 经常只出得动一部分平台（交叉链不动 ring / 没有 macOS SDK）。这种半套
# MANIFEST 直接落到首页清单上，页面就会显示一个「中心镜像上没有这个包」的 404 链接，
# 或者干脆少了三个平台 —— 而清单一旦提交，用户复制的就是坏命令。要发全量就走
# publish-manifest-from-github.sh（从 release 的资产拼），确实只想发子集时显式加
# STUB_PUBLISH_PARTIAL=1，让「我知道我在发半套」这个决定留下痕迹。
skipped = [s.get("target", "?") for s in (m.get("skipped_targets") or [])]
if skipped and not os.environ.get("STUB_PUBLISH_PARTIAL"):
    sys.exit(
        "MANIFEST 里有构建失败的平台（" + ", ".join(skipped) + "），拒绝把这套半份清单写到首页："
        + dst + "\n  出全量用 packaging/publish-manifest-from-github.sh（从 GitHub release 拼）；"
        "\n  只想发子集就 STUB_PUBLISH_PARTIAL=1 重跑（首页会缺这些平台）。"
    )
m["download_base"] = (base or "").rstrip("/")   # 尾斜杠去掉：install 块是 {{base}}/<文件>
m["default_center_url"] = center
# 安装说明也写进清单（packaging/install-block.py 生成，前端只渲染）：版本、下载路径、
# 命令文案同一份数据、同一次原子换，以后换格式不用重新出中心镜像。
sys.path.insert(0, os.environ.get("STUB_PKG_DIR", ""))
import importlib
install = importlib.import_module("install-block").block(m)
m["install"] = install

m["generated_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
os.makedirs(os.path.dirname(dst), exist_ok=True)
with open(dst, "w", encoding="utf-8") as f:
    json.dump(m, f, ensure_ascii=False, indent=2)
print(f"  已写入首页清单: {dst}")
print("  下载地址: " + (base if base else "（未设 STUB_DOWNLOAD_BASE —— 首页不显示下载链接）"))
PY
