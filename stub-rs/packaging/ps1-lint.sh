#!/usr/bin/env bash
# 门禁：随包发布的 .ps1 必须能被 Windows PowerShell 5.1 正确解码。
#
# 为什么要有这个文件（用户实测，0.1.6 的 install-service.ps1）：
#   Windows PowerShell 5.1 读「没有 BOM 的 .ps1」时用系统 ANSI 代码页，中文 Windows
#   就是 CP936(GBK)。脚本本身是 UTF-8，于是三字节中文被当成两个一节的 GBK 对：
#     1) 消息变乱码 —— 只是难看；
#     2) 某些字节对正好落在 GBK 的 “ ‘’ “” 上（0xA1 0xB0 之类），**凭空多出一个引号**。
#        PowerShell 把弯引号也当字符串定界符，于是从那一行起字符串不再闭合，
#        后面的 `)` `}` `<` 全被吞进字符串里 —— 用户看到的是一串语法错，
#        而脚本字节一个都没坏。开发机（Linux / PowerShell 7 默认 UTF-8）永远不复现。
#   和 macOS 那条 bash 3.2 门禁（bash32-lint.sh）是同一族：解释器版本 / 代码页
#   决定了「本地能跑」不等于「用户机器能跑」，所以扫产物，不扫仓库。
#
# 本机没有 PowerShell（CI 也只有 linux/macos runner），所以这里不靠 ps 解析器，
# 而是直接模拟那次误读：按 CP936 解一遍字节，和按 UTF-8 解出来比 ——
# 引号字符数或括号数一旦变化，就是会被吞结构的确凿证据。
#
# 用法：bash ps1-lint.sh FILE.ps1 [FILE.ps1 ...]      退出码 0=过 1=不过
set -u

if [ "$#" -eq 0 ]; then
  echo "用法: bash ps1-lint.sh FILE.ps1 [...]" >&2
  exit 2
fi

if ! command -v python3 >/dev/null 2>&1; then
  echo "[err] 没有 python3，无法做编码检查（宁缺毋滥：报失败而不是静默放过）" >&2
  exit 1
fi
# 安装类测试会往 PATH 里塞一个 exit 1 的假 python3（见 tests/install-identity.sh）。
if ! python3 -c 'import sys' >/dev/null 2>&1; then
  echo "[err] python3 不可用（PATH 里那个可能是测试用的假 python3）" >&2
  exit 1
fi

fail=0
for f in "$@"; do
  # 本文件自己含有这些字符的样本（正是为了讲清规则），不扫自己。
  case "$(basename "$f")" in ps1-lint.sh) continue ;; esac
  if [ ! -f "$f" ]; then
    echo "[err] $f 不存在" >&2
    fail=1
    continue
  fi
  python3 - "$f" <<'PY' || fail=1
import sys, codecs

path = sys.argv[1]
raw = open(path, "rb").read()
bom = raw.startswith(codecs.BOM_UTF8)
body = raw[len(codecs.BOM_UTF8):] if bom else raw
non_ascii = any(b >= 0x80 for b in body)
STRUCT = "\"'‘’“”"          # PowerShell 认的字符串定界符（含弯引号）
BRACKETS = "(){}"

errs = []
if not bom and non_ascii:
    errs.append("含非 ASCII 字符但没有 UTF-8 BOM：Windows PowerShell 5.1 会按系统 ANSI "
                "代码页（中文 Windows = CP936）解码，字节不变但结构会变")

try:
    utf8_text = body.decode("utf-8")
except UnicodeDecodeError as e:
    errs.append(f"BOM 之后的字节不是合法 UTF-8：{e}")
    utf8_text = None

# 模拟「没 BOM 时被 ANSI 解码」的后果。cp936 解码几乎不会抛（未知字节走 replace），
# 所以真正要比的是：误读之后定界符 / 括号的数量有没有变。
swallow = ""
if utf8_text is not None:
    try:
        gbk = body.decode("cp936", errors="replace")
    except LookupError:
        gbk = None
    if gbk is not None:
        dq = sum(gbk.count(c) - utf8_text.count(c) for c in STRUCT)
        db = sum(abs(gbk.count(c) - utf8_text.count(c)) for c in BRACKETS)
        extra = [c for c in STRUCT if gbk.count(c) > utf8_text.count(c)]
        lines = []
        if dq or extra:
            lines.append("凭空多出定界符 " + "".join(repr(c) for c in extra) + f"（{dq} 个）")
        if db:
            lines.append(f"括号数量偏差 {db}")
        if lines and not bom:
            errs.append("按 CP936 误读会" + "、".join(lines) +
                        "—— PowerShell 里这就是「表达式或语句中包含意外的标记」")
        elif lines:
            swallow = "、".join(lines)

if errs:
    for e in errs:
        print(f"[err] {path}: {e}", file=sys.stderr)
    print(f"[i ]  修法：给该文件加 UTF-8 BOM（EF BB BF），消息文本可以留中文；"
          f"纯 ASCII 的 .ps1 才可以不带 BOM", file=sys.stderr)
    sys.exit(1)
if not non_ascii:
    print(f"[ok] {path}: 纯 ASCII（BOM={'有' if bom else '无'}），任何 ANSI 代码页都解得开")
elif swallow:
    print(f"[ok] {path}: UTF-8 BOM 已带；若被 ANSI 误读会{swallow} —— BOM 正是为挡住这个")
else:
    print(f"[ok] {path}: UTF-8 BOM 已带，ANSI 误读也不会改变结构字符")
PY
done

if [ "$fail" -ne 0 ]; then
  echo "[err] ps1 编码门禁未通过（上面列出文件与行）" >&2
  exit 1
fi
exit 0
