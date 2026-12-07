#!/bin/sh
# 本地清单闭环校验：
#  1) 中心服务上的 /satnet-stub-manifest.json 返回 200 且是有效 JSON、含 5 个平台
#  2) 清单引用的每个包 URL 可达（GitHub release 资产 + 中心自带的离线镜像两条路）
#  3) 页面上的安装命令用的是出厂中心地址 wss://x.ei.ac.cn/satnet/tunnel，而不是占位符
TMPD=$(mktemp -d -t manifest-serve.XXXXXX)
export TMPD
trap 'rm -rf "$TMPD"' EXIT
BASE="${STUB_CENTER_URL:-http://127.0.0.1:3002}"
WEB="${STUB_WEB_DIR:-$(cd "$(dirname "$0")/../../../new-api/web" && pwd)}"
fails="$TMPD/fails"
: > "$fails"
say_ok() { printf '  ok   %s\n' "$1"; }
say_no() { printf '  FAIL %s\n' "$1"; echo x >> "$fails"; }

code=$(curl -s -o "$TMPD/m.json" -w '%{http_code}' "$BASE/satnet-stub-manifest.json")
[ "$code" = 200 ] && say_ok "清单 HTTP 200" || say_no "清单 HTTP $code"

python3 - > "$TMPD/urls.txt" 2>"$TMPD/m.err" <<PY
import json, os
d = json.load(open(os.path.join(os.environ["TMPD"], "m.json")))
arts = d.get('artifacts', [])
want = {'linux-x86_64', 'linux-arm64', 'windows-x86_64', 'macos-x86_64', 'macos-arm64'}
got = {a['target'] for a in arts}
assert got == want, f'平台不齐: {sorted(got)}'
assert all(a.get('sha256') and a.get('bytes', 0) > 0 for a in arts), '缺 sha256/bytes'
assert d.get('default_center_url') == 'wss://x.ei.ac.cn/satnet/tunnel', d.get('default_center_url')
print('OKJSON')
for a in arts:
    print(a['target'], a['file'])
PY
if grep -q '^OKJSON$' "$TMPD/urls.txt"; then
  say_ok "JSON 有效、5 个平台、sha256/bytes 齐全、default_center_url=wss://x.ei.ac.cn/satnet/tunnel"
else
  say_no "清单内容校验: $(head -2 "$TMPD/m.err" | tr '\n' ' ')"
fi

# 版本先取出来：下面既用它拼 GitHub release 的 URL，也用它找镜像里的校验和文件
ver=$(python3 - <<'PY'
import json, os
print(json.load(open(os.path.join(os.environ["TMPD"], "m.json")))["version"])
PY
)
grep -E '^[a-z]+[-_a-z0-9]+ ' "$TMPD/urls.txt" > "$TMPD/pairs.txt"
while read -r tgt f; do
  # GitHub 的匿名下载跳转偶发限流/抖动（curl 会给出 000），重试三次再判定：
  # 实测同一条 URL 会 200 / 000 / 200 交替出现，一次重试不够稳定。
  g=000
  # 版本跟着清单走，不写死 v0.1.0：写死之后每发一版，这里都会稳定报「release 资产 404」，
  # 那看起来像发布坏了，其实是测试自己指着旧版。仓库可用 STUB_GH_REPO 覆盖；
  # 离线或 GitHub 抖动时用 STUB_SKIP_GH=1 只检中心镜像。
  if [ "${STUB_SKIP_GH:-0}" = "1" ]; then
    g=skip
  else
    for try in 1 2 3; do
      g=$(curl -sL -m 30 -o /dev/null -w '%{http_code}' -r 0-0 "https://github.com/${STUB_GH_REPO:-mz24cn/exchange}/releases/download/v${ver}/$f")
      case "$g" in 200|206) break;; esac
      [ "$try" != 3 ] && sleep 5
    done
  fi
  l=$(curl -s -m 20 -o /dev/null -w '%{http_code}' -r 0-0 "$BASE/satnet-stub-dist/$f")
  case "$g" in skip) say_ok "release 资产 $tgt（STUB_SKIP_GH=1 跳过）";; 200|206) say_ok "release 资产可达 $tgt ($g)";; *) say_no "release 资产 $tgt -> $g";; esac
  case "$l" in 200|206) say_ok "中心镜像可达 $tgt ($l)";; *) say_no "中心镜像 $tgt -> $l";; esac
done < "$TMPD/pairs.txt"

# 离线镜像那份校验和文件：必须取得到，且逐条与清单一致（内网那条路全靠它验包）
scode=$(curl -s -o "$TMPD/sums.txt" -w '%{http_code}' "$BASE/satnet-stub-dist/stubd-$ver-SHA256SUMS.txt")
if [ "$scode" = 200 ] && python3 - <<'PY'
import json, os, re
d = json.load(open(os.path.join(os.environ["TMPD"], "m.json")))
sums = {}
for line in open(os.path.join(os.environ["TMPD"], "sums.txt"), encoding="utf-8"):
    m = re.match(r"^([0-9a-f]{64})\s+\S*?([\w.+-]+)$", line.strip())
    if m:
        sums[m.group(2)] = m.group(1)
bad = [a["file"] for a in d["artifacts"] if sums.get(a["file"]) != a["sha256"]]
if bad:
    print("  不一致: " + " ".join(bad))
raise SystemExit(1 if bad or len(sums) != len(d["artifacts"]) else 0)
PY
then
  say_ok "镜像里的 SHA256SUMS.txt（$ver）与清单逐条一致"
else
  say_no "镜像里的 SHA256SUMS.txt 缺失或与清单不一致（HTTP $scode）"
fi
# 真下载一个包回来重算哈希：清单里的 sha256 必须是这份字节
first=$(head -1 "$TMPD/pairs.txt" | cut -d' ' -f2)
want=$(python3 - "$first" <<'PY'
import json, os, sys
d = json.load(open(os.path.join(os.environ["TMPD"], "m.json")))
print(next(a["sha256"] for a in d["artifacts"] if a["file"] == sys.argv[1]))
PY
)
curl -s -m 90 -o "$TMPD/pkg" "$BASE/satnet-stub-dist/$first"
if [ -s "$TMPD/pkg" ] && [ "$(sha256sum "$TMPD/pkg" | cut -d' ' -f1)" = "$want" ]; then
  say_ok "从中心下载的包重算 SHA-256 与清单一致（$first）"
else
  say_no "从中心下载的包重算 SHA-256 与清单不符（$first）"
fi

rel=$(cd "$WEB" && grep -rl 'x\.ei\.ac\.cn/satnet/tunnel' dist/static/js 2>/dev/null | head -1 | sed 's|^dist||')
[ -n "$rel" ] && say_ok "本地产物中含出厂中心地址的 chunk: $rel" || say_no "本地产物里找不到出厂中心地址"
chunk=$(curl -s "$BASE$rel")
printf '%s' "$chunk" | grep -q 'x\.ei\.ac\.cn/satnet/tunnel' \
  && say_ok "服务器上同一 chunk 也带 wss://x.ei.ac.cn/satnet/tunnel" || say_no "服务端 chunk 缺中心地址"
printf '%s' "$chunk" | grep -q '<wss://your-center' && say_no "页面里还有占位中心地址" || say_ok "页面/产物里没有 <wss://your-center 占位符"

n=$(wc -l < "$fails" | tr -d ' ')
printf '\n检查失败: %s\n' "$n"
[ "$n" = 0 ]
