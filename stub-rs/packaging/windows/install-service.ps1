# 把 stubd 装成 Windows 开机常驻（计划任务实现，不依赖第三方服务包装器）。
#
#   .\install-service.ps1 -SetupKey <你在中心的 API 密钥 sk-…>
#   最常用就这一个参数：它只在中心给这台机器开一条节点档案 —— 桩第一次启动时拿它换
#   link_secret，换完即焚（配置里那一行会被桩删掉）。多台机器每台各换各的，不搞配额；
#   之后删掉或停用这条密钥，也不影响已建好的节点继续服务。-Secret 省略时现场生成一个 link_secret 写进配置（不打印明文）；
#   已经有合法值的不会被动过。中心地址默认取 stubd.exe 里烘的值（公开版 wss://x.ei.ac.cn/satnet/tunnel）。
#   可选：-Secret <管理员 rotate 后给你的新令牌>
#         -Center wss://你的中心/satnet/tunnel  -EngineBase http://127.0.0.1:11434
#         -ApiKey <引擎密钥，引擎开了鉴权才需要>
#         -InstallDir C:\ProgramData\satnet  -RunAsUser "$env:USERDOMAIN\$env:USERNAME"  -TaskName satnet-stubd
#         -ConfigFile D:\satnet\config.toml
#               只有一种人要给：桩自己原地更新（-Update）时，它把**正在读的那份 config**传进来。
#               手动装机不用管，留空就是 $InstallDir\config.toml。
#         -Name <这台在中心里的显示名>  -Device <硬件串，如 "RTX 4060 8GB">
#               两个都在建档那一刻被中心取走：不传则这台留空名字，新中心按 node_id 显示
#               （升级前的中心会写一个「账号 · 设备」，那种旧名字它不改）；建档后改配置不刷新。
#               已经接入过的机器想换个好认的名字：补一次 -Name 重跑本脚本就行 —— 中心只给
#               「还没有名字」的档案补名，不换已有名字，不用重装、不换 link_secret。
#               引擎走 OpenAI 兼容地址时桩报不出显存，-Device 是中心能看到硬件的唯一一行。
#
# 怎么跑：用同目录的 install-service.cmd（它写死 powershell -File），或在 PowerShell 里
#   powershell -NoProfile -ExecutionPolicy Bypass -File .\install-service.ps1 ...
#   都要在**管理员**终端里。别在 cmd.exe 里直接敲本文件、也别双击 .ps1：cmd 执行 .ps1 走
#   的是文件关联，而很多机器上 .ps1 的默认「打开」动词是记事本 —— 那一下是「用记事本打开
#   安装器」，零输出、没报错、什么都没写、中心看不到节点（0.1.7 用户实测）。
#
# 装到哪里、配置读哪里：
#   可执行文件  $InstallDir\stubd.exe（默认 C:\ProgramData\satnet）
#   配置        $InstallDir\config.toml（计划任务用 --config 写死这个路径，
#               并设 STUB_CONFIG_DIR / STUB_STATE_DIR，换 RunAsUser 也不会把身份搬走）
#   状态 / 日志 $InstallDir\state、$InstallDir\logs\stubd.log
#   不带参数再跑一次是安全的：只换二进制、把参数写回原配置，已有 link_secret 保留。
#
# 三个坑直接写进实现里：
#   1) 计划任务必须设 WorkingDirectory，否则配置（含 link_secret）与账本落到别处，
#      重启后中心把它当新节点，渠道与历史结算断链；
#   2) 配置里含节点令牌，ACL 收紧到当前用户 + SYSTEM；
#   3) account / link_secret 没凑齐之前，不写文件、不改 ACL、不注册任务、不启动 ——
#      半套参数装上去，中心只会在日志里回一串 401，很难查。
param(
    # 中心地址。留空 = 用 stubd.exe 里烘的出厂默认中心；自建中心/测试环境才传。
    [string]$Center = "",
    [string]$Secret = "",
    # 已废弃：以前靠账号名定归属（中心会把节点挂到管理员配的 node_owner 户头上）。
    # 带上不报错（老命令还能跑完），但归属只由 -SetupKey 决定，改它也换不了归属。
    [string]$Account = "",
    # 装机登记凭据：你在中心 web「API 密钥」页里那枚 key（sk-…）。**一次性，不落配置**：
    # 脚本在注册计划任务之前拿它打一次 POST /satnet/enroll 建档案，进程退出这枚 key 就没了，
    # 之后这台机器的身份只有 link_secret。也可以 $env:SATNET_SETUP_KEY 传进来（命令行上不留痕）。
    # 只有「现场生成新 link_secret」（= 中心还没有这台机器的档案）时必须有它，否则拒装；
    # 已有档案的机器（配置里带着 link_secret，或 -Secret 传了中心签发的令牌）不带也能装。
    [string]$SetupKey = "",
    [string]$EngineBase = "",
    # 引擎自己的密钥（llama-server --api-key / vLLM --api-key）。落在 config.toml 里，
    # 不拼进计划任务的命令行：命令行上的密钥在进程列表里谁都看得见。
    [string]$ApiKey = "",
    # 中心侧显示名 / 硬件串。写进 config.toml 的 name / device（config.rs 里的字段），
    # hello 记录带着走（main.rs）。只在中心第一次给这台建档时被取一次，之后改配置
    # 不会刷新已建档的名字 —— 所以要在第一次握手前写对。
    [string]$Name = "",
    # 例：-Device "RTX 4060 8GB" / -Device "M2 16GB"。engine=openai（远端 base URL）时
    # 桩自己探不到显存，中心 provider_nodes.device 只有这一条路能填上。
    [string]$Device = "",
    [string]$InstallDir = "$env:ProgramData\satnet",
    # 桩自己在原地更新（-Update）时把它**实际在读的那份 config** 传进来。
    # 默认空 = $InstallDir\config.toml，也就是计划任务里写死的那条，正常装机完全不受影响。
    # 只有当这台的 config 不在装机目录里时才需要给：不给，安装器会去读另一份文件里的
    # link_secret —— 那等于在同一台机器上凭空分出第二个节点身份。
    [string]$ConfigFile = "",
    [string]$RunAsUser = "$env:USERDOMAIN\$env:USERNAME",
    [string]$TaskName = "satnet-stubd",
    # 升级：只换二进制，身份原样。版本从已装 stubd.exe 的 --print-paths 头一行读，
    # 读不到退回包里的 VERSION 文件。同版本直接退出（不 stop 任务、不改配置、不重启）。
    [switch]$Update
)
$ErrorActionPreference = "Stop"

