#!/usr/bin/env bash
# stubd 发布打包：本机 + 可交叉构建的目标。
#
#   ./packaging/build.sh                      # 构建所有能构建的目标
#   ./packaging/build.sh --only linux-x86_64,windows-x86_64
#   ./packaging/build.sh --skip-build         # 复用已有 target/ 产物只打包
#   ./packaging/build.sh --deb                # 额外再出 .deb（默认不出）
#
# 产物：dist/<version>/
#   stubd-<ver>-<name>-install.sh（Linux/macOS）· stubd-<ver>-<name>-install.ps1（Windows）
#   SHA256SUMS.txt  VERSION  MANIFEST.json（--deb 时另有 .deb）
#
# 0.1.31 起不再对外发 tar.gz / zip：压缩包要多一步解压，而解压落点还能多钻一层目录
# （0.1.7 的 Windows 用户实测「安装路径也不对」，§33.3）。现在发的是**自解压安装器**：
# 载荷本体仍是 tar.gz / zip（里面的布局一字未改），只是在外面套了一层 base64 和一个
# 带 SHA-256 自校验的解包器。解包器只「校验 → 解到临时目录 → 原样转交参数」，
# 不复制任何安装规则 —— 规则仍然只有 install.sh / install-service.ps1 一份。
#
# 拿不到的工具链就**明确跳过并写进 MANIFEST**，不产出「大概能跑」的包。
# macOS 需要 macOS SDK（真机或 osxcross）—— Linux 上无法链接 Mach-O，直接列为不可构建。
#
# Linux 只出 musl 全静态一份（Debian/Ubuntu/CentOS/RHEL/
# Alma/Rocky/Alpine 通用），不再出 glibc 变体，deb 改成 --deb 才出。
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"

SKIP_BUILD=0
MAKE_DEB=0
KEEP_PAYLOAD=0
ONLY=""
while [ $# -gt 0 ]; do
  case "$1" in
    --only) ONLY="$2"; shift 2 ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    --deb) MAKE_DEB=1; shift ;;
    --no-deb) MAKE_DEB=0; shift ;;
    --keep-payload) KEEP_PAYLOAD=1; shift ;;   # 调试用：留着中间的 tar.gz/zip（不进清单）
    -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
    *) echo "未知参数: $1" >&2; exit 2 ;;
  esac
done

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
OUT="$ROOT/dist/$VERSION"
# dist/VERSION 是「上一次本地造了哪一版」的记号，verify.sh / 发布脚本都拿它当默认值。
# 只写 dist/<ver>/VERSION 而留下旧的 dist/VERSION，就会出这种事故：Cargo.toml 已经是
# 0.1.18，dist/VERSION 还停在 0.1.16，publish-manifest-from-github.sh 于是去 GitHub 找
# v0.1.16 的校验和（404），或者更糟——把上一版验过体检当这一版发出去。这里每次覆盖，
# 记号就永远跟着真正构建的那一版走。
# dist/ 也得先有：CI 的干净工作区里没有 dist/，重定向会直接报
# 「dist/VERSION: No such file or directory」（这一行跑在 mkdir $OUT 之前）。
mkdir -p "$ROOT/dist"
printf '%s\n' "$VERSION" > "$ROOT/dist/VERSION"

# 暂存树放真实文件系统：仓库所在挂载点常忽略 chmod（目录一律 777），
# 直接打包会产出「文档也带执行位」的包；dpkg-deb 还会因 DEBIAN 权限 777 直接报错。
STAGE="$(mktemp -d /tmp/stubd-stage.XXXX)"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$OUT" "$STAGE"

# 先把上一轮的目标清掉：SHA256SUMS 是按目录里现存的包生成的，publish-manifest.sh
# 也是按后缀拷贝。留着上一版（比如已下掉的 glibc 变体 / deb）就会一边从 MANIFEST
# 消失、一边继续被求和、继续被复制进 center 里发出去。
# 0.1.31 起还要清掉 tar.gz/zip 这两个后缀：它们不再对外发，但打包机上留着旧文件的话，
# 会被「目录里现存的包」那条逻辑重新算进校验和、重新拷进 center 发出去。
rm -f "$OUT"/stubd-*.tar.gz "$OUT"/stubd-*.deb "$OUT"/stubd-*.zip \
      "$OUT"/stubd-*-install.sh "$OUT"/stubd-*-install.ps1 \
      "$OUT"/SHA256SUMS.txt "$OUT"/MANIFEST.json "$OUT"/VERSION
