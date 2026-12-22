#!/usr/bin/env bash
# 回归：`set -euo pipefail` + 「可选读取」= 静默死亡。
# 起因（2026-12-23）：mirror-manifest-to-center.sh 里
#   localv=$(cat "$ROOT/dist/VERSION" 2>/dev/null || ls "$ROOT/dist" 2>/dev/null | sort -V | tail -1)
# 从 GitHub release 发布时本地根本没有 dist/：ls 失败 -> pipefail 把管道判为失败 ->
# 赋值语句失败 -> errexit 让脚本一声不响退出（连报错都没有，只留 bash -x 里一行 localv=）。
# 同类写法在 workflow 的 plan step 也炸过一次（gh 在 release 不存在时退出码 1）。
# 这条测试不需要包、不需要网络，只钉住写法本身。
set -u
fail=0

# 1) 老写法必须炸（否则说明测试环境没复现出前提）
if bash -euo pipefail -c '
  ROOT=$(mktemp -d)
  localv=$(cat "$ROOT/dist/VERSION" 2>/dev/null || ls "$ROOT/dist" 2>/dev/null | sort -V | tail -1)
  echo "还活着 localv=$localv"
' >/dev/null 2>&1; then
  echo "  FAIL 老写法竟然没炸：测试前提不成立"; fail=1
else
  echo "  OK   老写法在非零处死掉（正是它咬人的方式）"
fi

# 2) 修好的写法必须活
if bash -euo pipefail -c '
  ROOT=$(mktemp -d)
  localv=$(cat "$ROOT/dist/VERSION" 2>/dev/null || ls "$ROOT/dist" 2>/dev/null | sort -V | tail -1 || true)
  [ -z "$localv" ] || exit 3
' >/dev/null 2>&1; then
  echo "  OK   显式 || true 之后，无 dist/ 也不再杀脚本"
else
  echo "  FAIL 修好的写法还是退了"; fail=1
fi

# 3) 脚本里不能再留这种「管道收尾、无兜底」的可选读取
bad=$(grep -n '2>/dev/null | sort -V | tail -1)' packaging/mirror-manifest-to-center.sh || true)
if [ -n "$bad" ]; then
  echo "  FAIL 还有未兜底的可选读取：$bad"; fail=1
else
  echo "  OK   可选读取都带 || true"
fi

[ $fail = 0 ] && echo "全部通过" || echo "有失败"
exit $fail