# 中心站点：缺参数时把人指到这儿，别让他在终端里猜下一步。
$CenterWeb = "https://x.ei.ac.cn"
# 示例配置 / 文档里出现过的占位串，只按「整串精确相等」判定。
# 绝不能用「含 请替换 / your / replace 之类子串」这种模糊判断：account 可以是任意用户名，
# 用户手填的随机 secret 里出现 replace 完全合法 —— 误判会把好好的一台机器换成新节点。
$PlaceholderAccounts = @("你的中心用户名", "<your center username>", "your center username", "<中心账号名>", "中心账号名")
$PlaceholderSecrets  = @("请替换成中心发给你的节点令牌", "<link_secret>", "<你的 link_secret>", "<从中心拿 link_secret>", "link_secret")
# link_secret 最短 16 字节（中心发的是 32 字节 = 十六进制 64 字符）。这个下限同时是
# 「密钥太短会拖低握手性能」那条产品约束，不是随手取的。
$SecretMinChars = 16

# 退出码和 install.sh 对齐，调用方（和 CI）拿到的是确定的非零码，不靠 Write-Error 的默认行为：
#   1  身份没凑齐（缺 account，或随机源生成不出 secret）：什么都没写、没注册、没启动；
#   2  传进来的值本身不可用（太短、带双引号/反斜杠/控制字符、未知参数）：同样什么都没动。
function Fail([string]$Message) {
    [Console]::Error.WriteLine("[err] $Message")
    exit 1
}

function FailValue([string]$Message) {
    [Console]::Error.WriteLine("[err] $Message")
    exit 2
}

