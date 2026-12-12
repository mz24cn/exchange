# 卸载 stubd 的 Windows 常驻任务。
# 故意保留配置与 node_id：状态目录里的节点身份一旦丢失，中心会把这台机器
# 当新节点，历史结算与渠道归属就断了。要彻底清除请手动删 %ProgramData%\satnet。
param(
    [string]$TaskName = "satnet-stubd",
    [switch]$Purge
)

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
