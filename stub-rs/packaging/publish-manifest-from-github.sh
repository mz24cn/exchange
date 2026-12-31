#!/usr/bin/env bash
# 从 **GitHub Release** 生成首页清单：下载链接、体积、SHA-256 全部来自那次 release
# 的真实资产。这样五个平台（linux / windows / macos）都由 GitHub Actions 出包，
# 首页只认一个来源，不再出现「中心自己只出得了三个平台，macOS 永远显示开发中」。
#
#   ./packaging/publish-manifest-from-github.sh                     # 默认 mz24cn/exchange 的 v<版本号>
#   STUB_GH_TAG=v0.2.0 ./packaging/publish-manifest-from-github.sh  # 指定 tag
#   STUB_GH_REPO=you/fork STUB_GH_TAG=v0.2.0 ./packaging/publish-manifest-from-github.sh
#   STUB_GH_VERIFY_DOWNLOAD=1 ./packaging/publish-manifest-from-github.sh   # 每个包整份下载回来重算 SHA
#   STUB_GH_FETCH=1 ./packaging/publish-manifest-from-github.sh             # 顺手把 release 的包拉进中心离线镜像
#
# 为什么坚持「先有 release 再生成清单」：清单里写一个不存在的链接，比清单缺失更糟
# —— 首页会渲染出一排点了才 404 的按钮。所以这里对每个 URL 做真实可达性检查，
# 拿不到校验和文件、或有包不可达，就直接失败退出，绝不写半成品清单。
#
# 想继续用「中心二进制自己带包」那套（离线、或 GitHub 被墙时做镜像），用
# packaging/publish-manifest.sh；两者写的是同一个文件，后跑的赢。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
# 版本号按权威程度排：显式 STUB_VERSION > Cargo.toml（包的真实版本，CI 也用它比对 tag）
# > dist/VERSION（只是「上一次本地造了哪一版」的记号，很可能是上一版的残留）。
# 旧写法把 dist/VERSION 排在 Cargo.toml 前面，于是那个残留记号能劫持整次发布：
# 实测 0.1.18 这次它停在 0.1.16，脚本跑去 GitHub 找 v0.1.16 的 SHA256SUMS，拿到 404；
# 更糟的情形不是报错而是把上一版验过体检的包当这一版发出去。
# 2>/dev/null + || true：Cargo.toml 不存在时 sed 非零，pipefail+errexit 会在到达
# 「定不出版本号」那句之前就把脚本打死（version-source.sh 抓到过）。
PKG_VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" 2>/dev/null | head -1 || true)"
LASTBUILT="$(cat "$ROOT/dist/VERSION" 2>/dev/null || true)"
VERSION="${STUB_VERSION:-${PKG_VERSION:-$LASTBUILT}}"
if [ -z "$VERSION" ]; then
  echo "定不出版本号：Cargo.toml 里没有 version，dist/VERSION 也不存在。显式传 STUB_VERSION=x.y.z。" >&2
  exit 1
fi
if [ -n "$LASTBUILT" ] && [ "$LASTBUILT" != "$VERSION" ]; then
  # ${} 不是风格问题：裸 $LASTBUILT 紧跟中文逗号会被 bash 3.2 吞进变量名（bash32-lint 拦的
  # 就是这个），CI 的 macos job 用的正是 /usr/bin/bash = 3.2。
  echo "提示：dist/VERSION 记的是上一次构建的 ${LASTBUILT}，本次按 ${VERSION} 发布。" >&2
  echo "      verify.sh 默认验 dist/VERSION 那份目录——要让体检对得上，先跑 packaging/build.sh" >&2
  echo "      （它会覆盖这个记号），或给 verify.sh 传 STUB_VERSION/OUT。" >&2
