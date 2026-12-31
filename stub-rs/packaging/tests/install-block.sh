#!/usr/bin/env bash
# 回归：清单里的安装说明（install 块）与产物一致，前端解析它时按「会被写坏」防。
#
# 为什么要有这条（2026-12-31，发 0.1.31 时踩的）：首页那段命令原来是前端按包名拼的。
# 清单换成自解压包、镜像里还是旧前端时，页面给的是 `tar xzf stubd-0.1.31-*.tar.gz` ——
# 那个名字已经不发，点了 404。说明进清单以后，版本 / 下载路径 / 文案是同一份数据，
# 新的失败方式就变成「文案指着一个不存在的包」——这里两头对掉它。
set -u
ROOT_REAL="$(cd "$(dirname "$0")/../.." && pwd)"   # .../stub-rs
export GEN="$ROOT_REAL/packaging/install-block.py"
HARNESS="$ROOT_REAL/packaging/tests/home_install_commands.js"
WEB_PUBLIC="${STUB_WEB_DIST:-$ROOT_REAL/../new-api/web/public}"
LIVE="${STUB_LIVE_MANIFEST:-$WEB_PUBLIC/satnet-stub-manifest.json}"
REL_TS="$ROOT_REAL/../new-api/web/src/features/home/lib/stub-release.ts"
fail=0
pass=0
say_ok() { echo "  ok   $*"; pass=$((pass+1)); }
say_no() { echo "  FAIL $*"; fail=$((fail+1)); }
summary() { printf '\n小结：%d 条通过，%d 条失败\n' "$pass" "$fail"; exit $([ "$fail" = 0 ] && echo 0 || echo 1); }

TMP="$(mktemp -d /tmp/stubd-instblock.XXXX)"
trap 'rm -rf "$TMP"' EXIT
[ -f "$GEN" ] || { say_no "找不到 $GEN"; summary; }

# 交叉校验：说明里点到的包必须在 artifacts 里；artifacts 里每个包（校验和除外）
# 也得被某段说明提到 —— 表里能下载却没一处交代，等于少写一段说明。
cat > "$TMP/xcheck.py" <<'PY'
import json, os, re, subprocess, sys
mf = sys.argv[1]
block = json.loads(subprocess.check_output(["python3", os.environ["GEN"], mf]))
m = json.load(open(mf, encoding="utf-8"))
files = {(a.get("file") or a.get("artifact") or "") for a in (m.get("artifacts") or [])}
files.discard("")
bad, mentioned = [], set()
for p, b in block.items():
    for line in b["lines"]:
        for name in re.findall(r"stubd-[0-9][^\s'\"<>]*", line):
            if name not in files:
                bad.append("%s: 说明里的 %s 不在 artifacts" % (p, name))
            mentioned.add(name)
for f in sorted(files):
    if f.endswith(".txt"):
        continue
    if f not in mentioned:
        bad.append("包 %s 在表里能下载，三段说明里却没有一处提到它" % f)
open(sys.argv[2], "w", encoding="utf-8").write(json.dumps(block, ensure_ascii=False))
for x in bad:
    print("  .. " + x, file=sys.stderr)
sys.exit(1 if bad else 0)
PY

# ---------------------------------------------------------------------------
# 1) 仓库里那份真清单：三段都在，且与产物互指得上
# ---------------------------------------------------------------------------
if [ -f "$LIVE" ]; then
  python3 "$TMP/xcheck.py" "$LIVE" "$TMP/gen.json" \
    && say_ok "真清单：说明 ↔ 产物互相指得上（没有不存在的包，也没有包没人提）" \
    || say_no "真清单：说明与产物对不上（详情见上）"
  for p in linux windows macos; do
    python3 -c "import json,sys; d=json.load(open(sys.argv[1],encoding='utf-8')); sys.exit(0 if '$p' in d else 1)" "$TMP/gen.json" \
      && say_ok "真清单生成出 $p 的 install 块" \
      || say_no "真清单少了 $p 的 install 块"
  done
  grep -q '"install"' "$LIVE" \
    && say_ok "清单文件里已经带 install 键（发布脚本会写进去）" \
    || say_no "清单里没有 install 键：publish/mirror 没接上生成步骤"
