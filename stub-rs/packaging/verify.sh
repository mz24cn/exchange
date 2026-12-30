#!/usr/bin/env bash
# 发布包体检：只验「包本身」对不对（内容、权限、架构、链接方式、校验和、能否启动），
# 不验业务链路 —— 业务链路走 harness 的端到端矩阵。
#
#   ./packaging/verify.sh [dist/<version>]
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
OUT="${1:-}"
[ -z "$OUT" ] && OUT="$ROOT/dist/$(cat "$ROOT/dist/VERSION" 2>/dev/null || ls "$ROOT/dist" | sort -V | tail -1)"

fail=0
ok()   { printf '  OK   %s\n' "$1"; }
bad()  { printf '  FAIL %s\n' "$1"; fail=$((fail+1)); }
note() { printf '  ..   %s\n' "$1"; }

# ---------------- 仓库侧门禁（跟具体产物无关，先跑）----------------
# 包体自检只能保证「这一份包里的 install.sh」能跑；仓库里另外几十个 .sh / .ps1
# （测试脚本、门禁脚本、发布脚本）坏在同样的坑上，而 CI 的 macos job 用的就是
# /usr/bin/bash = 3.2。0.1.6 那轮 install-identity.sh 里一个裸 $CODE 紧跟全角括号
# 就是这么炸的 —— 测试脚本自己炸比 install.sh 炸更难查：它只在 macos runner 上红。
# $SHFILES 故意不加引号展开：这里全是 packaging 下的路径，不含空格；用 -print0
# 就得把结果过一层子 shell，得不偿失。
SHFILES=$(find "$HERE" -name '*.sh' -not -path '*/dist/*' 2>/dev/null | sort)
if [ -n "$SHFILES" ]; then
  if bash "$HERE/bash32-lint.sh" $SHFILES >/dev/null 2>&1; then
    ok "仓库 $(printf '%s\n' $SHFILES | wc -l) 个 .sh 兼容 bash 3.2"
  else
    bad "有 .sh 在 bash 3.2 下会炸（看 bash32-lint.sh 的输出）"
    # 别 grep '^\[err\]'：lint 输出的不是这个前缀，一过滤就什么都不剩，体检只留下
    # 「有 .sh 会炸」这一行——正是「报错不带上下文」要治的病。直接给原文前几行。
    bash "$HERE/bash32-lint.sh" $SHFILES 2>&1 | head -8 | sed 's/^/       /'
  fi
fi
PS1FILES=$(find "$HERE" -name '*.ps1' 2>/dev/null | sort)
if [ -n "$PS1FILES" ]; then
  if bash "$HERE/ps1-lint.sh" $PS1FILES >/dev/null 2>&1; then
    ok "仓库 $(printf '%s\n' $PS1FILES | wc -l) 个 .ps1 带 UTF-8 BOM、无 PS7 专属语法"
  else
    bad "有 .ps1 会被 PowerShell 5.1 按 ANSI 代码页读坏（看 ps1-lint.sh 的输出）"
    bash "$HERE/ps1-lint.sh" $PS1FILES 2>&1 | grep '^\[err\]' | head -5 | sed 's/^/       /'
  fi
fi

[ -d "$OUT" ] || { echo "找不到产物目录: $OUT"; exit 2; }
cd "$OUT"

command -v sha256sum >/dev/null || { echo "缺 sha256sum"; exit 2; }
# 校验和文件有两个名字：build.sh 在 dist/ 下写 SHA256SUMS.txt；release 与中心镜像里那份带版本号
# （stubd-<ver>-SHA256SUMS.txt，首页和 packaging/tests/manifest-serve.sh 认的是这个）。体检要能
# 对着任一份跑，否则「体检一下中心真正发出去的那批包」这件事就做不了。
sums_list="SHA256SUMS.txt"
[ -f "SHA256SUMS.txt" ] || sums_list=""
# 中心的镜像目录是**累积**的（0.1.3/0.1.5/0.1.6 一起躺着，老节点按老清单升级要能下到），
# 所以每一代各自的 SUMS 都得验。以前这里只取 `ls | head -1`，字典序最小 = 最老那代 ——
# 也就是说新包的哈希一次都没在这儿核过。
for sv in $(ls stubd-*-SHA256SUMS.txt 2>/dev/null | sort -V); do sums_list="$sums_list $sv"; done
if [ -z "${sums_list// /}" ]; then
  echo "找不到校验和文件（SHA256SUMS.txt 或 stubd-<ver>-SHA256SUMS.txt）：$OUT"
  exit 2
