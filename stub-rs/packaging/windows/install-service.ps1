# 把 stubd 装成 Windows 开机常驻（计划任务实现，不依赖第三方服务包装器）。
#
#   .\install-service.ps1 -Center wss://center.example.com/satnet/tunnel -Secret <节点令牌> -Account <供应者账号名>
#   可选：-EngineBase http://127.0.0.1:11434  -InstallDir C:\ProgramData\satnet
#         -RunAsUser "$env:USERDOMAIN\$env:USERNAME"  -TaskName satnet-stubd
#
# 两个坑直接写进实现里：
#   1) 计划任务必须设 WorkingDirectory，否则配置（含 link_secret）与账本落到别处，
#      重启后中心把它当新节点，渠道与历史结算断链；
#   2) 配置里含节点令牌，ACL 收紧到当前用户 + SYSTEM。
param(
    [Parameter(Mandatory = $true)][string]$Center,
    [Parameter(Mandatory = $true)][string]$Secret,
    # 供应者账号名：中心按它认定这台机器的收益归属，留空会被记到默认户头
    [Parameter(Mandatory = $true)][string]$Account,
    [string]$EngineBase = "http://127.0.0.1:11434",
    [string]$InstallDir = "$env:ProgramData\satnet",
    [string]$RunAsUser = "$env:USERDOMAIN\$env:USERNAME",
    [string]$TaskName = "satnet-stubd"
)
$ErrorActionPreference = "Stop"

$isAdmin = ([Security.Principal.WindowsPrincipal] `
    [Security.Principal.WindowsIdentity]::GetCurrent()
    ).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Error "需要管理员权限（计划任务在开机时以其他用户身份运行）。请用管理员 PowerShell 重跑。"
}

$exe = Join-Path $PSScriptRoot "bin\stubd.exe"
if (-not (Test-Path $exe)) { $exe = Join-Path $PSScriptRoot "stubd.exe" }
if (-not (Test-Path $exe)) { Write-Error "找不到 stubd.exe（在解压目录里运行本脚本）" }

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Copy-Item $exe (Join-Path $InstallDir "stubd.exe") -Force

$cfg = Join-Path $InstallDir "config.toml"
if (-not (Test-Path $cfg)) {
    @"
center_url = "$Center"
link_secret = "$Secret"
account = "$Account"
engine = "auto"
engine_base = "$EngineBase"
max_concurrency = 2
"@ | Set-Content -Encoding UTF8 $cfg
    Write-Host "已生成配置 $cfg（请核对 engine_base）"
} else {
    Write-Host "已存在配置 $cfg，未覆盖"
}
# 令牌只给当前用户和 SYSTEM
icacls $cfg /inheritance:r /grant "SYSTEM:F" "$RunAsUser:F" | Out-Null

$state = Join-Path $InstallDir "state"
$logDir = Join-Path $InstallDir "logs"
New-Item -ItemType Directory -Force -Path $state | Out-Null
New-Item -ItemType Directory -Force -Path $logDir | Out-Null

# 计划任务既不能直接设环境变量，也不会把 stdout 留给用户看。用一个启动小脚本：
#   1) 把身份目录钉死在 $InstallDir —— 换 RunAsUser（当前用户 → SYSTEM）时
#      配置（含 link_secret）与账本不会跟着账号搬到另一个 AppData，中心侧不会把这台机器当成新的；
#   2) 日志落到 logs\stubd.log，出问题时有东西可看。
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

Write-Host ""
Write-Host "已注册计划任务 $TaskName（开机自启、失败 1 分钟后重试）"
Write-Host "检查： Get-ScheduledTaskInfo -TaskName $TaskName"
Write-Host "停止： .\uninstall-service.ps1"
Write-Host "注意： 状态目录已钉死为 $InstallDir\state（本地留底账本），日志在 $logDir\stubd.log"
Write-Host "      换运行账号不会搬身份；备份 $InstallDir 才不会丢节点。自查： & $InstallDir\stubd.exe --print-paths --config $cfg"