else
  echo "  ..   没有 ${LIVE}，跳过真清单这一组"
fi

# ---------------------------------------------------------------------------
# 2) 模板按包名后缀选，不按版本号比：回滚清单时说明要跟着回去
# ---------------------------------------------------------------------------
cat > "$TMP/legacy.json" <<'JSON'
{
  "version": "0.1.30",
  "download_base": "https://x.ei.ac.cn/satnet-stub-dist/",
  "artifacts": [
    {"target": "linux-x86_64", "file": "stubd-0.1.30-linux-x86_64.tar.gz"},
    {"target": "linux-arm64", "file": "stubd-0.1.30-linux-arm64.tar.gz"},
    {"target": "windows-x86_64", "file": "stubd-0.1.30-windows-x86_64.zip"},
    {"target": "macos-arm64", "file": "stubd-0.1.30-macos-arm64.tar.gz"},
    {"target": "macos-x86_64", "file": "stubd-0.1.30-macos-x86_64.tar.gz"}
  ]
}
JSON
python3 "$GEN" "$TMP/legacy.json" > "$TMP/legacy-block.json"
grep -q 'tar xzf' "$TMP/legacy-block.json" \
  && say_ok "tar.gz 产物 -> 说明还是解包那套（回滚 0.1.30 不会教用户 bash 一个 .sh）" \
  || say_no "0.1.30 清单生成的说明里没有 tar xzf"
grep -q 'Expand-Archive' "$TMP/legacy-block.json" \
  && say_ok "Windows zip 产物 -> Expand-Archive 那套" \
  || say_no "zip 产物生成的 Windows 说明不对"
grep -q -- '-install\.sh' "$TMP/legacy-block.json" \
  && say_no "0.1.30 的说明里出现了自解压才有的 -install.sh" \
  || say_ok "0.1.30 的说明里没有自解压字样"
grep -q 'Intel macs' "$TMP/legacy-block.json" \
  && say_ok "macOS 两个架构都在 -> Intel 那版在注释里给出" \
  || say_no "缺 Intel macs 那条注释"

cat > "$TMP/semi.json" <<'JSON'
{
  "version": "0.2.0",
  "download_base": "",
  "artifacts": [
    {"target": "linux-x86_64", "file": "stubd-0.2.0-linux-x86_64-install.sh"},
    {"target": "windows-x86_64", "file": "stubd-0.2.0-windows-x86_64-install.ps1"}
  ]
}
JSON
python3 "$GEN" "$TMP/semi.json" > "$TMP/semi-block.json"
grep -q '"linux"' "$TMP/semi-block.json" && grep -q '"windows"' "$TMP/semi-block.json" \
  && ! grep -q '"macos"' "$TMP/semi-block.json" \
  && say_ok "只发两个平台就只生成两段（不凭空补一个没有包的平台）" \
  || say_no "半套清单生成了不该有的平台块"
grep -q '{{base}}' "$TMP/semi-block.json" \
  && say_ok "占位符留着：download_base 是 mirror 脚本在生成之后才改写的" \
  || say_no "install 块把下载地址写死了，mirror 改 base 就白改"
grep -q 'arm64' "$TMP/semi-block.json" \
  && say_no "没有 arm64 产物却在说明里提它" \
  || say_ok "没有的架构不会出现在注释里（arm64 那半句是产物在才写）"

# 3) 只有校验和文件：不要凭空长出说明
echo '{"version":"1.0.0","artifacts":[{"target":"linux-x86_64","file":"stubd-1.0.0-SHA256SUMS.txt"}]}' > "$TMP/onlysums.json"
[ "$(python3 "$GEN" "$TMP/onlysums.json")" = "{}" ] \
  && say_ok "只有校验和文件时生成空块（不给用户一段没有包的命令）" \
  || say_no "只有 SHA256SUMS 的清单也生成了 install 块"
