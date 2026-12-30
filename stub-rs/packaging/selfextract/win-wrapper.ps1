# stubd 自解压安装器（Windows）—— 由 packaging/selfextract/make-selfextract.sh 用
# packaging/selfextract/win-wrapper.ps1 这个模板生成。这份文件 = 外壳 + base64 载荷（一个 zip）。
#
# 外壳只干三件事：验载荷（长度 + SHA-256）、解包、把参数转交里面的 install-service.ps1。
# 安装规则一条都不写在这里。顺手把 GNU 风格的 --setup-key / --engine-base / --api-key 翻成
# install-service.ps1 认的 -SetupKey / -EngineBase / -ApiKey，这样首页上 Linux 和 Windows
# 两条命令就不用"注意 Windows 参数名不一样"那句解释了。
#
# 用法（管理员 PowerShell 里，最常见就这一句）：
#     .\stubd-@VER@-windows-x86_64-install.ps1 --setup-key <中心「API 密钥」页里那条 sk-…>
# 引擎不在默认位置时追加：--engine-base <地址> --api-key <密钥>
# 换机重新上线 / 升级：追加 --update（link_secret 不变，版本会替换）
# 不带任何参数 = 只打这段说明就退出（退出码 2），既不装也不生成 link_secret。
# 另有：--verify-only 只校验载荷；--unpack [目录] 只解包不安装。
# 原生命名也照常收：-SetupKey / -EngineBase / -ApiKey / -Update / -Uninstall …
#
# 浏览器下载后如果报"无法加载文件 …… 未数字签名"，先 Unblock-File .\<这个文件>，
# 或者 powershell -ExecutionPolicy Bypass -File .\<这个文件> --setup-key …
$ErrorActionPreference = "Stop"

$PkgName = "@PKG@"
$PkgVer = "@VER@"
$PkgTarget = "@TARGET@"
$PkgFmt = "@FMT@"      # 这个外壳只会解 zip（tar.gz 走 unix-wrapper.sh）
$PkgBytes = "@BYTES@"
$PkgSha = "@SHA@"
$PkgRoot = "@ROOT@"
$PkgInner = "@INNER@"

# 标记分两段拼出来：模板里不出现完整串，"恰好出现一次" 才是可用的自检判据。
$BeginMark = "__STUBD_PAYLOAD_" + "BEGIN__"
$EndMark = "__STUBD_PAYLOAD_" + "END__"

function Show-StubUsage {
    # 帮助 = 这份文件头部的注释块（碰到第一条非注释行就停）。写两遍必然说两种话。
    $lines = [System.IO.File]::ReadAllLines($PSCommandPath, [System.Text.Encoding]::UTF8)
    for ($i = 1; $i -lt $lines.Count; $i++) {
        $line = $lines[$i]
        if ($line.StartsWith("#")) {
            Write-Host $line.Substring(1).TrimStart()
        } elseif ($line.Trim().Length -eq 0) {
            continue
        } else {
            break
        }
    }
}

function Get-StubSha256($Path) {
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    $hash = [System.Security.Cryptography.SHA256]::Create().ComputeHash($bytes)
    $hex = ""
    foreach ($b in $hash) { $hex += $b.ToString("x2") }
    return $hex
}

