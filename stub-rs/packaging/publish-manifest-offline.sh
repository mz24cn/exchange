#!/usr/bin/env bash
# **离线**生成首页清单：包已经躺在本地某个目录里（从 GitHub release 拉下来的，或本机
# build.sh 出的），这里以目录里那份 SHA256SUMS 为准，逐个整份重算 SHA-256 再写清单。
#
# 为什么要有这个：publish-manifest-from-github.sh 要从 GitHub 现抓，而这台机器到 GitHub
# 的连接经常超时（0.1.4、0.1.5 两次都是），但 release 本身已经出好包了。前两轮都是临时
# 手搓 python 生成清单，规则只在聊天记录里 —— 现在固化成脚本。
#
#   STUB_PKG_DIR=/tmp/live016/dist ./packaging/publish-manifest-offline.sh
#   STUB_VERSION=0.1.6                       # 默认从 $STUB_PKG_DIR/VERSION 或 SUMS 文件名推
#   STUB_DOWNLOAD_BASE=https://x.ei.ac.cn/satnet-stub-dist/
#   STUB_CENTER_URL=wss://x.ei.ac.cn/satnet/tunnel
#   STUB_MANIFEST_DEST=../new-api/web/public/satnet-stub-manifest.json
#   STUB_ALLOW_PARTIAL=1                     # 默认要求五个平台齐；缺一个就不写（见下）
#
# 为什么默认要求五个平台齐：清单缺 macos 那两行，首页就再也点不出 macOS 的包，而清单里
# 少一行比清单整体缺失更难被发现 —— 用户只会看到「没有 mac 版下载」。要故意发少平台的，
# 显式 STUB_ALLOW_PARTIAL=1。
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
PKG_DIR="${STUB_PKG_DIR:-}"
[ -n "$PKG_DIR" ] && [ -d "$PKG_DIR" ] || { echo "STUB_PKG_DIR 要指向躺着包的目录（当前: '$PKG_DIR'）" >&2; exit 2; }
WEB_PUBLIC="${STUB_WEB_DIST:-$ROOT/../new-api/web/public}"
DEST="${STUB_MANIFEST_DEST:-$WEB_PUBLIC/satnet-stub-manifest.json}"
BASE="${STUB_DOWNLOAD_BASE:-https://x.ei.ac.cn/satnet-stub-dist/}"
CENTER_URL="${STUB_CENTER_URL-wss://x.ei.ac.cn/satnet/tunnel}"

command -v python3 >/dev/null 2>&1 && python3 -c 'import sys' >/dev/null 2>&1 || { echo "需要能用的 python3" >&2; exit 2; }

python3 - "$PKG_DIR" "${STUB_VERSION:-}" "$DEST" "$BASE" "$CENTER_URL" "${STUB_ALLOW_PARTIAL:-0}" <<'PY'
import hashlib, json, os, re, sys, time

pkg_dir, want_ver, dest, base, center, allow_partial = sys.argv[1:7]

sums_files = [f for f in ("SHA256SUMS.txt",) if os.path.isfile(os.path.join(pkg_dir, f))]
sums_files += sorted(f for f in os.listdir(pkg_dir) if re.fullmatch(r'stubd-.+-SHA256SUMS\.txt', f))
if not sums_files:
    sys.exit(f"{pkg_dir} 里没有 SHA256SUMS.txt / stubd-<ver>-SHA256SUMS.txt：没有权威校验和就不出清单")
sums_name = sums_files[-1]                      # 带版本号那份优先（release 与中心镜像用那份）

m = re.fullmatch(r'stubd-(.+)-SHA256SUMS\.txt', sums_name)
version = want_ver or (m.group(1) if m else (open(os.path.join(pkg_dir, "VERSION")).read().strip()
                     if os.path.isfile(os.path.join(pkg_dir, "VERSION")) else None))
if not version:
    sys.exit("推不出版本号：给 STUB_VERSION=<ver>，或目录里放 VERSION 文件")

artifacts, errs = [], []
for line in open(os.path.join(pkg_dir, sums_name), encoding="utf-8"):
    line = line.strip()
    if not line:
        continue
    parts = line.split()
    want, fname = parts[0], parts[-1]
    path = os.path.join(pkg_dir, fname)
    if not os.path.isfile(path):
        errs.append(f"{fname}: 目录里没有这个文件（清单不写）"); continue
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    got = h.hexdigest()
    if got != want:
        errs.append(f"{fname}: SHA 不一致（SUMS={want[:12]}… 实算={got[:12]}…）"); continue
    # 两种命名都收：自解压（-install.sh / -install.ps1）和历史 tar.gz/zip/deb/rpm。
    tm = re.fullmatch(
        r'stubd-(.+?)-(linux|macos|windows)-(arm64|x86_64)'
        r'(?:-install\.(?:sh|ps1)|\.(?:tar\.gz|zip|deb|rpm))', fname)
    if not tm:
        errs.append(f"{fname}: 文件名认不出平台（应该是 stubd-<ver>-<os>-<arch>-install.sh"
                    f" / -install.ps1，或历史的 .tar.gz/.zip）"); continue
    artifacts.append({"target": f"{tm.group(2)}-{tm.group(3)}", "file": fname, "sha256": got,
                      "bytes": os.path.getsize(path)})

if errs:
    print("\n".join("  FAIL " + e for e in errs)); sys.exit(1)

got_targets = {a["target"] for a in artifacts}
need = {"linux-arm64", "linux-x86_64", "macos-arm64", "macos-x86_64", "windows-x86_64"}
missing = sorted(need - got_targets)
if missing and allow_partial != "1":
    print("  FAIL 少平台：" + " ".join(missing) + "\n  清单不写（首页会从此再也点不出这些平台的包）；"
          "确实要发少平台的：STUB_ALLOW_PARTIAL=1")
    sys.exit(1)

manifest = {
    "package": "stubd", "component": "stubd", "version": version,
    "source": f"https://github.com/mz24cn/exchange/releases/tag/v{version}",
    "generated_by": f"offline from {sums_name}（每个包整份重算并比对）",
    "artifacts": sorted(artifacts, key=lambda a: a["target"]),
    "download_base": (base or "").rstrip("/"), "default_center_url": center,
    "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    "not_buildable_here": [],
}
os.makedirs(os.path.dirname(os.path.abspath(dest)), exist_ok=True)
tmp = dest + ".tmp"
with open(tmp, "w", encoding="utf-8") as f:
    json.dump(manifest, f, ensure_ascii=False, indent=2)
    f.write("\n")
os.replace(tmp, dest)                     # 原子换：别让首页读到半份清单
for a in manifest["artifacts"]:
    print(f"  OK   {a['target']:<16} {a['bytes']:>9} B  {a['sha256'][:16]}…")
print(f"清单: {dest}  version={version}  download_base={base}")
if missing:
    print(f"  ..   注意：这份清单缺平台 {' '.join(missing)}（STUB_ALLOW_PARTIAL=1 放行）")
PY
