#!/usr/bin/env bash
# 清 dist 目录里的老包，只留最近 STUB_PRUNE_KEEP（默认 2）个版本。
#
#   ./packaging/prune-dist.sh <目录> [<清单.json>]
#   STUB_PRUNE_KEEP=3 ./packaging/prune-dist.sh /opt/new-api/data/satnet-stub/dist
#   STUB_PRUNE_KEEP=0 ... # 不清，只打印会删什么
#
# 为什么留 2 版而不是 1 版：docs/07 §1.2 的回滚办法是把上一版的清单换回去 ——
# 前提是上一版的包还在。留 1 版的「回滚」等于把链接指向已删的文件：清单里的哈希
# 都对得上，文件却 404，比不回去还糟。
#
# 为什么不无限留：中心 dist/ 从 0.1.3 攒到过 287M（22 版），中心机根分区已经 90%。
# 老包也不是「唯一副本」——发布出去的版本在 GitHub release 里都还在。
#
# 只删 stubd-<版本>-* 这种带版本号的包名；其它文件一律不碰（清单、VERSION、
# 运维自己放的备份都在里面）。带版本号的判断也顺带挡住了把 latest/ 之类当包删掉。
set -euo pipefail

KEEP="${STUB_PRUNE_KEEP:-2}"
DIR="${1:-}"
MANIFEST="${2:-}"

[ -n "$DIR" ] && [ -d "$DIR" ] || { echo "用法: $0 <dist 目录> [<清单.json>]（目录不存在：${DIR:-未给}）" >&2; exit 1; }
printf '%s' "$KEEP" | grep -Eq '^[0-9]+$' || { echo "STUB_PRUNE_KEEP 要是不负整数，现在是：$KEEP" >&2; exit 1; }

# 清单引用的版本永远留：先删包再换清单会做出「清单指向 404」的状态，
# 先换清单再清又把当前版删了。两边都挡住。
keep_re=""
if [ -n "$MANIFEST" ] && [ -f "$MANIFEST" ]; then
  keep_re=$(python3 -c '
import json,sys
m=json.load(open(sys.argv[1],encoding="utf-8"))
names=[(a.get("file") or a.get("artifact") or "") for a in (m.get("artifacts") or m.get("targets") or [])]
vers={m.get("version") or ""}
for n in names:
    parts=n.split("-")
    if len(parts)>2: vers.add(parts[1])
print("|".join(sorted(v for v in vers if v)))
' "$MANIFEST")
fi

cd "$DIR"
# ls 在这个目录不存在该模式时非零；pipefail 会把整条管道判失败，显式兜住
vers=$(ls -1 2>/dev/null | sed -nE 's/^stubd-([0-9]+\.[0-9.]+)-.*/\1/p' | sort -uV || true)
if [ -z "$vers" ]; then
  echo "  ${DIR}：没有 stubd-<版本>-* 这种包，不清"
  exit 0
fi

total=$(printf '%s\n' "$vers" | wc -l | tr -d ' ')
if [ "$total" -le "$KEEP" ]; then
  echo "  ${DIR}：${total} 个版本 ≤ 保留 ${KEEP}，不清"
  exit 0
fi

drop=$(printf '%s\n' "$vers" | head -n "$((total - KEEP))")
freed=0
for v in $drop; do
  if [ -n "$keep_re" ] && printf '%s' "$v" | grep -Eq "^($keep_re)$"; then
    echo "  留（清单在用）：stubd-$v-*"
    continue
  fi
  bytes=$(du -cb stubd-"$v"-* 2>/dev/null | tail -1 | cut -f1)
  n=$(ls -1 stubd-"$v"-* 2>/dev/null | wc -l | tr -d ' ')
  if [ "$KEEP" = "0" ]; then
    echo "  会删：stubd-$v-*（$n 个，$bytes 字节）"
    continue
  fi
  rm -f stubd-"$v"-*
  freed=$((freed + ${bytes:-0}))
  echo "  删：stubd-$v-*（$n 个，$(numfmt --to=iec "${bytes:-0}" 2>/dev/null || echo "${bytes}B")）"
done

if [ "$KEEP" != "0" ]; then
  left=$(ls -1 2>/dev/null | sed -nE 's/^stubd-([0-9]+\.[0-9.]+)-.*/\1/p' | sort -uV | tr '\n' ' ')
  echo "  ${DIR}：留下 ${left% }（释放 $(numfmt --to=iec "$freed" 2>/dev/null || echo "${freed}B")）"
fi