# 3b) 尾斜杠：这条不是为好看。清单里 download_base 带不带尾斜杠，抄出来的命令不一样——
# 前端 parseStubInstall 会 rstrip（a20f75b 起，配了测试），所以带斜杠**在线上不会坏**；
# 但任何照抄文案的脚本 / 运维手工拼串都会拼出 //。于是把 base 定成不带尾斜杠，
# 并在生成处钉一条：占位符后面出现两个斜杠就是写错了，别让它进清单。
cat > "$TMP/slash.py" <<'PYS'
import json, sys, importlib, os
sys.path.insert(0, os.path.dirname(os.path.abspath(os.environ["GEN"])))
ib = importlib.import_module("install-block")
base = {"version": "1.2.3",
        "artifacts": [{"target": "linux-x86_64",
                       "file": "stubd-1.2.3-linux-x86_64-install.sh",
                       "sha256": "x", "bytes": 1}]}
# 生成处正常一份，再改一行文案模拟写错占位符
good = ib.block(dict(base, download_base="https://d.test/stub-dist"))
if "//" in good["linux"]["lines"][0].replace("https://", ""):
    print("GOOD_HAS_SLASH2"); raise SystemExit(0)
ib.selfextract_lines_orig = ib.selfextract_lines
def broken(p, main, other, _o=ib.selfextract_lines_orig):
    ls = _o(p, main, other); ls[0] = "curl -LO {{base}}//" + main; return ls
ib.selfextract_lines = broken
try:
    ib.block(dict(base, download_base="https://d.test/stub-dist"))
    print("BAD_NOT_CAUGHT")
except AssertionError:
    print("BAD_CAUGHT")
# 尾斜杠的 base 不该被误杀（前端会去斜杠，这里也 rstrip 过再代）
ib.selfextract_lines = ib.selfextract_lines_orig
tail = ib.block(dict(base, download_base="https://d.test/stub-dist/"))
print("TAIL_OK" if "{{base}}/" in tail["linux"]["lines"][0] else "TAIL_BROKE")
PYS
python3 "$TMP/slash.py" > "$TMP/slash.out" 2>"$TMP/slash.err" || cat "$TMP/slash.err"
grep -q BAD_CAUGHT "$TMP/slash.out"   && say_ok "占位符后两个斜杠：生成处直接拒绝（这条断言不是摆设）"   || say_no "占位符后两个斜杠没被拦下：$TMP/slash.out"
grep -q TAIL_OK "$TMP/slash.out"   && say_ok "download_base 带尾斜杠：不误杀生成（前端 rstrip，数据侧由 mirror 去掉）"   || say_no "带尾斜杠的 base 把生成搞挂了"


# ---------------------------------------------------------------------------
# 4) 前端那侧：占位符填对、坏数据按规则裁、老清单走内置兜底
# ---------------------------------------------------------------------------
if [ -f "$REL_TS" ]; then
  python3 - "$REL_TS" > "$TMP/parse.js" <<'PY'
import re, sys
src = open(sys.argv[1], encoding="utf-8").read()
# 锚点带一个换行：只按「文本第一次出现」定位时，注释里提一次常量名就会撞上 ——
# 上一轮取出来的第一行是「const INSTALL_MAX_LINES` -> `」，那是解释锚点的注释本身。
i = src.index("\nconst INSTALL_MAX_LINES")
j = src.index("\nexport function parseStubManifest")
if j < i:
    sys.exit("锚点顺序不对：parseStubInstall 应在 parseStubManifest 之前")
