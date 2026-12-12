#!/usr/bin/env bash
# ps1-lint.sh 的用例：Windows 那份 .ps1 是要在中文 Windows 的 Windows PowerShell 5.1
# 上跑的，而开发机（Linux / PowerShell 7）永远不复现——0.1.6 的首装就是死在这里
# （报的是 ) } < 的语法错，脚本字节却一个没坏）。所以这道门禁本身必须能被真实产物
# 证伪：用例 5 直接拿随包的 install-service.ps1 剥掉 BOM，必须报错且报出「凭空多出的
# 定界符」，否则扫描器就成了摆设。
#
#   ./packaging/tests/ps1-encoding.sh
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"      # stub-rs/
LINT="$ROOT/packaging/ps1-lint.sh"
[ -f "$LINT" ] || { echo "找不到 $LINT"; exit 2; }

PASS=0; FAIL=0; SKIP=0
ok()   { printf '  ok   %s\n' "$1"; PASS=$((PASS+1)); }
bad()  { printf '  FAIL %s\n' "$1"; FAIL=$((FAIL+1)); }
skip() { printf '  --   跳过 %s：%s\n' "$1" "$2"; SKIP=$((SKIP+1)); }

if ! command -v python3 >/dev/null 2>&1 || ! python3 -c 'import sys' >/dev/null 2>&1; then
  echo "要 python3（门禁靠它做 CP936 模拟）"; exit 2
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/stubd-ps1enc.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

run() { bash "$LINT" "$@" >/tmp/ps1enc.out 2>&1; return $?; }

# —— 1. 纯 ASCII：有没有 BOM 都不该拦 ——
printf '$ErrorActionPreference = "Stop"\nWrite-Host "done"\n' > "$WORK/ascii.ps1"
if run "$WORK/ascii.ps1"; then ok "纯 ASCII 无 BOM → 过"; else bad "纯 ASCII 无 BOM 被拦了：$(cat /tmp/ps1enc.out)"; fi
printf '\xef\xbb\xbf$ErrorActionPreference = "Stop"\n' > "$WORK/ascii-bom.ps1"
if run "$WORK/ascii-bom.ps1"; then ok "纯 ASCII 带 BOM → 过"; else bad "纯 ASCII 带 BOM 被拦了"; fi

# —— 2. 中文 + BOM：正解 ——
printf '\xef\xbb\xbf# 把桩装成开机常驻\nFail "需要管理员权限（请用管理员 PowerShell 重跑）"\n' > "$WORK/cn-bom.ps1"
if run "$WORK/cn-bom.ps1"; then ok "中文 + UTF-8 BOM → 过"; else bad "中文带 BOM 竟然不过：$(cat /tmp/ps1enc.out)"; fi

# —— 3. 中文无 BOM：必须拦，并说明为什么 ——
printf '# 把桩装成开机常驻\nFail "需要管理员权限（请用管理员 PowerShell 重跑）"\n' > "$WORK/cn-nobom.ps1"
if run "$WORK/cn-nobom.ps1"; then
  bad "中文无 BOM 竟然放过（这才是 0.1.6 的死法）"
else
  grep -q 'BOM' /tmp/ps1enc.out && ok "中文无 BOM → 拦下并提到 BOM" || bad "拦下了但没说 BOM：$(cat /tmp/ps1enc.out)"
fi

# —— 4. BOM 之后不是合法 UTF-8：拦（不能拿 BOM 当免检金牌）——
printf '\xef\xbb\xbf# \xff\xfe \xe4\x00 bad bytes\n' > "$WORK/broken.ps1"
if run "$WORK/broken.ps1"; then bad "BOM 后非法 UTF-8 竟然放过"; else ok "BOM 后非法 UTF-8 → 拦下"; fi

# —— 5. 拿真实产物证伪：随包的 install-service.ps1 剥掉 BOM 必须报错，
#       且报错里要出现「凭空多出的定界符」——这正是用户看到的语法错根因 ——
SRC="$ROOT/packaging/windows/install-service.ps1"
if [ ! -f "$SRC" ]; then
  skip "真实产物证伪" "没有 $SRC"
else
  python3 -c "