rm -rf "$OUT/payload"
mkdir -p "$OUT/payload"

# name | rust target | 说明 | 只有这种宿主能出
read -r -d '' TARGETS <<'EOF' || true
linux-x86_64|x86_64-unknown-linux-musl|musl 全静态：与发行版 glibc 无关（CentOS 7+/Ubuntu 20+/Alpine 通用）|linux
linux-arm64|aarch64-unknown-linux-musl|musl 全静态：链接驱动用 aarch64-linux-gnu-gcc，crt 与 libc.a 由 rust-std 自带|linux
windows-x86_64|x86_64-pc-windows-gnu|需要 mingw-w64|linux
macos-arm64|aarch64-apple-darwin|Apple 的 ld 链接，arm64 默认带 ad-hoc 签名（macOS 拒绝执行无签名的 arm64 二进制）|macos
macos-x86_64|x86_64-apple-darwin|同一份 macOS SDK，在 arm mac 上顺手把 x86_64 也编了|macos
EOF

# Mach-O 只能在 mac 上链接，这不是交叉工具链的事：宿主 GNU ld 出不了 Mach-O；免费且
# 支持 Mach-O 的 ld.lld 喂给它合法目标文件也只差一样东西 —— Apple SDK 里的 libSystem
# 链接 stub（实测报 "library not found for -lSystem"）。那半截是 Apple 专有、任何发行
# 版都不带，所以 mac 的两个包由 mac runner 出。
case "$(uname -s)" in
  Linux)  HOST_OS=linux ;;
  Darwin) HOST_OS=macos ;;
  *)      HOST_OS=other ;;
esac

installed_targets="$(rustup target list --installed 2>/dev/null)"
SKIPPED=""
BUILT=""

emit_skip() { # name, reason
  SKIPPED="${SKIPPED}${1}||${2}
"
  echo "  $1: SKIP（$2）"
}

