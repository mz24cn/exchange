#!/bin/sh
# 装机脚本里那几段 awk，在机器上「哪一个 awk」底下都得一样使。
#
#   ./packaging/tests/awk-flavour.sh
#
# 为什么单独钉这一条：install.sh 叫的是 `awk`（PATH 里那个），而 PATH 里那个是谁完全看发行版——
# Ubuntu 默认 mawk，装了 gawk 的机器（gpu-dev 就是）是 gawk，Alpine 与不少容器里是 busybox awk。
# 三派对「awk 字符串里的反斜杠转义」不一样：把段头判断写成
#     line ~ "^#?[[:space:]]*\["          # 字符串当动态正则用
# 那个 `\[` 在字符串里是未定义转义 —— gawk 警告一声当成 `[`，动态正则里剩下一个**没闭合的字符类**，
# 直接 fatal；busybox awk 报 bad regex；mawk 也 fatal。写成**正则字面量** `/^#?[[:space:]]*\[/`
# 三家都认（不插值变量的地方本来就该写字面量）。
#
# 2026-12-31 真实翻车：0.1.31（1e672f8 起 install.sh 随自解压包对外发）在 gpu-dev 上装到
# 「改配置文件」那步中断，报的是「读 ~/.config/stubd/config.toml 失败（权限 / 磁盘）」——
# 权限没事，是 awk 死了。当天 13:00 之前发出去的每一个 0.1.31 安装器都带着这条。
#
# 两半：
#   A 真跑：同一次用户级安装，在这台机器上**每一种 awk** 底下各跑一遍；要求退出 0、身份键落在
#     节点级（第一个段头之前）、link_secret 是现生成的、且输出里没有 awk 的死法。
#   B 静态扫：仓库里的 awk 程序不许再用「双引号字符串 + 单反斜杠转义」拼动态正则。光靠 A 会在
#     只有 mawk 的机器上漏（mawk 那句 fatal 也可能被别的路径绕过），所以形状本身也钉住。
set -u

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"     # stub-rs/
SRC_INSTALL="${STUB_INSTALL_SRC:-$ROOT/packaging/linux/install.sh}"
EXAMPLE_SRC="$ROOT/packaging/config.example.toml"
UNIT_SRC="$ROOT/packaging/systemd/satnet-stubd.service"
[ -f "$SRC_INSTALL" ] || { echo "找不到 $SRC_INSTALL" >&2; exit 2; }
[ -f "$EXAMPLE_SRC" ] || { echo "找不到 $EXAMPLE_SRC" >&2; exit 2; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/stubd-awkflavour.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT HUP INT TERM

PASS=0; FAIL=0; SKIP=0
ok()   { PASS=$((PASS+1)); printf '  ok   %s\n' "$1"; }
bad()  { FAIL=$((FAIL+1)); printf '  FAIL %s\n' "$1" >&2; }
skip() { SKIP=$((SKIP+1)); printf '  skip %s（%s）\n' "$1" "$2"; }

# ---------- 假包（照 install-identity.sh 的布局，只留这条路径要用的东西）----------
PKG="$WORK/pkg"
mkdir -p "$PKG/bin" "$PKG/share/satnet" "$PKG/etc/stubd" "$WORK/fakebin"
cp "$SRC_INSTALL" "$PKG/install.sh"
cp "$UNIT_SRC" "$PKG/share/satnet/satnet-stubd.service"
cp "$EXAMPLE_SRC" "$PKG/etc/stubd/config.example.toml"
cat > "$PKG/bin/stubd" <<'FAKE'
#!/bin/sh
# 假桩：只回答「配置读不读得通」。这里关心的是 install.sh 怎么写配置，
# 桩怎么读配置由 install-identity.sh 与 verify.sh 覆盖。
cfg=""
while [ $# -gt 0 ]; do case "$1" in --config) cfg="$2"; shift 2 ;; *) shift ;; esac; done
[ -f "$cfg" ] || { echo "fake-stubd: 配置文件不存在 $cfg" >&2; exit 1; }
printf 'fake stubd\n  node_id: nd_awkflavour\n'
FAKE
chmod 755 "$PKG/bin/stubd"
cat > "$WORK/fakebin/systemctl" <<'FAKE'
#!/bin/sh
exit 0
FAKE
chmod 755 "$WORK/fakebin/systemctl"

# ---------- A. 每一种 awk 跑一遍真安装 ----------
# $1 标签；$2 要顶替 awk 的可执行（空串 = 就用 PATH 里的 awk）。带参数的（busybox awk）
# 直接拼进 shim 文本里，省得在 shim 里再处理引号。
probe() {
  _tag="$1"; _awk="$2"
  _home="$WORK/home-${_tag}"; _out="$WORK/out-${_tag}"; _shim="$WORK/shim-${_tag}"
  rm -rf "${_home}" "${_shim}"; mkdir -p "${_home}"
  if [ -n "${_awk}" ]; then
    mkdir -p "${_shim}"
    printf '#!/bin/sh\nexec %s "$@"\n' "${_awk}" > "${_shim}/awk"
    chmod 755 "${_shim}/awk"
    HOME="${_home}" PATH="${_shim}:$WORK/fakebin:$PATH" \
      sh "$PKG/install.sh" --setup-key "sk-AWKFLAVOUR-${_tag}-00000000000000000" \
         --engine-base "http://127.0.0.1:8080" --api-key "ek-${_tag}" \
         --run --no-start --name "probe-${_tag}" >"${_out}" 2>&1
  else
    HOME="${_home}" PATH="$WORK/fakebin:$PATH" \
      sh "$PKG/install.sh" --setup-key "sk-AWKFLAVOUR-${_tag}-00000000000000000" \
         --engine-base "http://127.0.0.1:8080" --api-key "ek-${_tag}" \
         --run --no-start --name "probe-${_tag}" >"${_out}" 2>&1
  fi
  _code=$?
  _cfg="${_home}/.config/stubd/config.toml"
  printf '== %s（awk = %s）退出 %s\n' "${_tag}" "${_awk:-PATH 里的 awk}" "$_code"
  if [ "$_code" = 0 ]; then ok "${_tag}：install.sh 退出 0"; else bad "${_tag}：install.sh 退出应为 0，实际 $_code"; fi
  # awk 编不出正则时三家都会留话；出现即说明这段在这个 awk 底下死了
  for _w in "invalid regexp" "bad regex" "escape sequence" "syntax error"; do
    if LC_ALL=C grep -qi -- "${_w}" "${_out}"; then
      bad "${_tag}：输出里有 awk 报错「${_w}」"
      LC_ALL=C grep -i -- "${_w}" "${_out}" | head -2 >&2
    else
      ok "${_tag}：没有 awk 报错「${_w}」"
    fi
  done
  if [ ! -f "${_cfg}" ]; then bad "${_tag}：没写出 ${_cfg}"; return; fi
  # 节点级那一段 = 第一个段头之前。身份键必须落在这里：落进 [[channels]] 桩会硬拒
  # （0.1.30 实装翻过一次——中心 401 后重跑，补的两行掉进 channels[4]，桩起不来）。
  _sec="$(LC_ALL=C grep -n -m1 -E '^[[:space:]]*\[' "${_cfg}" | cut -d: -f1)"
  _sec="${_sec:-999999}"
  # setup_key 不在名单里：装机凭据是一次性的，0.1.36 起安装器不写进配置（下面单独盯它）
  for _k in name link_secret; do
    _ln="$(LC_ALL=C grep -n -m1 -E "^[[:space:]]*${_k}[[:space:]]*=" "${_cfg}" | cut -d: -f1)"
    if [ -z "${_ln}" ]; then bad "${_tag}：${_k} 没落盘"; continue; fi
    if [ "${_ln}" -lt "${_sec}" ]; then
      ok "${_tag}：${_k} 在节点级（第 ${_ln} 行 < 第一个段头 ${_sec}）"
    else
      bad "${_tag}：${_k} 落到段里去了（第 ${_ln} 行 >= 段头 ${_sec}）"
    fi
  done
  # --engine-base 走的是另一条：一段 = 一路上游 = 中心一条渠道，所以 base / api_key
  # 就该落在 [[channels]] 里（示例配置里那两行是注释掉的，别把它们当成落盘）。
  _chan="$(LC_ALL=C grep -n -m1 -E '^[[:space:]]*\[\[channels\]\][[:space:]]*$' "${_cfg}" | cut -d: -f1)"
  if [ -z "${_chan}" ]; then
    bad "${_tag}：--engine-base 没生成 [[channels]] 段"
  else
    for _k in base api_key; do
      _ln="$(LC_ALL=C awk -v k="${_k}" -v from="${_chan}" 'NR>from && $0 ~ "^[[:space:]]*"k"[[:space:]]*=" {print NR; exit}' "${_cfg}")"
      if [ -n "${_ln}" ]; then ok "${_tag}：${_k} 落在渠道段里（第 ${_ln} 行 > 段头 ${_chan}）"
      else bad "${_tag}：--engine-base/--api-key 没写进渠道段"; fi
    done
    # 反过来也不许：渠道里出现身份键 = 这台机器的身份被拆到某条上游底下去了
    _inside="$(LC_ALL=C awk -v from="${_chan}" 'NR>from && /^[[:space:]]*(link_secret|setup_key)[[:space:]]*=/ {n++} END{print n+0}' "${_cfg}")"
    if [ "${_inside}" = "0" ]; then ok "${_tag}：渠道段里没有身份键"; else bad "${_tag}：渠道段里混进了 ${_inside} 行身份键"; fi
  fi
  # 装机凭据不落盘：换着 awk 方言跑一遍，确认 strip_cfg_key 那段 awk 在 busybox/mawk/gawk
  # 下都认「节点级那一段」，别只在本机的 gawk 上对。
  _sk="$(LC_ALL=C grep -cE '^[[:space:]]*(#?[[:space:]]*)?setup_key[[:space:]]*=' "${_cfg}")"
  if [ "${_sk}" = "0" ]; then ok "${_tag}：setup_key 没落盘（一次性凭据）"
  else bad "${_tag}：setup_key 被写进配置了（${_sk} 行）"; fi
  # link_secret 必须是现生成的十六进制，不是示例里那句「请替换成中心发给你的节点令牌」
  _ls="$(LC_ALL=C sed -n 's/^[[:space:]]*link_secret[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "${_cfg}" | head -1)"
  case "${_ls}" in
    *[!0-9a-fA-F]*) bad "${_tag}：link_secret 不是十六进制（看着像占位值）" ;;
    "")             bad "${_tag}：link_secret 是空的" ;;
    *)              _len=$(printf '%s' "${_ls}" | wc -c | tr -d ' ')
                    if [ "${_len}" -ge 64 ]; then ok "${_tag}：link_secret 现生成（${_len} 位）"
                    else bad "${_tag}：link_secret 只有 ${_len} 位"; fi ;;
  esac
  # 重跑一遍身份不能变（同一台机器拆成两枚令牌是最难查的那类事故）
  _before="${_ls}"
  if [ -n "${_awk}" ]; then
    HOME="${_home}" PATH="${_shim}:$WORK/fakebin:$PATH" \
      sh "$PKG/install.sh" --setup-key "sk-AWKFLAVOUR-${_tag}-00000000000000000" \
         --run --no-start --name "probe-${_tag}" >>"${_out}" 2>&1
  else
    HOME="${_home}" PATH="$WORK/fakebin:$PATH" \
      sh "$PKG/install.sh" --setup-key "sk-AWKFLAVOUR-${_tag}-00000000000000000" \
         --run --no-start --name "probe-${_tag}" >>"${_out}" 2>&1
  fi
  _ls2="$(LC_ALL=C sed -n 's/^[[:space:]]*link_secret[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "${_cfg}" | head -1)"
  if [ "$_ls2" = "$_before" ] && [ -n "$_before" ]; then ok "${_tag}：重跑沿用同一枚 link_secret"; else bad "${_tag}：重跑换了 link_secret"; fi
}

