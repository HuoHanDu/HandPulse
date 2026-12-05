<#
.SYNOPSIS
  HandPulse 采集组件诊断脚本：收集权限、计划任务、进程、管道与日志。

.DESCRIPTION
  只读操作，不会修改系统。输出同时打印到屏幕并保存到
  %LOCALAPPDATA%\HandPulse\logs\diagnose-<时间>.txt，方便直接贴给开发者。

.EXAMPLE
  pwsh -NoProfile -File scripts\diagnose-capture.ps1
#>

$ErrorActionPreference = 'SilentlyContinue'
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$logDir = Join-Path $env:LOCALAPPDATA 'HandPulse\logs'
New-Item -ItemType Directory -Force $logDir | Out-Null
$report = Join-Path $logDir "diagnose-$stamp.txt"
$lines = New-Object System.Collections.Generic.List[string]

function Add {
    param([string]$Text = '')
    $lines.Add($Text)
}

function Section {
    param([string]$Title)
    Add ''
    Add "===== $Title ====="
}

function Run {
    param([string]$Title, [scriptblock]$Command)
    Add "--- $Title"
    try { (& $Command 2>&1 | Out-String).TrimEnd() | ForEach-Object { Add $_ } }
    catch { Add "  <失败：$($_.Exception.Message)>" }
}

Add "HandPulse 诊断报告  $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')"

Section '账户与权限'
Run 'whoami /user' { whoami /user }
Run 'whoami /groups（Administrators / 完整性级别）' {
    whoami /groups | Select-String -Pattern 'S-1-5-32-544|S-1-16'
}
Run '是否以管理员身份运行本脚本' {
    ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator
    )
}
Run 'OS' { (Get-CimInstance Win32_OperatingSystem).Caption + ' / ' + (Get-CimInstance Win32_OperatingSystem).Version }

Section '安装文件'
Run 'Program Files\HandPulse' { Get-ChildItem "$env:ProgramFiles\HandPulse" | Select-Object Name,Length,LastWriteTime }
Run 'LocalAppData 下可能的旧安装' { Get-ChildItem "$env:LOCALAPPDATA" -Filter '*HandPulse*' -Directory | Select-Object FullName }
Run '主程序版本信息' {
    $exe = "$env:ProgramFiles\HandPulse\handpulse.exe"
    if (Test-Path $exe) { (Get-Item $exe).VersionInfo | Select-Object FileVersion,ProductVersion }
}

Section '计划任务'
Run 'HandPulse-Capture 详情' { schtasks /Query /TN HandPulse-Capture /V /FO LIST }
Run 'HandPulse-Capture XML（RunLevel / UserId / Command / Arguments）' {
    schtasks /Query /TN HandPulse-Capture /XML | Select-String -Pattern 'RunLevel|UserId|Command|Arguments|LogonType|Enabled|ExecutionTimeLimit'
}
Run '旧任务 HandPulse-Autostart' { schtasks /Query /TN HandPulse-Autostart }
Run '任务上次运行结果' {
    $raw = schtasks /Query /TN HandPulse-Capture /V /FO CSV | ConvertFrom-Csv
    $raw | Select-Object TaskName, Status, 'Last Run Time', 'Last Result', 'Task To Run'
}

Section '登录启动项'
Run 'HKCU Run HandPulse' { reg query 'HKCU\Software\Microsoft\Windows\CurrentVersion\Run' /v HandPulse }

Section '进程'
Run 'HandPulse 进程与命令行' {
    Get-CimInstance Win32_Process -Filter "Name='handpulse.exe' OR Name='handpulse-capture-helper.exe'" |
        Select-Object Name, ProcessId, ParentProcessId, CommandLine
}

Section '命名管道'
Run 'handpulse 管道' {
    [System.IO.Directory]::GetFiles('\\.\pipe\') | Where-Object { $_ -like '*handpulse*' }
}

Section '日志'
foreach ($name in 'capture-client.log', 'capture-helper.log') {
    $path = Join-Path $logDir $name
    if (Test-Path $path) {
        Add "--- $name（最后 40 行）"
        Get-Content $path -Encoding UTF8 -Tail 40 | ForEach-Object { Add $_ }
    } else {
        Add "--- $name：不存在"
    }
}

Section '事件日志'
Run 'TaskScheduler 最近与 HandPulse 相关的事件' {
    Get-WinEvent -LogName 'Microsoft-Windows-TaskScheduler/Operational' -MaxEvents 200 |
        Where-Object { $_.Message -match 'HandPulse' } | Select-Object -First 10 TimeCreated, Id, LevelDisplayName, Message
}
Run '应用程序日志里 HandPulse 的最近错误' {
    Get-WinEvent -FilterHashtable @{ LogName = 'Application'; Level = 1, 2; StartTime = (Get-Date).AddDays(-2) } -MaxEvents 200 |
        Where-Object { $_.Message -match 'handpulse' } | Select-Object -First 10 TimeCreated, ProviderName, Id, Message
}

$lines | Set-Content -Path $report -Encoding UTF8
$lines | ForEach-Object { Write-Host $_ }
Write-Host ''
Write-Host "报告已保存：$report" -ForegroundColor Cyan