body = src[i:j]
# 只去类型标注；去不干净就报错，别悄悄 eval 一段被截坏的代码
body = re.sub(r"^export ", "", body, flags=re.M)
# 锚点区里的类型声明要整块删掉：只删标注不删 `type X = {...}` 的话，剩下的
# `type X = { short?; }` 不是合法 JS，node eval 报的语法错看着像前端坏了。
# 两条规则都得开 MULTILINE —— 只认字符串开头的 `^type` 时，第二、第三个类型声明
# 会留着，报错点离真因隔着几十行。
body = re.sub(r"^type \w+ = \{.*?\}\n\n", "", body, flags=re.M | re.S)
# 这两条的顺序有意义：先吃 `as Record<...>` 这种带尖括号的，再兜底删 `as 大写类型`。
# 反过来写的话，兜底那条只吃掉 `as Record`，把 `<string, unknown>` 留在原地，
# 接着下面「片段里还有 < 就是没处理干净」就报「拒绝 eval」—— 看着像前端换了语法，
# 其实只是这里自己把标注拆坏了。
body = re.sub(r"\bas\s+Record<[^>]*>", "", body)       # as Record<string, unknown>
body = re.sub(r"\bas\s+[A-Z]\w*", "", body)
body = re.sub(r":\s*\{[^{}]*\}", "", body)            # 内联对象参数类型
body = re.sub(r"\)\s*:\s*\w+\s+is\s+\w+\s*=>", ") =>", body)   # (l): l is string =>
body = re.sub(r":\s*(string|number|boolean|unknown)(\[\])?", "", body)
body = re.sub(r":\s*StubInstallBlock(\[\])?", "", body)
if "<" in body or re.search(r"\binterface\b|\bis\s+\w+|:\s*[A-Z]\w*", body):
    # 三元里的 `: id` 是小写，不会被上面吃掉；剩下 `: 大写` 就是没处理掉的标注
    sys.exit("取出的片段里还有没处理掉的 TS 语法，拒绝 eval")
sys.stdout.write(body)
PY
  if [ $? -eq 0 ] && [ -s "$TMP/parse.js" ]; then
    node -e '
const fs = require("fs");
const f = new Function(fs.readFileSync(process.argv[1], "utf8") + "\nreturn parseStubInstall;")();
const vals = { base: "https://x.test/satnet-stub-dist/", center: "wss://x.test/satnet/tunnel", version: "9.9.9" };
let bad = 0;
const no = (m) => { console.log("  FAIL " + m); bad++; };
const ok = (m) => { console.log("  ok   " + m); };

if (f(undefined, vals).length !== 0) no("老清单（无 install 键）没有回空数组");
else ok("老清单（无 install 键）回空数组，前端用内置那套命令");

const a = f({ linux: { short: "Linux", title: "T", lines: ["curl -LO {{base}}/x", "--center {{center}}", "v={{version}}"] } }, vals);
if (a.length !== 1 || !a[0].lines[0].includes(vals.base) || !a[0].lines[1].includes(vals.center) || !a[0].lines[2].includes("v=9.9.9"))
  no("占位符没填对：" + JSON.stringify(a[0] && a[0].lines));
else ok("{{base}} / {{center}} / {{version}} 按清单填掉");

const b = f({ linux: { lines: ["ok", 42, null, "", "   ", {}] }, windows: null, macos: { lines: [] } }, vals);
if (b.length !== 1 || b[0].lines.length !== 1 || b[0].lines[0] !== "ok")
  no("非字符串 / 空行 / 空块没有按规则丢掉：" + JSON.stringify(b));
else ok("非字符串、空行、空块丢掉（清单是数据目录里的文件，按会被写坏来防）");

const c = f({ linux: { lines: Array.from({ length: 200 }, (x, i) => "line " + i) } }, vals);
if (c[0].lines.length > 60) no("行数没有封顶");
else ok("行数封顶 60：有人把整个 README 贴进清单也不会撑爆首页");

const d = f({ linux: { lines: ["x".repeat(5000)] } }, vals);
if (d[0].lines[0].length > 400) no("行长没有封顶");
else ok("单行封顶 400 字符");

const many = {};
for (let i = 0; i < 20; i++) many["p" + i] = { lines: ["l"] };
if (f(many, vals).length > 8) no("平台块数量没有封顶");
else ok("平台块封顶 8 个");