FLAV=""
for _b in awk mawk gawk busybox; do
  case "${_b}" in
    busybox) if command -v busybox >/dev/null 2>&1 && busybox awk 'BEGIN{exit 0}' 2>/dev/null; then
               FLAV="$FLAV busybox+awk"; fi ;;
    *)       if command -v "${_b}" >/dev/null 2>&1; then FLAV="$FLAV ${_b}"; fi ;;
  esac
done
if [ -z "$FLAV" ]; then
  skip "按 awk 取位跑安装" "这台机器上找不到任何 awk"
else
  printf '这台机器上的 awk：%s\n' "$(printf '%s' "$FLAV" | tr -s ' ' ' ')"
  for _f in $FLAV; do
    case "${_f}" in
      busybox+awk) probe busybox "busybox awk" ;;
      awk)         probe default "" ;;
      *)           probe "${_f}" "$(command -v "${_f}")" ;;
    esac
  done
fi

# ---------- B. 静态扫：awk 程序里别用字符串拼带转义的动态正则 ----------
if command -v python3 >/dev/null 2>&1; then
  SCANOUT="$(python3 - "$ROOT" <<'PY'
import io, os, re, sys
root = sys.argv[1]
scan, hits = [], []
for base in ("packaging", "console/scripts", "bin"):
    d = os.path.join(root, base)
    if not os.path.isdir(d):
        continue
    for dirpath, dirs, names in os.walk(d):
        if "__pycache__" in dirpath:
            continue
        for n in names:
            if n.endswith(".sh"):
                scan.append(os.path.join(dirpath, n))