$isAdmin = ([Security.Principal.WindowsPrincipal] `
    [Security.Principal.WindowsIdentity]::GetCurrent()
    ).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Fail "需要管理员权限（计划任务在开机时以其他用户身份运行）。请用管理员 PowerShell 重跑。"
}

$exe = Join-Path $PSScriptRoot "bin\stubd.exe"
if (-not (Test-Path $exe)) { $exe = Join-Path $PSScriptRoot "stubd.exe" }
if (-not (Test-Path $exe)) { Fail "找不到 stubd.exe（在解压目录里运行本脚本）" }

# 配置在哪：默认跟着装机目录（计划任务里就是这么写死的）；-ConfigFile 只给桩自己原地更新时用。
if ($ConfigFile) {
    # 同 -InstallDir 的规矩：只认 ASCII 绝对路径。计划任务经 run-stubd.cmd 启桩，cmd.exe 按
    # OEM 代码页读那一行，非 ASCII 路径会被静默写坏；相对路径则取决于谁在什么时候拉起它。
    if ($ConfigFile -match '[^\x20-\x7e]') {
        FailValue "-ConfigFile 只能用 ASCII 路径（当前含非 ASCII 字符）：那一行要写进 run-stubd.cmd，cmd.exe 按 OEM 代码页读，非 ASCII 会被写坏。"
    }
    if (-not [System.IO.Path]::IsPathRooted($ConfigFile)) {
        FailValue "-ConfigFile 要的是绝对路径（给的是 $ConfigFile）：计划任务的 WorkingDirectory 和谁在什么目录下拉起桩都不固定，相对路径会让桩读到另一份配置、认成别的节点。"
    }
    $cfg = $ConfigFile
} else {
    $cfg = Join-Path $InstallDir "config.toml"
}
$example = Join-Path $PSScriptRoot "etc\stubd\config.example.toml"
$cfgText = ""
$SeededFromExample = $false
if (Test-Path $cfg) {
    $cfgText = [System.IO.File]::ReadAllText($cfg)
} elseif (Test-Path $example) {
    # 第一次装：从随包的示例配置起步，用户手里就有一份带注释的完整模板
    # （engine / engine_base / max_concurrency 都在），而不是只被塞进两个身份键。
    # 注意只是读进内存，落盘在下面的原子写里，一次完成。
    $cfgText = [System.IO.File]::ReadAllText($example)
    $SeededFromExample = $true
}
function Read-TomlValue([string]$Key) {
    $match = [regex]::Match($cfgText, ('(?m)^\s*' + $Key + '\s*=\s*["' + "'" + ']([^"' + "'" + ']*)["' + "'" + ']'))
    if ($match.Success) { return $match.Groups[1].Value }
    return ""
}

# ---------- 1) 先把身份凑齐：account + link_secret（此时还没写任何文件）----------
$AccountSource = "命令行"
if (-not $Account) {
    $Account = Read-TomlValue "account"
    if ($Account) { $AccountSource = "已有配置" }
}
if ($PlaceholderAccounts -contains $Account) {
    # 示例配置里那句「你的中心用户名」不是账号；照它装上去中心只会 401。
    $Account = ""
}
if ($Account) {
    # account 已废弃：中心不再按账号名定归属（归属来自 setup-key）。老命令还带着它，
    # 不能报错（否则升级变成重装），但要说清楚它不再起作用，免得有人以为改了它就能换归属。
    [Console]::Error.WriteLine("[i ] -Account 已废弃并被忽略：归属由 -SetupKey（中心 API 密钥）决定，不在这里改。")
}
if ($Account -match '["\\\x00-\x1f\x7f]') { FailValue "account 不能含双引号、反斜杠或控制字符（当前值会写坏 $cfg）" }
# -SetupKey 也可以走环境变量：命令行上那枚 key 会留在进程列表与 PowerShell 历史里，谁都能
# 翻出来；两种给法都一样不落盘、都只用一次。
$SetupKeyFrom = "命令行"
if ([string]::IsNullOrWhiteSpace($SetupKey) -and $env:SATNET_SETUP_KEY) {
    $SetupKey     = $env:SATNET_SETUP_KEY.Trim()
    $SetupKeyFrom = "环境变量"
}
if ($SetupKey -match '["\\\x00-\x1f\x7f]') { FailValue "setup-key 不能含双引号、反斜杠或控制字符（多半是复制错了，这枚 key 用不了）" }

$SecretSource = "命令行"
$Generated = $false
if (-not $Secret) {
    $Secret = Read-TomlValue "link_secret"
    if ($PlaceholderSecrets -contains $Secret) {
        $Secret = ""       # 示例配置里的占位令牌 = 等于没填，下面现场生成
    } elseif ($Secret) {
        $SecretSource = "已有配置"
    }
}
if (-not $Secret) {
    # 密码学随机源：RNGCryptoServiceProvider（操作系统 CSPRNG），不取时间戳 / GUID 前缀。
    # 刻意用 Create() + GetBytes() + Dispose()，不用 RandomNumberGenerator.Fill：
    # Fill 只有 .NET Core / PowerShell 7 才有，Windows PowerShell 5.1（.NET Framework）
    # 上根本没有这个方法 —— 而 5.1 恰恰是多数 Windows 机器默认装着的那一个。
    # 兼容范围：Windows PowerShell 5.1 / .NET Framework 4.x 起，PowerShell 7 同样可用。
    $bytes = New-Object byte[] 32
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    try { $rng.GetBytes($bytes) } finally { $rng.Dispose() }
    $Secret = ([BitConverter]::ToString($bytes)).Replace("-", "").ToLowerInvariant()
    $SecretSource = "本机生成"
    $Generated = $true
}
if ($Generated -and [string]::IsNullOrWhiteSpace($SetupKey)) {
    # 现场生成 link_secret = 这是一台**新**机器，中心那边还没有它的档案；而直连隧道默认是关的
    # （satnet.direct_tunnel_enabled=false）：没档案的 link_secret 拨中心只吃 503，卫星名单也
    # 取不到 —— 注册成计划任务就是一台连不上网、开机就重试的常驻服务。所以新身份一律拒装
    # （非 0 退出、零副作用），让人当场补 -SetupKey，而不是几周后从日志里翻出
    # 「中心不认这条 link_secret」。已经有档案的机器不受这条约束（见上面 -SetupKey 注释）。
    [Console]::Error.WriteLine("[err] 缺 setup-key / Missing setup-key")
    [Console]::Error.WriteLine("      这台机器要生成新的 link_secret（中心还没有它的档案），但没带 -SetupKey。")
    [Console]::Error.WriteLine("      没档案的 link_secret 拨不进中心：直连隧道默认关闭，取卫星名单也要先有档案。")
    [Console]::Error.WriteLine("      setup-key = 你在 $CenterWeb 「API 密钥」页里的那条密钥（sk-…）。带上它重跑：")
    [Console]::Error.WriteLine("          .\install-service.ps1 -SetupKey sk-xxxxxxxxxxxxxxxxxxxx")
    [Console]::Error.WriteLine("      装机时登记一次，登记完即忘：**这枚 key 不写进配置文件**，落盘的只有 link_secret。")
    [Console]::Error.WriteLine("      已经有档案的机器：恢复 $cfg（那行 link_secret 就是这台机器的身份），")
    [Console]::Error.WriteLine("      或者用 -Secret <中心为该节点重新签发的新令牌>。本次没写、没注册、没启动。")
    exit 1
}
# 显式给过短 / 带引号 / 带控制字符的值：报错退出，绝不「顺手换一个」。
# 换 secret 等于换一台节点：静默换会让这台机器在中心变成新节点，旧渠道和历史结算就接不上了。
if ($Secret.Length -lt $SecretMinChars) {
    FailValue "link_secret 太短（当前 $($Secret.Length) 个字符，至少 $SecretMinChars；中心发的是 32 字节 / 十六进制 64 个字符）。安装器不会擅自换掉它 —— 换 secret 等于换一台节点。请粘贴中心给的那一串；确实是管理员在中心 rotate 过，就把新令牌用 -Secret <新令牌> 传进来。"
}
foreach ($value in @($Account, $SetupKey, $Secret, $Center, $EngineBase, $ApiKey, $Name, $Device)) {
    if ($value -match '["\\\x00-\x1f\x7f]') { FailValue "配置值不能含双引号、反斜杠或控制字符（会写坏 $cfg）" }
}
if ($Secret -notmatch '^[0-9a-fA-F]+$') {
    Write-Warning "link_secret 不是纯十六进制：中心发的是 32 字节的十六进制串。带其它字符多半是粘贴时串了字符 —— 能装，但中心可能不认。"
}
# run-stubd.cmd 只能用 ASCII 写（cmd.exe 按 OEM 代码页读那一行，非 ASCII 路径过不了
# 代码页往返），所以非 ASCII 的 -InstallDir 会被 Set-Content 静默变成 '?'，桩从此
# 指不到自己的配置。放在动盘之前：这条一旦不过，配置文件、ACL、任务都没建。
if ($InstallDir -match '[^\x20-\x7e]') {
    FailValue "-InstallDir 只能用 ASCII 路径（当前含非 ASCII 字符）：计划任务经 run-stubd.cmd 启动，cmd.exe 按 OEM 代码页读该行，非 ASCII 路径会被写坏。换一个纯 ASCII 目录，如 -InstallDir C:\ProgramData\satnet。"
}

function Set-TomlValue([string]$Key, [string]$Value) {
    $line = $Key + ' = "' + $Value + '"'
    $pattern = '(?m)^\s*#?\s*' + $Key + '\s*=.*$'
    if ([regex]::IsMatch($script:cfgText, $pattern)) {
        $script:cfgText = [regex]::Replace($script:cfgText, $pattern, [System.Text.RegularExpressions.MatchEvaluator]{ param($m) $line })
    } else { $script:cfgText += "`r`n" + $line + "`r`n" }
}
# 只删顶层那一条同名键（含被注释掉的那条占位）：[[channels]] 之类段里的同名键是渠道自己的，不碰。
function Remove-TomlValue([string]$Key) {
    $pattern = '(?m)^\s*#?\s*' + $Key + '\s*=.*\r?\n'
    $script:cfgText = [regex]::Replace($script:cfgText, $pattern, '')
}
if ($Account) { Set-TomlValue "account" $Account }      # 显式给了才写：中心已不按 account 定归属
# setup_key **不写进配置**（0.1.36 起）：它是用户在中心 web 上花钱的那枚 API key，落盘等于交给
# 这台机器上所有读得到配置的人；而「写进去、等桩登记成功后自己删」有两个洞 —— 登记没成
# （key 打错 / 中心不可达 / 档案被拒）它就一直在盘上，计划任务以 Limited 权限跑时还未必删得动。
# 现在由本脚本在注册计划任务之前拿它打一次 /satnet/enroll（见下面「登记」那一节），用完即忘。
# 老配置里遗留的那一行在这里顺手删掉（桩那边也留了「读到就烧」的兼容路径，谁先删都行）。
$StrippedSetupKey = [regex]::IsMatch($cfgText, '(?m)^\s*setup_key\s*=')
if ($StrippedSetupKey) { Remove-TomlValue "setup_key" }
Set-TomlValue "link_secret" $Secret
if ($Center) { Set-TomlValue "center_url" $Center }      # key 名跟 config.rs 的字段一致
# Windows 这边 0.1.31 仍然写节点级老键（一路引擎的单一形状），不写 [[channels]]：
# 这台机器上没有 pwsh，改 PS 的 TOML 写入只能靠肉眼验，而「装不上 / 装错形状」正是首页命令
# 最贵的失败方式。桩读老键，行为不变（0.1.31 起只有 kind 没有 base 时不再合成幽灵渠道）。
# 要多路就在 config.toml 里照着 config.example.toml 手写 [[channels]]。
if ($EngineBase) { Set-TomlValue "engine_base" $EngineBase }
if ($ApiKey) { Set-TomlValue "api_key" $ApiKey }        # 只用于「桩 → 引擎」这一跳
if ($Name) { Set-TomlValue "name" $Name }
if ($Device) { Set-TomlValue "device" $Device }

# ---------- 升级（-Update / --update）：只换二进制，身份原样 ----------
# Windows 侧「删掉这台桩再上线」原来是四步（卸载 → 删配置 → 重装 → 手填身份），中间
# 任何一步手滑都把一台有历史结算的节点变成新节点。-Update 的语义就一条：换程序、不换身份。
#   * 本机没有 link_secret 就别升级：中心那边没有这台机器的档案可恢复，自动重装只会
#     造一个新档案（换 secret = 换一台节点，旧渠道、历史结算、健康记录接不上）。
#   * 包里的版本 == 已装的版本 -> 直接退出：不 stop 任务、不改配置、不重启。
#   * 版本不同 -> 先停正在跑的 stubd（运行中的 exe 覆盖不掉），删旧再放新，末尾照旧
#     重新注册计划任务并立刻起跑一次。
# 版本读法与 Linux 侧同一套：已装二进制的 --print-paths 头一行 `stubd <ver> (target:…)`；
# 包里那个读不出来（旧包没带 VERSION）就不做版本比较，按普通重装走。
function Installed-Version([string]$Path) {
    if (-not (Test-Path $Path)) { return "" }
    $line = ""
    try { $line = (& $Path --print-paths 2>$null | Select-Object -First 1) } catch { return "" }
    if ($line -match '^stubd\s+(\S+)\s+\(') { return $matches[1] }
    return ""
}

$installedExe = Join-Path $InstallDir "stubd.exe"
$haveVer = ""
$pkgVer = ""
if ($Update) {
    if ($Generated) {
        Fail "-Update 要求本机已有 link_secret（$cfg 里没有可用的值），没有身份可恢复。升级只换二进制、不造新节点；这台机器要首次上线就用不带 -Update 的那句（带 -SetupKey）。本次没写、没改、没启动。"
    }
    $pkgVer = Installed-Version $exe
    if (-not $pkgVer) {
        $verFile = Join-Path $PSScriptRoot "VERSION"
        if (Test-Path $verFile) { $pkgVer = ([string](Get-Content $verFile -TotalCount 1)).Trim() }
    }
    $haveVer = Installed-Version $installedExe
    if (-not $haveVer) {
        [Console]::Error.WriteLine("[i ] 本机没有可读的已装 stubd.exe（$installedExe）：-Update 按首次安装处理（身份仍按 -Secret / -SetupKey 规则）。")
    } elseif (-not $pkgVer) {
        [Console]::Error.WriteLine("[i ] 包里的二进制读不出版本、包内也没有 VERSION 文件：不做版本比较，按普通重装覆盖（身份保留）。")
    } elseif ($pkgVer -eq $haveVer) {
        Write-Host "已是这个版本（stubd $haveVer）：不换二进制、不 stop 任务、不改配置、不重启。"
        Write-Host "要强制重装同一版本：去掉 -Update 重跑（link_secret 仍会保留）。"
        exit 0
    } else {
        Write-Host "版本替换：stubd $haveVer -> stubd $pkgVer（link_secret 原样保留）"
    }
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
# 先收紧目录 ACL，再写凭据或开机启动文件。
icacls $InstallDir /inheritance:r /grant:r "SYSTEM:(OI)(CI)F" "${RunAsUser}:(OI)(CI)F" "BUILTIN\Administrators:(OI)(CI)F" | Out-Null
if ($LASTEXITCODE -ne 0) { Fail "无法保护安装目录（icacls 失败）。" }
if (Test-Path $installedExe) {
    # 运行中的 exe 覆盖不掉：先让计划任务把当前进程停掉，再删 —— 先删后放，不留半个二进制。
    schtasks /End /TN $TaskName 2>$null | Out-Null
    Get-Process -Name stubd -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 400
    Remove-Item -Force -ErrorAction SilentlyContinue $installedExe
}
Copy-Item $exe $installedExe -Force
# 原子写：先落同目录 .tmp 再 Move（同卷 rename）。中途被杀不会留下半截配置，
# 而半截配置等于丢令牌 = 丢这台机器在中心的身份。
$tmp = "$cfg.tmp"
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
try {
    [System.IO.File]::WriteAllText($tmp, $cfgText, $utf8NoBom)
    Move-Item -Force -Path $tmp -Destination $cfg
} catch {
    Remove-Item -Force -ErrorAction SilentlyContinue $tmp
    Fail "写配置失败：$($_.Exception.Message)（原配置未改动）"
}
icacls $cfg /inheritance:r /grant:r "SYSTEM:F" "${RunAsUser}:F" "BUILTIN\Administrators:F" | Out-Null
if ($LASTEXITCODE -ne 0) { Fail "无法保护配置文件（icacls 失败）。" }
$ConfigOrigin = if ($SeededFromExample) { "配置由随包示例生成" } else { "沿用已有配置" }
if ($StrippedSetupKey) {
    Write-Host "[i ] 清掉了配置里上一版安装器留下的 setup_key（登记凭据不该落在盘上）"
}
if ($SetupKey) {
    Write-Host "身份参数已写入 $cfg（link_secret 来源：$SecretSource；setup_key 来源：$SetupKeyFrom，不写入配置，只用于下面那一次登记；$ConfigOrigin）"
    Write-Host "登记走的是 $CenterWeb/satnet/enroll：不占隧道、不计量，只把这台机器的 link_secret 落成档案。"
    Write-Host "登记由本脚本现拿现用，命令跑完这枚 key 就没了；想连命令行都不留：`$env:SATNET_SETUP_KEY='<装机凭据>' 然后不带 -SetupKey 重跑。"
} else {
    Write-Host "身份参数已写入 $cfg（account 来源：$AccountSource；link_secret 来源：$SecretSource；$ConfigOrigin）"
}
# 引擎密钥说一句就够：它落在配置文件里（不在计划任务命令行上），且只用于「桩 → 引擎」。
if ($ApiKey) {
    Write-Host "引擎密钥已写入 $cfg（$($ApiKey.Length) 个字符，值不回显）：只有「桩 → 引擎」这一跳会带上它。"
    Write-Host "     落点在 $cfg 顶层（单路引擎的老键），不在 [[channels]] 里；要多路引擎就照着"
    Write-Host "     etc\stubd\config.example.toml 手写 [[channels]] 段，桩会优先读那些段。"
} elseif ($EngineBase -and -not (Read-TomlValue "api_key")) {
    Write-Host "[i ] 换了引擎地址但配置里没有 api_key：引擎若开了鉴权会 401（加 -ApiKey <引擎密钥> 重跑，或在配置里写 api_key）。"
}

