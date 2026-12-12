#!/usr/bin/env bash
# 门禁：install.sh 必须能在 **macOS 自带的 /bin/bash 3.2** 上跑完。
#
# 为什么要有这个文件：0.1.4/0.1.5 的 macOS 首装死在
#
#     ./install.sh: line 513: CFG\xef: unbound variable
#
# 原因是变量名紧跟全角括号这种写法。bash 4.4+ 在解析参数名时认多字节字符，
# `$CFG` 后面紧跟全角括号就到此为止；**bash 3.2 把 >=0x80 的字节也当成名字的一部分**，
# 于是它查的是一个名字为 "CFG\xef\xbc\x88..." 的变量 —— 不存在，`set -u` 直接打死脚本。
# 开发机和 CI 的 runner 都是 bash 5.x，所以这类 bug 在这两处永远看不见，只在用户机器上炸。
# 同类坑还有大小写展开、mapfile、关联数组、-v 测试这些 4.x 才有的写法，一并扫掉。
#
#   ./packaging/bash32-lint.sh <file.sh> [...]      # 有命中就 exit 1 并列出行号
set -uo pipefail

[ $# -gt 0 ] || { echo "用法: $0 <file.sh> [...]" >&2; exit 2; }
# 探测要真跑一次：测试套件里会临时放一个 exit 1 的假 python3，光看 PATH 里有没有是骗人的
# —— 那样扫描器会「一声不吭地失败」，和「扫出违规」混在一起，比没有门禁更糟。
command -v python3 >/dev/null 2>&1 && python3 -c 'import sys' >/dev/null 2>&1 \
  || { echo "这个门禁要能用的 python3（装了但跑不起来？）" >&2; exit 2; }

python3 - "$@" <<'PY'
import re, sys

# 变量名后面直接跟非 ASCII 字节（全角括号、冒号、逗号……）。3.2 会把这些字节吞进变量名。
BARE = re.compile(rb'\$[A-Za-z_][A-Za-z0-9_]*[\x80-\xff]')
# 只在 bash 4+ 存在的写法。
BASH4 = [
    (re.compile(rb'\$\{[A-Za-z_][A-Za-z0-9_]*(?:,,|\^\^|@@|@Q)'), 'bash4 展开（,,/^^/@Q）'),
    (re.compile(rb'(?<![\w-])(mapfile|readarray)\b'),             'mapfile/readarray（bash4）'),
    (re.compile(rb'declare\s+-[a-z]*A'),                          'declare -A 关联数组（bash4）'),
    (re.compile(rb'\[\[\s+-[nv]\s'),                              '[[ -v / -n ]] 里的 -v（bash4.1）'),
    (re.compile(rb'(?<!\d)&>>'),                                  '&>>（bash4）'),
    (re.compile(rb'local\s+-n\s'),                                'local -n nameref（bash4.3）'),
    (re.compile(rb'\bwait\s+-n\b'),                               'wait -n（bash4.3）'),
    (re.compile(rb'shopt\s+-s\s+globstar'),                       'globstar（bash4）'),
    (re.compile(rb';;&'),                                         'case ;;&（bash4）'),
]
# 3.2 + set -u 下，空数组 "${a[@]}" 报 unbound（4.4 才修）；这里只报「定义了却没赋值就用」。
EMPTY_ARR = re.compile(rb'\$\{[A-Za-z_][A-Za-z0-9_]*[@*]\}')

bad = 0
for path in sys.argv[1:]:
    # 自指：本文件里那些模式是「待查写法」的样本（正则的数据），不是实装代码。
    if path.rstrip('/').split('/')[-1] == 'bash32-lint.sh':
        continue
    try:
        data = open(path, 'rb').read()
    except OSError as e:
        print(f"{path}: 读不到（{e}）"); bad += 1; continue
    lines = data.split(b'\n')
    def show(m, why):
        global bad
        ln = data[:m.start()].count(b'\n') + 1
        snippet = lines[ln - 1].decode('utf-8', 'replace').strip()
        print(f"{path}:{ln}: {why}\n    {snippet[:160]}")
        bad += 1
    for m in BARE.finditer(data):
        show(m, "裸 $VAR 紧跟非 ASCII —— bash 3.2 把它吞进变量名，写成 ${VAR}")
    for rx, why in BASH4:
        for m in rx.finditer(data):
            show(m, why + " —— macOS 的 /bin/bash 是 3.2")
    if path.endswith('install.sh'):
        for m in EMPTY_ARR.finditer(data):
            show(m, "数组展开：3.2 + set -u 下空数组会 unbound，除非保证非空")

sys.exit(1 if bad else 0)
PY