while IFS='|' read -r name rt note osreq; do
  [ -z "${name:-}" ] && continue
  if [ -n "$ONLY" ] && ! echo "$ONLY" | tr ',' '\n' | grep -qx "$name"; then continue; fi
  # 宿主天生出不了的包不进 skipped_targets（那栏只留「本该能出却失败」的情况），
  # 由 MANIFEST 的 not_buildable_here 按宿主列出，前端才不会渲染出两行同名占位。
  if [ "${osreq:-$HOST_OS}" != "$HOST_OS" ]; then
    echo "  $name: 跳过（宿主 $(uname -s) 出不了这种包）"
    continue
  fi

  if ! echo "$installed_targets" | grep -qx "$rt"; then
    emit_skip "$name" "未装 rust 目标：rustup target add $rt"
    continue
  fi

  bin=stubd
  case "$rt" in *windows*) bin=stubd.exe ;; esac
  RBIN="$ROOT/target/$rt/release/$bin"

  # musl 交叉目标不能让 rustc 拿宿主 cc 当链接驱动：x86 的 ld 不认 aarch64 的
  # --fix-cortex-a53-843419，代码全编过、只在全链接那步炸。rust-std 自带 musl 的
  # crt1.o 与 libc.a，所以换个 aarch64 驱动就够，不必装 musl 的 aarch64 交叉工具链。
  case "$rt" in
    aarch64-unknown-linux-musl)
      linker_bin="$(command -v aarch64-linux-gnu-gcc || true)"
      if [ -z "$linker_bin" ]; then
        emit_skip "$name" "缺 aarch64 链接驱动：apt install gcc-aarch64-linux-gnu"
        continue
      fi
      export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$linker_bin"
      ;;
  esac

  if [ "$SKIP_BUILD" = "0" ]; then
    # 发布构建必须刷新 build.rs 里的时间戳，否则 --version 里的构建时间是缓存值。
    touch "$ROOT/build.rs"
    # mac 镜像默认没有 GNU 的 timeout(1)，缺了就裸跑，别把整轮出包带崩。
    tmo=""
    if command -v timeout >/dev/null 2>&1; then tmo="timeout 2400"; fi
    if ! $tmo cargo build --release --target "$rt" --manifest-path "$ROOT/Cargo.toml" >/tmp/stubd-build-$name.log 2>&1; then
      emit_skip "$name" "构建失败，见 /tmp/stubd-build-$name.log"
      grep -E "^(error|collect2|ld:|undefined reference)" /tmp/stubd-build-$name.log | head -3 | sed 's/^/      /'
      continue
    fi
  fi
  if [ ! -f "$RBIN" ]; then
    emit_skip "$name" "缺二进制 $RBIN"
    continue
  fi

  # musl 目标必须是全静态（ELF 里没有 PT_INTERP）。一旦带解释器，就退回「挑构建机
  # glibc 版本」那种产物，正是这套打包要消灭的 GLIBC_2.3x not found。
  case "$rt" in
    *-musl)
      static_ok=$(python3 -c "import struct,sys;d=open(sys.argv[1],'rb').read(8192);ph=struct.unpack_from('<Q',d,0x20)[0];es,num=struct.unpack_from('<HH',d,0x36);print('no' if any(struct.unpack_from('<I',d,ph+i*es)[0]==3 for i in range(num)) else 'yes')" "$RBIN" 2>/dev/null || echo unknown)
      case "$static_ok" in
        yes) : ;;
        no) emit_skip "$name" "musl 产物带 PT_INTERP（不是全静态），不发这种包"; continue ;;
        *) emit_skip "$name" "无法判定产物链接方式（需要 python3）"; continue ;;
      esac
      ;;
  esac

  # darwin 产物里 arm64 必须有签名：arm64 macOS 直接拒绝执行无签名二进制。Apple 的 ld 对
  # arm64 默认 ad-hoc 签，这一步是门禁 —— 万一链接器换成不签名的（例如 lld），别把跑不起来
  # 的包发出去。x86_64 不能套用这条：ld 默认不给 x86_64 ad-hoc 签，而 x86_64 macOS 允许未
  # 签名二进制执行（实测门禁曾把 macos-x86_64 整个误跳过）。
  case "$rt" in
    aarch64-apple-darwin)
      if command -v codesign >/dev/null 2>&1 && ! codesign -dvv "$RBIN" >/dev/null 2>&1; then
        emit_skip "$name" "arm64 产物无签名（macOS 会拒绝执行）：codesign -s - $RBIN"
        continue
      fi
      ;;
    x86_64-apple-darwin)
      # ld 默认不给 x86_64 ad-hoc 签，这里补一个：两种切片行为一致，以后统一用
      # codesign -v 校验也省心（注意 ad-hoc 签名不等于 Developer ID，浏览器下载仍带
      # quarantine，要正式分发给别人得 Developer ID + notarize）。
      if command -v codesign >/dev/null 2>&1; then
        codesign --force --sign - "$RBIN" >/dev/null 2>&1 || \
          echo "  $name: 提示：ad-hoc 签名失败（x86_64 本机仍可跑）"
      fi
      ;;
  esac

  # —— 安装树 ——
  ROOTDIR="stubd-$VERSION-$name"
  D="$STAGE/$ROOTDIR"
  mkdir -p "$D/bin" "$D/etc/stubd" "$D/share/doc/stubd" "$D/share/satnet"
  cp "$RBIN" "$D/bin/$bin"; chmod 755 "$D/bin/$bin"
  cp "$HERE/config.example.toml" "$D/etc/stubd/config.example.toml"
  cp "$HERE/README.md" "$D/share/doc/stubd/README.md"
  # 权限归一化：挂载点常把所有文件标成 777，发布包里文档不该带执行位。
  chmod 644 "$D/etc/stubd/config.example.toml" "$D/share/doc/stubd/README.md"
  chmod 755 "$D/bin/$bin"
  case "$rt" in
    *windows*)
      cp "$HERE/windows/install-service.ps1" "$HERE/windows/uninstall-service.ps1" "$D/"
      # .cmd 启动器：cmd.exe 里敲 `.\install-service.ps1 ...`（或在资源管理器双击 .ps1）
      # 不一定走 PowerShell —— 很多机器上 .ps1 的默认「打开」动词就是记事本，于是安装器
      # 被当成文本打开：零输出、没报错、什么都没写、中心看不到节点（0.1.7 用户实测）。
      # .cmd 自己写死 powershell -File，绕开文件关联。两个硬约束：纯 ASCII（cmd.exe 按控制台
      # OEM 码页逐行读 .cmd，任何非 ASCII 都成 ?）、CRLF（LF-only 批处理的标签/GOTO 会走偏）。
      for c in install-service uninstall-service; do
        sed 's/$/\r/' "$HERE/windows/$c.cmd" > "$D/$c.cmd"
        chmod 644 "$D/$c.cmd"    # 批处理不是可执行文件，zip 里别带执行位
      done
      ;;
    *apple-darwin)
      # mac 没有 systemd：随包给 LaunchDaemon，install.sh 里走 launchctl 那一套。
      cp "$HERE/macos/com.satnet.stubd.plist" "$D/share/satnet/com.satnet.stubd.plist"
      chmod 644 "$D/share/satnet/com.satnet.stubd.plist"
      cp "$HERE/linux/install.sh" "$D/install.sh"; chmod 755 "$D/install.sh"
      ;;
    *)
      cp "$HERE/systemd/satnet-stubd.service" "$D/share/satnet/satnet-stubd.service"
      chmod 644 "$D/share/satnet/satnet-stubd.service"   # 单元文件不是可执行文件
      cp "$HERE/linux/install.sh" "$D/install.sh"; chmod 755 "$D/install.sh"
      ;;
  esac

  # 版本号打进包里（install.sh 的 --update 兜底要读它）。正常路径是问二进制的 banner，
  # 但老桩没有 --print-paths、或者新二进制在这台机器上跑不起来时，总得有个不依赖执行的来源。
  printf '%s\n' "$VERSION" > "$D/VERSION"; chmod 644 "$D/VERSION"

  artifacts=""
  case "$rt" in
    *windows*)
      # zip 里**不再套一层同名目录**：Windows 资源管理器「全部提取」会按 zip 名先建一层目录，
      # 包内再带一层就是用户看到的 `stubd-0.1.7-windows-x86_64\stubd-0.1.7-windows-x86_64`
      # （0.1.7 用户实测「安装路径也不对」）。tar.gz 那侧保持带根目录 —— tar 默认在当前目录
      # 铺开 bin/etc/share，没有根目录会把人的解压目录弄脏。
      python3 - "$STAGE" "$ROOTDIR" "$OUT/payload/stubd-$VERSION-$name.zip" <<'PY'