$self = $PSCommandPath
$tmp = $null
try {
    # ---------------- 1) 参数：外壳自己的开关摘掉，其余翻成内层认的名字 ----------------
    # 不用 param 块：一旦声明参数，PowerShell 会自动绑定，转交时就把用户写的原样弄丢了。
    $argv = @($args)
    if ($argv.Count -eq 0) {
        Show-StubUsage
        exit 2
    }

    $verifyOnly = $false
    $unpack = $false
    $unpackDir = ""
    $forward = New-Object System.Collections.ArrayList

    # GNU 风格 → 内层 install-service.ps1 的参数名
    $gnuValueArgs = @{
        "--setup-key"      = "-SetupKey"
        "--engine-base"    = "-EngineBase"
        "--api-key"        = "-ApiKey"
        "--center"         = "-Center"
        "--secret"         = "-Secret"
        "--account"        = "-Account"
        "--name"           = "-Name"
        "--device"         = "-Device"
        "--max-concurrency" = "-MaxConcurrency"
        "--install-dir"    = "-InstallDir"
        "--run-as-user"    = "-RunAsUser"
        "--task-name"      = "-TaskName"
    }
    $gnuSwitches = @{
        "--uninstall"   = "-Uninstall"
        "--no-start"    = "-NoStart"
        "--update"      = "-Update"
        "--new-identity" = "-ResetIdentity"
    }

    $i = 0
    while ($i -lt $argv.Count) {
        $a = [string]$argv[$i]
        if ($a -eq "-h" -or $a -eq "--help") {
            Show-StubUsage
            exit 0
        } elseif ($a -eq "--verify-only") {
            $verifyOnly = $true
        } elseif ($a -eq "--unpack") {
            $unpack = $true
            if (($i + 1) -lt $argv.Count) {
                $next = [string]$argv[$i + 1]
                if (-not $next.StartsWith("-")) { $unpackDir = $next; $i += 1 }
            }
        } elseif ($gnuValueArgs.ContainsKey($a)) {
            if (($i + 1) -ge $argv.Count) {
                Write-Host "[err] $a 后面要跟值"
                exit 2
            }
            [void]$forward.Add($gnuValueArgs[$a])
            [void]$forward.Add([string]$argv[$i + 1])
            $i += 1
        } elseif ($gnuSwitches.ContainsKey($a)) {
            [void]$forward.Add($gnuSwitches[$a])
        } elseif ($a.StartsWith("--")) {
            Write-Host "[err] 未知参数 $a（-h 看说明）。带值的一律写成 --xxx 值；要用内层原生开关请直接 -SetupKey 这种写法。"
            exit 2
        } elseif (-not $a.StartsWith("-")) {
            Write-Host "[err] 这个安装包不收位置参数（多出来的一截：$a）。-h 看说明。"
            exit 2
        } else {
            # -SetupKey / -Update / -InstallDir 这类原生写法：一个字节都不动，原样转交。
            [void]$forward.Add($a)
        }
        $i += 1
    }

    Write-Host "==> $PkgName  stubd $PkgVer  目标 $PkgTarget"

    # ---------------- 2) 取载荷：标记计数 + 字符集白名单 + 长度 + SHA-256 ----------------
    $raw = [System.IO.File]::ReadAllText($self, [System.Text.Encoding]::UTF8)
    $beginCount = ([regex]::Matches($raw, [regex]::Escape($BeginMark))).Count
    $endCount = ([regex]::Matches($raw, [regex]::Escape($EndMark))).Count
    if ($beginCount -ne 1) { throw "载荷开始标记出现 $beginCount 次（应为 1 次）—— 文件不完整或被改动过" }
    if ($endCount -ne 1) { throw "载荷结束标记出现 $endCount 次（应为 1 次）—— 文件不完整或被改动过" }
    $bi = $raw.IndexOf($BeginMark) + $BeginMark.Length
    $ei = $raw.IndexOf($EndMark)
    if ($ei -lt $bi) { throw "标记顺序反了（end 在 begin 之前）—— 文件被改动过" }

    $body = ($raw.Substring($bi, $ei - $bi) -replace "\s", "")
    if ($body.Length -eq 0) { throw "标记之间没有内容 —— 打包时载荷没写进去" }
    if ($body -notmatch "^[0-9A-Za-z+/=]+$") { throw "标记之间混进了非 base64 字符 —— 文件被改动过（多半是编辑器动了换行）" }

    $tmp = Join-Path $env:TEMP ("stubd-selfextract." + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    $zipPath = Join-Path $tmp "payload.zip"
    $payload = [Convert]::FromBase64String($body)
    [System.IO.File]::WriteAllBytes($zipPath, $payload)

    $actualBytes = (New-Object System.IO.FileInfo($zipPath)).Length
    if ([string]$actualBytes -ne $PkgBytes) {
        throw "载荷长度 $actualBytes，应为 $PkgBytes —— 文件不完整或被改动过"
    }
    $gotSha = Get-StubSha256 $zipPath
    if ($gotSha -ne $PkgSha.ToLowerInvariant()) {
        throw "载荷 SHA-256 不符`n      期望 $PkgSha`n      实际 $gotSha"
    }
    Write-Host "      载荷 $actualBytes 字节  SHA-256 一致"

    # 外壳与载荷的格式必须对上：这个 .ps1 只会 Expand-Archive，喂它 tar.gz 得到的是
    # 一句看不懂的解压异常，用户会以为是包坏了。make-selfextract 那边有同名闸门，
    # 这里是第二道 —— 手工拼出来的外壳也拦得住。
    if ($PkgFmt -ne "zip") {
        throw "载荷格式是 $PkgFmt，但这个 .ps1 外壳只会解 zip 载荷 —— 外壳与载荷配错了，不装"
    }

    if ($verifyOnly) {
        Write-Host "==> 载荷校验通过（--verify-only，没有安装任何东西）"
        exit 0
    }

    # ---------------- 3) 解包 ----------------
    $tree = Join-Path $tmp "tree"
    New-Item -ItemType Directory -Path $tree | Out-Null
    Expand-Archive -LiteralPath $zipPath -DestinationPath $tree -Force

    # 包内布局：Windows 侧载荷是**铺平的**（不带顶层目录 —— 0.1.7 用户实测资源管理器
    # 「全部提取」会按 zip 名再建一层，包里再带一层就是两层）。仍然两种都认，
    # 万一以后载荷改成带目录，这里不用改。
    $src = $null
    if ($PkgRoot -and (Test-Path -LiteralPath (Join-Path $tree (Join-Path $PkgRoot $PkgInner)))) {
        $src = Join-Path $tree $PkgRoot
    } elseif (Test-Path -LiteralPath (Join-Path $tree $PkgInner)) {
        $src = $tree
    } else {
        $tops = @(Get-ChildItem -LiteralPath $tree -Directory)
        if ($tops.Count -ne 1) { throw "包里的顶层目录不是唯一的（找到 $($tops.Count) 个），不敢猜" }
        $src = $tops[0].FullName
    }
    $inner = Join-Path $src $PkgInner
    if (-not (Test-Path -LiteralPath $inner)) { throw "解出来的目录里找不到 $PkgInner" }

    if ($unpack) {
        $dest = $unpackDir
        if ([string]::IsNullOrEmpty($dest)) {
            if ($PkgRoot) { $dest = ".\$PkgRoot" } else { $dest = ".\stubd-$PkgVer-$PkgTarget" }
        }
        if (Test-Path -LiteralPath $dest) { throw "目标目录已存在：$dest（换个地方，或先删掉它）" }
        Copy-Item -LiteralPath $src -Destination $dest -Recurse
        Write-Host "==> 已解包到 $dest —— 之后到那里跑 .\$PkgInner（参数同上）"
        exit 0
    }

    # ---------------- 4) 交给内层，规则都在那边 ----------------
    # 从 zip 里放出来的文件可能带"来自Internet"区域标记，Windows PowerShell 会拦加载；
    # 载荷是我们自己校验过 SHA 的，这里把内层脚本的标记清掉再跑。
    Unblock-File -LiteralPath $inner -ErrorAction SilentlyContinue

    Write-Host "==> 解开在 $src，下面交给 $PkgInner（它说的才算）"
    & $inner @forward
    # 内层没显式 exit 时 $LASTEXITCODE 是 $null，`exit $null` 会被 PowerShell 拒绝，
    # 安装其实已经成功却报个解析错 —— 这里按 0 收。
    $code = 0
    if ($null -ne $LASTEXITCODE) { $code = $LASTEXITCODE }
    exit $code
}
catch {
    Write-Host "[err] $($_.Exception.Message)"
    exit 1
}
finally {
    if ($null -ne $tmp -and (Test-Path -LiteralPath $tmp)) {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
}
