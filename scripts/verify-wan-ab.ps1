# 公网串流 A/B 实测（控制通道 开 / 关）
#
# 用法（**用 pwsh 跑**，别用 powershell —— 无 BOM 的 UTF-8 脚本会被 ANSI 解码）：
#   pwsh -NoProfile -File scripts\verify-wan-ab.ps1 <标签> <on|off> [relay|p2p]
#
#   on / off  —— 控制通道开不开。**只靠守护进程的环境变量 MESHLINK_NO_CONTROL_CHANNEL 切**
#                （客户端声明的 0x40 会被守护进程剥掉 —— 开关必须说了算）。
#   relay/p2p —— 链路走中继（强制对称 NAT，打不通洞）还是真实 NAT 画像（同机两节点能打洞 ⇒ 直连）。
#
# **开关必须自证**：每轮结束都去日志里取证 ——
#   开 ⇒ 主控端守护进程要有「控制通道已开」，桌面端要有「控制通道：开」；
#   关 ⇒ 这两行都不能有。
# **对不上就判本轮作废**（退出码 2）—— 宁可没有数据，也不要「两轮都开着」的数字。
#
# **一轮只能跑一次**（脚本里有互斥标记）：两轮重叠会共用 API 端口与数据目录，
# 后一轮的收尾会把前一轮的桌面端与节点杀掉 ⇒ 前一轮的会话中途散架，数据作废。
#
# 前置条件：
#   * 已 build 出 target\release\meshlinkd.exe / meshlink.exe 与
#     apps\desktop\src-tauri\target\release\meshlink-desktop.exe；
#   * 正式服务 meshlinkd 已装（本脚本会先停它、最后再拉起来）；
#   * 测试用的两个节点已经登录过同一个账号（数据目录在 $base\node-a / node-b）。
$ErrorActionPreference='Stop'

