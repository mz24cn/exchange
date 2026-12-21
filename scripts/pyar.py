#!/usr/bin/env python3
"""pyar —— 最小可用的 `ar` 替身（只为绕开本机 binutils / llvm-ar 的段错误）。

本机现象（2026-12-21，WSL2，内核 6.18.58.1-microsoft-standard）：

    nm <任意 .o>            → SIGSEGV
    ar cq / ar cqD / ar s / ar rc  → SIGSEGV
    ar rcS（不建索引）       → 正常
    readelf -sW / objdump -t / ld -r / strip / gcc → 正常
    重装 binutils（.11 → .12）、`llvm-ar-18`、`x86_64-w64-mingw32-ar`、
    `aarch64-linux-gnu-ar` 全都一样崩
    → 不是某个包的文件坏了，是这台机器上「读符号 / 建索引」这条路径整体在段错误。

为什么非要替身：`cargo build --release` 时 ring 的 C 汇编要走 cc-rs，而 cc-rs 归档只有一条路
（cc-1.14.0/src/lib.rs:4363 附近）：先试 `ar cqD <dst> <objs…>`，不行再退回 `ar cq`。
两条都崩 → release 构建死在 ring。而 debug 构建能用，只是因为 12 月 19 日那次成功的
缓存还在（缓存里的 .a 是当年真 ar 写的，带索引）。

关键一点（本机实测出来的）：**GNU ld 不接受没有索引的归档** ——
`ld: ./libcalc.a: error adding symbols: archive has no index; run ranlib to add one`。
所以「`ar q` 不写索引」这个说法在当前 binutils + 当前 ld 的组合上不成立，
本替身必须自己按 GNU 格式把 `/` 符号索引写出来（成员顺序、名字顺序 ld 都不挑）。

支持的操作符（认不出的直接报错，不装得像）：

    pyar cqD|cq|rc|rcs|rs <archive> <member...>   建/追加/替换成员，并重建符号索引
    pyar s|sD <archive>                        只重建索引（本机 `ar s` 正是要绕开的；cc-rs 用的是 sD）
    pyar t <archive>                             列成员
    pyar x <archive> [name...]                   解出成员

已知限制（写明白，别拿去当 binutils 用）：
  * 只认 ELF 成员（非 ELF 成员照样归档，但不贡献符号）；不支持薄归档（thin archive）；
  * 长名走 GNU `//` 表；不产 BSD `#1/<n>` 内联名、也不读 `__.SYMDEF`；
  * 索引是 32 位偏移格式（归档 < 4GB，够用）；同名符号只记第一次出现（与真 ar 行为一致地可用）；
  * 只为本机联调（ring 这类 C 依赖归档）存在，不参与任何发布产物。
"""

import os
import struct
import sys

MAGIC = b"!<arch>\n"
HDR_LEN = 60

SHN_UNDEF = 0
SHT_SYMTAB = 2
STT_SECTION = 3
STT_FILE = 4


def die(msg, code=2):
    sys.stderr.write("pyar: %s\n" % msg)
    raise SystemExit(code)


class Member(object):
    __slots__ = ("name", "data", "mtime", "mode", "syms")

    def __init__(self, name, data, mtime=0, mode="100644", syms=None):
        self.name = name
        self.data = data
        self.mtime = mtime
        self.mode = mode
        self.syms = syms if syms is not None else elf_defined_symbols(data)


def _field(hdr, start, end, default):
    v = hdr[start:end].decode("ascii", "replace").strip()
    return v if v else default


def read_archive(path):
    """读出成员（还原 `//` 长名；丢弃符号索引成员）。"""
    with open(path, "rb") as f:
        blob = f.read()
    if not blob.startswith(MAGIC):
        die("%s 不是 GNU ar 归档（头部魔数不对）" % path)
    pos = len(MAGIC)
    longnames = b""
    members = []
    while pos + HDR_LEN <= len(blob):
        hdr = blob[pos:pos + HDR_LEN]
        if hdr[58:60] != b"`\n":
            break
        raw = hdr[0:16].decode("ascii", "replace").rstrip()
        mtime = int(_field(hdr, 16, 28, "0"))
        mode = _field(hdr, 40, 48, "100644")
        size = int(_field(hdr, 48, 58, "0"))
        body = blob[pos + HDR_LEN:pos + HDR_LEN + size]
        pos += HDR_LEN + size
        if size % 2:
            pos += 1
        if raw.startswith("//"):
            if raw == "//":
                longnames = body
            continue
        if raw.startswith("/"):
            if raw[1:].strip().isdigit():
                off = int(raw[1:])
                try:
                    end = longnames.index(b"\n", off)
                except ValueError:
                    end = len(longnames)
                name = longnames[off:end].decode("utf-8", "replace").strip()
                if name.endswith("/"):
                    name = name[:-1]
            else:
                continue                       # `/` = 符号索引，重写时再生成
        else:
            name = raw[:-1] if raw.endswith("/") else raw
        members.append(Member(name, body, mtime, mode))
    return members


