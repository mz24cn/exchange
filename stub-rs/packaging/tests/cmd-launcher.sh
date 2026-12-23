#!/usr/bin/env bash
# Windows 随包的 .cmd 启动器用例。
#
# 起因是 0.1.7 的用户实测：在 cmd.exe 里敲
#     .\install-service.ps1 -Account mike -EngineBase http://localhost:11434
# 屏幕上一个字都没打、没报错、直接回到提示符，中心里也没有节点。原因不在脚本内容 ——
# 脚本里每一条失败路径都会先写 [err]，一个字都没有就说明**它根本没被执行**：cmd.exe 执行
# 一个 .ps1 时走的是 .ps1 的文件关联，而很多机器上 .ps1 的默认「打开」动词是记事本
# （资源管理器双击 .ps1 弹记事本也是同一条），于是"跑安装器"变成了"用记事本打开安装器"。
# 这比 0.1.6 的 GBK 误读更阴：连报错都不给，看起来像静默成功。
#
# 修法是随包给一个 .cmd 启动器，自己写死 powershell -File，绕开文件关联。它有自己的
# 两条约束（前两轮已经栽过）：必须纯 ASCII（cmd.exe 按控制台 OEM 码页逐行读 .cmd），
# 必须 CRLF（LF-only 批处理里标签/GOTO 会走偏）。本仓库里存的是 LF，转换发生在 build.sh，
# 所以用例 10 直接把那段转换跑一遍，证明产出的真是 CRLF 且没混进非 ASCII。
#
#   ./packaging/tests/cmd-launcher.sh
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"      # stub-rs/
WIN="$ROOT/packaging/windows"
BUILD="$ROOT/packaging/build.sh"
README="$ROOT/packaging/README.md"

PASS=0; FAIL=0; SKIP=0
ok()   { printf '  ok   %s\n' "$1"; PASS=$((PASS+1)); }
bad()  { printf '  FAIL %s\n' "$1"; FAIL=$((FAIL+1)); }
skip() { printf '  --   跳过 %s：%s\n' "$1" "$2"; SKIP=$((SKIP+1)); }

if ! command -v python3 >/dev/null 2>&1 || ! python3 -c 'import sys' >/dev/null 2>&1; then
  echo "要 python3（判 ASCII/CRLF 靠它）"; exit 2
fi

ascii() { python3 -c 'import sys;d=open(sys.argv[1],"rb").read();sys.exit(0 if all(b<0x80 for b in d) else 1)' "$1"; }
eol()   { python3 -c 'import sys;d=open(sys.argv[1],"rb").read();print("crlf" if b"\r\n" in d else ("lf" if b"\n" in d else "none"))' "$1"; }

# 仓库里存的 .cmd（LF 是刻意的，转 CRLF 是打包时做的）
for pair in "install-service:install-service.ps1" "uninstall-service:uninstall-service.ps1"; do
  base="${pair%%:*}"; ps1="${pair##*:}"
  cmd="$WIN/$base.cmd"
  if [ ! -f "$cmd" ]; then
    bad "$base.cmd 不存在（没有它，cmd.exe 里的 .ps1 会被文件关联接走）"
    continue
  fi
  if ascii "$cmd"; then ok "${base}.cmd 纯 ASCII（cmd.exe 按 OEM 码页逐行读也不会出 ?）"; else bad "${base}.cmd 含非 ASCII"; fi

  grep -q -- '-NoProfile -ExecutionPolicy Bypass -File' "$cmd" \
    && ok "${base}.cmd 写死 powershell -NoProfile -ExecutionPolicy Bypass -File（不吃 .ps1 关联）" \
    || bad "${base}.cmd 没有 powershell -File：起不到绕开关联的作用"
  grep -q -- "-File \"%PS1%\" %\*" "$cmd" \
    && ok "${base}.cmd 把命令行原样转给 .ps1（%\* —— 少了它 -SetupKey/-Name 全丢）" \
    || bad "${base}.cmd 没转发 %*"

  # 提权检查：注册/删除开机计划任务需要管理员。这里刻意不用 `net session` —— 它靠
  # LanmanServer 服务，服务被停过的机器上即使是管理员也会失败，把好人判成没提权。
  grep -q 'S-1-16-12288' "$cmd" && grep -q 'S-1-16-16384' "$cmd" \
    && ok "${base}.cmd 按完整性级别 SID 判提权（High + System，跟系统语言无关）" \
    || bad "${base}.cmd 的提权检查不是 SID 版"
  grep -q 'net session' "$cmd" && bad "${base}.cmd 用 net session 判提权（服务停了会误判）" || ok "${base}.cmd 没用 net session"

  # 找不到 .ps1 时必须非 0，别让人以为装好了
  grep -Eq 'exit /b 2' "$cmd" \
    && ok "${base}.cmd 缺同目录 $ps1 时 exit /b 2（不静默）" \
    || bad "${base}.cmd 没给 $ps1 缺失的非 0 码"
  [ -f "$WIN/$ps1" ] && ok "${base}.cmd 指的 $ps1 在仓库里存在" || bad "${base}.cmd 指的 $ps1 不存在：$ps1"

  # 退出码要透出来：调用方（和 CI）拿确定的码，而不是靠肉眼看有没有字
  grep -Eq 'exit /b %RC%' "$cmd" \
    && ok "${base}.cmd 把 .ps1 的退出码原样透出（exit /b %RC%）" \
    || bad "${base}.cmd 没透出退出码"
