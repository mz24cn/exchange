#!/bin/sh
# 本地清单闭环校验：
#  1) 中心服务上的 /satnet-stub-manifest.json 返回 200 且是有效 JSON、含 5 个平台
#  2) 清单引用的每个包 URL 可达（GitHub release 资产 + 中心自带的离线镜像两条路）
#  3) 出厂中心烘在桩包里（首页命令不带 --center 的前提），前端不写死中心地址，也不出现占位符
TMPD=$(mktemp -d -t manifest-serve.XXXXXX)
export TMPD
trap 'rm -rf "$TMPD"' EXIT
# 站点基址（清单和镜像都在这个 host 上）。别复用 STUB_CENTER_URL：那个名字在
# build.rs / publish-manifest*.sh 里是**烘进桩二进制/写进清单的 wss:// 中心地址**，
# 在这里却是 https 站点根 —— 同名两义，export 一次就会让 manifest-offline 抱怨
# 「default_center_url 不像 ws(s)」，更糟的是 build.rs 认这个变量，将来 cargo 重建时
# 会把一条 https 站点地址烘成默认中心。
BASE="${STUB_SITE_URL:-http://127.0.0.1:3002}"
WEB="${STUB_WEB_DIR:-$(cd "$(dirname "$0")/../../../new-api/web" && pwd)}"
fails="$TMPD/fails"
: > "$fails"
say_ok() { printf '  ok   %s\n' "$1"; }
say_no() { printf '  FAIL %s\n' "$1"; echo x >> "$fails"; }
skips="$TMPD/skips"
: > "$skips"
say_skip() { printf '  skip %s\n' "$1"; echo x >> "$skips"; }

code=$(curl -s -o "$TMPD/m.json" -w '%{http_code}' "$BASE/satnet-stub-manifest.json")
[ "$code" = 200 ] && say_ok "清单 HTTP 200" || say_no "清单 HTTP $code"

python3 - > "$TMPD/urls.txt" 2>"$TMPD/m.err" <<PY
import json, os
d = json.load(open(os.path.join(os.environ["TMPD"], "m.json")))
arts = d.get('artifacts', [])
got = {a['target'] for a in arts}
want = {'linux-x86_64', 'linux-arm64', 'windows-x86_64', 'macos-x86_64', 'macos-arm64'}
# 平台可以缺，但必须**写在清单里**：not_buildable_here 里点名 + 给原因，首页才会显示
# 一行「这版没做出来」。凭空少一行（0.1.18 的 macOS 就是这种情况：Linux 出不了 Mach-O，
# 要等 mac runner）比整份清单缺失更难被发现——用户只会当成「这个中心没有 mac 版」。
skipped = {s.get('target') for s in d.get('not_buildable_here', [])}
assert got | skipped == want, f'平台不齐也没写明: 有包={sorted(got)} 声明缺={sorted(skipped)}'
assert skipped <= want, f'清单里声明了不认识的平台: {sorted(skipped - want)}'
for s in d.get('not_buildable_here', []):
    assert (s.get('reason') or '').strip(), f'{s.get("target")} 被跳过却没写原因'
assert all(a.get('sha256') and a.get('bytes', 0) > 0 for a in arts), '缺 sha256/bytes'
assert d.get('default_center_url') == 'wss://x.ei.ac.cn/satnet/tunnel', d.get('default_center_url')

# 安装说明也搬到清单里了，那就得**在线**验它自己：说明里点了个不存在的包名、或者
# 某个有包的平台压根没说明，前端都会照常渲染出一段装不上的命令 —— 而这份清单是
# 不用重新出镜像就能换的，比编译进前端的兜底少了一道「镜像里就是对的」保证。
base = (d.get('download_base') or '').rstrip('/')
assert base.startswith('https://') or base.startswith('http://'), f'download_base 不是 URL: {base}'
ins = d.get('install') or {}
assert set(ins) <= {'linux', 'macos', 'windows'}, f'install 里有不认识的键: {sorted(set(ins) - {"linux","macos","windows"})}'
for plat, blk in ins.items():
    lines = blk.get('lines') or []
    assert 0 < len(lines) <= 60, f'{plat} 的 install 行数异常: {len(lines)}'
    assert all(0 < len(l) <= 400 for l in lines), f'{plat} 的 install 有超长行'
    # 行里是 {{base}} / {{center}} 占位符，**不写死域名**：换中心域名时只改清单顶层那两个
    # 字段（download_base / default_center_url），文案不用跟着改，也不会漏改一处。
    assert any('{{base}}' in l for l in lines), f'{plat} 的 install 没有从 {{{{base}}}} 下载的行'
    # 代一遍值再看：base 带尾斜杠时 {{base}}/<文件> 就是 //。前端 parseStubInstall 自己
    # 会 rstrip（线上不会坏），但这份清单同时被人抄进脚本、贴进文档 —— 数据本身该是
    # 不带尾斜杠的那份。这条查的是**线上这份**，不是生成处（生成处由 install-block.sh 查）。
    dbase = d.get('download_base') or ''
    assert not dbase.endswith('/'), f'download_base 带尾斜杠（{dbase!r}）：抄出来的命令会是 //'
    for l in lines:
        filled = l.replace('{{base}}', dbase).replace('{{center}}', d.get('default_center_url') or '')
        tail = filled.split('://', 1)[-1] if '://' in filled else filled
        assert '//' not in tail, f'{plat} 的 install 行代完值出现两斜杠: {l}'
