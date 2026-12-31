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

[ -f "$MANIFEST" ] || { echo "找不到清单 ${MANIFEST}（先跑 publish-manifest-from-github.sh 或 publish-manifest.sh）" >&2; exit 1; }
[ -d "$MIRROR" ] || { echo "找不到镜像目录 ${MIRROR}：中心二进制里没有这批包，改了下载链接也是 404" >&2; exit 1; }

# 改清单之前先过一遍产物体检。这一轮 0.1.1 我就是跳过了 verify.sh 直接改清单发出去的，
# 结果同一批包在 CI 上红了两次（红的原因是门禁自己写错，不是包坏了 —— 但「本地发布不体检」
# 这个洞是真的：真坏了也一样会静悄悄发出去）。要跳过只能显式 STUB_SKIP_VERIFY=1。
if [ "${STUB_SKIP_VERIFY:-0}" != "1" ]; then
  if [ ! -f "$HERE/verify.sh" ]; then
    echo "找不到 $HERE/verify.sh —— 不体检就发布是允许的例外，但要显式 STUB_SKIP_VERIFY=1" >&2
    exit 1
  fi
  # 体检对象按**清单自己声明的版本**找，不是按 dist/VERSION：0.1.2 这次就是被这条坑到的 ——
  # 清单已是 0.1.2，本地还留着上次构建的 dist/0.1.1，于是脚本去体检 0.1.1（那批包在新闸门下
  # 如实报错），把一次正常的发布挡在门外。验一份不会发出去的旧字节，本身就没意义。
  mver=$(python3 -c "import json,sys;print(json.load(open(sys.argv[1]))['version'])" "$MANIFEST")
  vdist="$ROOT/dist/$mver"
  if [ ! -f "$vdist/SHA256SUMS.txt" ]; then
    # 读的是「本地是否有一次构建遗留」——不存在是常态（从 GitHub release 发布时根本没有
    # 本地 dist/）。但脚本开头是 set -euo pipefail：ls 失败会让整条管道非零，赋值随之非零，
    # 于是脚本在毫无输出的情况下退出（本机实测：只剩一句 localv= 的 trace）。必须显式兜住。
    localv=$(cat "$ROOT/dist/VERSION" 2>/dev/null || ls "$ROOT/dist" 2>/dev/null | sort -V | tail -1 || true)
    if [ -n "${localv:-}" ] && [ "$localv" != "$mver" ]; then
      echo "  ..   本地 dist/$localv 与清单版本 $mver 不一致：那是一次本地构建的遗留，不参与体检"
    fi
  fi
  # 两处都体检：dist/<ver> 是本地刚打出来的那批（有 MANIFEST.json，能顺便对「清单↔目录」），
  # 中心镜像是**真正发出去**的那批字节（清单里的哈希就是对着它）。只体检 dist 而发镜像，
  # 等于对着一份不会发给任何人的字节做体检。
  targets=""
  [ -f "$vdist/SHA256SUMS.txt" ] && targets="$vdist"
  ls "$MIRROR"/stubd-*-SHA256SUMS.txt >/dev/null 2>&1 && targets="$targets $MIRROR"
  if [ -z "$targets" ]; then
    echo "没有可体检的对象：既没有 $vdist/SHA256SUMS.txt，也没有 $MIRROR/stubd-*-SHA256SUMS.txt（清单版本 ${mver}）" >&2
    exit 1
  fi
  for t in $targets; do
    vlog="/tmp/stubd-mirror-verify-$(basename "$t").log"
    if bash "$HERE/verify.sh" "$t" >"$vlog" 2>&1; then
      echo "  产物体检通过（${t}）：$(grep -c '^  OK' "$vlog") 项"
    else
      echo "verify.sh 没过，不改清单：${t}（详情 ${vlog}）" >&2
      tail -15 "$vlog" >&2
      exit 1
    fi
  done
fi

if [ -n "$BASE" ] && ! printf '%s' "$BASE" | grep -Eq '^https?://'; then
  echo "STUB_DOWNLOAD_BASE 必须是 http(s):// 开头的绝对地址，现在是：$BASE" >&2
  echo "（首页把它直接拼进 curl -LO，相对路径用户复制过去跑不通）" >&2
  exit 1
fi

STUB_PKG_DIR="$HERE" python3 - "$MANIFEST" "$MIRROR" "$BASE" <<'PY'
import hashlib, json, os, sys, time