# 中心侧显示成什么样，装完这一刻就该看得见：name/device 是在第一次握手时被中心取走的，
# 之后改配置不会刷新已建档的名字 —— 用户实测三台机器在界面上都叫 mike，就是这个口子。
# 引擎走 OpenAI 兼容地址（http://…:11434 这类）时桩探不到显存，device 也是中心唯一
# 能看到硬件的地方，不写就只能靠隧道里实测的 TTFT 反推。
$NameShown = if ($Name) { $Name } else { "(未设：中心按 node_id 显示)" }
$DeviceShown = if ($Device) { $Device } else { "(未设：中心看不到硬件)" }
Write-Host "中心侧显示：name=$NameShown device=$DeviceShown"
if (-not $Name -and -not $Device) {
    Write-Host "     已经接入过的机器换个名字：补一次 -Name 重跑本脚本即可（中心只给没名字的档案补名），不用重装、不换接入密钥。"
    Write-Host '     想要一台一个名字：-Name andrea-win -Device "RTX 4060 8GB"（建档那一刻取一次，之后改配置不刷新旧名字）。'
}

# 用刚装的二进制验一遍配置：两边共用同一份解析器，脚本自己猜一遍校验迟早和真代码分叉。
# 这里失败就退出：仍然没有注册计划任务、没有启动。
& (Join-Path $InstallDir "stubd.exe") --config $cfg --print-paths | Out-Null
if ($LASTEXITCODE -ne 0) { Fail "配置写完了但 stubd.exe 读不通它（见上面它自己的报错）。没有注册计划任务、没有启动。检查 $cfg。" }

