#!/usr/bin/env python3
"""首页安装说明的**唯一来源**：从发布清单（artifacts + version）生成清单里的 `install` 块。

为什么放在打包这一侧而不是前端里：
首页那段命令以前是前端按包名拼的（`stub.tsx` 里的 `SELFEXTRACT_SINCE` 分支）。清单换成自解压包
而镜像里还是旧前端时，页面会给出 `tar xzf stubd-0.1.31-*.tar.gz` —— 文件名已经不发，点了 404。
也就是说「换版不换中心」这条承诺当时只覆盖版本号，不覆盖包格式和文案。
生成出来写进清单之后，安装说明和版本、下载路径同一份数据、同一次原子换，前端只渲染。

模板按**包名后缀**选，不按版本号比较：回滚清单到 0.1.30（tar.gz / zip）时，说明自动跟着回到
解包那套，不会出现「包是 tar.gz、说明教你 bash 一个 .sh」。

占位符只有三个（前端只认这三个）：
  {{base}}    清单的 download_base（mirror 脚本会在生成之后改写它，所以这里绝不能写死）
  {{center}}  清单的 default_center_url
  {{version}} 清单的 version
"""
import json
import sys

SELFEXTRACT = ("-install.sh", "-install.ps1")
LEGACY = (".tar.gz", ".zip")

TITLES = {
    "linux": ("Linux", "Linux (CentOS · RHEL · Ubuntu · Debian · Alpine)"),
    "macos": ("macOS", "macOS (launchd)"),
    "windows": ("Windows", "Windows (scheduled task)"),
}
# 主架构：Linux/Windows 只发 x86_64 一种安装器；macOS 默认 arm64（Apple Silicon），
# Intel 那版在注释里给。跟下载表里 x86_64 在左、arm64 在右的顺序一致。
PRIMARY = {"linux": "x86_64", "windows": "x86_64", "macos": "arm64"}
OTHER = {"linux": "arm64", "macos": "x86_64"}

DL = "curl -LO {{base}}/"
def dl_win(f):
    # -Uri 里带完整文件名，-OutFile 只留文件名：PowerShell 5.1 的 curl 是 Invoke-WebRequest
    # 的别名、不认 -LO；$ProgressPreference 那半句不是讲究，进度条能把几 MB 拖到几分钟。
    return ("$ProgressPreference = 'SilentlyContinue'; Invoke-WebRequest -Uri "
            "{{base}}/" + f + " -OutFile " + f)


def arch_of(fname):
    for a in ("x86_64", "arm64"):
        if "-" + a in fname:
            return a
    return ""


def platform_of(fname):
    for p in ("linux", "macos", "windows"):
        if "-%s-" % p in fname:
            return p
    return ""


def block(manifest):
    """返回 {platform: {"short","title","lines"}}；没有可讲的产物就返回 {}。"""
    arts = manifest.get("artifacts") or manifest.get("targets") or []
    version = manifest.get("version") or ""
    by_platform = {}
    for a in arts:
        f = a.get("file") or a.get("artifact") or ""
        if not f or f.endswith(".txt") or f.endswith(".deb") or f.endswith(".rpm"):
            continue
        p = platform_of(f)
        if not p or p not in TITLES:
            continue
        by_platform.setdefault(p, []).append(f)

    out = {}
    for p, files in by_platform.items():
        primary = PRIMARY.get(p, "x86_64")
        main = next((f for f in files if arch_of(f) == primary), sorted(files)[0])
        other = OTHER.get(p, "")
        other_file = next((f for f in files if arch_of(f) == other), "") if other else ""
        selfextract = main.endswith(SELFEXTRACT)
        lines = (selfextract_lines(p, main, other_file) if selfextract
                 else legacy_lines(p, main, other_file))
        if not lines:
            continue
        # 文案里不许出现连着两个占位符斜杠（{{base}}//x）：这类只有代完值才显形，
        # 而代值这步在生成处就能做一次（base 用清单里当前那份，没设就用空串）。
        # 注意：**尾斜杠不在这儿管** —— download_base 是 mirror 脚本事后改写的，生成时
        # 看到的还不是最终值；那条钉在 mirror/publish 写 download_base 的地方，线上那条
        # 钉在 manifest-serve.sh。前端 parseStubInstall 也会自己 rstrip（有测试）。
        probe = (manifest.get("download_base") or "").rstrip("/")
        for l in lines:
            if "{{base}}//" in l or "{{center}}//" in l:
                raise AssertionError("%s 的 install 行占位符后有两个斜杠：%s" % (p, l))
            filled = l.replace("{{base}}", probe).replace("{{center}}",
                          (manifest.get("default_center_url") or "").rstrip("/"))
            tail = filled.split("://", 1)[-1] if "://" in filled else filled
            if "//" in tail:
                raise AssertionError(
                    "%s 的 install 行代完值出现两斜杠：%s（base=%r）" % (p, filled, probe))
        short, title = TITLES[p]
        out[p] = {"short": short, "title": title, "lines": lines}
    return out


