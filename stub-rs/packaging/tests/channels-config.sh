#!/usr/bin/env bash
# [[channels]]（一段 = 一路上游 = 一条中心渠道）的运行时用例（Linux 上跑，用 debug 构建的桩）。
#
#   ./packaging/tests/channels-config.sh
#
# 这个脚本钉的是**身份边界**，而身份边界只能在真进程里钉：
#   1) link_secret 认的是**桩**（这台机器 / 这条隧道），**不是渠道**。一台桩写几段都只有一枚
#      身份，中心那边是一条节点档案挂 N 条渠道。段里写 link_secret / secret_file 换不来第二条
#      档案，只换来一个「以为有两条」的运维 —— 所以必须**停**，不能警告后继续跑；
#   2) 既然不带身份，就不该在配置目录里落下任何 channels/<id>.key —— 那是替 provider 建了他
#      从没要过的节点；
#   3) 改名升级（engine_base / [[engines]] → [[channels]]）前后身份不变、台账主文件不变；
#   4) 台账按渠道分文件（append 写，两路往同一文件追加会交错行，事后对不上「这一笔当时为什么慢」）；
#   5) [[channels]] 与 [[engines]] 并存是写法错误（同一件事两种写法会静默吞掉一段）；
#   6) 渠道 id 会被中心原样带回请求帧、也当台账文件名用：非法字符只能清洗、不能炸启动。
#
# 单测看得到解析出来的结构，看不到落盘与否、退出码、以及「身份到底几枚」。故有此脚本。
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.."; pwd)                      # stub-rs/
BIN="$ROOT/target/debug/stubd"
PASS=0
FAIL=0

step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }
ok()   { PASS=$((PASS+1)); printf '  \033[32mok\033[0m %s\n' "$*"; }
bad()  { FAIL=$((FAIL+1)); printf '  \033[31mFAIL\033[0m %s\n' "$*"; }

has() {
  if printf '%s' "$OUT" | grep -qF -- "$2"; then ok "$1"; else
    bad "$1（没找到：$2）"
    printf '%s\n' "$OUT" | sed 's/^/     | /' | head -30
  fi
}
hasnt() {
  if printf '%s' "$OUT" | grep -qF -- "$2"; then
    bad "$1（不该出现：$2）"
    printf '%s\n' "$OUT" | grep -nF -- "$2" | head -5 | sed 's/^/     | /'
  else ok "$1"; fi
}

if [ ! -x "$BIN" ]; then
  step "没有 debug 构建，先编一个"
  ( cd "$ROOT" && cargo build --offline --quiet ) || { echo "构建失败"; exit 1; }
fi

D=$(mktemp -d)
trap 'rm -rf "$D"' EXIT

# ------------------------------------------------------------------
step "两段 [[channels]]：一台桩一枚身份，两条渠道，两本台账"
cat > "$D/two.toml" <<'EOF'
center_url = "wss://center.invalid/ws"
link_secret = "shared_top_level_secret_for_test"
name = "本机"

[[channels]]
id = "local"
base = "http://127.0.0.1:8080/v1"

[[channels]]
id = "vendor"
name = "邻居的机器"
base = "https://vendor.invalid/v1"
EOF
OUT=$("$BIN" --config "$D/two.toml" --print-engines 2>&1)
has "两段都在" "channels=2"
has "第一段顶到最前" "channel=local"
has "第二段排在后面" "channel=vendor"
has "身份是桩级、只有一枚" "identity=stub(2 路渠道, 1 枚 link_secret)"
has "写明这是渠道写法" "channels_form=[[channels]]"
has "第一段顶到了 name" "name=本机"
has "第二段用自己的展示名" "name=邻居的机器"
if printf '%s' "$OUT" | grep -qE 'channel=vendor[^\n]*name=本机'; then bad "第二段继承了节点级 name"; else ok "第二段不继承节点级 name"; fi
has "第一段用默认账本" "/ledger.jsonl"
has "第二段自己的账本" "ledger.vendor.jsonl"
hasnt "不该有『生成身份』这回事" "identity=generated"
hasnt "不该有『身份文件』这回事" "identity=key file"
hasnt "不该提渠道身份文件" "channels/"
hasnt "不该把顶层身份值打出来" "shared_top_level_secret_for_test"
[ ! -e "$D/channels" ] && ok "配置目录里没有 channels/（渠道不带身份）" || bad "配置目录里冒出了 channels/"

