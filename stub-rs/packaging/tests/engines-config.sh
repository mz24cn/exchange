#!/usr/bin/env bash
# [[channels]] / [[channels]] 多路配置的运行时用例（Linux 上跑，用 debug 构建的桩）。
# [[channels]]（一段一份身份）那组在 packaging/tests/channels-config.sh，这个脚本只钉共用身份的旧写法。
#
#   ./packaging/tests/engines-config.sh
#
# 为什么单测不够、要再跑一遍真进程：config.rs 里的单元测试看的是「解析出来的结构对不对」，
# 而多引擎最容易出事的三件事都在进程边界上——
#   1) 警告文案：坏一路要点名是哪一路、为什么丢，运维只看得到 stderr；
#   2) 退出码：「一个能用的渠道都没有」要退非 0，而 --print-channels 在同样坏的配置上必须退 0
#      （它就是给「桩起不来」那种时刻用的）；
#   3) 密钥走向：引擎级 api_key **不继承**节点级那把。这条写错就是把本机 llama-server 的
#      --api-key 当 Bearer 发给第三方域名，出事前没有任何症状。
#
# 这些用例钉的就是上面三条，外加「列表顺序 = 撞名裁决顺序」与「非法 id 只清洗不炸」。
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)                      # stub-rs/
BIN="$ROOT/target/debug/stubd"
PASS=0
FAIL=0

step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }
ok()   { PASS=$((PASS+1)); printf '  \033[32mok\033[0m %s\n' "$*"; }
bad()  { FAIL=$((FAIL+1)); printf '  \033[31mFAIL\033[0m %s\n' "$*"; }

# has <说明> <固定串>：输出里必须出现
has() {
  if printf '%s' "$OUT" | grep -qF -- "$2"; then ok "$1"; else
    bad "$1（没找到：$2）"
    printf '%s\n' "$OUT" | sed 's/^/     | /' | head -20
  fi
}
# hasnt <说明> <固定串>：输出里必须不出现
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

# ---------------------------------------------------------------- 1) 只有老键
step "只有老键 → 等价单引擎，且标出来自老键"
cat > "$D/legacy.toml" <<'EOF'
link_secret = "0123456789abcdef0123"
account = "t"
center_url = "ws://127.0.0.1:1/satnet/tunnel"
engine = "openai"
engine_base = "http://127.0.0.1:8080/v1"
EOF
OUT=$("$BIN" --config "$D/legacy.toml" --print-channels 2>&1)
RC=$?
[ $RC -eq 0 ] && ok "退出 0" || bad "退出 $RC"
has "解析出一路" "channels=1"
has "id=default" "id=default"
has "标注来自老键" "来自老键"
hasnt "不该有并存警告" "与 [[channels]] 并存"

# ------------------------------------------------- 2) 老键与列表并存：不炸、点名
step "老键与列表并存 → 老键那路排最前 + 警告点名"
cat > "$D/mixed.toml" <<'EOF'
link_secret = "0123456789abcdef0123"
account = "t"
center_url = "ws://127.0.0.1:1/satnet/tunnel"
engine_base = "http://127.0.0.1:8080/v1"

[[channels]]
id = "local"
base = "http://127.0.0.1:8081/v1"

[[channels]]
id = "vendor"
base = "https://api.vendor.example/v1"
EOF
OUT=$("$BIN" --config "$D/mixed.toml" --print-channels 2>&1)
RC=$?
[ $RC -eq 0 ] && ok "并存不炸（退出 0）" || bad "并存炸了：$RC"
has "警告点名并存" "与 [[channels]] 并存"
has "一共三路" "channels=3"
# 三路且 default 在最前：第一路必须是老键那一路
FIRST=$(printf '%s' "$OUT" | grep -m1 '^  channel=')
case "$FIRST" in *"id=default"*) ok "老键那一路排最前";; *) bad "排最前的不是老键那路：$FIRST";; esac
has "https 引擎保留" "https://api.vendor.example/v1"

# --------------------------------------------- 3) 一路坏 base：只丢那一路，各自点名
step "一路 base 非法 → 只丢那一路，其余照跑"
cat > "$D/bad.toml" <<'EOF'
link_secret = "0123456789abcdef0123"
account = "t"
center_url = "ws://127.0.0.1:1/satnet/tunnel"

[[channels]]
id = "typo"
base = "not-a-url"

[[channels]]
id = "ftpish"
base = "ftp://127.0.0.1:21"

