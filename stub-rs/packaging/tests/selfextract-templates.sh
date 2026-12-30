#!/usr/bin/env bash
# 自解压外壳的模板与生成器必须是同一版：make-selfextract.sh 替换的每个占位符，
# 两个模板里都得出现。
#
# 为什么单独一条测试：占位符缺一个，错误只在**打包那一步**才炸，而本机跑不到那条路 ——
# 这台 Linux 上 arm64 链不动 ring、Windows 侧没有 pwsh、macOS 出不了 Mach-O。
# 0.1.31 那次就是这么漏的：win-wrapper.ps1 里没有 @FMT@，本机 windows 目标先编译失败，
# 这个错误根本没机会出现；CI 上 windows 编译过了，才报
# 「模板 win-wrapper.ps1 里找不到占位符 @FMT@ —— 生成器和模板不是一版」。
# 静态核对不需要交叉工具链，本机就能钉住。
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
SE_DIR="$(cd "$HERE/../selfextract" && pwd)"
GEN="$SE_DIR/make-selfextract.sh"
PASS=0; FAIL=0; SKIP=0
ok()   { PASS=$((PASS+1)); printf '  ok   %s\n' "$1"; }
bad()  { FAIL=$((FAIL+1)); printf '  FAIL %s\n' "$1"; }
skip() { SKIP=$((SKIP+1)); printf '  skip %s（%s）\n' "$1" "$2"; }

[ -f "$GEN" ] || { echo "找不到生成器 $GEN" >&2; exit 1; }

# 生成器替换表里的占位符（"@Xxx@": ...），不是靠猜：从代码里读。
PH="$(grep -oE '"@[A-Z]+@"' "$GEN" | sort -u | tr -d '"')"
[ -n "$PH" ] || { echo "从 $GEN 里没读到占位符表 —— 生成器写法变了，这条测试要跟着改" >&2; exit 1; }
echo "生成器声明的占位符: $(printf '%s ' $PH)"

# @ROOT@ 允许被替换成空串（zip 载荷是铺平的），但模板里必须出现这个占位符。
for tpl in unix-wrapper.sh win-wrapper.ps1; do
  f="$SE_DIR/$tpl"
  if [ ! -f "$f" ]; then
    skip "$tpl 存在" "仓库里没有这个模板"
    continue
  fi
  missing=""
  for p in $PH; do
    grep -qF -- "$p" "$f" || missing="$missing $p"
  done
  if [ -z "$missing" ]; then
    ok "$tpl 覆盖全部占位符（$(echo $PH | wc -w) 个）"
  else
    bad "$tpl 缺占位符:$missing —— 打包时才炸，且本机常常跑不到那条路"
  fi
done

# 两个模板不能同时缺自检锚点：外壳靠「标记恰好出现一次」判断载荷段完整。
for tpl in unix-wrapper.sh win-wrapper.ps1; do
  f="$SE_DIR/$tpl"
  [ -f "$f" ] || continue
  if grep -q "__STUBD_PAYLOAD_" "$f"; then
    ok "$tpl 带载荷段标记锚点"
  else
    bad "$tpl 不带 __STUBD_PAYLOAD_* 锚点：外壳没法自检载荷段"
  fi
done

# 外壳选错格式要拦得住（CI 那次的另一半教训：windows 载荷是 zip，unix 外壳是 tar.gz）。
grep -q 'PKG_FMT=' "$SE_DIR/unix-wrapper.sh" && ok "unix 外壳声明载荷格式（PKG_FMT）" \
  || bad "unix 外壳没有 PKG_FMT"
grep -q 'PkgFmt = "@FMT@"' "$SE_DIR/win-wrapper.ps1" && ok "win 外壳声明载荷格式（PkgFmt）" \
  || bad "win 外壳没有 PkgFmt"

echo
echo "通过 ${PASS}，失败 ${FAIL}，跳过 ${SKIP}"
[ "$FAIL" = 0 ]