# ------------------------------------------------------------------
step "段里写 link_secret / secret_file → 拒绝启动并说清为什么"
for key in link_secret secret_file; do
  cat > "$D/id-$key.toml" <<EOF
center_url = "wss://center.invalid/ws"
link_secret = "shared_top_level_secret_for_test"

[[channels]]
id = "local"
base = "http://127.0.0.1:8080/v1"

[[channels]]
id = "vendor"
$key = "this_should_not_be_here_at_all"
base = "https://vendor.invalid/v1"
EOF
  OUT=$("$BIN" --config "$D/id-$key.toml" --self-check 2>&1); RC=$?
  [ "$RC" -ne 0 ] && ok "$key 写在渠道段里退非 0" || bad "$key 写在渠道段里竟然退 0"
  has "$key 那条报错点明身份在桩级" "渠道不带身份"
  has "$key 那条教人去起两个桩" "两个桩进程"
  hasnt "$key 那条不回显密钥值" "this_should_not_be_here_at_all"
  [ ! -e "$D/channels" ] && ok "$key 这条没落身份文件" || bad "$key 这条落了 channels/"
done

# ------------------------------------------------------------------
step "改名升级：单 engine_base 原样改成一段 [[channels]]，身份与台账都不动"
cat > "$D/old.toml" <<'EOF'
center_url = "wss://center.invalid/ws"
link_secret = "shared_top_level_secret_for_test"
name = "本机"
engine_base = "http://127.0.0.1:8080/v1"
EOF
cat > "$D/new.toml" <<'EOF'
center_url = "wss://center.invalid/ws"
link_secret = "shared_top_level_secret_for_test"
name = "本机"

[[channels]]
base = "http://127.0.0.1:8080/v1"
EOF
OUT=$("$BIN" --config "$D/old.toml" --print-engines 2>&1)
has "旧写法只有一路" "channels=1"
has "旧写法身份也是桩级" "identity=stub(1 路渠道, 1 枚 link_secret)"
has "旧写法是一路引擎写法" "channels_form=engine_base"
has "旧写法台账就是默认文件" "/ledger.jsonl"
hasnt "旧写法不落身份文件" "channels/"
OUT=$("$BIN" --config "$D/new.toml" --print-engines 2>&1)
has "改名后还是一路" "channels=1"
has "改名后身份仍是那一枚" "identity=stub(1 路渠道, 1 枚 link_secret)"
has "改名后台账不换文件" "/ledger.jsonl"
[ ! -d "$D/channels" ] && ok "改名这条不建 channels/ 目录" || bad "改名这条建了 channels/ 目录"

# ------------------------------------------------------------------
step "两段撞展示名不影响身份：只有一枚，中心是一条档案"
cat > "$D/same.toml" <<'EOF'
center_url = "wss://center.invalid/ws"
link_secret = "shared_top_level_secret_for_test"
name = "本机"

[[channels]]
id = "a"
base = "http://127.0.0.1:8080/v1"

[[channels]]
id = "b"
base = "http://127.0.0.1:8081/v1"
link_secret = "shared_top_level_secret_for_test"
EOF
OUT=$("$BIN" --config "$D/same.toml" --self-check 2>&1); RC=$?
[ "$RC" -ne 0 ] && ok "段里带身份一律退非 0（不管是否与顶层相同）" || bad "段里带身份竟然退 0"
has "报错说清身份在桩级" "渠道不带身份"
hasnt "报错里不该带出身份值" "shared_top_level_secret_for_test"