fi
for SUMS in $sums_list; do
  if sha256sum -c "$SUMS" >/dev/null 2>&1; then
    ok "$SUMS 全部匹配（$(wc -l < "$SUMS") 个文件）"
  else
    bad "$SUMS 校验失败"
  fi
done
# 后面「清单↔目录对账」仍按最新一代那份 SUMS 说话（dist/<ver> 只有一个版本，取谁都一样）。
SUMS="$(printf '%s\n' $sums_list | grep -v '^SHA256SUMS\.txt$' | tail -1)"
[ -n "$SUMS" ] || SUMS="SHA256SUMS.txt"

# 目录里最新的那代版本号。行为类门禁（如 macOS bash 3.2 兼容）只对这一代判失败：老包是留着
# 给老节点升级用的，把发版卡死在一个改不动的历史文件上没有意义 —— 但必须说出来是哪些包坏。
# 0.1.31 起对外产物是 stubd-<ver>-<平台>-install.sh / -install.ps1（自解压），
# tar.gz / zip 退成外壳里的载荷。两种名字都要认：中心镜像目录里同时躺着历史 tar 包
# （老节点升级要拿它们当对照），只认一种就会把 NEWEST_VER 取错，连带后面
# 「历史包只 note 不 bad」那条判断跟着错。
NEWEST_VER="$(ls stubd-*-install.sh stubd-*-install.ps1 stubd-*.tar.gz stubd-*.zip 2>/dev/null \
              | sed -n 's/^stubd-\([^-]*\)-.*/\1/p' | sort -V | tail -1)"

# MANIFEST 与目录里实际躺着的包必须一一对应：否则「首页列出的包」和「能下载的包」
# 会分叉（上一轮下掉的目标最容易在这露馅）。
if [ -f MANIFEST.json ]; then
python3 - "$SUMS" MANIFEST.json > /tmp/manifest-check-$$ <<'PY'
import json, sys
sums = {l.split()[-1] for l in open(sys.argv[1], encoding='utf-8') if l.strip()}
m = json.load(open(sys.argv[2], encoding='utf-8'))
listed = {a['file'] for a in m.get('artifacts', [])}
missing, extra = sorted(listed - sums), sorted(sums - listed)
for f in missing: print("MANIFEST_HAS", f)
for f in extra:   print("SUMS_HAS", f)
if not missing and not extra: print("MATCH", len(listed))
PY
if grep -q '^MATCH' /tmp/manifest-check-$$; then
  ok "MANIFEST 与 SHA256SUMS 一一对应（$(awk '/^MATCH/{print $2}' /tmp/manifest-check-$$) 个包）"
else
  bad "MANIFEST 与 SHA256SUMS 不一致: $(grep -v '^MATCH' /tmp/manifest-check-$$ | tr '\n' ' ')"
fi
rm -f /tmp/manifest-check-$$
else
  note "没有 MANIFEST.json（这是中心镜像目录而不是 dist/）：跳过清单↔目录对账，"
  note "这一层由 publish-manifest-from-github.sh 的逐包哈希核对兜着（对不上它不写清单）"
fi

magic() { python3 - "$1" <<'PY'
import sys
p = sys.argv[1]
mode = "zip"
with open(p, "rb") as f:
    head = f.read(8)
if head[:2] == b"\x1f\x8b":
    mode = "tar.gz"
elif head[:4] == b"!<ar":
    mode = "deb(ar)"
elif head[:2] == b"PK":
    mode = "zip"
print(mode)
PY
}

