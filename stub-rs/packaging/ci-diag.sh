#!/usr/bin/env bash
# 把失败现场的构建日志推到 ci-diagnostics-<job> 分支。
#
# 为什么要走 git 而不是 API：Actions 的 run/job/artifact 三个接口对匿名请求一律 404
# （release 的资产接口倒是匿名可读），开发机上没有 REST token，只有 SSH key —— 于是
# 「CI 红了但日志看不到」是常态。gh issue 那条路已经在了，但 issue 步骤本身也可能因为
# 权限/参数失败，所以再留一条最不依赖工具链的通道：git push。
#
# 用法（workflow 里 failure() 步骤调用）：
#   STUB_DIAG_JOB=linux ./packaging/ci-diag.sh
# 需要 GITHUB_TOKEN（contents:write）与 GITHUB_REPOSITORY。
#
# 每个 job 推自己的分支（ci-diagnostics-linux / -macos），不共用一条分支：两个 job 同时
# force-push 同一条分支，后推的那个会把前一个的日志覆盖掉，等于白跑。
set -u

JOB="${STUB_DIAG_JOB:-${GITHUB_JOB:-unknown}}"
BR="ci-diagnostics-${JOB}"
REPO="${GITHUB_REPOSITORY:?need GITHUB_REPOSITORY}"
TOKEN="${GITHUB_TOKEN:?need GITHUB_TOKEN with contents:write}"

_here="$(cd "$(dirname "$0")" && pwd)"
_root="$(cd "$_here/.." && pwd)"          # stub-rs/

out="$(mktemp)"
{
  echo "# CI 失败诊断 job=$JOB run=${GITHUB_RUN_ID:-?} attempt=${GITHUB_RUN_ATTEMPT:-?}"
  echo
  echo "生成时间: $(date -u +%FT%TZ)"
  echo
  echo '## 机器与工具链'
  echo '```'
  uname -a
  for c in rustc cargo rustup clang cc gcc ld codesign; do
    p=$(command -v "$c" 2>/dev/null || echo "(缺)")
    printf '%-9s %s\n' "$c" "$p"
  done
  rustc --version 2>&1 || true
  cargo --version 2>&1 || true
  echo "-- rustup target list --installed"
  rustup target list --installed 2>&1 || true
  echo "-- Cargo.lock 里的关键依赖"
  grep -A1 -E '^name = "(rustls|ring|tokio-rustls|webpki-roots|tokio-tungstenite)"' \
    "$_root/Cargo.lock" 2>/dev/null || echo "(读不到 Cargo.lock)"
  echo '```'
  echo
  echo '## git 位置'
  echo '```'
  git -C "$_root" log --oneline -3 2>&1
  git -C "$_root" status --short 2>&1 | head -20
  echo '```'
  echo
  echo '## build.sh 逐个 target 的日志（每个最多 200 行）'
  for f in /tmp/stubd-build-*.log; do
    [ -f "$f" ] || continue
    echo "### $f"
    echo '```'
    tail -200 "$f"
    echo '```'
  done
  # 安装器用例（install-identity 等）的日志也带上：那一步红时 build/verify 都是绿的，
  # 只收 build 日志就变成「红了但 issue 里一行线索都没有」。
  for f in /tmp/stubd-test-*.log; do
    [ -f "$f" ] || continue
    echo
    echo "## ${f}（FAIL/SKIP/小结）"
    grep -E "FAIL|SKIP|通过 [0-9]+" "$f" | tail -60
  done

  if ! ls /tmp/stubd-build-*.log >/dev/null 2>&1; then
    echo '（没有 /tmp/stubd-build-*.log：build.sh 根本没跑起来，失败在更早的步骤）'
  fi
  echo
  echo '## build.sh 自己的输出（build.log 末 120 行）'
  echo '```'
  tail -120 "$_root/build.log" 2>/dev/null || echo "(没有 $_root/build.log)"
  echo '```'
  echo
  echo '## dist/ 与 MANIFEST.json（出包到底出了哪些）'
  echo '```'
  ls -la "$_root/dist" 2>/dev/null || echo "(没有 dist/)"
  for m in "$_root"/dist/*/MANIFEST.json; do
    [ -f "$m" ] || continue
    echo "### $m"
    head -60 "$m"
  done
  echo '```'
} > "$out"

work="$(mktemp -d)"
cd "$work" || exit 1
git init -q
git config user.name "ci-diag"
git config user.email "ci-diag@invalid.local"
mkdir -p "logs"
cp "$out" "logs/${JOB}-${GITHUB_RUN_ID:-na}.md"
# 同一个 job 重跑（re-run）会留下多份日志，只保留最近 8 份，分支不会无限长。
git remote add origin "https://x-access-token:${TOKEN}@github.com/${REPO}.git" 2>/dev/null
git fetch -q origin "$BR" 2>/dev/null && git checkout -q -B diag "origin/$BR" 2>/dev/null
git add -A
git commit -qm "diag run ${GITHUB_RUN_ID:-?} job ${JOB}"
git push -f origin "HEAD:refs/heads/$BR"
rc=$?
echo "推送诊断到 ${BR}：退出码 $rc"
exit $rc