fi
TAG="${STUB_GH_TAG:-v${VERSION}}"
REPO="${STUB_GH_REPO:-mz24cn/exchange}"
WEB_PUBLIC="${STUB_WEB_DIST:-$ROOT/../new-api/web/public}"
DEST="${STUB_MANIFEST_DEST:-$WEB_PUBLIC/satnet-stub-manifest.json}"
# 中心地址也写进清单：三平台的安装命令都要显式带上 --center（公开 v0.1.0 的 Windows
# 脚本三个参数全必填；Linux 只要给了任一身份参数就会顺手重写 center_url）。
# 默认就是生产中心；自建的人导出 STUB_CENTER_URL=wss://你自己的/satnet/tunnel 即可。
# 故意不写「<wss://your-center/...>」这种占位符：照抄就连不上，看起来却像能跑。
CENTER_URL="${STUB_CENTER_URL-wss://x.ei.ac.cn/satnet/tunnel}"

STUB_PKG_DIR="$HERE" python3 - "$REPO" "$TAG" "$VERSION" "$DEST" "${STUB_GH_VERIFY_DOWNLOAD:-0}" "$CENTER_URL" "$WEB_PUBLIC" "${STUB_GH_FETCH:-0}" <<'PY'
import hashlib, json, os, re, shutil, sys, tempfile, time, urllib.error, urllib.request

repo, tag, version, dest, verify, center, web_public, fetch = sys.argv[1:9]
base = f"https://github.com/{repo}/releases/download/{tag}/"
ua = {"User-Agent": "satnet-publish-manifest"}


def get(url, max_bytes=None):
    req = urllib.request.Request(url, headers=ua)
    with urllib.request.urlopen(req, timeout=60) as r:
        return r.status, r.read(max_bytes) if max_bytes else r.read()


def total_size(url):
    """只取 1 字节，从 Content-Range 读真实体积；GitHub 的 302 跳转 urllib 会跟。"""
    req = urllib.request.Request(url, headers=dict(ua, Range="bytes=0-0"))
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            cr = r.headers.get("Content-Range") or ""
            if "/" in cr:
                return int(cr.rsplit("/", 1)[1])
            cl = r.headers.get("Content-Length")
            return int(cl) if cl else 0
    except urllib.error.HTTPError as e:
        return -1 if e.code in (404, 451) else -2


# 校验和文件是这次 release 的权威清单：文件名列表 + 哈希都从它来
sums_url = base + f"stubd-{version}-SHA256SUMS.txt"
# STUB_GH_OFFLINE_DIR：不联网，清单与哈希都从本地目录读（那里得有 release 的那批包 +
# stubd-<ver>-SHA256SUMS.txt）。为什么要有这条：GitHub 的下载在某些网络里 curl 能过、
# python 的 urllib 过不去（代理环境不一样），或者整条路只有 curl 手动重试才拿得动。
# 这时候用 curl 把包先拉下来，再用这个开关生成清单，比手改 JSON 安全得多。
offline = os.environ.get("STUB_GH_OFFLINE_DIR", "").strip()
if offline:
    sp = os.path.join(offline, f"stubd-{version}-SHA256SUMS.txt")
    if not os.path.isfile(sp):
        sys.exit(f"STUB_GH_OFFLINE_DIR={offline} 里没有 stubd-{version}-SHA256SUMS.txt")
    with open(sp, "rb") as fh:
        raw = fh.read()
    print(f"离线模式：清单与哈希来自 {offline}（全程不联网）")
else:
    try:
        _, raw = get(sums_url)
    except urllib.error.HTTPError as e:
        sys.exit(f"拿不到校验和文件 {sums_url}（HTTP {e.code}）。"
                 f"要么这个 tag 还没出包，要么文件名不是约定样式，清单不生成。")

sums = {}
for line in raw.decode("utf-8").splitlines():
    # 0.1.31 起对外是自解压安装器（stubd-<ver>-<os>-<arch>-install.sh / -install.ps1），
    # 老镜像目录里还留着历史 tar.gz/zip，两种名字都要认，否则对账会把该发的包当成外来文件。
    m = re.match(r"^([0-9a-f]{64})\s+\S*?([\w.+-]+(?:-install\.(?:sh|ps1)|\.(?:tar\.gz|zip|deb|rpm)))$", line.strip())
    if m:
        sums[m.group(2)] = m.group(1)