# Mach-O 架构与代码签名（macOS 上 arm64 二进制没签名根本不给执行；tar 打包也不该把签名洗掉）
machinfo() { python3 - "$1" <<'PY'
import struct, sys
d = open(sys.argv[1], 'rb').read()   # 整份读：签名尾巴在文件末尾，读前 4MB 会把有签名的判成没签名
magic = struct.unpack_from('<I', d, 0)[0]
if magic != 0xfeedfacf:
    print("not-thin-macho:%#x" % magic); raise SystemExit
cpu, ncmds = struct.unpack_from('<I', d, 4)[0], struct.unpack_from('<I', d, 16)[0]
# LC_CODE_SIGNATURE 是 0x1d（0x20 是 LC_LAZY_LOAD_DYLIB，写错就把有签名的包判成没签名），
# 签名 blob 的 magic 按大端存：0xfade0cc0 = CSMAGIC_CODEDIRECTORY（ld 直接给的 ad-hoc 就是它），
# 0xfaded7cd = CSSUPERBLOB（codesign -s - 之后常见）。别照抄 CSSLOT_* 的槽位号。
off, sig, kind = 32, False, ""
for _ in range(ncmds):
    cmd, size = struct.unpack_from('<II', d, off)
    if cmd == 0x1d:                                   # LC_CODE_SIGNATURE
        dataoff, datasize = struct.unpack_from('<II', d, off + 8)
        if datasize >= 16 and dataoff + 16 <= len(d):
            magic = struct.unpack_from('>I', d, dataoff)[0]
            if magic in (0xfade0cc0, 0xfaded7cd):
                sig = True
                flags = struct.unpack_from('>I', d, dataoff + 12)[0]
                if magic == 0xfaded7cd:               # superblob 里再找 code directory
                    p = dataoff + 8
                    while p < dataoff + datasize - 8:
                        m2, l2 = struct.unpack_from('>II', d, p)
                        if m2 == 0xfade0cc0:
                            flags = struct.unpack_from('>I', d, p + 12)[0]
                            break
                        if l2 < 8: break
                        p += l2
                kind = "linker-signed" if flags & 0x08 else ("adhoc" if flags & 0x02 else "signed")
    if size < 8: break
    off += size
print("%#x %s%s" % (cpu, sig and kind or "UNSIGNED", ""))
PY
}

# ELF 架构与链接方式（不依赖 binutils：readelf 在最小化构建机上常常没有）
elfinfo() { python3 - "$1" <<'PY'
import struct, sys
d = open(sys.argv[1], 'rb').read(8192)
mach = struct.unpack_from('<H', d, 18)[0]
ph = struct.unpack_from('<Q', d, 0x20)[0]
es, num = struct.unpack_from('<HH', d, 0x36)
interp = any(struct.unpack_from('<I', d, ph + i*es)[0] == 3 for i in range(num))
print(f"{mach:x} {'interp' if interp else 'static'}")
PY
}

# ---------------- 自解压外壳自己的体检 ----------------
# 载荷「里面是什么」由下面那一大圈检查管（它们一行没改，收的文件换成还原出来的载荷）；
# 这一段只管外壳本身：标记完整、空跑不装、校验能挡住被改过的字节、以及「外壳里没有安装规则」。
SCRATCH="$(mktemp -d)"
trap 'rm -rf "$SCRATCH"' EXIT

for w in stubd-*-install.sh stubd-*-install.ps1; do
  [ -f "$w" ] || continue
  # 标记各恰好一次：外壳正文里那两个串是分段拼出来的，凑不出完整标记，所以这条判据
  # 不会被自己的注释污染。少一次 = 载荷被截；多一次 = 有人在文件里塞了第二份载荷。
  nb=$(grep -c "^__STUBD_PAYLOAD_BEGIN__$" "$w" 2>/dev/null || true)
  ne=$(grep -c "^__STUBD_PAYLOAD_END__$" "$w" 2>/dev/null || true)
  if [ "$nb" = "1" ] && [ "$ne" = "1" ]; then
    ok "$w 载荷标记各一次"
  else
    bad "$w 载荷标记 begin=$nb end=${ne}（应各 1 次）—— 文件不完整或被改动过"
  fi

  # 外壳里不该有任何安装动作：规则只在内层那份，两份实现迟早说出不同的话。
  if grep -qE 'useradd|systemctl enable|launchctl load|schtasks' "$w"; then
    bad "$w 外壳里出现了安装动作（useradd/systemctl/launchctl/schtasks）—— 规则应在内层"
  else
    ok "$w 外壳只做校验+解包+转交（没夹带安装规则）"
  fi

  case "$w" in
    *-install.sh)
      # 不带参数必须「只打说明、不动机器」：误执行的代价是在中心多出一个陌生节点档案，
      # 旧档案还接不回来，所以这条是产品判据不是风格判据。
      bare_out=$(bash "$w" 2>&1); bare_rc=$?
      if [ "$bare_rc" = "2" ] && printf '%s' "$bare_out" | grep -q -- '--setup-key'; then
        ok "$w 不带参数 = 打参数说明并退 2（不会当场生成 link_secret）"
      else
        bad "$w 不带参数：退出码 ${bare_rc}，输出里没有 --setup-key 说明（应当只打说明不装）"
      fi
      bash "$w" --verify-only >/dev/null 2>&1 \
        && ok "$w --verify-only 通过" || bad "$w --verify-only 失败（载荷和外壳对不上）"
      # 改一个字节必须被挡下来：这一条是整段设计的意义所在。
      python3 - "$w" "$SCRATCH/mut.sh" <<'PYM' || bad "$w 造损坏副本失败"