if ($Generated) {
    # 不打印明文：终端回滚缓冲、截图、CI 日志都留得住明文，而这就是一台机器的身份。
    Write-Host "已现场生成 link_secret 并写入 $cfg（不打印明文；要自己确认就用 notepad $cfg）"
    Write-Host "link_secret 代表「一个推理引擎」这一个节点的身份，不是这台机器的硬件指纹："
    Write-Host "  * 本机再生成一个新的 secret，中心就把它当成新节点接入、要重新开渠道；"
    Write-Host "    旧渠道、历史结算、健康记录不再和这台机器关联（中心不会删它们，只是接不上）。"
    Write-Host "  * 管理员在中心侧对同一个节点做 rotate 是另一回事：节点本身保留，只是换令牌 ——"
    Write-Host "    那种情况把新令牌用 -Secret <新令牌> 传进来就行。"
    Write-Host "A link_secret identifies one inference engine (one node), not this machine's hardware: generating a"
    Write-Host "different secret locally makes the center see a brand-new node with a brand-new channel, and the old"
    Write-Host "channel, settlement history and health records are kept on the center but are no longer linked to this"
    Write-Host "machine (they are not deleted). An admin rotating the token of the same node keeps the node itself."
    Write-Host "备份 = 备份 $InstallDir（配置里含令牌），别弄丢。"
}