if not sums:
    sys.exit(f"{sums_url} 里解析不出任何条目，清单不生成。")

prefix = f"stubd-{version}-"
artifacts, unreachable = [], []
for f, sha in sorted(sums.items()):
    target = f[len(prefix):] if f.startswith(prefix) else f
    # -install.sh / -install.ps1 要先剥：它们是「后缀 + 安装器」两段，剩下才是 target。
    for ext in ("-install.sh", "-install.ps1", ".tar.gz", ".zip", ".deb", ".rpm"):
        if target.endswith(ext):
            target = target[: -len(ext)]
            break
    url = base + f
    if offline:
        src = os.path.join(offline, f)
        if not os.path.isfile(src):
            unreachable.append(f"{f}（离线目录里没有：{src}）")
            continue
        size = os.path.getsize(src)
        h = hashlib.sha256()
        with open(src, "rb") as fh:
            for chunk in iter(lambda: fh.read(1 << 20), b""):
                h.update(chunk)
        if h.hexdigest() != sha:
            sys.exit(f"{f} 离线目录里的字节与校验和不符：{h.hexdigest()[:16]}… != {sha[:16]}…")
        print(f"  重算 SHA 一致（本地字节）: {f}")
    else:
        size = total_size(url)
        if size < 0:
            unreachable.append(f"{f}（HTTP {'不存在' if size == -1 else '不可达'}）")
            continue
        if verify == "1":
            h = hashlib.sha256()
            _, blob = get(url)
            h.update(blob)
            if h.hexdigest() != sha:
                sys.exit(f"{f} 下载回来的 SHA-256 与清单不符：{h.hexdigest()} != {sha}")
            print(f"  重算 SHA 一致: {f}")
    # 文件名里就能取出 target，不依赖任何额外映射表
    artifacts.append({"target": target, "file": f, "sha256": sha, "bytes": size})

if unreachable:
    sys.exit("这些包在 release 里不可达，清单不生成：\n  " + "\n  ".join(unreachable))

# 出了三个平台却不显示第四个，比假装四个都在强
known = ["linux-x86_64", "linux-arm64", "windows-x86_64", "macos-x86_64", "macos-arm64"]
missing = [t for t in known if t not in {a["target"] for a in artifacts}]

out = {
    "package": "stubd",
    "component": "stubd",
    "version": version,
    "source": f"https://github.com/{repo}/releases/tag/{tag}",
    "generated_by": "packaging/publish-manifest-from-github.sh",
    "artifacts": artifacts,
    "download_base": (base or "").rstrip("/"),
    "default_center_url": center,
    "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    "not_buildable_here": [{"target": t, "reason": "这次 release 里没有这个包"} for t in missing],
}
os.makedirs(os.path.dirname(os.path.abspath(dest)), exist_ok=True)
# 安装说明也写进清单（packaging/install-block.py 生成，前端只渲染）：版本、下载路径、
# 命令文案同一份数据、同一次原子换，以后换格式不用重新出中心镜像。
sys.path.insert(0, os.environ.get("STUB_PKG_DIR", ""))
import importlib
install = importlib.import_module("install-block").block(out)
out["install"] = install

with open(dest, "w", encoding="utf-8") as fh:
    json.dump(out, fh, ensure_ascii=False, indent=2)
    fh.write("\n")

# 离线镜像（`new-api/web/public/satnet-stub-dist/`，GitHub 到不了的网走中心这条）里的
# 校验和必须跟这次 release 一致。曾经出过这样的事：包是从 release 拷来的、
# SHA256SUMS.txt 却是上一次本地打包留下的 —— 用户照 README 跑 `sha256sum -c` 全线失败，
# 只会以为「下载坏了」。所以：逐个哈希对上才写新的；对不上就把旧的删掉并报错退出，
# 绝不留一份错的在那儿。
mirror = os.path.join(web_public, "satnet-stub-dist")