import pathlib, sys
src, dst = sys.argv[1], sys.argv[2]
b = bytearray(pathlib.Path(src).read_bytes())
mark = b"__STUBD_" + b"PAYLOAD_BEGIN__"
i = b.index(mark) + len(mark) + 1
b[i] = 65 if b[i] != 65 else 66      # 换成 'A'/'B'：仍是合法 base64，绕过字符集检查，专测摘要
pathlib.Path(dst).write_bytes(bytes(b))
PYM
      if bash "$SCRATCH/mut.sh" --verify-only >/dev/null 2>&1; then
        bad "$w 载荷被改过一个字节却仍校验通过 —— 摘要没起作用"
      else
        ok "$w 载荷被改一字节即被拒（SHA-256 生效）"
      fi
      rm -f "$SCRATCH/mut.sh"
      ;;
    *-install.ps1)
      bash "$HERE/ps1-lint.sh" "$w" >/dev/null 2>&1 \
        && ok "$w 外壳自身带 UTF-8 BOM（中文 Windows 上 PowerShell 5.1 能读）" \
        || bad "$w 外壳编码会被中文 Windows 按 ANSI 误读（见 ps1-lint.sh 输出）"
      ;;
  esac

  # 还原载荷：给下面那些「包里面是什么」的检查用。.sh 走外壳的 --unpack（顺带实测外壳），
  # .ps1 只能按同样标记规则解 base64（本机没有 PowerShell）。还原不出来就是发布事故。
  unw=$(bash "$HERE/selfextract/unwrap-payload.sh" "$w" "$SCRATCH" 2>/tmp/unwrap-err-$$)
  if [ -n "$unw" ] && [ -f "$unw" ]; then
    ok "$w 载荷可还原 -> $(basename "$unw")"
  else
    bad "$w 载荷还原失败：$(tr '\n' ' ' < /tmp/unwrap-err-$$)"
  fi
  rm -f "/tmp/unwrap-err-$$"
done