import os, sys, time, zipfile
stage, tree, dst = sys.argv[1], sys.argv[2], sys.argv[3]
with zipfile.ZipFile(dst, "w", zipfile.ZIP_DEFLATED) as z:
    for base, _, files in os.walk(os.path.join(stage, tree)):
        for f in files:
            p = os.path.join(base, f)
            arc = os.path.relpath(p, os.path.join(stage, tree))
            info = zipfile.ZipInfo(arc, date_time=time.gmtime()[:6])
            mode = 0o100755 if f.endswith(".exe") or f.endswith(".ps1") else 0o100644
            info.external_attr = mode << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            with open(p, "rb") as fh:
                z.writestr(info, fh.read())
PY
      artifacts="$OUT/payload/stubd-$VERSION-$name.zip"
      ;;
    *)
      # 归一到 root:root，别让打包机的 uid/gid 混进发布包。GNU tar 还顺手抹掉组/其他写位
      # （工作区挂载点把文档也标成 777）；但 macOS 自带的 bsdtar 不认 --mode 的符号写法
      # （实测 "tar: Option --mode=go-w is not supported"），那边改用 --uid/--gid，写位靠
      # stage 树里已经 chmod 好的权限。
      # 先取版本再判断：直接 `tar --version | grep -q` 在 pipefail 下会被 grep 提前关管道
      # 搞出 SIGPIPE，条件结果不可靠（这个坑在 verify.sh 里记过）。
      tar_ver="$(tar --version 2>/dev/null | head -1 || true)"
      case "$tar_ver" in
        *"GNU tar"*) tar_norm="--owner=0 --group=0 --mode=go-w" ;;
        *)           tar_norm="--uid=0 --gid=0" ;;
      esac
      ( cd "$STAGE" && tar czf "$OUT/payload/stubd-$VERSION-$name.tar.gz" $tar_norm "$ROOTDIR" )
      artifacts="$OUT/payload/stubd-$VERSION-$name.tar.gz"
      if [ "$MAKE_DEB" = "1" ] && command -v dpkg-deb >/dev/null 2>&1; then
        debarch=""
        case "$name" in linux-x86_64*) debarch=amd64 ;; linux-arm64) debarch=arm64 ;; esac
        if [ -n "$debarch" ]; then
          R="$STAGE/debroot-$name"
          rm -rf "$R"
          mkdir -p "$R/DEBIAN" "$R/usr/local/bin" "$R/etc/stubd" \
                   "$R/usr/lib/systemd/system" "$R/usr/lib/tmpfiles.d" "$R/usr/share/doc/stubd"
          cp "$D/bin/stubd" "$R/usr/local/bin/stubd"
          cp "$HERE/config.example.toml" "$R/etc/stubd/config.example.toml"
          cp "$HERE/systemd/satnet-stubd.service" "$R/usr/lib/systemd/system/satnet-stubd.service"
          # 状态目录由 tmpfiles.d 建：本地留底账本在里面。
          printf 'd /var/lib/stubd 0750 stubd stubd -\n' > "$R/usr/lib/tmpfiles.d/stubd.conf"
          cp "$HERE/README.md" "$R/usr/share/doc/stubd/README.md"
          cp "$HERE/deb/postinst" "$HERE/deb/prerm" "$HERE/deb/postrm" "$R/DEBIAN/"
          chmod 755 "$R/DEBIAN/postinst" "$R/DEBIAN/prerm" "$R/DEBIAN/postrm"
          chmod 644 "$R/etc/stubd/config.example.toml" "$R/usr/share/doc/stubd/README.md"
          cat > "$R/DEBIAN/control" <<EOF