# ------------------------------------------------------------------
step "[[engines]] 这个段名已删除 → 停下并教改名（不做向下兼容）"
cat > "$D/mixed.toml" <<'EOF'
center_url = "wss://center.invalid/ws"
link_secret = "shared_top_level_secret_for_test"

[[channels]]
base = "http://127.0.0.1:8080/v1"

[[engines]]
base = "https://vendor.invalid/v1"
EOF
OUT=$("$BIN" --config "$D/mixed.toml" --self-check 2>&1); RC=$?
[ "$RC" -ne 0 ] && ok "撞见已删除的段名退非 0" || bad "撞见已删除的段名竟然退 0"
has "报错点名是哪个文件" "mixed.toml"
has "报错教人怎么改（整段改名，不是一段段搬）" "整段改名"
has "报错点明改名不换身份" "改名前后 link_secret 不变"
hasnt "报错里不该带出身份值" "shared_top_level_secret_for_test"

# 只有旧段名、没有 [[channels]]：同样停下，不「顺手兼容」。
# 兼容收下的代价是同一件事两种写法长期并存：谁生效要靠读代码猜。
cat > "$D/retired.toml" <<'EOF'
center_url = "wss://center.invalid/ws"
link_secret = "shared_top_level_secret_for_test"

[[engines]]
id = "local"
base = "http://127.0.0.1:8080/v1"
EOF
OUT=$("$BIN" --config "$D/retired.toml" --self-check 2>&1); RC=$?
[ "$RC" -ne 0 ] && ok "只有旧段名也退非 0" || bad "只有旧段名竟然退 0"
has "给出改名后的写法" "[[channels]]"

# ------------------------------------------------------------------
step "展示名写在 [[channels]] 段里 → 打人看得懂的那一行（--print-channels）"
cat > "$D/named.toml" <<'EOF'
center_url = "wss://center.invalid/ws"
link_secret = "shared_top_level_secret_for_test"

[[channels]]
id = "local"
name = "本机 vLLM"
base = "http://127.0.0.1:8080/v1"
EOF
OUT=$("$BIN" --config "$D/named.toml" --print-channels 2>&1); RC=$?
[ "$RC" -eq 0 ] && ok "--print-channels 退 0" || bad "--print-channels 退了 $RC"
has "展示名打得出来" "本机 vLLM"
has "打的是 channels= 而不是 engines=" "channels="
OUT=$("$BIN" --config "$D/named.toml" --print-engines 2>&1); RC=$?
[ "$RC" -eq 0 ] && ok "旧开关名仍能用（升级期文档/工单里到处是 --print-engines）" \
  || bad "旧开关名 --print-engines 退了 $RC"

# ------------------------------------------------------------------
step "id 里混了不能当文件名的字符 → 只清洗不炸，台账名跟着清洗后的 id"
cat > "$D/bad.toml" <<'EOF'
center_url = "wss://center.invalid/ws"
link_secret = "shared_top_level_secret_for_test"

[[channels]]
id = "local"
base = "http://127.0.0.1:8080/v1"

[[channels]]
id = "a b/../c"
base = "https://vendor.invalid/v1"
EOF
OUT=$("$BIN" --config "$D/bad.toml" --print-engines 2>&1); RC=$?
[ "$RC" -eq 0 ] && ok "怪 id 不炸" || bad "怪 id 却退了 $RC"
has "清洗后的 id 打得出来" "channel=a-b----c"
has "台账名也跟着清洗后的 id" "ledger.a-b----c.jsonl"
hasnt "不该出现清洗前的怪 id" "channel=a b/../c"
[ ! -e "$D/channels" ] && ok "怪 id 也不落身份文件" || bad "怪 id 落了 channels/"

printf '\n\033[1m小结：%d 条通过，%d 条失败\033[0m\n' "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ] || exit 1