for f in stubd-*; do
  [ -f "$f" ] || continue
  # 自解压外壳不是 tar/zip，直接喂给下面的分支会一律落到「不认识」。把 $f 换成上面
  # 还原出来的那份载荷，检查逻辑本身一行不用改。
  case "$f" in
    *-install.sh)  f="$SCRATCH/${f%-install.sh}.tar.gz" ;;
    *-install.ps1) f="$SCRATCH/${f%-install.ps1}.zip" ;;
  esac
  [ -f "$f" ] || continue
  case "$f" in
    *.tar.gz)
      # 先整体取列表再 grep：grep -q 提前关管道会让 tar/dpkg-deb 以 SIGPIPE 报错，
      # 看起来像「包里缺文件」，其实是检查器自己的假阳性。
      list=$(tar tzf "$f" 2>/dev/null) || bad "$f 损坏"
      verbose=$(tar tzvf "$f" 2>/dev/null)
      for need in bin/stubd etc/stubd/config.example.toml share/doc/stubd/README.md; do
        echo "$list" | grep -q "$need" || bad "$f 缺 $need"
      done
      case "$f" in
        *windows*) : ;;
        *) echo "$list" | grep -q "install.sh" || bad "$f 缺 install.sh" ;;
      esac
      exec_bits=$(echo "$verbose" | awk '$1 ~ /^-rwx/ {print $6}' | grep -vE '(^|/)(stubd|stubd.exe|install.sh)$' | tr '\n' ' ')
      [ -z "$exec_bits" ] || bad "$f 文档带执行位: $exec_bits"
      # 包内二进制架构与目标一致；Linux 目标还必须是全静态
      tmp=$(mktemp -d)
      tar xzf "$f" -C "$tmp"
      bin="$tmp/$(tar tzf "$f" | head -1)"
      case "$f" in
        *linux-x86_64*|*linux-arm64*)
          info=$(elfinfo "$bin/bin/stubd")
          want=3e; label=x86-64
          case "$f" in *linux-arm64*) want=b7; label=AArch64 ;; esac
          [ "${info%% *}" = "$want" ] && ok "$f 架构=$label" || bad "$f 架构不是 ${label}（elf=${info}）"
          [ "${info##* }" = static ] && ok "$f 全静态：与发行版 glibc 无关" \
            || bad "$f 带 PT_INTERP：这种包会挑目标机的 libc 版本"
          ;;
        *windows*) python3 -c "import sys;d=open(sys.argv[1],'rb').read(2);sys.exit(0 if d==b'MZ' else 1)" "$bin/bin/stubd.exe" && ok "$f 是 PE(exe)" || bad "$f 不是 PE" ;;
        *macos-arm64*|*macos-x86_64*)
          minfo=$(machinfo "$bin/bin/stubd")
          want=0x100000c; label=arm64
          case "$f" in *macos-x86_64*) want=0x1000007; label=x86-64 ;; esac
          [ "${minfo%% *}" = "$want" ] && ok "$f 架构=${label}（Mach-O thin）" || bad "$f 架构不是 ${label}（macho=${minfo}）"
          # ad-hoc 签名就够本机跑（不签名的 arm64 直接不给执行）。签名在 Mach-O 里，
          # 但「Linux 上重新打包 mac 产物」这类操作能把它洗掉，所以每次发布都实测一遍。
          case "${minfo##* }" in
            linker-signed|adhoc|signed) ok "$f 带代码签名（${minfo##* }，未公证：本机可跑、浏览器下载要清隔离位）" ;;
            *) bad "$f 没有代码签名：macOS 上执行会被系统杀掉" ;;
          esac
          echo "$list" | grep -q 'share/satnet/com.satnet.stubd.plist' \
            && ok "$f 带 LaunchDaemon plist（--system 能常驻）" \
            || bad "$f 缺 plist：mac 上 --system 装不成常驻"
          ;;
      esac
      # 生命周期脚本自己也要体检：Linux 只发 tar.gz + install.sh，装/启/卸都得靠它
      sh_file=$(tar tzf "$f" | grep -m1 'install.sh$')
      if [ -n "$sh_file" ]; then
        tar xzf "$f" -C "$tmp" "$sh_file" 2>/dev/null
        s="$tmp/$sh_file"
        grep -q -- '--uninstall' "$s" && ok "$f install.sh 有卸载开关" || bad "$f install.sh 没有 --uninstall"
        grep -q 'systemctl enable satnet-stubd' "$s" && ok "$f install.sh 默认开机自启" || bad "$f install.sh 没有默认 enable"
        # 0640 这条以前是假失败：install.sh 写的是 `chmod 0640 "$CFG"`，门禁只匹配字符串
        # `chmod 640`，于是 0.1.1 的 CI 红了两次而包本身没问题。正则放宽到 0*640，同时要求
        # 同一行确实在动配置路径 —— 否则哪天写成 chmod 0640 /etc/shadow 也能过，就白设门禁了。
        # 0.1.5 起 chown 一律走 own_path（BSD 上 `chown root:root` 会失败，见 §macOS 首装），
        # 所以认「同一行把 0640 交给 chmod/own_path 并落在 $CFG 上」；`[^#]*` 是为了不把
        # 讲解 0640 的注释行当成实装。
        grep -Eq '^[[:space:]]*[^#]*0*640.*"[$]{?\(?(CFG|cfg)' "$s" \
          && ok "$f install.sh 给配置设 0640（服务用户可读）" \
          || bad "$f install.sh 没给 config 设 0640：User=stubd 会读不到配置"
        bash -n "$s" && ok "$f install.sh 语法过（bash -n）" || bad "$f install.sh 语法不过"
        # macOS 的 /bin/bash 是 3.2：`$CFG` 紧跟全角括号会被吞进变量名，set -u 下当场
        # unbound variable —— bash -n 与开发机的 bash 5 都看不出来（0.1.5 的 macOS 首装
        # 就死在这，见 §29），所以这一层必须扫「包里的这份脚本」，不是仓库里的。
        # 用 bash 显式调：这个仓库 core.fileMode=false，新加的脚本 chmod +x 不进 index，
        # 干净检出后直接执行会 Permission denied —— 0.1.6 第一次 CI 就是这么红的。
        pkgver=$(printf '%s' "$f" | sed -n 's/^stubd-\([^-]*\)-.*/\1/p')
        if bash "$HERE/bash32-lint.sh" "$s"; then
          ok "$f install.sh 兼容 macOS 自带的 bash 3.2"
        elif [ "$pkgver" = "$NEWEST_VER" ]; then
          bad "$f install.sh 有 bash 3.2 跑不了的写法（上面列出行号）"
        else
          note "${f}：历史镜像包（${pkgver}）过不了新版 macOS 门禁 —— 拿它首装 macOS 会死，留着只为老节点升级"
        fi
        # 顺序闸门（mac）：清隔离位必须早于「执行包里的二进制」。0.1.1 是反的 —— 浏览器
        # 下载的包带 com.apple.quarantine，第一个撞上 Gatekeeper 的是 --print-paths 自检，
        # 脚本报的是「$BIN 读不通这份配置」，用户去查 config 什么都查不到，原因其实是隔离位。
        strip=$(grep -n 'xattr.*com\.apple\.quarantine' "$s" | head -1 | cut -d: -f1)   # 只认动手清的那行，注释里提一句不算
        first=$(grep -n '"\$BIN" --' "$s" | head -1 | cut -d: -f1)
        if [ -n "${strip:-}" ] && [ -n "${first:-}" ] && [ "$strip" -lt "$first" ]; then
          ok "$f install.sh 第 $strip 行清隔离位 < 第 $first 行执行包内二进制"
        else
          bad "$f install.sh 清隔离位没有排在执行包内二进制之前（${strip:-无} / ${first:-无}）：浏览器下载的包会误报成配置读不通"
        fi
        grep -q 'useradd\|adduser' "$s" && ok "$f install.sh 自建 stubd 用户" || bad "$f install.sh 不建服务用户"
      fi
      rm -rf "$tmp"
      ;;
    *.deb)
      dpkg-deb -f "$f" Package Version Architecture >/dev/null 2>&1 && ok "$f 元数据可读" || bad "$f 元数据缺失"
      arch=$(dpkg-deb -f "$f" Architecture)
      # deb 文件名保持 Debian 的架构写法（amd64），只有 tar 包用 x86_64 —— 两套写法各有主人，别混
      case "$f" in *_linux-amd64.deb) [ "$arch" = amd64 ] || bad "$f Architecture=$arch";; *_linux-arm64.deb) [ "$arch" = arm64 ] || bad "$f Architecture=$arch";; esac
      deblist=$(dpkg-deb -c "$f" 2>/dev/null)
      for need in ./usr/local/bin/stubd ./etc/stubd/config.example.toml ./usr/lib/systemd/system/satnet-stubd.service ./usr/lib/tmpfiles.d/stubd.conf; do
        echo "$deblist" | grep -q "$need" || bad "$f 缺 $need"
      done
      dpkg-deb -e "$f" /tmp/debx-$$ >/dev/null 2>&1
      for s in postinst prerm postrm control; do [ -f "/tmp/debx-$$/$s" ] || bad "$f 缺 DEBIAN/$s"; done
      # 配置权限守一下：postinst 若把 /etc/stubd/config.toml 设成 0600（属主 root），
      # User=stubd 的服务就读不到自己的配置，装完直接起不来 —— 实测踩过。
      if grep -q 'chmod 600 /etc/stubd/config.toml' "/tmp/debx-$$/postinst" 2>/dev/null; then
        bad "$f postinst 把配置设成 0600：以 stubd 运行的服务读不到"
      elif grep -q 'chmod 640 /etc/stubd/config.toml' "/tmp/debx-$$/postinst" 2>/dev/null; then
        ok "$f postinst 配置权限 root:stubd 0640（服务用户可读）"
      else
        bad "$f postinst 未显式设置 /etc/stubd/config.toml 权限"
      fi
      rm -rf "/tmp/debx-$$"
      ok "$f 含 postinst/prerm/postrm（不会自动启用带占位令牌的设备）"
      ;;
    *.zip)
      python3 - "$f" <<'PY' || bad "$f 不可读"