Package: stubd
Version: $VERSION
Section: net
Priority: optional
Architecture: $debarch
Maintainer: SatNet <ops@localhost>
Description: SatNet 本地供给桩（stubd）
 把本地推理引擎（Ollama / llama-server / vLLM 等 OpenAI 兼容端点）经
 STun v0 隧道接入 SatNet 中心：只用出站连接，不开放入站端口。
 .
 构建目标：$rt
 适用说明：$note
EOF
          dpkg-deb --build --root-owner-group "$R" "$OUT/stubd-${VERSION}_linux-${debarch}.deb" >/dev/null \
            && artifacts="$artifacts $OUT/stubd-${VERSION}_linux-${debarch}.deb"
          rm -rf "$R"
        fi
      fi
      ;;
  esac

  # ---- 给载荷套上自解压外壳：对外只发一个文件 ------------------------------
  # payload/ 里的 tar.gz / zip 到这一步就只是中间产物：包完即删（--keep-payload 例外）。
  # 这样 dist/ 里只剩 -install.sh / -install.ps1 两类后缀，SHA256SUMS 与 MANIFEST 也只
  # 会列它们 —— 免得出现「清单里没有、目录里还躺着」那种分叉（verify.sh 有对账门禁）。
  # 外壳只做「校验载荷 → 解到临时目录 → 原样转交参数」，安装规则仍只在里面的
  # install.sh / install-service.ps1 里有一份。
  case "$rt" in
    *windows*) ext="ps1" ;;
    *)         ext="sh" ;;
  esac
  new_arts=""
  for a in $artifacts; do
    case "$a" in
      *.tar.gz|*.zip)
        b="$(basename "$a")"
        stem="${b%.tar.gz}"; stem="${stem%.zip}"
        inst="$OUT/$stem-install.$ext"
        bash "$HERE/selfextract/make-selfextract.sh" \
             --payload "$a" --out "$inst" \
             --version "$VERSION" --target "$name" --root "$ROOTDIR" \
          || { echo "  $name: 自解压包装失败（${a}）" >&2; exit 1; }
        new_arts="$new_arts $inst"
        if [ "$KEEP_PAYLOAD" = 1 ]; then
          echo "  $name: 载荷留着备用 $(basename "$a")（--keep-payload，不进清单）"
        else
          rm -f "$a"
        fi
        ;;
      # .deb 这类不套壳：它本来就是 dpkg 认的格式，套一层反而装不了。
      *) new_arts="$new_arts $a" ;;
    esac
  done
  artifacts="$new_arts"

  echo "  $name: OK（${rt}）"
  for a in $artifacts; do
    BUILT="${BUILT}${name}|$(basename "$a")|$(sha256sum "$a" | cut -d' ' -f1)