done

# 转换发生在打包：build.sh 必须带上这两个 .cmd，并且把 LF 转成 CRLF
grep -q 'for c in install-service uninstall-service' "$BUILD" \
  && ok "build.sh 把两个 .cmd 都打进 windows 包" \
  || bad "build.sh 没打 .cmd 启动器"
grep -Eq "sed 's/\\\$\/\\\\r/' .*windows/\\\$c\\.cmd" "$BUILD" \
  && ok "build.sh 出包时把 .cmd 转成 CRLF（仓库里存 LF 是可 diff，包里必须是 CRLF）" \
  || bad "build.sh 没做 LF→CRLF 转换"

# zip 结构：包内不带同名根目录，否则资源管理器「全部提取」再建一层 = 用户实测的套两层
grep -q 'os.path.relpath(p, os.path.join(stage, tree))' "$BUILD" \
  && ok "build.sh 的 zip 是平的（解压到哪，脚本就在那一层）" \
  || bad "build.sh 又往 zip 里塞了一层同名目录（Windows 提取后必然套两层）"
grep -q 'arc = os.path.relpath(p, stage)$' "$BUILD" \
  && bad "build.sh 里还有旧的 zip 打包写法（arc 带根目录）" || ok "旧的 zip 打包写法已清干净"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/stubd-cmdlaunch.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
for base in install-service uninstall-service; do
  [ -f "$WIN/$base.cmd" ] || continue
  sed 's/$/\r/' "$WIN/$base.cmd" > "$WORK/$base.cmd"
  [ "$(eol "$WORK/$base.cmd")" = "crlf" ] && ok "${base}.cmd 过一遍打包转换后是 CRLF" || bad "${base}.cmd 转换后仍不是 CRLF"
  ascii "$WORK/$base.cmd" && ok "${base}.cmd 转换后仍纯 ASCII" || bad "${base}.cmd 转换后混进非 ASCII"
  grep -q -- '-ExecutionPolicy Bypass -File' "$WORK/$base.cmd" && ok "${base}.cmd 转换后仍能跑" || bad "${base}.cmd 转换后命令没了"
done

# 文档别再教人踩这个坑：README 的 Windows 命令得是 .cmd
if [ ! -f "$README" ]; then
  skip "README 口径" "没有 $README"
else
  grep -q 'install-service.cmd' "$README" \
    && ok "README 给的是 install-service.cmd（不是裸 .\\install-service.ps1）" \
    || bad "README 还让人直接跑 .\\install-service.ps1 —— 那正是打不开的那条命令"
fi

printf '\ncmd-launcher: %d passed, %d failed, %d skipped\n' "$PASS" "$FAIL" "$SKIP"
[ "$FAIL" -eq 0 ] || exit 1