import sys, zipfile
z = zipfile.ZipFile(sys.argv[1])
names = z.namelist()
for need in ("bin/stubd.exe", "etc/stubd/config.example.toml", "install-service.ps1", "uninstall-service.ps1"):
    assert any(n.endswith(need) for n in names), f"缺 {need}"
print("  OK   " + sys.argv[1] + " 含 exe + 配置样例 + 服务脚本")
PY
      # Windows 的 .ps1 是给 Windows PowerShell 5.1 读的：无 BOM 的 UTF-8 在中文 Windows 上
      # 按系统 ANSI（CP936）解码，字节错位时会凭空造出一个弯引号，而 PowerShell 把弯引号
      # 当字符串定界符 —— 于是一路吞掉后面的 ) } <。0.1.6 的用户首装就是这副死法（§31）。
      # 和 macOS 的 bash 3.2 那条一样：扫「包里的这一份」，本机 PowerShell 不存在也没关系，
      # 门禁自己模拟那次误读（packaging/ps1-lint.sh）。历史镜像包只 note 不 bad。
      pkgver=$(printf '%s' "$f" | sed -n 's/^stubd-\([^-]*\)-.*/\1/p')
      wtmp=$(mktemp -d)
      # zip 必须是**平的**（根层直接是 bin/ etc/ share/ *.ps1 *.cmd）：Windows 资源管理器
      # 「全部提取」会按 zip 名先建一层目录，包内再自带一层就是用户实测的那个
      # `stubd-0.1.7-windows-x86_64\stubd-0.1.7-windows-x86_64`（「安装路径也不对」，§33.3）。
      # 只按最外层判断：老包（0.1.7 及更早）确实是套一层的，改了会误伤历史镜像，只 note。
      nested=$(python3 -c 'import sys,zipfile;print("yes" if any(n.startswith("stubd-") for n in zipfile.ZipFile(sys.argv[1]).namelist()) else "0")' "$f" 2>/dev/null || echo unknown)
      case "$nested" in
        0) ok "$f 的 zip 是平的（解压到哪，脚本就在那一层）" ;;
        unknown) bad "$f 读不出 zip 目录层级（python3 不可用或包损坏）" ;;
        *) if [ "$pkgver" = "$NEWEST_VER" ]; then
             bad "$f 的 zip 里套了一层 stubd-*：资源管理器会自动再建一层，用户永远多钻一层目录"
           else
             note "${f}：历史镜像包（${pkgver}）的 zip 带一层同名目录 —— 用它装 Windows 记得先 cd 进那一层"
           fi ;;
      esac
      python3 - "$f" "$wtmp" <<'PY'