[[channels]]
id = "good"
base = "http://127.0.0.1:8080/v1"
EOF
OUT=$("$BIN" --config "$D/bad.toml" --print-channels 2>&1)
RC=$?
[ $RC -eq 0 ] && ok "两路非法仍退出 0" || bad "退出 $RC"
has "非法那路点名" 'base="not-a-url"'
has "第二种非法也点名" 'base="ftp://127.0.0.1:21"'
has "只剩那一路好的" "channels=1"
has "好的一路在" "id=good"

# ------------------------------------- 4) 一个能用的都没有：启动退非 0，诊断退 0
step "一个能用的渠道都没有 → 启动拒绝，--print-channels 仍可跑"
printf 'link_secret = "0123456789abcdef0123"\naccount = "t"\n' > "$D/none.toml"
OUT=$("$BIN" --config "$D/none.toml" 2>&1); RC=$?
[ $RC -ne 0 ] && ok "启动退出非 0（${RC}）" || bad "没引擎却退出 0"
has "报错说清缺什么" "一个能用的渠道都没有"
hasnt "不该先白警告一句空 base" 'base=""'
OUT=$("$BIN" --config "$D/none.toml" --print-channels 2>&1); RC=$?
[ $RC -eq 0 ] && ok "--print-channels 在坏配置上能跑" || bad "诊断开关退出 $RC"
has "看得见是零路" "channels=0"

# --------------------------------- 5) id 清洗与去重、prefix 补斜杠：都不该让桩起不来
step "id 非法字符 / 重复 / prefix 少斜杠 → 清洗 + 点名，不炸"
cat > "$D/ids.toml" <<'EOF'
link_secret = "0123456789abcdef0123"
account = "t"
center_url = "ws://127.0.0.1:1/satnet/tunnel"

[[channels]]
id = "My Local GPU!"
base = "http://127.0.0.1:8080/v1"

[[channels]]
id = "My Local GPU!"
base = "http://127.0.0.1:8081/v1"
prefix = "vendor"
EOF
OUT=$("$BIN" --config "$D/ids.toml" --print-channels 2>&1); RC=$?
[ $RC -eq 0 ] && ok "退出 0" || bad "退出 $RC"
has "非法 id 被清洗" "改成 my-local-gpu"
has "重复 id 加序号" "改叫 my-local-gpu-2"
has "prefix 补尾斜杠" "→ vendor/"

# --------------------------------- 6) 引擎子表里的键拼错：要点名是哪一路哪个键
step "[[channels]] 里的键拼错 → 点名 channels[i].键名"
cat > "$D/typo.toml" <<'EOF'
link_secret = "0123456789abcdef0123"
account = "t"
center_url = "ws://127.0.0.1:1/satnet/tunnel"

[[channels]]
id = "vendor"
base = "https://api.vendor.example/v1"
api_keyn = "sk-typo"
EOF
OUT=$("$BIN" --config "$D/typo.toml" --print-channels 2>&1)
has "点名到第几路哪个键" "channels[0].api_keyn"

# ------------------------ 6b) [engines] 写成一个方括号：退非 0，并把正确写法说出来
step "[engines] 写成单表 → 退非 0，且提示该写 [[channels]]"
cat > "$D/single.toml" <<'EOF'
link_secret = "0123456789abcdef0123"
account = "t"
center_url = "ws://127.0.0.1:1/satnet/tunnel"

[engines]
id = "local"
base = "http://127.0.0.1:8080/v1"
EOF
OUT=$("$BIN" --config "$D/single.toml" --print-channels 2>&1); RC=$?
[ $RC -ne 0 ] && ok "单表不当列表用（退出 ${RC}）" || bad "单表被当列表收下了（退出 0）"
has "补出正确写法" "[[channels]]"


# ---------------------------- 7) 引擎级密钥不继承节点级：这一路必须是 unset
step "引擎级 api_key 不继承节点级那把（否则本机 key 会被发给第三方）"
cat > "$D/key.toml" <<'EOF'
link_secret = "0123456789abcdef0123"
account = "t"
center_url = "ws://127.0.0.1:1/satnet/tunnel"
api_key = "sk-local-llama"

[[channels]]
id = "vendor"
base = "https://api.vendor.example/v1"
EOF
OUT=$("$BIN" --config "$D/key.toml" --print-channels 2>&1)
has "警告：节点级那把没去处" "不继承"
VENDOR=$(printf '%s' "$OUT" | grep -m1 'id=vendor')
case "$VENDOR" in *"key=unset"*) ok "第三方那路 key=unset";; *) bad "第三方那路带上了不该有的 key：$VENDOR";; esac