def _header(name, size, mtime, mode):
    n = name.encode("utf-8", "replace")
    n = n[:16] if len(n) <= 16 else n
    n = n.ljust(16, b" ")
    parts = [
        n,
        ("%d" % mtime).ljust(12, " ")[:12].encode("ascii"),
        b"0     ",
        b"0     ",
        str(mode).ljust(8, " ")[:8].encode("ascii"),
        ("%d" % size).ljust(10, " ")[:10].encode("ascii"),
        b"`\n",
    ]
    h = b"".join(parts)
    if len(h) != HDR_LEN:
        die("内部错误：成员头长度 %d != 60" % len(h))
    return h


def elf_defined_symbols(blob):
    """这个 ELF 对象**定义**了哪些全局/弱符号（ld 从归档里要挑的就是这些）。"""
    if len(blob) < 64 or not blob.startswith(b"\x7fELF"):
        return []
    little = blob[5] == 1
    end = "<" if little else ">"
    is64 = blob[4] == 2
    if is64:
        e_shoff = struct.unpack_from(end + "Q", blob, 0x28)[0]
        e_shentsize = struct.unpack_from(end + "H", blob, 0x3A)[0]
        e_shnum = struct.unpack_from(end + "H", blob, 0x3C)[0]
    else:
        e_shoff = struct.unpack_from(end + "I", blob, 0x20)[0]
        e_shentsize = struct.unpack_from(end + "H", blob, 0x3A)[0]
        e_shnum = struct.unpack_from(end + "H", blob, 0x3C)[0]
    if not e_shoff or not e_shnum or e_shentsize == 0:
        return []            # 没有节表（比如目标码之外的碎片），不贡献符号
    secs = []
    for i in range(e_shnum):
        o = e_shoff + i * e_shentsize
        if o + e_shentsize > len(blob):
            return []
        if is64:
            sh_type = struct.unpack_from(end + "I", blob, o + 4)[0]
            sh_offset = struct.unpack_from(end + "Q", blob, o + 24)[0]
            sh_size = struct.unpack_from(end + "Q", blob, o + 32)[0]
            sh_link = struct.unpack_from(end + "I", blob, o + 40)[0]
            sh_entsize = struct.unpack_from(end + "Q", blob, o + 56)[0]
        else:
            sh_type = struct.unpack_from(end + "I", blob, o + 4)[0]
            sh_offset = struct.unpack_from(end + "I", blob, o + 16)[0]
            sh_size = struct.unpack_from(end + "I", blob, o + 20)[0]
            sh_link = struct.unpack_from(end + "I", blob, o + 24)[0]
            sh_entsize = struct.unpack_from(end + "I", blob, o + 36)[0]
        secs.append((sh_type, sh_offset, sh_size, sh_link, sh_entsize))
    names = []
    for sh_type, sh_offset, sh_size, sh_link, sh_entsize in secs:
        if sh_type != SHT_SYMTAB:
            continue
        if sh_link >= len(secs):
            continue
        strtab_off, strtab_sz = secs[sh_link][1], secs[sh_link][2]
        strtab = blob[strtab_off:strtab_off + strtab_sz]
        ent = sh_entsize or (24 if is64 else 16)
        count = sh_size // ent if ent else 0
        for i in range(count):
            o = sh_offset + i * ent
            if o + ent > len(blob):
                break
            st_name = struct.unpack_from(end + "I", blob, o)[0]
            info = blob[o + 4] if is64 else blob[o + 12]
            if is64:
                st_shndx = struct.unpack_from(end + "H", blob, o + 6)[0]
            else:
                st_shndx = struct.unpack_from(end + "H", blob, o + 14)[0]
            bind, typ = info >> 4, info & 0xF
            if bind not in (1, 2):           # 只要 GLOBAL / WEAK
                continue
            if typ in (STT_SECTION, STT_FILE):
                continue
            if st_shndx == SHN_UNDEF:        # 未定义符号是「要别人给」的，不进索引
                continue
            try:
                nm = strtab.split(b"\x00", 1)[0] if st_name == 0 else \
                    strtab[st_name:strtab.index(b"\x00", st_name)]
            except ValueError:
                continue
            if nm:
                names.append(nm.decode("utf-8", "replace"))
    return names