import sys, zipfile, os
z = zipfile.ZipFile(sys.argv[1])
for n in z.namelist():
    if n.endswith(".ps1") or n.endswith(".cmd"):
        open(os.path.join(sys.argv[2], os.path.basename(n)), "wb").write(z.read(n))
PY
      if ! ls "$wtmp"/*.ps1 >/dev/null 2>&1; then
        bad "$f 解不出 .ps1（上面刚说含服务脚本）"
      elif bash "$HERE/ps1-lint.sh" "$wtmp"/*.ps1 >/dev/null 2>&1; then
        ok "$f 的 .ps1 能被中文 Windows 的 PowerShell 5.1 解码（UTF-8 BOM）"
      elif [ "$pkgver" = "$NEWEST_VER" ]; then
        bash "$HERE/ps1-lint.sh" "$wtmp"/*.ps1 || true
        bad "$f 的 .ps1 在中文 Windows 上会被 GBK 误读（上面列出文件与原因）"
      else
        note "${f}：历史镜像包（${pkgver}）的 .ps1 没有 BOM —— 拿它首装 Windows 会死，留着只为老节点升级"
      fi
      # .cmd 启动器（0.1.8 起随包）：cmd.exe 里敲 `.\install-service.ps1` 不一定执行 PowerShell ——
      # 很多机器 .ps1 的默认「打开」动词是记事本（资源管理器双击同理），于是安装器被当成文本打开：
      # 零输出、无报错、什么都没写、中心看不到节点（0.1.7 用户实测）。.cmd 写死 powershell -File
      # 绕开关联。它自己两条硬约束：纯 ASCII（cmd.exe 按控制台 OEM 码页逐行读 .cmd，非 ASCII 一律
      # 变 ?）、CRLF（LF-only 批处理的标签/GOTO 会走偏）。历史镜像包没这文件只 note。
      cmdmissing=""
      for c in install-service uninstall-service; do
        [ -f "$wtmp/$c.cmd" ] || cmdmissing="${cmdmissing} $c.cmd"
      done
      if [ -n "$cmdmissing" ]; then
        if [ "$pkgver" = "$NEWEST_VER" ]; then
          bad "$f 缺${cmdmissing}：没有它，cmd.exe 里跑 .ps1 会被文件关联接走（记事本打开 = 零输出 = 没装）"
        else
          note "${f}：历史镜像包（${pkgver}）没有 .cmd 启动器 —— 用它装 Windows 必须自己写 powershell -File"
        fi
      else
        for c in install-service uninstall-service; do
          cm="$wtmp/$c.cmd"
          nonascii=$(python3 -c 'import sys;d=open(sys.argv[1],"rb").read();print("yes" if any(b>=0x80 for b in d) else "0")' "$cm")
          [ "$nonascii" = "0" ] && ok "$f $c.cmd 纯 ASCII（cmd.exe 按 OEM 码页读也不会有 ?）" \
            || bad "$f $c.cmd 含非 ASCII：cmd.exe 按控制台码页逐行读，那行会坏"
          eol=$(python3 -c 'import sys;d=open(sys.argv[1],"rb").read();print("crlf" if b"\r\n" in d else "lf")' "$cm")
          [ "$eol" = "crlf" ] && ok "$f $c.cmd 行尾 CRLF" || bad "$f $c.cmd 行尾是 LF：批处理的标签/GOTO 会走偏"
          grep -q -- '-ExecutionPolicy Bypass -File' "$cm" && ok "$f $c.cmd 走 powershell -File（不吃 .ps1 文件关联）" \
            || bad "$f $c.cmd 没有 powershell -File —— 起不到绕开关联的作用"
          grep -q 'S-1-16-12288' "$cm" && ok "$f $c.cmd 按完整性级别 SID 查提权（不靠 net session/本地化文本）" \
            || bad "$f $c.cmd 缺提权检查：注册计划任务需要管理员，缺了会装一半"
        done
      fi
      rm -rf "$wtmp"
      ;;
  esac
done

# 本机可执行性（只跑与架构无关的 --version / --print-paths）
NATIVE=""
case "$(uname -m)" in
  # 载荷可能只在 SCRATCH 里（自解压包解出来的），两处都找。
  x86_64)  NATIVE=$(ls "$OUT"/stubd-*-linux-x86_64.tar.gz "$SCRATCH"/stubd-*-linux-x86_64.tar.gz 2>/dev/null | head -1) ;;
  aarch64) NATIVE=$(ls "$OUT"/stubd-*-linux-arm64.tar.gz "$SCRATCH"/stubd-*-linux-arm64.tar.gz 2>/dev/null | head -1) ;;
esac
if [ -n "${NATIVE:-}" ] && [ -f "$NATIVE" ]; then
  tmp=$(mktemp -d)
  tar xzf "$NATIVE" -C "$tmp"
  bin=$(find "$tmp" -name stubd -type f | head -1)
  v=$("$bin" --version 2>&1)
  echo "$v" | grep -q "stubd" && ok "--version: $v" || bad "--version 异常: $v"
  HOME=/tmp/stubd-verify-home "$bin" --print-paths --secret 0123456789abcdef >/tmp/pp.out 2>&1
  grep -q "state_dir=" /tmp/pp.out && ok "--print-paths 正常（身份目录可见）" || bad "--print-paths 异常: $(cat /tmp/pp.out)"
  grep -q "fallback=false" /tmp/pp.out && ok "状态目录解析非兜底路径" || note "状态目录走了兜底路径（发布包场景应显式设 HOME）"
  rm -rf "$tmp"
else
  note "本机架构无对应产物，跳过可执行性检查"
fi

# 交叉架构：有 qemu-user 就真跑一次。musl 全静态产物不需要目标机 sysroot，
# 所以 qemu-user 能把「交叉产物只是编出来了」升级成「真的能起进程」。
QEMU="$(command -v qemu-aarch64-static || command -v qemu-aarch64 || true)"
CROSS=""
XARCH=""
case "$(uname -m)" in
  x86_64)  CROSS=$(ls "$OUT"/stubd-*-linux-arm64.tar.gz "$SCRATCH"/stubd-*-linux-arm64.tar.gz 2>/dev/null | head -1); XARCH=aarch64-unknown-linux-musl ;;
  aarch64) CROSS=$(ls "$OUT"/stubd-*-linux-x86_64.tar.gz "$SCRATCH"/stubd-*-linux-x86_64.tar.gz 2>/dev/null | head -1); XARCH=x86_64-unknown-linux-musl
           QEMU="$(command -v qemu-x86_64-static || command -v qemu-x86_64 || true)" ;;
esac
if [ -n "${QEMU:-}" ] && [ -n "${CROSS:-}" ] && [ -f "$CROSS" ]; then
  tmp=$(mktemp -d)
  tar xzf "$CROSS" -C "$tmp"
  bin=$(find "$tmp" -name stubd -type f | head -1)
  v=$("$QEMU" "$bin" --version 2>&1)
  echo "$v" | grep -q "$XARCH" && ok "qemu 实测 $CROSS: $v" || bad "$CROSS 在 qemu 下异常: $v"
  rm -rf "$tmp"
else
  note "无 qemu-user：交叉产物只做了静态/架构检查，没实跑"
fi

echo
if [ "$fail" = 0 ]; then echo "发布包体检通过：$OUT"; else echo "发布包体检失败 $fail 项：$OUT"; fi
exit $fail
