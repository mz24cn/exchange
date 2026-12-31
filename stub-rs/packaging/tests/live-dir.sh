#!/usr/bin/env bash
# 测「原地换版」目录的产出：中心把 SATNET_STUB_DIR 指到这种目录之后，
# 发一版桩只需换文件，不必重编前端与中心。
#
# 这里用假包假清单跑，重点不在包内容，而在几条规矩：
#   * 清单里的下载基址被改写；
#   * live 目录里包与清单成对出现，sha256 与清单一致；
#   * 镜像目录缺包时整体不写，不留半套；
#   * 先包后清单：中途失败时旧清单仍在原位。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PKG="$HERE/.."

pass=0
fails=0
skips=0
note() { printf '       %s\n' "$*"; }
assert() {
  local desc="$1" code="$2"
  if [ "$code" = "0" ]; then pass=$((pass + 1)); printf '  OK   %s\n' "$desc"
  else fails=$((fails + 1)); printf '  FAIL %s\n' "$desc"; fi
}
assert_ne() {
  local desc="$1" code="$2"
  if [ "$code" != "0" ]; then pass=$((pass + 1)); printf '  OK   %s（预期失败）\n' "$desc"
  else fails=$((fails + 1)); printf '  FAIL %s：本该失败却成功了\n' "$desc"; fi
}
run() {
  local desc="$1"; shift
  local log="$WORK/$(printf '%s' "$desc" | tr -c '[:alnum:]' '_').log"
  set +e
  "$@" >"$log" 2>&1
  local code=$?
  set -e
  assert "$desc" "$code"
  [ "$code" = "0" ] || { note "exit=$code"; sed 's/^/     | /' "$log" | tail -15; }
}

# 本该失败的调用：非零才算通过。
run_fail() {
  local desc="$1"; shift
  local log="$WORK/$(printf '%s' "$desc" | tr -c '[:alnum:]' '_').log"
  set +e
  "$@" >"$log" 2>&1
  local code=$?
  set -e
  assert_ne "$desc" "$code"
  [ "$code" != 0 ] || note "本该拒绝，却成功了"
}

WORK="$(mktemp -d /tmp/stubd-live-dir.XXXXXX)"
trap 'rm -rf "$WORK"' EXIT

web="$WORK/web/public"
mirror="$web/satnet-stub-dist"
live="$WORK/live"
mkdir -p "$mirror"

# 两个假包 + 真哈希的清单：清单与文件必须互相对得上，否则脚本本该拒绝。
printf 'linux 字节\n' > "$mirror/stubd-9.9.9-linux-x86_64.tar.gz"
printf 'macos 字节\n' > "$mirror/stubd-9.9.9-macos-arm64.tar.gz"
sha() { sha256sum "$1" | awk '{print $1}'; }
linux_sha=$(sha "$mirror/stubd-9.9.9-linux-x86_64.tar.gz")
macos_sha=$(sha "$mirror/stubd-9.9.9-macos-arm64.tar.gz")
{
  printf '%s  stubd-9.9.9-linux-x86_64.tar.gz\n' "$linux_sha"
  printf '%s  stubd-9.9.9-macos-arm64.tar.gz\n' "$macos_sha"
} > "$mirror/stubd-9.9.9-SHA256SUMS.txt"

python3 - "$mirror" "$web/satnet-stub-manifest.json" <<'PY'
import json, sys
mirror, out = sys.argv[1], sys.argv[2]
m = {
    "version": "9.9.9",
    "generated_at": "2026-12-08T00:00:00Z",
    "default_center_url": "wss://center.example.test/satnet/tunnel",
    "download_base": "https://github.example.test/releases/download/v9.9.9/",
    "artifacts": [
        {"file": "stubd-9.9.9-linux-x86_64.tar.gz", "sha256": None, "bytes": 11},
        {"file": "stubd-9.9.9-macos-arm64.tar.gz", "sha256": None, "bytes": 12},
    ],
}
import hashlib, os
for a in m["artifacts"]:
    a["sha256"] = hashlib.sha256(open(os.path.join(mirror, a["file"]), "rb").read()).hexdigest()
