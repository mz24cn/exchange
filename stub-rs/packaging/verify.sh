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

[ -d "$OUT" ] || { echo "找不到产物目录: $OUT"; exit 2; }
cd "$OUT"

command -v sha256sum >/dev/null || { echo "缺 sha256sum"; exit 2; }
# 校验和文件有两个名字：build.sh 在 dist/ 下写 SHA256SUMS.txt；release 与中心镜像里那份带版本号
# （stubd-<ver>-SHA256SUMS.txt，首页和 packaging/tests/manifest-serve.sh 认的是这个）。体检要能
# 对着任一份跑，否则「体检一下中心真正发出去的那批包」这件事就做不了。
SUMS="SHA256SUMS.txt"
[ -f "$SUMS" ] || SUMS="$(ls stubd-*-SHA256SUMS.txt 2>/dev/null | head -1)"
if [ -z "$SUMS" ] || [ ! -f "$SUMS" ]; then
  echo "找不到校验和文件（SHA256SUMS.txt 或 stubd-<ver>-SHA256SUMS.txt）：$OUT"
  exit 2
fi
if sha256sum -c "$SUMS" >/dev/null 2>&1; then ok "$SUMS 全部匹配（$(wc -l < "$SUMS") 个文件)"; else bad "$SUMS 校验失败"; fi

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

for f in stubd-*; do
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
        grep -Eq 'chmod[[:space:]]+0*640[[:space:]]+"?[$](CFG|cfg)' "$s" \
          && ok "$f install.sh 给配置设 0640（服务用户可读）" \
          || bad "$f install.sh 没给 config 设 0640：User=stubd 会读不到配置"
        bash -n "$s" && ok "$f install.sh 语法过（bash -n）" || bad "$f install.sh 语法不过"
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
      ;;
  esac
done

# 本机可执行性（只跑与架构无关的 --version / --print-paths）
NATIVE=""
case "$(uname -m)" in
  x86_64)  NATIVE=$(ls "$OUT"/stubd-*-linux-x86_64.tar.gz   2>/dev/null | head -1) ;;
  aarch64) NATIVE=$(ls "$OUT"/stubd-*-linux-arm64.tar.gz   2>/dev/null | head -1) ;;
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
  x86_64)  CROSS=$(ls "$OUT"/stubd-*-linux-arm64.tar.gz 2>/dev/null | head -1); XARCH=aarch64-unknown-linux-musl ;;
  aarch64) CROSS=$(ls "$OUT"/stubd-*-linux-x86_64.tar.gz 2>/dev/null | head -1); XARCH=x86_64-unknown-linux-musl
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
