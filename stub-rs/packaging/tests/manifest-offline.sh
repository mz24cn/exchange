#!/usr/bin/env bash
# publish-manifest-offline.sh 的用例：这个脚本干的是「决定首页能下到什么」这件事，
# 错一次就是全网用户下到错包或点不到包，所以每一句拒绝都得真的拒绝、写就得真的对。
#
#   ./packaging/tests/manifest-offline.sh
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"      # stub-rs/
GEN="$ROOT/packaging/publish-manifest-offline.sh"
[ -f "$GEN" ] || { echo "找不到 $GEN"; exit 2; }

PASS=0; FAIL=0; SKIP=0
ok()  { printf '  ok   %s\n' "$1"; PASS=$((PASS+1)); }
bad() { printf '  FAIL %s\n' "$1"; FAIL=$((FAIL+1)); }
skip(){ printf '  --   跳过 %s：%s\n' "$1" "$2"; SKIP=$((SKIP+1)); }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/stubd-manifest-offline.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

command -v python3 >/dev/null 2>&1 && python3 -c 'import sys' >/dev/null 2>&1 || { echo "要 python3"; exit 2; }

mkpkg() {   # mkpkg <dir> <ver>  —— 造五个假包 + release 那份带版本号的 SUMS
  local d="$1" v="$2" f
  mkdir -p "$d"
  for t in linux-arm64 linux-x86_64 macos-arm64 macos-x86_64; do
    printf 'pkg-%s-%s-%s' "$v" "$t" "$RANDOM$RANDOM" > "$d/stubd-$v-$t.tar.gz"
  done
  printf 'pkg-%s-windows-%s' "$v" "$RANDOM$RANDOM" > "$d/stubd-$v-windows-x86_64.zip"
  ( cd "$d" && sha256sum stubd-*.tar.gz stubd-*.zip > "stubd-$v-SHA256SUMS.txt" )
}

# —— 1. 正常：五个包齐，清单要写对 ——
D1="$WORK/good"; VER=9.9.9; mkpkg "$D1" "$VER"
DEST="$WORK/out/manifest.json"
OUT="$(STUB_PKG_DIR="$D1" STUB_MANIFEST_DEST="$DEST" STUB_DOWNLOAD_BASE="https://c.example/dist/" \
       bash "$GEN" 2>&1)"; RC=$?
[ "$RC" = "0" ] && ok "五个平台齐 → 退出 0" || bad "正常目录却失败（rc=${RC}）：$(printf '%s' "$OUT" | tr '\n' ' ')"
[ -f "$DEST" ] || bad "没写出清单文件 $DEST"
if [ -f "$DEST" ]; then
  P="$(python3 - "$DEST" "$D1" "$VER" <<'PY'
import hashlib, json, os, sys
dest, d, ver = sys.argv[1:4]
m = json.load(open(dest, encoding="utf-8"))
errs = []
if m.get("version") != ver: errs.append(f"version={m.get('version')}")
# 传进来带尾斜杠，出去必须不带（9e15b0b 那次归一化的一条）：抄命令那条路只有安装器会剥斜杠，
# download_base 带斜杠 + 代码里写 "{{base}}/stubd-..." 就是 //stubd-...，用户抄下来不好认。
if m.get("download_base") != "https://c.example/dist": errs.append(f"download_base={m.get('download_base')}")
if not m.get("default_center_url", "").startswith(("wss://", "ws://")): errs.append("default_center_url 不像 ws(s)")
tg = {a["target"] for a in m.get("artifacts", [])}
need = {"linux-arm64","linux-x86_64","macos-arm64","macos-x86_64","windows-x86_64"}
if tg != need: errs.append(f"artifacts 平台={sorted(tg)}")
for a in m.get("artifacts", []):
    p = os.path.join(d, a["file"])
    if not os.path.isfile(p): errs.append(f"{a['file']} 不在包目录"); continue
    real = hashlib.sha256(open(p,'rb').read()).hexdigest()
    if a["sha256"] != real: errs.append(f"{a['file']} sha 写错")
    if a["bytes"] != os.path.getsize(p): errs.append(f"{a['file']} bytes 写错")