if ins:
    for a in arts:
        plat = a['target'].split('-')[0]
        blk = ins.get(plat)
        assert blk, f'{a["target"]} 有包但 install 里没有 {plat}'
        assert any(a['file'] in l for l in blk['lines']), f'install({plat}) 里没有 {a["file"]}'
else:
    # 没有 install 键**不算坏**：0.1.30 及以前的清单就是这个形状，首页用的是编译进前端的
    # 那套命令。但那条路只对「镜像认识这种包格式」成立 —— 回滚到旧清单时正好是这种状态
    # （旧清单 + 新镜像，或新清单 + 旧镜像都可能对不上），所以这里明着喊一声，
    # 让跑测试的人自己去核对镜像里那套说明认不认这些包名。
    print('NOTE-NO-INSTALL')
print('OKJSON')
for a in arts:
    print(a['target'], a['file'])
PY
if grep -q '^NOTE-NO-INSTALL$' "$TMPD/urls.txt"; then
  say_skip "这份清单没有 install 键：首页那几行命令来自镜像编译时那套，本测试证不了它认这批包名"
fi
if grep -q '^OKJSON$' "$TMPD/urls.txt"; then
  say_ok "JSON 有效、五个平台要么有包要么在 not_buildable_here 里写明、sha256/bytes 齐全、default_center_url 正确"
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
      # 跟到 objects.githubusercontent.com 那一跳偶尔 000（这台机器对那个域名时通时不通），
      # 但 github.com 自己回的 302 已经证明「这个 release 里有这个资产」——缺资产时它回 404。
      # 字节对不对由下面的镜像 sha 复核，不靠这里。
      r=$(curl -s -m 20 -o /dev/null -w '%{http_code}' "https://github.com/${STUB_GH_REPO:-mz24cn/exchange}/releases/download/v${ver}/$f")
      case "$r" in 302|301) g=$r; break;; esac
      [ "$try" != 3 ] && sleep 5
    done
  fi
  l=$(curl -s -m 20 -o /dev/null -w '%{http_code}' -r 0-0 "$BASE/satnet-stub-dist/$f")
  # GitHub 那条要分清两种「没拿到」：**404/403 是真缺资产**（这个 release 里没有它），
  # 而 000 只是这台开发机到 objects.githubusercontent.com 够不着 —— 中心镜像那份可达时，
  # 用户装的是镜像那份，GitHub 通不通不该把整条链判死（这台机器实测同一 URL 会 206/000 交替）。
  # 但也不能一声不吭：跳过的条数最后要打印出来，全跳过了还「0 失败」是自欺。
  case "$g" in
    skip) say_ok "release 资产 ${tgt}（STUB_SKIP_GH=1 跳过）";;
    200|206|301|302) say_ok "release 资产可达 $tgt ($g)";;
    403|404) say_no "release 资产 ${tgt} -> ${g}：这个 release 里没有这个资产";;
    *)
      case "$l" in
        200|206) say_skip "release 资产 ${tgt} 这台机器够不着（${g}）；中心镜像那份可达 (${l})，字节由下面的 sha 复核兜"
          ;;
        *) say_no "release 资产 ${tgt} -> ${g}，中心镜像也不可达（${l}）：两头都没包";;
      esac
      ;;
  esac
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
  say_ok "镜像里的 SHA256SUMS.txt（${ver}）与清单逐条一致"
else
  say_no "镜像里的 SHA256SUMS.txt 缺失或与清单不一致（HTTP ${scode}）"
