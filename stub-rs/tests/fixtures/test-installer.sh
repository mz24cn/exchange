#!/bin/sh
# 假安装器：只用来让 update.rs 的下载→校验→调用这一段在测试里跑通。
#
# 它必须认这些开关（update.rs 会传）：
#   --update --no-start [--run|--system] [--in-place --bin-path <exe> --config-path <config>]
# 并把收到的参数原样打出来 —— 测试就断言「原地升级那两条路径到了安装器手里」。
#
# 它**不装任何东西**：真替换逻辑在 install.sh，那边由 packaging/tests/install-identity.sh 测。
set -eu
printf 'fake-installer args:'
for a in "$@"; do printf ' [%s]' "$a"; done
printf '\n'
case " $* " in
  *" --update "*) ;;
  *) echo "假安装器：没收到 --update" >&2; exit 2 ;;
esac
exit 0