# api_key_env 写了变量名但环境里没有 → 点名，且不带密钥
cat > "$D/key2.toml" <<'EOF'
link_secret = "0123456789abcdef0123"
account = "t"
center_url = "ws://127.0.0.1:1/satnet/tunnel"

[[channels]]
id = "vendor"
base = "https://api.vendor.example/v1"
api_key_env = "NOT_SET_KEY"
EOF
OUT=$("$BIN" --config "$D/key2.toml" --print-channels 2>&1)
has "变量没设上也点名" 'api_key_env = "NOT_SET_KEY"'
cat > "$D/key3.toml" <<'EOF'
link_secret = "0123456789abcdef0123"
account = "t"
center_url = "ws://127.0.0.1:1/satnet/tunnel"

[[channels]]
id = "vendor"
base = "https://api.vendor.example/v1"
api_key_env = "STUB_SMOKE_ENGINE_KEY"
EOF
OUT=$(STUB_SMOKE_ENGINE_KEY="sk-must-not-be-printed" "$BIN" --config "$D/key3.toml" --print-channels 2>&1)
has "打印点名变量名" "set(env=STUB_SMOKE_ENGINE_KEY)"
hasnt "密钥值不进输出" "sk-must-not-be-printed"

# ---------------------------- 8) 明文密钥警告按每一路来（第二路是第三方时才警告）
step "明文密钥警告：只点那一路非本机非 https 的"
cat > "$D/plain.toml" <<'EOF'
link_secret = "0123456789abcdef0123"
account = "t"
center_url = "ws://127.0.0.1:1/satnet/tunnel"

[[channels]]
id = "local"
base = "http://127.0.0.1:8080/v1"
api_key = "sk-loopback"

[[channels]]
id = "remote"
base = "http://not-here.invalid:8080/v1"
api_key = "sk-remote-leak"
EOF
# 这道警告是**运行期**按每一路打的（诊断开关下不打警告，只打事实）：
# 用真启动跑，看到警告就杀掉。
OUT=$(timeout 30 "$BIN" --config "$D/plain.toml" 2>&1)
has "警告点名那一路" "渠道 remote 配了 api-key"
has "点出地址" "not-here.invalid"
hasnt "本机那一路不该警告" "渠道 local 配了 api-key"
has "两路都接进同一条隧道" "渠道：2 路接进每一条隧道（local / remote）"

# ---------------------------- 9) --self-check 把解析出的引擎列打出来
step "--self-check 里看得见引擎列表（在线打印，探不探通另说）"
cat > "$D/self.toml" <<'EOF'
link_secret = "0123456789abcdef0123"
account = "t"
center_url = "ws://127.0.0.1:1/satnet/tunnel"

[[channels]]
id = "local"
base = "http://127.0.0.1:8080/v1"

[[channels]]
id = "vendor"
base = "https://api.vendor.example/v1"
EOF
OUT=$(timeout 20 "$BIN" --config "$D/self.toml" --self-check 2>&1)
has "列出第一路" "id=local"
has "列出第二路" "id=vendor"
has "非主渠道挂了也点名这一路（不是整机抖动）" "渠道 vendor 引擎不可用"
has "这一路是接进隧道的，只是列不出模型" "这一路已接进隧道，但列不出模型"

# --------------------------- 10) 引擎级别名：表形状与字符串形状都得收
step "model_alias 写成 TOML 表（最自然的写法）不能再报 invalid type: map"
cat > "$D/alias.toml" <<'EOF'
link_secret = "0123456789abcdef0123"
account = "t"
center_url = "ws://127.0.0.1:1/satnet/tunnel"
model_alias = "gpt-4o-mini=cheap-node-level"

[[channels]]
id = "local"
base = "http://127.0.0.1:8080/v1"
model_alias = { "gpt-4o-mini" = "vendor-4o-mini", "llama3:8b" = "l3" }
EOF
OUT=$("$BIN" --config "$D/alias.toml" --print-channels 2>&1)
has "别名表形状被接受" 'alias=[("gpt-4o-mini", "vendor-4o-mini"), ("llama3:8b", "l3")]'
has "合并后引擎级压过节点级" 'merged_alias=[("gpt-4o-mini", "vendor-4o-mini"), ("llama3:8b", "l3")]'
hasnt "不该再冒出 serde 那句 map/string" "invalid type: map"

printf '\n\033[1m小结：%d 条通过，%d 条失败\033[0m\n' "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ] || exit 1
