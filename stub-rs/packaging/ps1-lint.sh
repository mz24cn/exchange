#!/usr/bin/env bash
# 门禁：随包发布的 .ps1 必须能被 Windows PowerShell 5.1 正确解码。
#
# 为什么要有这个文件（用户实测，0.1.6 的 install-service.ps1）：
#   Windows PowerShell 5.1 读「没有 BOM 的 .ps1」时用系统 ANSI 代码页（中文 Windows
#   =CP936，西欧=CP1252，日文=CP932…）。脚本本身是 UTF-8，于是三字节中文被当成两个
#   一节地配对：
#     1) 消息变乱码 —— 只是难看；
#     2) 某些字节对正好落在该代码页的 ‘ ’ “ ” 上（GBK 的 0xA1 0xB0、CP1252 的 0x91-0x94），
#        **凭空多出引号**。
#        PowerShell 把弯引号也当字符串定界符，于是从那一行起字符串不再闭合，
#        后面的 `)` `}` `<` 全被吞进字符串里 —— 用户看到的是一串语法错，
#        而脚本字节一个都没坏。开发机（Linux / PowerShell 7 默认 UTF-8）永远不复现。
#   和 macOS 那条 bash 3.2 门禁（bash32-lint.sh）是同一族：解释器版本 / 代码页
#   决定了「本地能跑」不等于「用户机器能跑」，所以扫产物，不扫仓库。
#
# 本机没有 PowerShell（CI 也只有 linux/macos runner），所以这里不靠 ps 解析器，
# 而是直接模拟那次误读：按几个常见 ANSI 代码页各解一遍字节，和按 UTF-8 解出来比 ——
# 引号字符数或括号数一旦变化，就是会被吞结构的确凿证据。实测 0.1.6 那份脚本：
# CP936 凭空多出 1 个定界符（就是用户撞到的那次），CP1252 凭空多出 183 个 ——
# 因为 UTF-8 三字节中文的中间字节常落在 0x91-0x94，而 CP1252 把它们定义成 ‘ ’ “ ”。
# 结论不是「中文 Windows 才有问题」，而是**任何语言的 PS 5.1 都装不上**，只有 PS7 能跑。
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
                "代码页解码（中文 Windows=CP936、西欧=CP1252），字节不变但结构会变")

try:
    utf8_text = body.decode("utf-8")
except UnicodeDecodeError as e:
    errs.append(f"BOM 之后的字节不是合法 UTF-8：{e}")
    utf8_text = None

# BOM 只许出现在文件开头一个。第二个 U+FEFF 会作为普通字符留在脚本里，PowerShell 5.1 按
# 「表达式或语句中包含意外的标记」当场失败 —— 而且它是自己补出来的：给已经带 BOM 的文件
# 再补一次 EF BB BF 是最常见的手滑（本轮改脚本头注释时就补出过第二个，门禁当场拦下）。
if utf8_text is not None:
    stray = utf8_text.count("\ufeff")
    if stray:
        errs.append(f"BOM 之外还有 {stray} 个 U+FEFF（第二个 BOM 落在脚本正文里）："
                    "PowerShell 只认开头那一个，多出来的按非法字符报错")

# 模拟「没 BOM 时被 ANSI 解码」的后果。ANSI 解码几乎不会抛（未知字节走 replace），
# 所以真正要比的是：误读之后定界符 / 括号的数量有没有变。
# 扫多个代码页而不是只扫 cp936 —— 这不是中文 Windows 独有的坑：UTF-8 三字节中文的
# 中间字节常落在 0x91-0x94，而 cp1252（西欧）/ cp1251（俄文）把这些单字节直接定义成
# ‘ ’ “ ”，不需要像双字节代码页那样配对。实测线上 0.1.6 那份 install-service.ps1
# （正确解出来弯引号 0 个）：cp936 多 1 个、cp949 多 1 个、cp1252 与 cp1251 各多 162 个，
# cp932 / cp850 结构不炸但消息全乱。也就是说这套包在任何语言的 Windows PowerShell 5.1
# 上都装不上（西欧/俄文错得比中文还多两个数量级），只有 PS7（默认 UTF-8）能跑。
swallow = ""
if utf8_text is not None:
    worst = None   # (codepage, dq, db, extra)
    for cp in ("cp936", "cp1252", "cp850", "cp949", "cp1251"):
        try:
            g = body.decode(cp, errors="replace")
        except LookupError:
            continue
        dq = sum(g.count(c) - utf8_text.count(c) for c in STRUCT)
        db = sum(abs(g.count(c) - utf8_text.count(c)) for c in BRACKETS)
        extra = [c for c in STRUCT if g.count(c) > utf8_text.count(c)]
        if worst is None or dq > worst[1]:
            worst = (cp, dq, db, extra)
    if worst and (worst[1] or worst[2]):
        cp, dq, db, extra = worst
        lines = []
        if dq:
            lines.append(f"凭空多出定界符 {''.join(repr(c) for c in extra)}（{dq} 个）")
        if db:
            lines.append(f"括号数量偏差 {db}")
        detail = f"按 {cp.upper()} 误读会" + "、".join(lines)
        if not bom:
            errs.append(detail + " —— PowerShell 里这就是「表达式或语句中包含意外的标记」")
        else:
            swallow = detail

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