const e = f({ freebsd: { lines: ["pkg install stubd"] } }, vals);
if (e.length !== 1 || e[0].id !== "freebsd") no("未知平台键被吞了");
else ok("未知平台键留着（将来真加 freebsd，下载表里有那行就该有那段说明）");
process.exit(bad ? 1 : 0);
' "$TMP/parse.js" && say_ok "前端解析 install 块：占位符、裁剪、封顶都按预期" \
      || say_no "前端解析 install 块不符合预期"
  else
    say_no "取不出 parseStubInstall（锚点或 TS 语法变了）"
  fi
else
  echo "  ..   没有 ${REL_TS}，跳过前端这一组"
fi

# ---------------------------------------------------------------------------
# 5) 打包侧那条 e2e 取的是同一份文案，不是抄本
# ---------------------------------------------------------------------------
if [ -f "$LIVE" ] && [ -f "$HARNESS" ]; then
  if node "$HARNESS" --dump "$TMP/harness-linux.sh" --platform linux --from-manifest "$LIVE" >/dev/null 2>"$TMP/harness.err"; then
    python3 -c '
import json, os, subprocess, sys
mf, dumped = sys.argv[1], sys.argv[2]
block = json.loads(subprocess.check_output(["python3", os.environ["GEN"], mf]))["linux"]["lines"]
base = json.load(open(mf, encoding="utf-8")).get("download_base", "").rstrip("/")
# 期望值也按前端那条规则去尾斜杠 —— 不这么写的话，清单里多个尾斜杠就会变成
# 「harness 与生成物不一致」这种看不出所以然的失败
want = [l.replace("{{base}}", base) for l in block]
got = open(dumped, encoding="utf-8").read().rstrip("\n").split("\n")
if got != want:
    for a, b in list(zip(want, got)) + [(x, None) for x in want[len(got):]]:
        print("  .. 差: 生成=%r 取到=%r" % (a, b))
    sys.exit(1)
' "$LIVE" "$TMP/harness-linux.sh" \
      && say_ok "harness --from-manifest 取到的 = install-block.py 的生成物（同一份文案）" \
      || say_no "harness 取到的文案与生成物不一致"
    say_ok "home_install_commands.js 能从清单取 linux 那段"
    # harness 的**代入规则**也得和前端一致：parseStubInstall 填 {{base}} 前会去尾斜杠
    # （stub-release.ts:150，配了测试）。harness 以前只照抄了占位符、漏了这条，
    # 于是它装的脚本里是 //，而用户抄到的是一条斜杠 —— 测的 URL 和用的 URL 不是一个。
    python3 - "$LIVE" "$TMP/slash-mf.json" "$TMP/slash-h.sh" "$HARNESS" <<'PYS'
import json, os, subprocess, sys
live, mfout, dumpout, harness = sys.argv[1:5]
mf = json.load(open(live, encoding="utf-8"))
mf["download_base"] = (mf.get("download_base") or "").rstrip("/") + "/"
json.dump(mf, open(mfout, "w", encoding="utf-8"), ensure_ascii=False)
subprocess.check_call(["node", harness, "--dump", dumpout, "--platform", "linux",
                       "--from-manifest", mfout])
body = open(dumpout, encoding="utf-8").read()
bad = [l for l in body.splitlines() if "//" in l.split("://", 1)[-1]]
if bad:
    for l in bad[:3]:
        print("  .. 带尾斜杠的 base 让 harness 拼出两斜杠: %s" % l)
    sys.exit(1)
PYS
    [ $? -eq 0 ] && say_ok "harness 代入规则跟前端一致：base 带尾斜杠也拼不出 //" \
      || say_no "harness 的代入规则和前端不一样（尾斜杠）：测的 URL 不是用户抄的那条"
  else
    say_no "harness --from-manifest 取不到 linux 段：$(head -2 "$TMP/harness.err")"
  fi
fi

summary