fi
# 真下载一个包回来重算哈希：清单里的 sha256 必须是这份字节。
# 0.1.31 起 pairs.txt 里第一个可能是 windows 的 -install.ps1，也可能是历史 tar.gz。
# 挑包有个先后：下面「出厂中心地址烘在哪」那条只能在 Linux 上真解开看，所以优先挑
# 能 --unpack 的自解压 .sh（老清单没有就退回 tar.gz / 第一行），别一上来挑个 .ps1 然后
# 报「解不开」——那不是发布坏了，是测试自己指错了文件。
first=$(awk '$2 ~ /-install\.sh$/ {print $2; exit}' "$TMPD/pairs.txt")
[ -n "$first" ] || first=$(awk '$2 ~ /\.tar\.gz$/ {print $2; exit}' "$TMPD/pairs.txt")
[ -n "$first" ] || first=$(head -1 "$TMPD/pairs.txt" | cut -d' ' -f2)
want=$(python3 - "$first" <<'PY'
import json, os, sys
d = json.load(open(os.path.join(os.environ["TMPD"], "m.json")))
print(next(a["sha256"] for a in d["artifacts"] if a["file"] == sys.argv[1]))
PY
)
curl -s -m 90 -o "$TMPD/pkg" "$BASE/satnet-stub-dist/$first"
if [ -s "$TMPD/pkg" ] && [ "$(sha256sum "$TMPD/pkg" | cut -d' ' -f1)" = "$want" ]; then
  say_ok "从中心下载的包重算 SHA-256 与清单一致（${first}）"
else
  say_no "从中心下载的包重算 SHA-256 与清单不符（${first}）"
fi

# 中心地址现在只有一个来源：出厂默认烘在桩二进制里（config.rs 的 DEFAULT_CENTER_URL），
# 清单里的 default_center_url 是给人看的声明，首页命令不带 --center。于是这两条检查换了方向：
#   1) 刚从中心下载的那个包里，确实烘着出厂中心地址 —— 页面省略 --center 的前提；
#   2) 前端产物里不再自己写死中心地址 —— 两处各写一遍迟早对不上。
# （以前这里查的是「首页那个 chunk 带 wss://x.ei.ac.cn/satnet/tunnel」，那是命令块里
#   每次都拼 --center 的副产品；命令块简化后那条断言就不再是需求了。）
rm -rf "$TMPD/pkgx"
# 自解压 .sh 不是 tar，`tar xzf` 打不开它（报的不是「没烘中心地址」而是「不像 gzip」，
# 容易把人带偏）；外壳自己有 --unpack，就用它，顺带真的验了一次外壳能解包。
# 注意别提前 mkdir：外壳对**已存在**的目标目录是直接拒的（防止把包混进用户已有目录），
# 测试先把目录建出来就会吃到「目标目录已存在」，看着像发布坏了、其实是测试自己指的。
case "$first" in
  *-install.sh) bash "$TMPD/pkg" --unpack "$TMPD/pkgx" >/dev/null 2>&1 \
                  || { echo "  （自解压外壳 --unpack 失败：${first}）" >&2; } ;;
  *.zip) mkdir -p "$TMPD/pkgx"; unzip -qq -o "$TMPD/pkg" -d "$TMPD/pkgx" ;;
  *) mkdir -p "$TMPD/pkgx"; tar xzf "$TMPD/pkg" -C "$TMPD/pkgx" ;;
esac
if grep -arl 'x\.ei\.ac\.cn/satnet/tunnel' "$TMPD/pkgx" >/dev/null 2>&1; then
  say_ok "下载的包里烘着出厂中心地址（${first}），首页可以不带 --center"
else
  say_no "下载的包里找不到出厂中心地址（${first}）：页面省略 --center 就不成立"
fi
hard=$(cd "$WEB" && grep -rl 'x\.ei\.ac\.cn/satnet/tunnel' dist/static/js 2>/dev/null | head -1)
[ -z "$hard" ] && say_ok "前端产物不写死中心地址（单一来源在桩二进制/清单里）" \
  || say_no "前端产物里还写死着中心地址：$hard"
entry=$(curl -s -m 60 "$BASE/" | grep -oE 'static/js/index\.[a-f0-9]+\.js' | head -1)
echunk=$(curl -s -m 90 "$BASE/$entry")
printf '%s' "$echunk" | grep -q '<wss://your-center' && say_no "服务端产物里还有占位中心地址" \
  || say_ok "服务端产物（${entry}）里没有 <wss://your-center 占位符"

n=$(wc -l < "$fails" | tr -d ' ')
s=$(wc -l < "$skips" | tr -d ' ')
printf '\n检查失败: %s，跳过: %s\n' "$n" "$s"
[ "$n" = 0 ]