# STUB_GH_FETCH=1：顺手把 release 的包拉进离线镜像。为什么要脚本做而不是手动 cp：上一轮
# 镜像里就是「包是手动拷来的、SHA256SUMS.txt 是上一次本地打包留下的」，用户照 README 跑
# sha256sum -c 全线失败。这里拉一个核一个，核不过不落盘（.part 改名，不留半个文件）。
if fetch == "1":
    os.makedirs(mirror, exist_ok=True)
    for f, sha in sorted(sums.items()):
        p = os.path.join(mirror, f)
        if os.path.isfile(p):
            h = hashlib.sha256()
            with open(p, "rb") as fh:
                for chunk in iter(lambda: fh.read(1 << 20), b""):
                    h.update(chunk)
            if h.hexdigest() == sha:
                print(f"  镜像里已有且哈希一致: {f}")
                continue
        tmp = p + ".part"
        if offline:
            shutil.copyfile(os.path.join(offline, f), tmp)
        else:
            _, blob = get(base + f)
            with open(tmp, "wb") as fh:
                fh.write(blob)
        # 落盘前再核一次哈希：不管来源是 release 还是离线目录，进镜像的一定是核过的字节。
        h = hashlib.sha256()
        with open(tmp, "rb") as fh:
            for chunk in iter(lambda: fh.read(1 << 20), b""):
                h.update(chunk)
        if h.hexdigest() != sha:
            os.remove(tmp)
            sys.exit(f"{f} 进镜像前的 SHA 与校验和不符："
                     f"{h.hexdigest()[:16]}… != {sha[:16]}…，不写入镜像")
        os.replace(tmp, p)
        print(f"  已进镜像: {f}（{os.path.getsize(p)} bytes）")

if os.path.isdir(mirror):
    sums_name = f"stubd-{version}-SHA256SUMS.txt"
    bad = []
    for f, sha in sorted(sums.items()):
        p = os.path.join(mirror, f)
        if not os.path.isfile(p):
            continue
        h = hashlib.sha256()
        with open(p, "rb") as fh:
            for chunk in iter(lambda: fh.read(1 << 20), b""):
                h.update(chunk)
        if h.hexdigest() != sha:
            bad.append(f"{f}：本地 {h.hexdigest()[:16]}… ≠ release {sha[:16]}…")
    if bad:
        stale = os.path.join(mirror, sums_name)
        if os.path.isfile(stale):
            os.remove(stale)
        sys.exit("离线镜像里的包与这次 release 对不上，已删除旧校验和（也不写新的）：\n  "
                 + "\n  ".join(bad)
                 + f"\n  把 release 的包重新拷进 {mirror} 再跑一次。")
    with open(os.path.join(mirror, sums_name), "w", encoding="utf-8") as fh:
        fh.write(raw.decode("utf-8"))
    # 同一个目录里放两份校验和（旧的无版本名 SHA256SUMS.txt + 带版本名的），早晚会互相对不上；
    # 首页/测试认的是带版本名那份，旧的删掉。
    legacy = os.path.join(mirror, "SHA256SUMS.txt")
    if os.path.isfile(legacy):
        os.remove(legacy)
        print(f"  已删除镜像里旧的无版本名 SHA256SUMS.txt（保留 {sums_name}）")
    print(f"  镜像校验和 -> {os.path.join(mirror, sums_name)}（逐字节 = release 的那份）")

print(f"清单 -> {dest}")
print(f"  来源: {out['source']}")
print(f"  中心地址: {center or '（留空：首页落到出厂默认）'}")
for a in artifacts:
    print(f"  {a['target']:<16} {a['bytes']:>9}  {a['sha256'][:16]}…  {base}{a['file']}")
if missing:
    print("  这次 release 里没有: " + " ".join(missing))
PY