def selfextract_lines(p, main, other_file):
    """0.1.31 起对外产物是自解压安装器：一个文件，外壳校验载荷后再把参数交给里面的脚本。"""
    run = ("bash ./" + main) if p in ("linux", "macos") else (".\\" + main)
    hint = ("# arm64 machines: use {{base}}/" + other_file if other_file and p == "linux"
            else "# Intel macs: use {{base}}/" + other_file if other_file and p == "macos"
            else None)
    if p == "linux":
        lines = [DL + main]
        if hint:
            lines.append(hint)
        lines += [
            "# one file, nothing to untar: it checks its own payload (SHA-256),",
            "# unpacks to a temp dir, then runs the installer that lives inside it",
            "# paste the API key from this center's Tokens page (sk-...): it only opens",
            "# a node record for this machine, then the stub burns it after enrolling",
            "# run it with no arguments and it just prints the flags - it installs nothing",
            "# engine on another address, or started with --api-key? append:",
            "#   --engine-base http://127.0.0.1:8080 --api-key '<engine key>'",
            "# upgrading this same box, or re-onlining it? add --update (link_secret stays)",
            run + " --setup-key '<your center API key>'",
            "# nothing else to pick: it installs a boot-time service where that works and",
            "# falls back to a background process (containers, WSL) - it prints which one",
            'journalctl -u satnet-stubd -f   # service mode: "registered" = connected',
        ]
    elif p == "macos":
        lines = [DL + main]
        if hint:
            lines.append(hint)
        lines += [
            "# curl -LO does not set the quarantine bit, a browser download does; if you",
            "# fetched it with a browser: xattr -d com.apple.quarantine <that file>",
            "# engine on another address, or started with --api-key? append:",
            "#   --engine-base http://127.0.0.1:8080 --api-key '<engine key>'",
            run + " --setup-key '<your center API key>'",
            "# same default here: a launchd service; add --run to keep it a plain process",
            "sudo launchctl print system/com.satnet.stubd   # state = running",
        ]
    else:  # windows
        lines = [
            dl_win(main),
            "# one file: it checks its own payload, unpacks, then runs the",
            "# service installer that lives inside it - nothing to unzip by hand,",
            "# no \"which folder did the extractor make\" question",
            "# run it in an ELEVATED console (right-click Start, then Terminal (Admin)):",
            "# registering a boot-time task is machine-wide",
            "# same flag names as the Linux page (--setup-key / --engine-base / --api-key);",
            "# the older -SetupKey / -EngineBase / -ApiKey spellings still work",
            "# engine on another address, or started with an API key? append:",
            "#   --engine-base http://127.0.0.1:8080 --api-key '<engine key>'",
            run + " --setup-key '<your center API key>'",
            "# upgrade / re-online this box: add --update (link_secret stays as it is)",
            'Get-Content "$env:ProgramData\\satnet\\logs\\stubd.log" -Wait   # "registered" = connected',
        ]
    return lines


def legacy_lines(p, main, other_file):
    """0.1.30 及更早的 tar.gz / zip 产物：回滚清单时说明要跟着回去，不能教用户 bash 一个 .sh。"""
    stem = main.rsplit(".", 1)[0]
    if main.endswith(".tar.gz"):
        stem = main[: -len(".tar.gz")]
    if p in ("linux", "macos"):
        lines = [DL + main]
        if other_file:
            lines.append(("# arm64 machines: use {{base}}/" + other_file) if p == "linux"
                         else ("# Intel macs: use {{base}}/" + other_file))
        lines += [
            "tar xzf " + main,
            "cd " + stem,
            "# paste the API key from this center's Tokens page (sk-...): it only opens",
            "# a node record for this machine, then the stub burns it after enrolling",
            "# engine on another address, or started with --api-key? append:",
            "#   --engine-base http://127.0.0.1:8080 --api-key '<engine key>'",
            "sudo ./install.sh --setup-key '<your center API key>'",
        ]
        lines += (['journalctl -u satnet-stubd -f   # service mode: "registered" = connected']
                  if p == "linux" else
                  ["sudo launchctl print system/com.satnet.stubd   # state = running"])
        return lines
    return [
        dl_win(main),
        "# the zip is flat: -DestinationPath IS the folder you cd into",
        "Expand-Archive .\\" + main + " -DestinationPath C:\\stubd",
        "cd C:\\stubd",
        "# run it in an ELEVATED console (right-click Start, then Terminal (Admin)):",
        "# registering a boot-time task is machine-wide",
        "# engine on another address, or started with an API key? append:",
        "#   -EngineBase http://127.0.0.1:8080 -ApiKey '<engine key>'",
        "install-service.cmd -SetupKey '<your center API key>'",
        'Get-Content "$env:ProgramData\\satnet\\logs\\stubd.log" -Wait   # "registered" = connected',
    ]


if __name__ == "__main__":
    # 单独跑：./install-block.py <清单.json> [> 片段]，用来核对某份清单会生成什么说明
    if len(sys.argv) < 2:
        sys.exit("用法: install-block.py <清单.json>")
    print(json.dumps(block(json.load(open(sys.argv[1], encoding="utf-8"))),
                     ensure_ascii=False, indent=2))
