#!/usr/bin/env bash
# 回归：发布脚本的版本号不能被 dist/VERSION 那个残留记号劫持。
#
# 起因（2026-12-23，发 0.1.18 时踩的）：publish-manifest{,-from-github}.sh 原来是
#   VERSION="${STUB_VERSION:-$(cat dist/VERSION || sed ... Cargo.toml)}"
# 把 dist/VERSION 排在 Cargo.toml 前面。dist/VERSION 只是「上一次本地造了哪一版」的记号，
# 而且 build.sh 当时根本不写它——仓库里那份停在 0.1.16。于是发 0.1.18 时脚本跑去 GitHub
# 找 v0.1.16 的 SHA256SUMS（404），换个仓库还可能更糟：把上一版验过体检的包当这一版发出去。
# 这条测试不联网、不需要包，只钉「谁说了算」。
set -u
ROOT_REAL="$(cd "$(dirname "$0")/../.." && pwd)"   # .../stub-rs
fail=0
pass=0
say_ok() { echo "  ok   $*"; pass=$((pass+1)); }
say_no() { echo "  FAIL $*"; fail=$((fail+1)); }

TMP="$(mktemp -d /tmp/stubd-versrc.XXXX)"
trap 'rm -rf "$TMP"' EXIT

# 造一棵假的 stub-rs 树：Cargo.toml 说 9.9.9，dist/VERSION 停在 0.1.16。
mk_tree() {   # $1=Cargo.toml 里的版本（空=没有 version 行） $2=dist/VERSION 内容（空=不存在）
  local t v m
  # 脚本里的 WEB_PUBLIC 是 "$ROOT/../new-api/web/public"，所以假根必须再套一层，
  # 那个兄弟目录才落在 TMP 里（否则测试会往 /tmp/new-api 写东西还漏清理）。
  t="$(mktemp -d "$TMP/tree.XXXX")/stub-rs"
  mkdir -p "$t/packaging" "$t/dist" "$(dirname "$t")/new-api/web/public"
  if [ -n "$1" ]; then printf 'name = "stubd"\nversion = "%s"\n' "$1" > "$t/Cargo.toml"; fi
  if [ -n "$2" ]; then printf '%s\n' "$2" > "$t/dist/VERSION"; fi
  cp "$ROOT_REAL/packaging/publish-manifest.sh" "$t/packaging/"
  cp "$ROOT_REAL/packaging/publish-manifest-from-github.sh" "$t/packaging/"
  echo "$t"
}

run_local() {   # 本地发布：没有 dist/<ver>/MANIFEST.json 时，报错里应出现它认定的版本号
  bash "$1/packaging/publish-manifest.sh" 2>&1
}
run_gh() {      # GitHub 发布：离线模式下拿不到校验和文件，报错里同样应出现版本号
  STUB_GH_OFFLINE_DIR="$TMP/nowhere" bash "$1/packaging/publish-manifest-from-github.sh" 2>&1
}
mkdir -p "$TMP/nowhere"

# 1) 残留记号比包旧：按 Cargo.toml 走
t=$(mk_tree 9.9.9 0.1.16)
out=$(run_local "$t"); rc=$?
echo "$out" | grep -q 'dist/9\.9\.9/MANIFEST\.json' \
  && say_ok "publish-manifest.sh 按 Cargo.toml 取 9.9.9（残留记号 0.1.16 没劫持）" \
  || { say_no "publish-manifest.sh 没按 Cargo.toml 出版本：$(echo "$out" | head -2)"; }
[ $rc -ne 0 ] || say_no "找不到 MANIFEST.json 却没退出非零"
echo "$out" | grep -q '0\.1\.16' \
  && say_ok "记号不一致时会明说（提示里点了 0.1.16，不是静默按新版跑）" \
  || say_no "记号不一致却没有任何提示"

t=$(mk_tree 9.9.9 0.1.16)
out=$(run_gh "$t")
echo "$out" | grep -q 'stubd-9\.9\.9-SHA256SUMS\.txt' \
  && say_ok "publish-manifest-from-github.sh 按 Cargo.toml 取 9.9.9" \
  || say_no "from-github 没按 Cargo.toml 出版本：$(echo "$out" | head -2)"

# 2) 残留记号比包新：还是按 Cargo.toml（记号只是记号，不是权威）
t=$(mk_tree 9.9.8 9.9.9)
out=$(run_local "$t")
echo "$out" | grep -q 'dist/9\.9\.8/MANIFEST\.json' \
  && say_ok "记号更新（9.9.9）也不会把发布拉离包真实版本 9.9.8" \
  || say_no "记号比包新时出版本错了：$(echo "$out" | head -2)"

# 3) 记号与包一致：不该有多余提示，也不该被 errexit 打死
t=$(mk_tree 9.9.9 9.9.9)
out=$(run_local "$t")
echo "$out" | grep -q '提示：dist/VERSION' \
  && say_no "记号一致却还唠叨" \
  || say_ok "记号一致时无提示、且脚本没被 errexit 悄悄杀掉（报错照常打出来）"
echo "$out" | grep -q 'MANIFEST\.json' \
  || say_no "记号一致时脚本静默退出（多半是 a && b && echo 撞上 set -e）"

# 4) Cargo.toml 读不出版本时，记号仍然兜底（老行为不能丢）
t=$(mk_tree "" 8.8.8)
out=$(run_local "$t")
echo "$out" | grep -q 'dist/8\.8\.8/MANIFEST\.json' \
  && say_ok "Cargo.toml 没有 version 时退回 dist/VERSION 兜底" \
  || say_no "缺 Cargo.toml 版本时没兜底：$(echo "$out" | head -2)"

# 5) 两边都没有：要人显式传，不许猜出一个空版本
t=$(mk_tree "" "")
out=$(run_local "$t")
echo "$out" | grep -q 'STUB_VERSION' \
  && say_ok "版本无从得知时直接要 STUB_VERSION，不产出空版本清单" \
  || say_no "版本无从得知时没有明确报错：$(echo "$out" | head -2)"

# 6) build.sh 会覆盖记号：以后不会再有「停在上一版」的残留
grep -q 'dist/VERSION' "$ROOT_REAL/packaging/build.sh" \
  && say_ok "build.sh 每次写 dist/VERSION（记号跟着真正构建的那版走）" \
  || say_no "build.sh 仍不写 dist/VERSION，残留记号还会再咬人"

printf '\n小结：%d 条通过，%d 条失败\n' "$pass" "$fail"
exit $([ $fail = 0 ] && echo 0 || echo 1)