print("ERR " + "; ".join(errs) if errs else "GOOD")
PY
)"
  if printf '%s' "$P" | grep -q '^ERR'; then
    bad "清单内容不对：$(printf '%s' "$P" | grep '^ERR')"
  else
    ok "清单内容对（版本/五个平台/每个包的 sha 与体积/download_base/center）"
  fi
fi

# —— 2. 有一个包被改过：必须拒绝，且**不动**老清单 ——
BEFORE="$(cat "$DEST")"
printf 'tampered' >> "$D1/stubd-$VER-macos-arm64.tar.gz"
OUT2="$(STUB_PKG_DIR="$D1" STUB_MANIFEST_DEST="$WORK/out/manifest.json" bash "$GEN" 2>&1)"; RC2=$?
[ "$RC2" != "0" ] && ok "SHA 对不上 → 拒绝写清单" || bad "SHA 对不上还写清单"
printf '%s' "$OUT2" | grep -q 'SHA 不一致' && ok "说清了是哪一行不一致" || bad "拒绝时没指出哪个包：$(printf '%s' "$OUT2" | tr '\n' ' ')"
[ "$(cat "$DEST")" = "$BEFORE" ] && ok "老清单原样留着（没写半成品）" || bad "拒绝却把老清单改坏了"

# —— 3. 少平台：默认拒绝，显式放行才写 ——
D3="$WORK/partial"; mkpkg "$D3" 9.9.8; rm -f "$D3"/stubd-9.9.8-macos-*.tar.gz
# SUMS 里还写着 mac 两行，得同步删掉，让这一条测的是「少平台」而不是「少文件」
grep -v 'macos' "$D3/stubd-9.9.8-SHA256SUMS.txt" > "$D3/s" && mv "$D3/s" "$D3/stubd-9.9.8-SHA256SUMS.txt"
OUT3="$(STUB_PKG_DIR="$D3" STUB_MANIFEST_DEST="$WORK/out/partial.json" bash "$GEN" 2>&1)"; RC3=$?
[ "$RC3" != "0" ] && [ ! -f "$WORK/out/partial.json" ] && ok "缺 macos 两个平台 → 默认不出清单" \
  || bad "缺平台却出了清单（rc=${RC3}）：$(printf '%s' "$OUT3" | tr '\n' ' ')"
printf '%s' "$OUT3" | grep -q 'macos-arm64' && ok "缺哪个平台说得出名字" || bad "没说明缺哪个平台"
OUT4="$(STUB_PKG_DIR="$D3" STUB_MANIFEST_DEST="$WORK/out/partial.json" STUB_ALLOW_PARTIAL=1 bash "$GEN" 2>&1)"; RC4=$?
[ "$RC4" = "0" ] && [ -f "$WORK/out/partial.json" ] && ok "STUB_ALLOW_PARTIAL=1 才允许发少平台的清单" \
  || bad "显式放行仍失败（rc=${RC4}）"

# —— 4. 没有权威校验和文件：不写 ——
D4="$WORK/nosums"; mkdir -p "$D4"; : > "$D4/stubd-9.9.7-linux-x86_64.tar.gz"
OUT5="$(STUB_PKG_DIR="$D4" STUB_MANIFEST_DEST="$WORK/out/nosums.json" STUB_VERSION=9.9.7 bash "$GEN" 2>&1)"; RC5=$?
[ "$RC5" != "0" ] && printf '%s' "$OUT5" | grep -q 'SHA256SUMS' && ok "没有 SUMS 文件 → 拒绝（没权威校验和就不出清单）" \
  || bad "没有 SUMS 文件却往下走：$(printf '%s' "$OUT5" | tr '\n' ' ')"

# —— 5. 目录不存在 / 没给目录：直接 2 ——
STUB_PKG_DIR="$WORK/nope" bash "$GEN" >/dev/null 2>&1; [ "$?" = "2" ] && ok "包目录不存在 → 退出码 2" || bad "包目录不存在时退出码不是 2"

printf '\n通过 %d，失败 %d，跳过 %d\n' "$PASS" "$FAIL" "$SKIP"
[ "$FAIL" = "0" ] || exit 1
