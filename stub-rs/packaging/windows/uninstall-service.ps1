# 卸载 stubd 的 Windows 常驻任务。
# 故意保留配置与 node_id：状态目录里的节点身份一旦丢失，中心会把这台机器
# 当新节点，历史结算与渠道归属就断了。要彻底清除请手动删 %ProgramData%\satnet。
#
# 怎么跑：用同目录的 uninstall-service.cmd（写死 powershell -File，绕开 .ps1 文件关联），
#   管理员终端。在 cmd.exe 里直接敲本文件可能被记事本接走 —— 零输出、什么也没删，
#   看起来像「已经卸了」。
param(
    [string]$TaskName = "satnet-stubd",
    [switch]$Purge
)

# 计划任务是机器级的：普通账户查得到、删不掉。先挡住，别让它在半路报一串红字之后
# 留下一半状态（任务还在，脚本却以为自己卸完了）。
$isAdmin = ([Security.Principal.WindowsPrincipal] `
    [Security.Principal.WindowsIdentity]::GetCurrent()
    ).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    [Console]::Error.WriteLine("[err] 需要管理员权限：开机计划任务是机器级的，普通账户删不掉。什么也没动。")
    [Console]::Error.WriteLine("[err] Needs elevation: the boot-time scheduled task is machine-wide. Nothing was removed.")
    exit 1
}

$task = Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
if ($task) {
    Stop-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
    Write-Host "已移除计划任务 $TaskName"
} else {
    Write-Host "没有找到计划任务 $TaskName"
}

if ($Purge) {
    $dir = "$env:ProgramData\satnet"
    Write-Host "即将删除 $dir（含节点令牌与 node_id）。先确认中心侧历史结算不再需要它。"
    Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
    Write-Host "已删除 $dir"
} else {
    Write-Host "已保留 $env:ProgramData\satnet（config.toml 与节点身份）。"
    Write-Host "要彻底清除： .\uninstall-service.ps1 -Purge"
}