import sys
b = open(sys.argv[1],'rb').read()
if b.startswith(b'\xef\xbb\xbf'): b = b[3:]
open(sys.argv[2],'wb').write(b)
" "$SRC" "$WORK/stripped.ps1" || bad "剥 BOM 失败（python 出错了）"
  if run "$WORK/stripped.ps1"; then
    bad "剥掉 BOM 的真实脚本竟然过门禁（扫描器恒真）"
  else
    grep -Eq '定界符|CP936' /tmp/ps1enc.out \
      && ok "真实脚本剥 BOM → 拦下并报出误读后果" \
      || bad "拦下了但没给出误读证据：$(cat /tmp/ps1enc.out)"
  fi
  # 带 BOM 的原样必须过：谁以后用编辑器重存丢了 BOM，这里就红。
  if run "$SRC"; then ok "仓库里的 install-service.ps1 带 BOM → 过"; else bad "仓库里的 install-service.ps1 过不了门禁：$(cat /tmp/ps1enc.out)"; fi
fi

# —— 6. 多文件里坏一个：非 0 且指名道姓（不能只报总数）——
if run "$WORK/cn-bom.ps1" "$WORK/cn-nobom.ps1"; then
  bad "一好一坏竟然整体通过"
else
  grep -q 'cn-nobom.ps1' /tmp/ps1enc.out && ok "批量检查点名了坏的那个" || bad "失败了却没说是哪个文件：$(cat /tmp/ps1enc.out)"
fi

# —— 7. 文件不存在：非 0（不能静默当成通过）——
if run "$WORK/nope-does-not-exist.ps1"; then bad "文件不存在却返回 0"; else ok "文件不存在 → 非 0"; fi

# —— 8. PATH 里塞一个假 python3（安装类测试就这么干）：要报错而不是放过 ——
FAKE="$WORK/fakebin"; mkdir -p "$FAKE"
printf '#!/bin/sh\nexit 1\n' > "$FAKE/python3"; chmod +x "$FAKE/python3"
OUT="$(PATH="$FAKE:$PATH" bash "$LINT" "$WORK/cn-bom.ps1" 2>&1)"; RC=$?
if [ "$RC" -ne 0 ] && printf '%s' "$OUT" | grep -q 'python3'; then
  ok "假 python3（exit 1）→ 明确报错，不当成通过"
else
  bad "假 python3 时行为不对（rc=${RC}）：$(printf '%s' "$OUT" | head -2)"
fi

# —— 9. 第二个 BOM 落在正文里：必须拦。PowerShell 只认文件开头那一个 U+FEFF，多出来的
#       当非法字符当场 parse 失败；来源通常是「给已带 BOM 的文件又补一次 EF BB BF」——
#       本轮改脚本头注释的补丁脚本自己就补出过第二个，所以这条得是门禁而不是运气。
python3 -c "
import sys
b = open(sys.argv[1], 'rb').read()
if not b.startswith(b'\xef\xbb\xbf'):
    b = b'\xef\xbb\xbf' + b
open(sys.argv[2], 'wb').write(b'\xef\xbb\xbf' + b)
" "$WORK/cn-bom.ps1" "$WORK/double-bom.ps1" || bad "造双 BOM 失败（python 出错了）"
if run "$WORK/double-bom.ps1"; then
  bad "双 BOM 竟然放过（PowerShell 5.1 会按非法字符报错）"
else
  grep -q 'U+FEFF' /tmp/ps1enc.out && ok "双 BOM → 拦下并点出 U+FEFF 在正文里" || bad "拦下了但没说 U+FEFF：$(cat /tmp/ps1enc.out)"
fi

# —— 10. 恰好一个 BOM 的正常文件不能被这条误伤 ——
if run "$WORK/cn-bom.ps1"; then ok "单 BOM 正常文件仍过（新闸门不误伤）"; else bad "单 BOM 正常文件被误伤：$(cat /tmp/ps1enc.out)"; fi

rm -f /tmp/ps1enc.out
printf '\nps1-encoding: %d passed, %d failed, %d skipped\n' "$PASS" "$FAIL" "$SKIP"
[ "$FAIL" -eq 0 ] || exit 1
