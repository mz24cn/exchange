#!/usr/bin/env bash
# 回归：packaging/prune-dist.sh 只清老包，且永远不动「清单正在用的那一版」。
#
# 起因（2026-12-31）：中心 dist/ 从 0.1.3 攒到 287M（22 版），中心机根分区 90%。
# 清目录这种脚本的失败方式很难看——删掉当前版等于把首页链接指向 404，删错排序
# （0.1.9 比 0.1.10 新）等于把新版删了留着旧的。这里不联真机，全在临时目录里判。
set -u
ROOT_REAL="$(cd "$(dirname "$0")/../.." && pwd)"   # .../stub-rs
PRUNE="$ROOT_REAL/packaging/prune-dist.sh"
fail=0
pass=0
say_ok() { echo "  ok   $*"; pass=$((pass+1)); }
say_no() { echo "  FAIL $*"; fail=$((fail+1)); }

TMP="$(mktemp -d /tmp/stubd-prune.XXXX)"
trap 'rm -rf "$TMP"' EXIT

# 一棵假 dist：五个版本 + 清单/VERSION/运维备份 + 一个不带版本号的包名
mk_dist() {   # $1=清单里的版本（空=不给清单）
  local d v f
  d="$(mktemp -d "$TMP/dist.XXXX")"
  for v in 0.1.3 0.1.9 0.1.10 0.1.30 0.1.31; do
    for f in "stubd-$v-linux-x86_64-install.sh" "stubd-$v-windows-x86_64-install.ps1"; do
      : > "$d/$f"
    done
    : > "$d/stubd-$v-SHA256SUMS.txt"
  done
  : > "$d/stubd-latest-install.sh"          # 不带版本号：不该被当成包删
  printf '0.1.31\n' > "$d/VERSION"
  printf 'x\n' > "$d/satnet-stub-manifest.json.bak-0.1.22"
  if [ -n "$1" ]; then
    printf '{"version":"%s","artifacts":[{"file":"stubd-%s-linux-x86_64-install.sh"}]}\n' "$1" "$1" > "$d/manifest.json"
    echo "$d"
  else
    echo "$d"
  fi
}
left() { ls -1 "$1" | sed -nE 's/^stubd-([0-9]+\.[0-9.]+)-.*/\1/p' | sort -uV | tr '\n' ' '; }

# 1) 留最近两版，且版本按数字排（0.1.9 比 0.1.10 老）
d=$(mk_dist 0.1.31)
STUB_PRUNE_KEEP=2 bash "$PRUNE" "$d" "$d/manifest.json" >"$TMP/out1" 2>&1 \
  || say_no "prune 正常清理却退出非零：$(head -3 "$TMP/out1")"
got=$(left "$d")
[ "$got" = "0.1.30 0.1.31 " ] \
  && say_ok "留最近两版（0.1.30 0.1.31），0.1.9 没有被当成比 0.1.10 新" \
  || say_no "留下的版本不对：${got}（要 0.1.30 0.1.31）"

# 2) 清单在用的版本永远留：清单指回 0.1.9 时，那一版不能被删
d=$(mk_dist 0.1.9)
STUB_PRUNE_KEEP=2 bash "$PRUNE" "$d" "$d/manifest.json" >"$TMP/out2" 2>&1
left "$d" | grep -q '0\.1\.9' \
  && say_ok "清单指向旧版时那一版被保住（回滚不会指向 404）" \
  || say_no "清单在用的 0.1.9 被删了：$(left "$d")"
grep -q '清单在用' "$TMP/out2" \
  && say_ok "被保住时会明说原因，不是静默少删" \
  || say_no "保住了清单版本却没解释"

# 3) 不带版本号的文件一律不碰
d=$(mk_dist 0.1.31)
STUB_PRUNE_KEEP=2 bash "$PRUNE" "$d" >/dev/null 2>&1
[ -f "$d/stubd-latest-install.sh" ] && [ -f "$d/VERSION" ] && [ -f "$d/satnet-stub-manifest.json.bak-0.1.22" ] \
  && say_ok "VERSION、清单备份、不带版本号的包名都没被删" \
  || say_no "清包时顺手删了不该删的文件"

# 4) 幂等：第二次跑不该再删，也不该报错
d=$(mk_dist 0.1.31)
STUB_PRUNE_KEEP=2 bash "$PRUNE" "$d" "$d/manifest.json" >/dev/null 2>&1
out2=$(STUB_PRUNE_KEEP=2 bash "$PRUNE" "$d" "$d/manifest.json" 2>&1) \
  && echo "$out2" | grep -q '≤ 保留' \
  && say_ok "第二次跑说「版本数 ≤ 保留」就收工（幂等）" \
  || say_no "第二次跑不幂等：$(echo "$out2" | head -2)"

# 5) STUB_PRUNE_KEEP=0 是预演，不是「一个都不留」
d=$(mk_dist 0.1.31)
STUB_PRUNE_KEEP=0 bash "$PRUNE" "$d" "$d/manifest.json" >"$TMP/out5" 2>&1 \
  || say_no "预演模式退出非零"
[ "$(left "$d")" = "0.1.3 0.1.9 0.1.10 0.1.30 0.1.31 " ] \
  && say_ok "STUB_PRUNE_KEEP=0 只打印会删什么，不动文件" \
  || say_no "预演模式真删了东西"
grep -q '会删' "$TMP/out5" \
  && say_ok "预演有「会删」输出（不然等于静默什么都不做）" \
  || say_no "预演没有任何输出"

# 6) 空目录 / 没包可删：不报错
e=$(mktemp -d "$TMP/empty.XXXX")
bash "$PRUNE" "$e" >/dev/null 2>&1 \
  && say_ok "空目录不报错（首次部署的 dist 就是这个样子）" \
  || say_no "空目录让 prune 退出非零"
# 7) 参数乱给要挡：KEEP 不是数字、目录不存在
STUB_PRUNE_KEEP=x bash "$PRUNE" "$e" >/dev/null 2>&1 \
  && say_no "STUB_PRUNE_KEEP=x 没有挡下来" \
  || say_ok "STUB_PRUNE_KEEP 非数字直接拒绝"
bash "$PRUNE" "$TMP/不存在" >/dev/null 2>&1 \
  && say_no "目录不存在却退出零" \
  || say_ok "目录不存在直接拒绝"

# 8) 发布链真的会调它：mirror 脚本收尾清中心镜像目录与原地换版目录
grep -q 'prune-dist.sh' "$ROOT_REAL/packaging/mirror-manifest-to-center.sh" \
  && say_ok "mirror-manifest-to-center.sh 收尾调用 prune（每次发版自动清）" \
  || say_no "mirror 脚本没接 prune，dist 又会攒回去"

printf '\n小结：%d 条通过，%d 条失败\n' "$pass" "$fail"
exit $([ $fail = 0 ] && echo 0 || echo 1)