json.dump(m, open(out, "w", encoding="utf-8"), ensure_ascii=False, indent=2)
PY

run "备好原地换版目录" env STUB_WEB_DIST="$web" STUB_SKIP_VERIFY=1 \
    STUB_DOWNLOAD_BASE=https://center.example.test/satnet-stub-dist/ \
    STUB_LIVE_DIR="$live" \
    bash "$PKG/mirror-manifest-to-center.sh"

# 清单：下载基址换到中心，版本号不变。
# 喂进去带尾斜杠、落到清单里必须不带尾斜杠（9e15b0b 定的写法：install 块写的是
# `{{base}}/<文件名>`，清单里留着斜杠就渲染成 `…dist//stubd-…`）。这里曾经按
# 带斜杠断言，脚本早已 rstrip —— 门禁红在测试这一侧，不是发布这一侧。
python3 - "$web/satnet-stub-manifest.json" <<'PY' || exit 1
import json, sys
m = json.load(open(sys.argv[1], encoding="utf-8"))
assert m["download_base"] == "https://center.example.test/satnet-stub-dist", m["download_base"]
assert not m["download_base"].endswith("/")
assert m["version"] == "9.9.9"
PY
assert "清单已改指中心" $?

# live 目录：清单与包成对，且包能按清单里的哈希核过去。
[ -f "$live/satnet-stub-manifest.json" ] && [ -f "$live/VERSION" ] &&
  [ "$(cat "$live/VERSION")" = "9.9.9" ]
assert "live 目录里有清单与 VERSION" $?

check=0
for f in stubd-9.9.9-linux-x86_64.tar.gz stubd-9.9.9-macos-arm64.tar.gz; do
  want=$(python3 -c "
import json,sys
m=json.load(open('$live/satnet-stub-manifest.json',encoding='utf-8'))
print(next(a['sha256'] for a in m['artifacts'] if a['file']=='$f'))")
  got=$(sha "$live/dist/$f")
  [ "$want" = "$got" ] || check=1
done
assert "live 目录里的包与清单哈希一致" $check

[ -f "$live/dist/stubd-9.9.9-SHA256SUMS.txt" ]
assert "带上校验和文件供运维复核" $?

# 没有 .tmp 残留：中途失败的半成品不该留在目录里。
[ -z "$(find "$live" -name '*.tmp' -print -quit)" ]
assert "没有 .tmp 残留" $?

# 镜像目录缺包：整次拒绝，清单也不改（停在上一版）。
rm -f "$mirror/stubd-9.9.9-macos-arm64.tar.gz"
python3 - "$web/satnet-stub-manifest.json" <<'PY'
import json, sys
p = sys.argv[1]
m = json.load(open(p, encoding="utf-8"))
m["download_base"] = "https://github.example.test/releases/download/v9.9.9/"
json.dump(m, open(p, "w", encoding="utf-8"), ensure_ascii=False, indent=2)
PY
run_fail "缺包时拒绝改写清单" env STUB_WEB_DIST="$web" STUB_SKIP_VERIFY=1 STUB_LIVE_DIR="$WORK/live2" \
    bash "$PKG/mirror-manifest-to-center.sh"
python3 - "$web/satnet-stub-manifest.json" <<'PY' || exit 1
import json, sys
m = json.load(open(sys.argv[1], encoding="utf-8"))
assert m["download_base"].startswith("https://github."), m["download_base"]
PY
assert "缺包时清单停在上一版" $?
[ ! -f "$WORK/live2/satnet-stub-manifest.json" ]
assert "缺包时不写半套 live 目录" $?

printf '\n%d 条通过，%d 条失败，%d 条跳过（跳过：真实中心机器上的 rsync 与 systemd 重载）\n' "$pass" "$fails" "$skips"
[ "$fails" = 0 ] || exit 1