$state = Join-Path $InstallDir "state"
$logDir = Join-Path $InstallDir "logs"
New-Item -ItemType Directory -Force -Path $state | Out-Null
New-Item -ItemType Directory -Force -Path $logDir | Out-Null

# 计划任务既不能直接设环境变量，也不会把 stdout 留给用户看。用一个启动小脚本：
#   1) 把身份目录钉死在 $InstallDir —— 换 RunAsUser（当前用户 → SYSTEM）时
#      配置（含 link_secret）与账本不会跟着账号搬到另一个 AppData，中心侧不会把这台机器当成新的；
#   2) 日志落到 logs\stubd.log，出问题时有的看。
# ---------- 登记：拿 -SetupKey 打一次 /satnet/enroll，用完即忘 ----------
# 这一步交给桩自己做（stubd.exe --enroll），脚本只把那枚凭据递进去：模型清单、name/device/vram
# 这批事实，以及「中心说这把 link_secret 作废了就换身份重试」那条路都在桩那边；脚本自己拼一份
# JSON 迟早跟 config.rs / 中心字段对不上号。
# 凭据走环境变量不走命令行：命令行会留在进程列表与 shell 历史里，谁都能翻出来。
# 登记标记（state\enroll.ok）要落在计划任务用的那个状态目录里 —— 不钉这个变量，桩下次启动
# 读不到标记，会每次开机多打一次中心。
if ($SetupKey) {
    $env:STUB_CONFIG_DIR  = $InstallDir
    $env:STUB_STATE_DIR   = $state
    $env:SATNET_SETUP_KEY = $SetupKey
    try {
        $enrollOut = & $installedExe --config $cfg --enroll 2>&1
        $enrollRc = $LASTEXITCODE
    } catch {
        $enrollOut = "$($_.Exception.Message)"
        $enrollRc = 1
    }
    Remove-Item Env:\SATNET_SETUP_KEY -ErrorAction SilentlyContinue
    if ($enrollRc -eq 0) {
        foreach ($l in $enrollOut) { Write-Host "[i ] $l" }
        Write-Host "已向中心登记本机：这台机器的身份只剩 link_secret（$cfg 里没有、也不会有装机凭据）"
    } else {
        foreach ($l in $enrollOut) { Write-Host "[warn] $l" }
        Write-Host "[warn] 登记这一步没走通：计划任务照注册、隧道照连，桩下次启动会再试；急着接上可重跑："
        Write-Host "[warn]   `$env:SATNET_SETUP_KEY='<装机凭据>'; & $installedExe --config $cfg --enroll"
    }
}