# awk 程序体：awk ... '  body '  —— 按单引号配对粗取，够抓这类写法
prog = re.compile(r"awk[^\n]*?'((?:[^'\\]|\\.)*)'", re.S)
# 这一行里字符串确实被当正则用（~ / match / sub / gsub）
used = re.compile(r'(?:~|match\(|sub\(|gsub\()')
strs = re.compile(r'"((?:[^"\\]|\\.)*)"')
# 单反斜杠 + 正则元字符：在字符串里是未定义转义，到了正则里就变味
badone = re.compile(r'(?<!\\)\\[][.*+?(){}|]')
for p in scan:
    s = io.open(p, encoding="utf-8", errors="replace").read()
    for m in prog.finditer(s):
        body = m.group(1)
        start = s[:m.start()].count("\n") + 1
        for i, l in enumerate(body.split("\n")):
            if not used.search(l):
                continue
            for sm in strs.finditer(l):
                if badone.search(sm.group(1)):
                    hits.append("%s:%d: %s" % (os.path.relpath(p, root), start + i, l.strip()[:100]))
                    break
print("FILES %d" % len(scan))
for h in hits:
    print("  " + h)
print("BAD %d" % len(hits))
PY
)"
  echo "$SCANOUT" | sed -n '1p'
  _nbf=$(echo "$SCANOUT" | sed -n 's/^BAD \([0-9]*\)$/\1/p')
  if [ "${_nbf:-1}" = "0" ]; then
    ok "awk 程序里没有「字符串 + 单反斜杠转义」拼出来的动态正则"
  else
    bad "有 ${_nbf} 处 awk 用字符串拼带转义的动态正则（gawk/busybox 会死，见上）"
    echo "$SCANOUT" | sed -n '2,12p' >&2
  fi
else
  skip "静态扫 awk 正则写法" "这台机器没有 python3"
fi

echo
printf '通过 %d，失败 %d，跳过 %d\n' "$PASS" "$FAIL" "$SKIP"
[ "$FAIL" = 0 ] || exit 1