# **出错也要把正式服务拉回来**（实测踩过）：
# 脚本中途抛异常时，最后那步收尾跑不到 ⇒ 正式服务会一直停着（本机就没组网了）。
trap {
    Write-Host ("脚本中断：" + $_.Exception.Message)
    try {
        Get-Process -Name 'meshlink-desktop' -ErrorAction SilentlyContinue | ForEach-Object { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue }
        Get-CimInstance Win32_Process -Filter "Name='meshlinkd.exe'" | Where-Object { $_.CommandLine -like '*verify*wan*' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
        $env:MESHLINK_API_ADDR = $null
        $env:MESHLINK_API_TOKEN_FILE = $null
        $env:MESHLINK_NO_CONTROL_CHANNEL = $null
        $env:MESHLINK_NAT_BEHAVIOR = $null
        if ((Get-Service meshlinkd).Status -ne 'Running') { Start-Service meshlinkd; Start-Sleep -Seconds 6 }
        if (Test-Path $installedDesktop) { Start-Process -FilePath $installedDesktop | Out-Null }
    } catch { Write-Host ("收尾也失败了：" + $_.Exception.Message) }
    if (Test-Path $lockFile) { Remove-Item $lockFile -Force -ErrorAction SilentlyContinue }
    exit 1
}

# ── 基本路径与参数 ──
$root = Split-Path -Parent $PSScriptRoot
$base = Join-Path $root 'target\verify\wan'
$cli = "$root\target\release\meshlink.exe"
$daemonExe = "$root\target\release\meshlinkd.exe"
$desktopExe = "$root\apps\desktop\src-tauri\target\release\meshlink-desktop.exe"
# **自己机器上的安装版桌面端**（收尾时拉回来；没装就跳过）。
$installedDesktop = 'C:\Program Files\meshlink\meshlink-desktop.exe'
# **会合 / 中继服务器**：默认是文档示例地址，跑真实网络前用环境变量覆盖。
$server = if ($env:MESHLINK_E2E_SERVER) { $env:MESHLINK_E2E_SERVER } else { '203.0.113.10:7000' }
$relay  = if ($env:MESHLINK_E2E_RELAY)  { $env:MESHLINK_E2E_RELAY }  else { '203.0.113.10:7001' }
$svcToken = Join-Path $env:ProgramData 'meshlink\api-token'
$lockFile = Join-Path $base 'ab.running'

$label = if ($args.Count -gt 0) { $args[0] } else { 'A/B' }
$mode  = if ($args.Count -gt 1) { $args[1].ToLowerInvariant() } else { 'on' }
$link  = if ($args.Count -gt 2) { $args[2].ToLowerInvariant() } else { 'relay' }
if (@('on','off') -notcontains $mode) { throw '第二个参数只能是 on 或 off' }
if (@('relay','p2p') -notcontains $link) { throw '第三个参数只能是 relay 或 p2p' }

function Say($m) { Write-Host ("### " + $m) }
function Hit($path, $pattern) {
    if (-not (Test-Path $path)) { return @() }
    return @(Select-String -Path $path -Pattern $pattern -ErrorAction SilentlyContinue)
}

# ── 0. 互斥 + 清掉上一轮残留的测试节点 ──
if (Test-Path $lockFile) {
    throw ("已经有一轮在跑了（标记文件 " + $lockFile + "）—— 两轮重叠会把数据搞坏，先等它跑完")
}
New-Item -ItemType Directory -Path $base -Force | Out-Null
Set-Content -Path $lockFile -Value "$PID $label $mode $link" -Encoding utf8
# 残留的测试节点跑的是 target\release\meshlinkd.exe：留着会占住二进制
# （cargo build 报「拒绝访问」），也会继续连公网。
Get-CimInstance Win32_Process -Filter "Name='meshlinkd.exe'" |
    Where-Object { $_.CommandLine -like '*verify*wan*' } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
Start-Sleep -Seconds 2

# ── 1. 正式服务必须停：否则守护进程会把安装版桌面端拉回来抢 DXGI 复制对象 ──
Say '停正式服务'
# **普通用户停不了这个服务**（Stop-Service 报「Cannot open service」）——
# 得靠 CLI **转发**给守护进程（守护进程是 SYSTEM 身份，它能停自己）。
# **但守护进程停自己时连接会断，CLI 可能挂住** ⇒ 子进程 + 20 秒超时兜底。
$stop = Start-Process -FilePath $cli -ArgumentList @('--socket','127.0.0.1:47832','--token-file',$svcToken,'service','stop') -NoNewWindow -PassThru
if (-not $stop.WaitForExit(20000)) { Write-Host 'CLI 停服务超时，结束它'; $stop.Kill() }
# **等它真的停下来**：上一轮收尾刚把服务拉起来时再停，会经过 StopPending
# （守护进程自己停自己 ⇒ 连接先断）—— 固定等几秒不够，会误判成「没停掉」。
$deadline = (Get-Date).AddSeconds(40)
do {
    Start-Sleep -Seconds 2
    $svc = Get-Service meshlinkd
} while ($svc.Status -eq 'StopPending' -or $svc.Status -eq 'Stopping' -or $svc.Status -eq 'Starting')
if ($svc.Status -ne 'Stopped') { throw ("正式服务没停掉（现在是 " + $svc.Status + "）—— 带着它测会抢 DXGI，数据作废") }

# ── 2. 一个桌面端都不许留（DXGI 桌面复制同一块屏只能有一个进程拿着）──
Get-Process -Name 'meshlink-desktop' -ErrorAction SilentlyContinue | ForEach-Object {
    Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
}
Get-CimInstance Win32_Process -Filter "Name='node.exe'" | Where-Object { $_.CommandLine -like '*verify-remote-desktop*' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }
Start-Sleep -Seconds 10
# **再杀一次**：守护进程有「桌面端不见了就把它拉回来」的自愈策略。
Get-Process -Name 'meshlink-desktop' -ErrorAction SilentlyContinue | ForEach-Object {
    Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
}
# **GPU 驱动释放 duplication 对象是有延迟的** —— 多等一会儿再试。
Start-Sleep -Seconds 8
$left = @(Get-Process -Name 'meshlink-desktop' -ErrorAction SilentlyContinue)
if ($left.Count -gt 0) { throw ("还有 " + $left.Count + " 个桌面端在跑（抢 DXGI），数据作废") }

$deskLog = "$env:APPDATA\meshlink\meshlink-desktop.log"
if (Test-Path $deskLog) { Move-Item $deskLog "$base\meshlink-desktop.ab.prev.log" -Force }

# ── 3. 起测试用的两个节点 + 开发版桌面端 ──
if ($link -eq 'p2p') {
    Write-Host '### 走真实 NAT 画像（期望 P2P 直连）'
    $env:MESHLINK_NAT_BEHAVIOR = $null
} else {
    $env:MESHLINK_NAT_BEHAVIOR = 'symmetric'
}
$a = Start-Process -FilePath $daemonExe -ArgumentList @('run','--no-tun','--data-dir',"$base\node-a",'--server',$server,'--relay',$relay,'--api-port','47862','--firewall','off') -WindowStyle Hidden -RedirectStandardOutput "$base\node-a\daemon-ab.log" -RedirectStandardError "$base\node-a\daemon-ab.err" -PassThru
# **控制通道的开关只加在主控端（node-b）** ——
# 主控端声明的位决定被控端会不会连控制桥 ⇒ 关掉主控端这一位就够。
# **必须在这个进程启动之前设、启动之后立刻清** ——
# 否则被控端与桌面端也会继承（它们不读这个变量，但别留隐患）。
if ($mode -eq 'off') { $env:MESHLINK_NO_CONTROL_CHANNEL = '1' }
$b = Start-Process -FilePath $daemonExe -ArgumentList @('run','--no-tun','--data-dir',"$base\node-b",'--server',$server,'--relay',$relay,'--api-port','47872','--firewall','off') -WindowStyle Hidden -RedirectStandardOutput "$base\node-b\daemon-ab.log" -RedirectStandardError "$base\node-b\daemon-ab.err" -PassThru
$env:MESHLINK_NO_CONTROL_CHANNEL = $null
Start-Sleep -Seconds 12

$env:MESHLINK_API_ADDR='127.0.0.1:47862'
$env:MESHLINK_API_TOKEN_FILE="$base\node-a\api-token"
$desk = Start-Process -FilePath $desktopExe -WorkingDirectory "$root\apps\desktop\src-tauri" -PassThru
Start-Sleep -Seconds 12

$hostId=(node -e "const j=require('$($base -replace '\\','/')/node-a/account.json');console.log(j.device.id)")
# **能力位固定 63**（与真界面一致）：控制通道那一位由守护进程自己加 ——
# 于是两轮的差别**只有**守护进程的那个开关，别的变量全一样。
node "$root\scripts\verify-remote-desktop.mjs" --api 127.0.0.1:47872 --token-file "$base\node-b\api-token" --host $hostId --label $label --seconds 45 --pings 5 --caps 63
$rc = $LASTEXITCODE

# ── 4. 取证：控制通道到底开没开 ──
$viewerLog = "$base\node-b\daemon-ab.log"
$hostLog   = "$base\node-a\daemon-ab.log"
$viewerOpened = Hit $viewerLog '控制通道已开'
$deskOpen     = Hit $deskLog '控制通道：开'
$deskClosed   = Hit $deskLog '控制通道：关'
Say '=== 控制通道取证 ==='
Write-Output ('主控端守护进程「控制通道已开」：' + $viewerOpened.Count + ' 条')
foreach ($m in $viewerOpened) { Write-Output ('  ' + $m.Line) }
foreach ($m in $deskOpen)   { Write-Output ('  ' + $m.Line) }
foreach ($m in $deskClosed) { Write-Output ('  ' + $m.Line) }
$switchBad = $false
if ($mode -eq 'on') {
    if ($viewerOpened.Count -eq 0) { $switchBad = $true }
    if ($deskOpen.Count -eq 0) { $switchBad = $true }
} else {
    if ($viewerOpened.Count -gt 0) { $switchBad = $true }
    if ($deskOpen.Count -gt 0) { $switchBad = $true }
}
if ($switchBad) {
    Say '**开关没生效 —— 本轮数据作废**'
    $rc = 2
} else {
    Say ('开关生效：本轮控制通道 = ' + $mode)
}

# ── 5. 链路路径取证（中继 / 直连 / 打洞结果）──
Say '=== 链路路径 ==='
foreach ($m in (Hit $hostLog '当前路径|打洞结束|直连'))   { Write-Output ('  ' + $m.Line) }
foreach ($m in (Hit $viewerLog '当前路径|打洞结束|直连')) { Write-Output ('  ' + $m.Line) }

# ── 6. 抓屏路径校验（**必须在会话之后**）──
# DXGI 的失败只在**真正抓屏时**才报出来 —— 会话之前查日志永远是「正常」。
if (Test-Path $deskLog) {
    $dxgiBad = Hit $deskLog 'DXGI 桌面复制不可用' | Select-Object -First 1
    if ($dxgiBad) { Say ("**抓屏掉到 GDI 兜底了**（本轮延迟数字偏悲观）：" + $dxgiBad.Line) }
    else { Say '抓屏走的是 DXGI（正常）' }
}
Write-Output '=== 桌面端串流统计 ==='
foreach ($m in (Hit $deskLog '串流统计')) { Write-Output ('  ' + $m.Line) }
Write-Output '=== 链路心跳（被控端） ==='
foreach ($m in (Hit "$base\node-a\daemon-ab.log" '心跳')) { Write-Output ('  ' + $m.Line) }

# ── 7. 收摊：停测试进程，把正式服务与安装版桌面端拉回来 ──
Get-Process -Name 'meshlink-desktop' -ErrorAction SilentlyContinue | ForEach-Object { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue }
Get-CimInstance Win32_Process -Filter "Name='meshlinkd.exe'" | Where-Object { $_.CommandLine -like '*verify*wan*' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
Start-Sleep -Seconds 3
# **正式服务用 SCM 直接拉起来**（不能走 CLI 的 service start ——
# 那条路是「转发给守护进程」，而守护进程就是服务本身：服务停了 ⇒ 转发不通 ⇒ 起不来）。
try { Start-Service meshlinkd -ErrorAction Stop } catch { Write-Host ("启动服务失败：" + $_.Exception.Message) }
Start-Sleep -Seconds 6
# **先把测试用的环境变量清掉**：不清理的话，安装版桌面端会继承
# MESHLINK_API_ADDR=127.0.0.1:47862（测试节点的端口）⇒ 连不上真正的守护进程。
$env:MESHLINK_API_ADDR = $null
$env:MESHLINK_API_TOKEN_FILE = $null
$env:MESHLINK_NO_CONTROL_CHANNEL = $null
$env:MESHLINK_NAT_BEHAVIOR = $null
if (Test-Path $installedDesktop) { Start-Process -FilePath $installedDesktop | Out-Null }
Start-Sleep -Seconds 5
if (Test-Path $lockFile) { Remove-Item $lockFile -Force -ErrorAction SilentlyContinue }
Say '收尾：服务与桌面端已恢复'
Get-Service meshlinkd | Select-Object Name,Status | Format-Table -AutoSize | Out-String
exit $rc