$runner = Join-Path $InstallDir "run-stubd.cmd"
@(
    '@echo off',
    ('set "STUB_CONFIG_DIR=' + $InstallDir + '"'),
    ('set "STUB_STATE_DIR=' + $state + '"'),
    ('"' + (Join-Path $InstallDir "stubd.exe") + '" --config "' + $cfg + '" >> "' + (Join-Path $logDir "stubd.log") + '" 2>&1')
) | Set-Content -Encoding ASCII -Path $runner

$action = New-ScheduledTaskAction `
    -Execute $runner `
    -WorkingDirectory $InstallDir          # 不设就可能把配置/账本写到别处
$trigger = New-ScheduledTaskTrigger -AtStartup
$settings = New-ScheduledTaskSettingsSet `
    -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) `
    -ExecutionTimeLimit ([TimeSpan]::Zero) `
    -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -MultipleInstances IgnoreNew
$principal = New-ScheduledTaskPrincipal -UserId $RunAsUser -LogonType S4U -RunLevel Limited

Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger `
    -Settings $settings -Principal $principal -Force -Description "SatNet 本地供给桩 stubd" | Out-Null
Start-ScheduledTask -TaskName $TaskName

if ($Update -and $haveVer -and $pkgVer -and $haveVer -ne $pkgVer) {
    Write-Host "升级完成：stubd $haveVer -> stubd $pkgVer（link_secret 未改）。核对： & $InstallDir\stubd.exe --version"
}
Write-Host ""
Write-Host "已注册计划任务 $TaskName（开机自启、失败 1 分钟后重试），并已立刻起跑一次"
Write-Host "检查： Get-ScheduledTaskInfo -TaskName $TaskName"
Write-Host "停止： .\uninstall-service.ps1"
Write-Host "注意： 状态目录已钉死为 $InstallDir\state（本地留底账本），日志在 $logDir\stubd.log"
Write-Host "      换运行账号不会搬身份；备份 $InstallDir 才不会丢节点。自查： & $InstallDir\stubd.exe --print-paths --config $cfg"