"
  done
done <<< "$TARGETS"
# payload/ 收掉必须在**所有目标跑完**之后：这条原来写在循环里，第一个平台（x86_64）
# 包完就把目录 rmdir 了，下一个平台（arm64）的 tar czf 找不到目录，报的是
# 「payload/stubd-<ver>-linux-arm64.tar.gz: Cannot open」—— 看着像载荷丢了，其实是目录先没了。
# CI 上只有交叉平台会走到这条（本机 arm64 链不动 ring，压根没跑到这一步）。
rmdir "$OUT/payload" 2>/dev/null || true

printf '%s\n' "$VERSION" > "$OUT/VERSION"
# 对外的只有 -install.sh / -install.ps1（以及可选 .deb）。payload/ 里的中间产物
# 默认已被删掉；万一 --keep-payload 留着，也绝不进 SHA256SUMS —— 不然清单里会多出
# 页面上根本不该下的文件。
( cd "$OUT" && ls -1 | grep -E '^stubd-.*-install\.(sh|ps1)$|^stubd-.*\.deb$' | sort | xargs -r sha256sum > SHA256SUMS.txt )

python3 - "$OUT" "$VERSION" "$SKIPPED" "$BUILT" "$HOST_OS" <<'PY' > "$OUT/MANIFEST.json"
import hashlib, json, os, subprocess, sys
out, version, skipped, built, host_os = sys.argv[1:6]
arts = []
for line in built.strip().splitlines():
    if not line.strip():
        continue
    name, f, sha = line.split("|", 2)
    p = os.path.join(out, f)
    arts.append({"target": name, "file": f, "sha256": sha, "bytes": os.path.getsize(p)})
skips = []
for line in skipped.strip().splitlines():
    if not line.strip():
        continue
    parts = line.split("|")
    skips.append({"target": parts[0], "reason": parts[-1]})
manifest = {
    "component": "stubd",
    "version": version,
    "built_at": subprocess.run(["date", "-u", "+%Y-%m-%dT%H:%M:%SZ"], capture_output=True, text=True).stdout.strip(),
    "build_env": {
        "rust": subprocess.run(["rustc", "-V"], capture_output=True, text=True).stdout.strip(),
        "host": subprocess.run(["uname", "-sm"], capture_output=True, text=True).stdout.strip(),
    },
    "artifacts": sorted(arts, key=lambda a: a["file"]),
    "skipped_targets": skips,
    "not_buildable_here": [
        {"target": "macos-arm64", "reason": "Linux 上无法链接 Mach-O：需要 macOS 真机或 osxcross"},
        {"target": "macos-x86_64", "reason": "同上"},
    ],
}
print(json.dumps(manifest, ensure_ascii=False, indent=2))
PY

# stage/ 只是打包时的临时目录，别让它跟着发布物一起躺在 dist 里
rm -rf "$OUT/stage"

# 首页要能看到「现在有哪些包」：清单同步到中心的静态目录。
# download_base 由发布方通过环境变量决定；不设就不显示下载链接。
"$HERE/publish-manifest.sh" || true

echo
echo "产物： $OUT"
( cd "$OUT" && ls -la | grep -E 'stubd-|SHA256|MANIFEST|VERSION' )
if [ -n "$SKIPPED" ]; then
  echo
  echo "跳过："
  printf '%s' "$SKIPPED" | grep -v '^$' | sed 's/^/  /'
fi