manifest_path, mirror, base = sys.argv[1], sys.argv[2], sys.argv[3].strip()
# 尾斜杠必须去掉：install 块里是 {{base}}/<文件名>，留着斜杠就渲染成
base = base.rstrip("/")   # 这里才是最终值：install 行写的是 {{base}}/<文件名>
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
# 安装说明也写进清单（packaging/install-block.py 生成，前端只渲染）：版本、下载路径、
# 命令文案同一份数据、同一次原子换，以后换格式不用重新出中心镜像。
sys.path.insert(0, os.environ.get("STUB_PKG_DIR", ""))
import importlib
install = importlib.import_module("install-block").block(m)
m["install"] = install  # 老清单没有这段就地补上；有就按当前产物重算

m["generated_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
tmp = manifest_path + ".tmp"
with open(tmp, "w", encoding="utf-8") as fh:
    json.dump(m, fh, ensure_ascii=False, indent=2)
os.replace(tmp, manifest_path)
print(f"  下载地址: {before or '（无）'}\n     -> {base or '（清空：首页显示「向管理员索取安装包」）'}")
print(f"  已写入: {manifest_path}")
PY

# ---------------------------------------------------------------------------
# STUB_LIVE_DIR：顺手备好中心「原地换版」用的目录（docs/07 §1.1）。
#
# 中心把 SATNET_STUB_DIR 指到这个目录后，发一版桩只剩两件事：往 dist/ 放包、
# 换 satnet-stub-manifest.json。前端不用重编，中心二进制也不用重编 —— 首页本来
# 就不写版本号，它读清单，清单里写的是哪版就是哪版。
#
# 写入顺序刻意为「先包后清单」：清单先落地会留出「清单已换、包还没到」的中间态，
# 那几分钟首页给出的链接是 404。
# ---------------------------------------------------------------------------
LIVE="${STUB_LIVE_DIR:-}"
if [ -n "$LIVE" ]; then
  mver=$(python3 -c "import json,sys;print(json.load(open(sys.argv[1]))['version'])" "$MANIFEST")
  names=$(python3 -c "
import json,sys
m = json.load(open(sys.argv[1], encoding='utf-8'))
for a in (m.get('artifacts') or m.get('targets') or []):
    print(a.get('file') or a.get('artifact') or '')
" "$MANIFEST")
  mkdir -p "$LIVE/dist"
  copied=0
  for f in $names; do
    [ -n "$f" ] || continue
    [ -f "$MIRROR/$f" ] || { echo "镜像目录里缺 ${f}，不写 $LIVE" >&2; exit 1; }
    cp -f "$MIRROR/$f" "$LIVE/dist/$f.tmp" && mv -f "$LIVE/dist/$f.tmp" "$LIVE/dist/$f"
    chmod 0644 "$LIVE/dist/$f"
    copied=$((copied + 1))
  done
  # 校验和文件也带上：运维想自己再核一遍不必翻 GitHub。它不在 Web 白名单里，只给机器上的人看。
  if ls "$MIRROR"/stubd-"$mver"-SHA256SUMS.txt >/dev/null 2>&1; then
    cp -f "$MIRROR"/stubd-"$mver"-SHA256SUMS.txt "$LIVE/dist/"
  fi
  printf '%s\n' "$mver" > "$LIVE/VERSION"
  cp -f "$MANIFEST" "$LIVE/satnet-stub-manifest.json.tmp"
  mv -f "$LIVE/satnet-stub-manifest.json.tmp" "$LIVE/satnet-stub-manifest.json"
  echo "  原地换版目录: ${LIVE}（$copied 个包，版本 ${mver}）"
  echo "     上线：把 $LIVE/ 同步到中心 SATNET_STUB_DIR 指向的目录（清单要最后落）"
  echo "     中心：SATNET_STUB_DIR 只需设一次，且必须在卷上（中心 docs/07 §1.2、§2.1 有实际路径）"
  # 换完版顺手清老包：中心那个 dist/ 从 0.1.3 攒到过 287M，中心机根分区 90%。
  # 放在清单落盘**之后**：prune 会读清单把在用的版本永远留着，顺序反了也不会把
  # 当前版删掉，但先换清单能让「留最近两版」按新版算。
  bash "$HERE/prune-dist.sh" "$LIVE/dist" "$LIVE/satnet-stub-manifest.json"
fi

# 仓库里的镜像目录同样清（它是下次中心镜像里带的那批包；不清就会一路攒到几百 M）。
bash "$HERE/prune-dist.sh" "$MIRROR" "$MANIFEST"