def write_archive(path, members):
    """按 GNU 格式重写归档：`/` 索引 + `//` 长名表 + 成员。"""
    # 先算一遍布局（索引要写成员头的文件偏移，所以偏移得先知道）
    longnames = bytearray()
    shown = {}
    for m in members:
        b = m.name.encode("utf-8", "replace")
        if len(b) > 15:
            off = len(longnames)
            longnames += b + b"/\n"
            shown[id(m)] = "/%d" % off
        else:
            shown[id(m)] = m.name + "/"

    index_body = b""
    if True:
        # 名字表按成员顺序排（ld 不挑顺序；同名只留第一次）
        seen = set()
        pairs = []
        for m in members:
            for nm in m.syms:
                key = nm.encode("utf-8", "replace")
                if key in seen:
                    continue
                seen.add(key)
                pairs.append((key, m))
        if pairs:
            # 占位先算尺寸：索引本身的大小影响后面成员的偏移 → 两趟
            body = _index_body(pairs, offset_of=lambda mm: 0)
            idx_size = len(body)
            base = len(MAGIC)
            if longnames:
                base += HDR_LEN + _pad(len(longnames))
            # 索引成员排在最前，成员的绝对偏移 = base(不含索引) + 索引头 + 索引体 + 各自累加
            cursor = base + HDR_LEN + _pad(idx_size)
            offsets = {}
            for m in members:
                offsets[id(m)] = cursor
                cursor += HDR_LEN + _pad(len(m.data))
            body = _index_body(pairs, offset_of=lambda mm: offsets[id(mm)])
            index_body = body

    out = bytearray(MAGIC)
    if index_body:
        out += _header("/", len(index_body), 0, "100644") + index_body
        if len(index_body) % 2:
            out += b"\n"
    if longnames:
        out += _header("//", len(longnames), 0, "100644") + bytes(longnames)
        if len(longnames) % 2:
            out += b"\n"
    for m in members:
        out += _header(shown[id(m)], len(m.data), m.mtime, m.mode)
        out += m.data
        if len(m.data) % 2:
            out += b"\n"
    tmp = path + ".pyar.tmp"
    with open(tmp, "wb") as f:
        f.write(bytes(out))
    os.replace(tmp, path)


def _index_body(pairs, offset_of):
    body = struct.pack(">I", len(pairs))
    for key, m in pairs:
        body += struct.pack(">I", offset_of(m) & 0xFFFFFFFF)
    for key, _ in pairs:
        body += key + b"\x00"
    return body


def _pad(n):
    return n + (n % 2)


def cmd_add(replace, args):
    if not args:
        die("用法: pyar cq|cqD|rc|rcs <archive> <member...>")
    path, files = args[0], args[1:]
    zero_date = os.environ.get("ZERO_AR_DATE") == "1"
    existing = read_archive(path) if os.path.exists(path) else []
    new = []
    for fp in files:
        try:
            with open(fp, "rb") as f:
                data = f.read()
        except OSError as e:
            die("读 %s 失败：%s" % (fp, e))
        mt = 0 if zero_date else int(os.stat(fp).st_mtime)
        new.append(Member(os.path.basename(fp), data, mt))
    members = ([m for m in existing if not any(m.name == n.name for n in new)] + new) \
        if replace else (existing + new)
    write_archive(path, members)
    return 0


def main(argv):
    args = [a for a in argv if not a.startswith("-")]
    if not args:
        sys.stderr.write("用法: pyar cq|cqD|rc|rcs|s|t|x <archive> [member...]\n")
        return 1
    flags, rest = args[0], args[1:]
    if set(flags) - set("qcrsuDtvx"):
        die("不认识的操作符 %r（只支持 cq/cqD/rc/rcs/s/sD/t/x）" % flags)
    if set(flags) <= set("sD"):
        # `ar s`（以及 cc-rs 用的确定性变体 `sD`）= 只重建索引；本机真 `ar s` 段错误，
        # 这条正是 release 构建过不去的那一步。
        if not rest:
            die("用法: pyar s|sD <archive>")
        write_archive(rest[0], read_archive(rest[0]))
        return 0
    if "q" in flags or "r" in flags or "c" in flags:
        return cmd_add("r" in flags, rest)
    if "t" in flags:
        if not rest:
            die("用法: pyar t <archive>")
        for m in read_archive(rest[0]):
            sys.stdout.write("%-16s %8d  %d 个定义符号\n" % (m.name, len(m.data), len(m.syms)))
        return 0
    if "x" in flags:
        if not rest:
            die("用法: pyar x <archive> [name...]")
        want = set(rest[1:])
        for m in read_archive(rest[0]):
            if want and m.name not in want:
                continue
            with open(m.name, "wb") as f:
                f.write(m.data)
        return 0
    die("不支持的操作符 %r" % flags)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
