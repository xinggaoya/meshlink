<#
.SYNOPSIS
    meshlink 端到端自测（守护进程版）：由 meshlinkd 驱动，用 meshlink CLI 断言。

.DESCRIPTION
    旧脚本拉的是已经退役的 meshlink-node（一 peer 一进程、只做端口转发）。
    现在的架构是「特权守护进程 meshlinkd + 客户端（桌面界面 / meshlink CLI）」，
    这份脚本跟着改：起会合 + 中继 + 账号服务器 → 起 N 个 meshlinkd → 用 CLI 断言链路状态。

    **设备怎么进组**：会合协议 v4 要求设备带**账号的设备凭据**才能注册
    （房间口令那一套已经去掉了，服务端会拒）。所以每个节点先拿账号登录
    （第一个节点注册账号，后面的登录同一个账号），再起守护进程。
    每个节点一个数据目录 → 设备编码不同 → 服务端认得出是不同设备；
    但它们在**同一个账号**下 → 派生出的组号相同 → 在同一个组里。

    ## 这套脚本测不出什么（先看这一段，别拿它当 NAT 能力的证据）

    **所有节点都在 127.0.0.1 上**（会合服务器、中继、守护进程，全在本机回环里）。
    在回环上：

    * **打洞必然成功** —— 两端在同一台机器上，探测包不可能被 NAT 挡住；
    * **对称 NAT、端口映射稳定性、NAT 画像分类、池式打洞的真实路径**，
      这些分支**一次都跑不到**；
    * 所以「path == direct」在回环上是**必然**的，它**不是任何 NAT 能力的证据**。

    这套脚本能证明的只有两件事：
    **链路层状态机**（会合 → 经中继建连 → 后台升级到直连 → 回退）
    与 **地址改写**（虚拟 IP ↔ 链路层报文的互换）。
    NAT 相关的结论必须按 docs/deploy.md 的『真机验收清单』，
    在**两台真机**（都在 NAT 后面）上验。

    五个用例：

      1. 两节点经中继建连：devices --json 里对端的 path 是 relay
      2. 后台升级到直连：同一条链路的 path 变成 direct
      3. 池式打洞：两端强制成「依赖映射（对称）」（MESHLINK_NAT_BEHAVIOR=dependent），
         真的走池式路径 —— 断言链路升级到直连、**峰值通道数 > 1**（普通打洞只有 1 条）、
         峰值通道数 ≤ 129（0 号主通道 + 128 条备用通道）、
         以及**打完之后备用通道被回收**（直连只留命中的那条 + 主通道）。
         （环回上测不出守护进程的「入站 UDP 放行」是否生效 —— 见用例里的说明。）
      4. 端口转发：meshlink forward add + 本地回显服务验证 TCP 隧道
      5. 三节点同房间：任意两个都建连，且各自独立升级到直连（6 个方向全是 direct）

    ## 「直连」怎么才算数

    「path == direct」是**切换后收到验证数据**时才置上的；
    紧接着的验证如果不通过，链路会**回退到中继**。
    一条最终会退回中继的链路，会在回退前被抓到一次 direct ——
    一次性快照会把它**误判成「打洞成功」**。

    所以这里一律要求：**连续 $StableCount 次观察都是 direct，
    且这段连续期 ≥ $StableMs（默认 10 秒）**，才算通过。
    用例 5 的 6 个方向都这么查。

    用法：
      powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1

    端口：默认 17xxx 段。基址可以改（会合口 = 基址，中继口 = 基址 +1/+11/+12/+13，
    API 口 = 基址 +100 起，账号 API 口 = 基址 +200）：

      $env:MESHLINK_SMOKE_BASE = 17300

    这套脚本端口敏感，**不要和别的测试并行跑**。
#>
param(
    [switch]$KeepLogs,
    [switch]$SkipBuild,
    [int]$Base = 0
)

$ErrorActionPreference = 'Stop'

$root    = Split-Path -Parent $PSScriptRoot
$bin     = Join-Path $root 'target\debug'
$logDir  = Join-Path $root 'target\smoke-logs'
$workDir = Join-Path $root 'target\smoke-work'

$serverExe = Join-Path $bin 'meshlink-server.exe'
$daemonExe = Join-Path $bin 'meshlinkd.exe'
$cliExe    = Join-Path $bin 'meshlink.exe'

# ── 端口基址（可用 MESHLINK_SMOKE_BASE 改） ──────────────────────────────
if ($Base -le 0) {
    $envBase = $env:MESHLINK_SMOKE_BASE
    if ($envBase) { $Base = [int]$envBase } else { $Base = 17100 }
}
$rdvPort    = $Base
# 中继端口组：至少两个（现在**每对节点一个中继端口**，三节点就是三条边）。
$relayPorts = @(($Base + 1), ($Base + 11), ($Base + 12), ($Base + 13))
# 每个守护进程一个 API 端口：必须错开，否则第二个抢不到端口。
$apiPorts   = @(($Base + 100), ($Base + 101), ($Base + 102))
# 账号 API 端口（服务端 HTTPS/TLS，节点登录账号用它）。
#
# **别和端口转发的监听口撞**：用例 4 拿 `$Base + 200` 当转发监听口。
$acctPort   = $Base + 300
# 冒烟用的账号（服务端每个用例都是新起的，账号也就每个用例重建一次）。
$smokeUser     = 'smoke'
$smokePassword = 'smoke-password-1234'

# ── 进程与目录 bookkeeping ───────────────────────────────────────────────
$script:children  = @()
$script:caseDirs  = @()
$script:echoFile  = $null

function Add-Child($proc) { $script:children += $proc }

function Add-CaseDir([string]$dir) {
    if ($dir) { $script:caseDirs += $dir }
}

# ── 杀进程树 ─────────────────────────────────────────────────────────────
#
# 为什么必须杀整棵树：`python` 在本机是 mise 的 shim —— shim 自己是一个进程，
# 真正的解释器是它的子进程。只杀 shim（Stop-Process）的话，真正的回显服务还活着，
# 并且攥着父进程重定向的输出管道：脚本退不出去（父进程等 EOF 等成僵局），
# 而且每次跑都漏一个 python.exe。
#
# taskkill /T 连子孙一起杀，/F 强杀；返回码非零（进程已经没了）不算失败。
function Stop-Tree($proc) {
    if (-not $proc) { return }
    $target = $proc.Id
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & taskkill.exe /PID $target /T /F 2>$null | Out-Null
        try { $proc.WaitForExit(3000) | Out-Null } catch { }
    } catch {
        # taskkill 不可用：退回单进程强杀（不杀树，但至少不留进程）
        Stop-Process -Id $target -Force -ErrorAction SilentlyContinue
    } finally {
        $ErrorActionPreference = $prev
    }
}

# 兜底：shim 先死的时候 taskkill /T 已经找不到那棵树了，
# 按命令行里的脚本路径把漏网的解释器清掉（只认本脚本自己那个 echo.py）
function Stop-StrayEcho {
    param([string]$ScriptPath)
    if (-not $ScriptPath) { return }
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $strays = Get-CimInstance Win32_Process -Filter "name='python.exe'" -ErrorAction Stop |
            Where-Object { $_.CommandLine -and $_.CommandLine.Contains($ScriptPath) }
        foreach ($s in $strays) {
            Write-Host "  清理漏网的回显进程 PID $($s.ProcessId)" -ForegroundColor DarkGray
            & taskkill.exe /PID $s.ProcessId /T /F 2>$null | Out-Null
        }
    } catch {
        Write-Host "  兜底清理跳过：$($_.Exception.Message)" -ForegroundColor DarkGray
    } finally {
        $ErrorActionPreference = $prev
    }
}

# 杀掉本用例起的所有进程 + 清临时目录。
# **每个用例结束都要调一次**：否则上一个用例的守护进程还占着端口，
# 下一个用例要么抢不到端口，要么串到上一个用例的链路。
function Cleanup-Case {
    foreach ($c in $script:children) { Stop-Tree $c }
    $script:children = @()
    Stop-StrayEcho $script:echoFile
    foreach ($d in $script:caseDirs) {
        if ($d -and (Test-Path $d)) {
            Remove-Item $d -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    $script:caseDirs = @()
}

function Start-Child($exe, $argString, $logName) {
    $p = Start-Process -FilePath $exe -ArgumentList $argString `
        -RedirectStandardOutput (Join-Path $logDir "$logName.out.log") `
        -RedirectStandardError  (Join-Path $logDir "$logName.err.log") `
        -WindowStyle Hidden -PassThru
    Add-Child $p
    return $p
}

# ── CLI 调用 ─────────────────────────────────────────────────────────────
#
# 原生进程往 stderr 写东西时，$ErrorActionPreference='Stop' 会把它变成
# 终止性错误（PS 5.1 的 NativeCommandError）—— 哪怕重定向到文件也一样。
# 所以调用原生进程时先把 ErrorActionPreference 降下来，退出码自己看。
function Invoke-Meshlink {
    param([int]$ApiPort, [string]$TokenFile, [string[]]$CliArgs)
    $errFile = Join-Path $logDir 'cli-last.err.log'
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $out = & $cliExe --socket "127.0.0.1:$ApiPort" --token-file $TokenFile @CliArgs 2>$errFile
        $code = $LASTEXITCODE
    } catch {
        $out = ''
        $code = -1
    } finally {
        $ErrorActionPreference = $prev
    }
    $err = ''
    if (Test-Path $errFile) {
        $err = (Get-Content $errFile -Raw -Encoding UTF8 -ErrorAction SilentlyContinue)
    }
    return @{ Code = $code; Out = ($out -join "`n"); Err = $err }
}

# 拿设备列表（devices --json）。失败返回 $null。
function Get-Devices {
    param($Node)
    $r = Invoke-Meshlink $Node.apiPort $Node.token @('devices', '--json')
    if ($r.Code -ne 0 -or -not $r.Out) { return $null }
    try {
        return @($r.Out | ConvertFrom-Json)
    } catch {
        return $null
    }
}

# 找某个对端设备（按别名）。
function Get-PeerDevice {
    param($Devices, [string]$Alias)
    if (-not $Devices) { return $null }
    foreach ($d in $Devices) {
        if (-not $d.is_self -and $d.alias -eq $Alias) { return $d }
    }
    return $null
}

# 盯住某个对端的链路路径，并且要求它**稳住**。
#
# 返回：@{ Ok; Path; Seen; Json; Stable }
#   Seen   = 依次观察到的路径（去重、按顺序）：'relay' → 'direct' 这种
#   Json   = 最后一次 devices --json 的原文（失败时拿它当诊断）
#   Stable = 最后一次连续稳定的毫秒数（失败时拿它说「稳住了几秒」）
#
# **为什么要「稳住」才算过**：path=direct 是在切换后**收到验证数据**时才置上的，
# 紧接着的验证如果不过，链路会回退到中继。
# 一条最终会退回中继的链路，会在回退前被抓到一次 direct ——
# 一次性快照会把它**误判成「打洞成功」**。
#
# 所以判据是：**连续 $StableCount 次观察都是 $StopAt，
# 且这段连续期 ≥ $StableMs（默认 10 秒）**。中间只要出现别的路径（或对端不见了），
# 连续计数就清零重来。
function Watch-PeerPath {
    param($Node, [string]$Alias, [int]$TimeoutMs, [string]$StopAt = 'direct',
          [int]$StableMs = 10000, [int]$StableCount = 5)
    $deadline = (Get-Date).AddMilliseconds($TimeoutMs)
    $seen = New-Object System.Collections.ArrayList
    $json = ''
    $streak = 0
    $streakStart = $null
    # **别把这个变量叫 $stableMs**：PowerShell 的变量名**不区分大小写**，
    # 那样会直接把参数 $StableMs 覆盖成 0，时长判据就废了（只剩次数判据）。
    $stableForMs = 0
    while ((Get-Date) -lt $deadline) {
        $path = ''
        $devices = Get-Devices $Node
        if ($devices) {
            $json = ($devices | ConvertTo-Json -Depth 5 -Compress)
            $peer = Get-PeerDevice $devices $Alias
            if ($peer -and $peer.path) { $path = [string]$peer.path }
        }
        if ($path -and $path -eq $StopAt) {
            if ($streak -eq 0) { $streakStart = Get-Date }
            $streak++
            $stableForMs = [int]((Get-Date) - $streakStart).TotalMilliseconds
            if (-not $seen.Contains($path)) { [void]$seen.Add($path) }
            if ($streak -ge $StableCount -and $stableForMs -ge $StableMs) {
                return @{ Ok = $true; Path = $path; Seen = @($seen); Json = $json; Stable = $stableForMs }
            }
        } else {
            # 路径变了（或者对端不见了）：连续计数清零。
            if ($path -and -not $seen.Contains($path)) { [void]$seen.Add($path) }
            $streak = 0
            $streakStart = $null
        }
        Start-Sleep -Milliseconds 150
    }
    return @{ Ok = $false; Path = ''; Seen = @($seen); Json = $json; Stable = $stableForMs }
}

# 盯池式打洞：同时盯两端的链路路径**和**通道数（UDP socket 数）。
#
# 返回：@{ Ok; SeenA; SeenB; PeakA; PeakB; JsonA; JsonB }
#   Ok     = 两端都**稳住**在 direct（链路建立并升级到直连）
#   PeakA/B = 盯的过程中该端开过的**最多** UDP socket 数（= 通道数）
#
# **为什么两端都要盯**：池那一侧不固定是谁 —— 方案里池 = 依赖映射的那一端，
# 两端都被强制成依赖映射时池是接听端。通道数只在池那一侧涨。
#
# **为什么盯的过程中就得数**：备用通道只存在于打洞期间（打完之后就回收），
# 只在打完之后数，数不到峰值。
#
# **为什么也要求「稳住」**：同 Watch-PeerPath —— direct 是一次性快照的话，
# 一条会回退到中继的链路会被误判成「打通了」。
function Watch-PoolPunch {
    param($NodeA, [string]$AliasOfB, $NodeB, [string]$AliasOfA, [int]$TimeoutMs,
          [int]$StableMs = 10000, [int]$StableCount = 5)
    $deadline = (Get-Date).AddMilliseconds($TimeoutMs)
    $seenA = New-Object System.Collections.ArrayList
    $seenB = New-Object System.Collections.ArrayList
    $jsonA = ''
    $jsonB = ''
    $peakA = 0
    $peakB = 0
    $countFailed = $false
    $pathA = ''
    $pathB = ''
    $streakA = 0
    $streakB = 0
    $streakStartA = $null
    $streakStartB = $null
    while ((Get-Date) -lt $deadline) {
        # 通道数：netstat 很快（几十毫秒），但备用通道只开几秒，
        # 所以每轮 CLI 查询之间都得多采几次，别把峰值漏了。
        $socketUntil = (Get-Date).AddMilliseconds(400)
        while ((Get-Date) -lt $socketUntil -and (Get-Date) -lt $deadline) {
            $countA = Get-UdpSocketCount $NodeA.proc.Id
            if ($countA -lt 0) { $countFailed = $true } elseif ($countA -gt $peakA) { $peakA = $countA }
            $countB = Get-UdpSocketCount $NodeB.proc.Id
            if ($countB -lt 0) { $countFailed = $true } elseif ($countB -gt $peakB) { $peakB = $countB }
            Start-Sleep -Milliseconds 40
        }

        $devicesA = Get-Devices $NodeA
        $newPathA = ''
        if ($devicesA) {
            $jsonA = ($devicesA | ConvertTo-Json -Depth 5 -Compress)
            $peer = Get-PeerDevice $devicesA $AliasOfB
            if ($peer -and $peer.path) { $newPathA = [string]$peer.path }
        }
        $devicesB = Get-Devices $NodeB
        $newPathB = ''
        if ($devicesB) {
            $jsonB = ($devicesB | ConvertTo-Json -Depth 5 -Compress)
            $peer = Get-PeerDevice $devicesB $AliasOfA
            if ($peer -and $peer.path) { $newPathB = [string]$peer.path }
        }

        # 两端各自的「连续 direct」计数（变了就清零）。
        if ($newPathA -eq 'direct') {
            if ($streakA -eq 0) { $streakStartA = Get-Date }
            $streakA++
        } else {
            $streakA = 0
            $streakStartA = $null
        }
        if ($newPathB -eq 'direct') {
            if ($streakB -eq 0) { $streakStartB = Get-Date }
            $streakB++
        } else {
            $streakB = 0
            $streakStartB = $null
        }
        $pathA = $newPathA
        $pathB = $newPathB
        if ($newPathA -and -not $seenA.Contains($newPathA)) { [void]$seenA.Add($newPathA) }
        if ($newPathB -and -not $seenB.Contains($newPathB)) { [void]$seenB.Add($newPathB) }

        # 两端都**稳住**在直连才算链路建好（两端各自独立打洞）
        $stableA = ($streakA -ge $StableCount) -and ($null -ne $streakStartA) -and
                   (((Get-Date) - $streakStartA).TotalMilliseconds -ge $StableMs)
        $stableB = ($streakB -ge $StableCount) -and ($null -ne $streakStartB) -and
                   (((Get-Date) - $streakStartB).TotalMilliseconds -ge $StableMs)
        if ($stableA -and $stableB) {
            return @{ Ok = $true; SeenA = @($seenA); SeenB = @($seenB); PeakA = $peakA; PeakB = $peakB; CountFailed = $countFailed; JsonA = $jsonA; JsonB = $jsonB }
        }
    }
    return @{ Ok = $false; SeenA = @($seenA); SeenB = @($seenB); PeakA = $peakA; PeakB = $peakB; CountFailed = $countFailed; JsonA = $jsonA; JsonB = $jsonB }
}

# 两端同时盯：各自第一次看到对端时走的哪条路。
#
# **为什么要同时盯**：链路是先经中继建起来、后台再升级到直连的。
# 只盯一端的话，另一端可能在轮到它之前就已经切到直连了。
# 两端交替着盯，才能把「链路刚建立时走的是中继」这件事两头都看住。
function Watch-FirstPaths {
    param($NodeA, [string]$AliasA, $NodeB, [string]$AliasB, [int]$TimeoutMs)
    $firstA = ''
    $firstB = ''
    $deadline = (Get-Date).AddMilliseconds($TimeoutMs)
    while ((Get-Date) -lt $deadline) {
        if (-not $firstA) {
            $peer = Get-PeerDevice (Get-Devices $NodeA) $AliasB
            if ($peer -and $peer.path) { $firstA = [string]$peer.path }
        }
        if (-not $firstB) {
            $peer = Get-PeerDevice (Get-Devices $NodeB) $AliasA
            if ($peer -and $peer.path) { $firstB = [string]$peer.path }
        }
        if ($firstA -and $firstB) { break }
        Start-Sleep -Milliseconds 100
    }
    return @{ FirstA = $firstA; FirstB = $firstB }
}

# ── 端口与文件的小工具 ───────────────────────────────────────────────────

# 等本地 TCP 端口起来（守护进程的 API 是 TCP）。
# $proc 给了就盯着它：进程先死了就别再干等（参数写错时立刻能看到错误日志）。
function Wait-Listen($port, $timeoutMs, $proc) {
    for ($i = 0; $i -lt [int]($timeoutMs / 250); $i++) {
        Start-Sleep -Milliseconds 250
        if ($proc) {
            try { if ($proc.HasExited) { return $false } } catch { return $false }
        }
        try {
            $probe = New-Object System.Net.Sockets.TcpClient
            $probe.Connect('127.0.0.1', $port)
            $probe.Close()
            return $true
        } catch { }
    }
    return $false
}

# 等文件出现（守护进程写的令牌）。
function Wait-File([string]$path, $timeoutMs) {
    for ($i = 0; $i -lt [int]($timeoutMs / 250); $i++) {
        if (Test-Path $path) { return $true }
        Start-Sleep -Milliseconds 250
    }
    return $false
}

# UDP 端口有没有被占（会合口 / 中继口）。
function Test-UdpPortFree($port) {
    try {
        $udp = New-Object System.Net.Sockets.UdpClient([int]$port)
        $udp.Close()
        return $true
    } catch {
        return $false
    }
}

# TCP 端口有没有被占（API 口）。
function Test-TcpPortFree($port) {
    try {
        $listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, [int]$port)
        $listener.Start()
        $listener.Stop()
        return $true
    } catch {
        return $false
    }
}

# 守护进程开了多少个 UDP socket（= 交换板的通道数：0 号主通道 + 备用通道）。
#
# **PID 要按列取**：不能拿整行做 `EndsWith` 比对 ——
# 别的进程的 PID 可能恰好以我们的 PID 结尾（比如我们 12345、别的 2345），
# 那样会把别人的 socket 也数进来（峰值虚高，断言「≤ 129」就误报了）。
function Get-UdpSocketCount([int]$ProcessId) {
    $count = 0
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $lines = & netstat.exe -ano -p UDP 2>$null
        foreach ($l in $lines) {
            if ($l -notmatch '\s+UDP\s') { continue }
            $fields = $l.Trim() -split '\s+'
            if ($fields.Count -lt 2) { continue }
            if ($fields[$fields.Count - 1] -eq [string]$ProcessId) { $count++ }
        }
    } catch {
        $count = -1
    } finally {
        $ErrorActionPreference = $prev
    }
    return $count
}

# 取日志尾部若干行（诊断用）。
function Get-LogTail([string]$name, [int]$lines) {
    $out = Join-Path $logDir "$name.out.log"
    $err = Join-Path $logDir "$name.err.log"
    $text = ''
    if (Test-Path $out) { $text += (Get-Content $out -Raw -Encoding UTF8 -ErrorAction SilentlyContinue) }
    if (Test-Path $err) { $text += (Get-Content $err -Raw -Encoding UTF8 -ErrorAction SilentlyContinue) }
    if (-not $text) { return @() }
    return @($text -split "`r?`n" | Where-Object { $_ -ne '' } | Select-Object -Last $lines)
}

# 失败时打印有用的诊断：断言失败在哪、当时的 devices --json、服务端与守护进程日志尾部。
function Show-Diagnostics {
    param([string]$CaseName, $Nodes)
    Write-Host '  ── 诊断 ──' -ForegroundColor Yellow
    foreach ($n in @($Nodes)) {
        if (-not $n) { continue }
        $r = Invoke-Meshlink $n.apiPort $n.token @('status', '--json')
        Write-Host "  [$($n.alias)] status: $($r.Out -replace "`r?`n", ' ')" -ForegroundColor DarkGray
        $d = Invoke-Meshlink $n.apiPort $n.token @('devices', '--json')
        Write-Host "  [$($n.alias)] devices: $($d.Out -replace "`r?`n", ' ')" -ForegroundColor DarkGray
        foreach ($l in (Get-LogTail $n.logName 10)) {
            Write-Host "    | $l" -ForegroundColor DarkGray
        }
    }
    foreach ($l in (Get-LogTail "$CaseName-server" 10)) {
        Write-Host "    | [server] $l" -ForegroundColor DarkGray
    }
}

# ── 场景搭建 ─────────────────────────────────────────────────────────────

# 起会合 + 中继服务器（**外加账号 API**）。
function Start-SmokeServer([string]$CaseName) {
    $dir = Join-Path $workDir "$CaseName-server"
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    Add-CaseDir $dir
    $relayList = ($relayPorts | ForEach-Object { "127.0.0.1:$_" }) -join ','
    # 账号 API 也要起：设备进组要凭账号的设备凭据（会合协议 v4），
    # **房间口令那一套已经没有了** —— 没有账号就注册不上去。
    $argString = "--listen 127.0.0.1:$rdvPort --relay $relayList --public-ip 127.0.0.1 " +
                 "--api-listen 127.0.0.1:$acctPort --data-dir `"$dir`""
    $p = Start-Child $serverExe $argString "$CaseName-server"
    return $p
}

# 登录账号（**前台跑**，跑完凭据就落在数据目录里）。
#
# 先试「注册」再试「登录」：服务端每个用例是新起的，账号不存在 → 注册；
# 账号已经有人注册过了 → 登录。
#
# 密码走环境变量（`MESHLINK_PASSWORD`）：命令行里写密码会留在历史里。
function Login-Account([string]$Dir, [string]$Alias) {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $saved = [Environment]::GetEnvironmentVariable('MESHLINK_PASSWORD', 'Process')
    [Environment]::SetEnvironmentVariable('MESHLINK_PASSWORD', $smokePassword, 'Process')
    try {
        $server = "https://127.0.0.1:$acctPort"
        $common = @("--data-dir", $Dir, "--username", $smokeUser, "--device-name", $Alias, "--server", $server)
        & $daemonExe register @common 2>&1 | Out-Null
        if ($LASTEXITCODE -eq 0) { return $true }
        & $daemonExe login @common 2>&1 | Out-Null
        return ($LASTEXITCODE -eq 0)
    } finally {
        [Environment]::SetEnvironmentVariable('MESHLINK_PASSWORD', $saved, 'Process')
        $ErrorActionPreference = $prev
    }
}

# 起一个守护进程。
#
# `$EnvVars`：给这个守护进程额外设的环境变量（如 `MESHLINK_NAT_BEHAVIOR`）。
#
# **为什么要这么绕**：PowerShell 5.1 的 `Start-Process` 没有 `-Environment` 参数，
# 子进程只能继承**父进程当前**的环境。所以：先设好 → 启动 → 立即还原。
# （不还原的话，后面几个用例的守护进程也会拿到这个变量。）
function Start-Node {
    param([string]$CaseName, [string]$Alias, [int]$ApiPort, [hashtable]$EnvVars = @{})
    $dir = Join-Path $workDir "$CaseName-$Alias"
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    Add-CaseDir $dir
    $logName = "$CaseName-$Alias"
    # **先登录账号**：会合协议 v4 要求设备带账号的凭据才能进组
    # （房间口令那一套已经没有了）。每个节点一个数据目录 → 设备编码不同 →
    # 服务端认得出是不同设备，但它们在**同一个账号**下 → 在同一个组里。
    if (-not (Login-Account $dir $Alias)) {
        Write-Host "  [$Alias] 登录账号失败" -ForegroundColor Red
    }
    # `run` 是子命令：--no-tun 之类是 run 的参数，不能放在子命令前面。
    # `--server` 覆盖「从账号地址推导出来的会合地址」：本用例的会合口不是 7000。
    $argString = "run --no-tun --data-dir `"$dir`" --api-port $ApiPort --server 127.0.0.1:$rdvPort"
    $saved = @{}
    foreach ($key in $EnvVars.Keys) {
        $saved[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
        [Environment]::SetEnvironmentVariable($key, [string]$EnvVars[$key], 'Process')
    }
    try {
        $p = Start-Child $daemonExe $argString $logName
    } finally {
        foreach ($key in $EnvVars.Keys) {
            [Environment]::SetEnvironmentVariable($key, $saved[$key], 'Process')
        }
    }
    $node = @{
        alias   = $Alias
        apiPort = $ApiPort
        dir     = $dir
        token   = (Join-Path $dir 'api-token')
        logName = $logName
        proc    = $p
    }
    if (-not (Wait-Listen $ApiPort 30000 $p)) {
        Write-Host "  [$Alias] API 端口 $ApiPort 没起来" -ForegroundColor Red
    }
    if (-not (Wait-File $node.token 10000)) {
        Write-Host "  [$Alias] 令牌文件没生成：$($node.token)" -ForegroundColor Red
    }
    try {
        if ($p.HasExited) {
            Write-Host "  [$Alias] 守护进程退出了（退出码 $($p.ExitCode)）" -ForegroundColor Red
            foreach ($l in (Get-LogTail $logName 8)) {
                Write-Host "    | $l" -ForegroundColor DarkGray
            }
        }
    } catch { }
    return $node
}

# ── 回显服务（用例 4 的隧道目标） ─────────────────────────────────────────
function Start-EchoService([string]$CaseName) {
    $echoFile = Join-Path $logDir 'echo.py'
    $script:echoFile = $echoFile
    @'
import socket, threading
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", 19999)); s.listen(8)
def handle(c):
    try:
        while True:
            d = c.recv(4096)
            if not d: break
            c.sendall(b"echo:" + d)
    finally:
        c.close()
while True:
    c, _ = s.accept()
    threading.Thread(target=handle, args=(c,), daemon=True).start()
'@ | Set-Content -Path $echoFile -Encoding UTF8
    $proc = Start-Process -FilePath 'python' -ArgumentList $echoFile -PassThru `
        -RedirectStandardOutput (Join-Path $logDir 'echo.out.log') `
        -RedirectStandardError  (Join-Path $logDir 'echo.err.log') -WindowStyle Hidden
    Add-Child $proc
    Start-Sleep -Milliseconds 800
    return $proc
}

# 发一段数据，看回显（用例 4 验证 TCP 隧道通不通）。
function Test-Tunnel($listenPort, $label) {
    $payload = "smoke-$label"
    $bytes = [System.Text.Encoding]::ASCII.GetBytes($payload)
    $expect = 'echo:' + $payload
    $got = ''
    try {
        $client = New-Object System.Net.Sockets.TcpClient
        $client.ReceiveTimeout = 8000
        $client.SendTimeout = 8000
        $client.Connect('127.0.0.1', $listenPort)
        $stream = $client.GetStream()
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush()
        $buf = New-Object byte[] 256
        $n = $stream.Read($buf, 0, $buf.Length)
        $got = [System.Text.Encoding]::ASCII.GetString($buf, 0, $n)
        $client.Close()
    } catch {
        $got = "读取失败：$($_.Exception.Message)"
    }
    if ($got -eq $expect) { return $true }
    Write-Host "  数据不对，收到 '$got'，期望 '$expect'" -ForegroundColor Red
    return $false
}

# ── 结果表 ───────────────────────────────────────────────────────────────
$results = New-Object System.Collections.ArrayList

function Add-Result([string]$Name, [string]$Status, [string]$Detail) {
    [void]$results.Add(@{ name = $Name; status = $Status; detail = $Detail })
}

# 每个用例都跑一遍「起服务 → 起节点 → 断言 → 收尾」。
function Invoke-Case {
    param([string]$Title, [scriptblock]$Body)
    Write-Host ''
    Write-Host "=== $Title ===" -ForegroundColor Cyan
    try {
        $out = @(& $Body)
        $r = $out[-1]
        if (-not ($r -is [hashtable]) -or -not $r.ContainsKey('status')) {
            $r = @{ status = 'fail'; detail = '用例没有返回结果' }
        }
        Add-Result $Title $r.status $r.detail
        switch ($r.status) {
            'pass' { Write-Host "  通过：$($r.detail)" -ForegroundColor Green }
            'skip' { Write-Host "  跳过：$($r.detail)" -ForegroundColor Yellow }
            default { Write-Host "  失败：$($r.detail)" -ForegroundColor Red }
        }
    } catch {
        Add-Result $Title 'fail' "用例抛异常：$($_.Exception.Message)"
        Write-Host "  失败：用例抛异常：$($_.Exception.Message)" -ForegroundColor Red
    } finally {
        Cleanup-Case
        Start-Sleep -Milliseconds 500
    }
}

# ── 开始 ─────────────────────────────────────────────────────────────────

Write-Host "meshlink 端到端自测（守护进程 meshlinkd 驱动）" -ForegroundColor White
Write-Host "  会合端口  127.0.0.1:$rdvPort"
Write-Host "  中继端口  $($relayPorts -join ', ')"
Write-Host "  API 端口  $($apiPorts -join ', ')"
Write-Host "  账号 API  127.0.0.1:$acctPort"
Write-Host "  日志目录  $logDir"

# 每次都构建：直接跑旧的二进制会测出「代码改了但没重新编译」的假象
if (-not $SkipBuild) {
    Write-Host ''
    Write-Host '编译：cargo build --workspace' -ForegroundColor Yellow
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        Push-Location $root
        try {
            & cargo build --workspace
            $buildOk = ($LASTEXITCODE -eq 0)
        } finally {
            Pop-Location
        }
    } finally {
        $ErrorActionPreference = $prev
    }
    if (-not $buildOk) {
        Write-Host '  编译没成功：继续用已有的二进制跑（结果可能过时）' -ForegroundColor Red
    }
}

foreach ($exe in @($serverExe, $daemonExe, $cliExe)) {
    if (-not (Test-Path $exe)) {
        Write-Host "缺少可执行文件：$exe" -ForegroundColor Red
        exit 2
    }
}

# 端口预检：端口被占就直接说清楚，别跑到一半才炸
$portClash = @()
foreach ($p in @($rdvPort) + $relayPorts) {
    if (-not (Test-UdpPortFree $p)) { $portClash += "UDP $p" }
}
foreach ($p in $apiPorts) {
    if (-not (Test-TcpPortFree $p)) { $portClash += "TCP $p" }
}
# 账号 API 也是 TCP（TLS）。
if (-not (Test-TcpPortFree $acctPort)) { $portClash += "TCP $acctPort" }
if ($portClash.Count -gt 0) {
    Write-Host "端口被占：$($portClash -join ', ')。换个基址再跑（例如 `$env:MESHLINK_SMOKE_BASE = 17300）" -ForegroundColor Red
    exit 2
}

New-Item -ItemType Directory -Force -Path $logDir | Out-Null
Get-ChildItem $logDir -Filter *.log -ErrorAction SilentlyContinue |
    ForEach-Object { Remove-Item $_.FullName -Force -ErrorAction SilentlyContinue }
New-Item -ItemType Directory -Force -Path $workDir | Out-Null

# ── 用例 1：两节点经中继建连 ────────────────────────────────────────────
Invoke-Case '中继建连' {
    $server = Start-SmokeServer 'case1'
    Start-Sleep -Milliseconds 800
    $a = Start-Node 'case1' 'A' $apiPorts[0]
    $b = Start-Node 'case1' 'B' $apiPorts[1]

    # 两端同时盯：各自第一次看到对端时走的哪条路
    $first = Watch-FirstPaths $a 'A' $b 'B' 60000
    if (-not $first.FirstA -or -not $first.FirstB) {
        Show-Diagnostics 'case1' @($a, $b)
        return @{ status = 'fail'; detail = "链路没建起来（A 看到的 B：'$($first.FirstA)'，B 看到的 A：'$($first.FirstB)'）" }
    }
    if ($first.FirstA -ne 'relay' -or $first.FirstB -ne 'relay') {
        Show-Diagnostics 'case1' @($a, $b)
        return @{ status = 'fail'; detail = "链路建起来时走的不是中继（A 看到 '$($first.FirstA)'，B 看到 '$($first.FirstB)'）" }
    }
    return @{ status = 'pass'; detail = "两端都先经中继建连（path=relay）" }
}

# ── 用例 2：后台升级到直连 ──────────────────────────────────────────────
Invoke-Case '中继→直连升级' {
    $server = Start-SmokeServer 'case2'
    Start-Sleep -Milliseconds 800
    $a = Start-Node 'case2' 'A' $apiPorts[0]
    $b = Start-Node 'case2' 'B' $apiPorts[1]

    $watch = Watch-PeerPath $a 'B' 90000 'direct'
    if (-not $watch.Ok) {
        Show-Diagnostics 'case2' @($a, $b)
        return @{ status = 'fail'; detail = "90 秒内没有**稳住**直连（观察到的路径序列：$($watch.Seen -join ' → ')；连续直连最长 $([int]($watch.Stable / 1000)) 秒；devices: $($watch.Json)）" }
    }
    # 反方向也要升级（各自独立打洞）
    $watchB = Watch-PeerPath $b 'A' 90000 'direct'
    if (-not $watchB.Ok) {
        Show-Diagnostics 'case2' @($a, $b)
        return @{ status = 'fail'; detail = "B 这一侧没有**稳住**直连（观察到的路径序列：$($watchB.Seen -join ' → ')；连续直连最长 $([int]($watchB.Stable / 1000)) 秒）" }
    }
    return @{ status = 'pass'; detail = "两端都从中继升级到直连，并且**稳住**（A 侧：$($watch.Seen -join ' → ')；连续直连 $([int]($watch.Stable / 1000)) 秒 / $([int]($watchB.Stable / 1000)) 秒）" }
}

# ── 用例 3：池式打洞 ────────────────────────────────────────────────────
#
# 这一条要真的走**池式**路径才有意义：
# 两端都被强制成「依赖映射（对称）」（环境变量 `MESHLINK_NAT_BEHAVIOR=dependent`，
# 守护进程侧对应 `--nat-behavior`，见 `meshlinkd` 的启动参数），
# 两端各自算出来的打洞方案才是「池式」（core 的 `link::control::make_plan`），
# 池那一侧会一口气开 128 条备用通道（0 号主通道 + 128 条 = 129 个 UDP socket）。
#
# 以前这条用例只是「峰值 socket 数 ≤ 129」——那个断言**必然成立**
# （环回上只跑普通打洞，只有 1 条通道），什么也没断言住。
#
# **局限（环回上测不出来的）**：守护进程启动时会放行本程序的**入站 UDP**
# （Windows 防火墙，见 `meshlinkd` 的防火墙处理与 `meshlink_core::firewall`）。
# 环回上的对端包不受防火墙管，所以这条用例**测不到入站放行是否生效** ——
# 真机上「对端探测包收不到、打洞永远不命中」这个故障
# 只能靠两台真 NAT 后面的机器验证（见终审报告 M4）。
Invoke-Case '池式打洞' {
    $server = Start-SmokeServer 'case3'
    Start-Sleep -Milliseconds 800
    # 两端都强制成「依赖映射（对称）」→ 打洞方案 = 池式。
    $natEnv = @{ MESHLINK_NAT_BEHAVIOR = 'dependent' }
    $a = Start-Node 'case3' 'A' $apiPorts[0] -EnvVars $natEnv
    $b = Start-Node 'case3' 'B' $apiPorts[1] -EnvVars $natEnv

    # 通道上限：0 号主通道 + 池式打洞的 128 条备用通道 = 129 个 UDP socket。
    # 守护进程开多少个 UDP socket 就是开了多少条通道（交换板一条通道一个本地端口）。
    $cap = 129

    # 盯链路的同时数两端的 socket 数：备用通道只存在于打洞期间，
    # 只在打完之后数就数不到峰值了。
    $watch = Watch-PoolPunch $a 'B' $b 'A' 120000
    if (-not $watch.Ok) {
        Show-Diagnostics 'case3' @($a, $b)
        return @{ status = 'fail'; detail = "池式打洞这条路上链路没能建立 / 稳住直连（A 侧：$($watch.SeenA -join ' → ')；B 侧：$($watch.SeenB -join ' → ')；devices: $($watch.JsonA)）" }
    }
    # 断言 1：链路建立并升级到直连 —— 两端都要（各自独立打洞），
    # 上面 Watch-PoolPunch 只有两端都看到 direct 才返回 Ok。

    # 断言 2：真的开了池式通道（峰值通道数 > 1）。
    # 普通打洞只有 0 号主通道（1 个 UDP socket），所以这个断言不是必然成立的。
    if ($watch.CountFailed) {
        return @{ status = 'fail'; detail = "数不出 UDP socket 数（netstat 不可用）" }
    }
    $peak = [Math]::Max($watch.PeakA, $watch.PeakB)
    if ($peak -le 1) {
        Show-Diagnostics 'case3' @($a, $b)
        return @{ status = 'fail'; detail = "没看到池式通道：峰值 UDP socket 数 $peak（A 侧 $($watch.PeakA)，B 侧 $($watch.PeakB)）—— 普通打洞只有 1 条，池式路径没跑起来" }
    }

    # 断言 3：峰值通道数不超上限。
    if ($peak -gt $cap) {
        Show-Diagnostics 'case3' @($a, $b)
        return @{ status = 'fail'; detail = "通道数超上限：峰值 $peak 个 UDP socket，上限 $cap" }
    }

    # 断言 4：打完之后通道被回收（通道数回落到很小值）。
    # 直连用的是命中的那条通道（那条要留着），其余备用通道要关掉 ——
    # 所以回落后应该是 1（主通道）+ 1（命中的那条）这个量级。
    #
    # （以前这里是「跳过」：core 收到对端的 Cancel 直接 break，没执行 CloseLanes →
    #   128 条备用通道一直占着 socket。core 侧已经修了
    #   （link/upgrade.rs：打洞结束会跑 Step::CloseLanes），
    #   所以这条现在是**硬断言**：备用通道没回收就是真缺陷，不能再拿「已知缺口」遮过去。）
    Start-Sleep -Seconds 5
    $afterA = Get-UdpSocketCount $a.proc.Id
    $afterB = Get-UdpSocketCount $b.proc.Id
    if ($afterA -lt 0 -or $afterB -lt 0) {
        return @{ status = 'fail'; detail = "数不出 UDP socket 数（netstat 不可用）" }
    }
    $after = [Math]::Max($afterA, $afterB)
    if ($after -gt 4) {
        Show-Diagnostics 'case3' @($a, $b)
        return @{ status = 'fail'; detail = ("打完之后备用通道没回收：峰值 {0} 个 UDP socket → 现在 {1}（A 侧 {2}，B 侧 {3}）—— core 的 upgrade.rs 应该在打洞结束时跑 Step::CloseLanes" -f $peak, $after, $afterA, $afterB) }
    }
    return @{ status = 'pass'; detail = ("池式打洞：链路建立并稳住直连（A 侧 {0}，B 侧 {1}），通道数峰值 {2} → 打完后 {3}（上限 {4}）" -f ($watch.SeenA -join ' → '), ($watch.SeenB -join ' → '), $peak, $after, $cap) }
}

# ── 用例 4：端口转发 ────────────────────────────────────────────────────
Invoke-Case '端口转发' {
    $server = Start-SmokeServer 'case4'
    Start-Sleep -Milliseconds 800
    $a = Start-Node 'case4' 'A' $apiPorts[0]
    $b = Start-Node 'case4' 'B' $apiPorts[1]

    # 等链路建起来（并且**稳住**直连），好拿到对端的节点 ID。
    #
    # 以前这里等的是 'relay'：升级通常一两秒就完成，之后 path 再也不会回到 relay，
    # 于是要么秒退（抓到 relay）、要么空转满 60 秒；而 $watch.Ok 从头到尾没被用过。
    # 现在等 'direct'，并用 $watch.Ok 判「链路根本没建起来」—— 空转变成有意义的结果。
    $watch = Watch-PeerPath $a 'B' 90000 'direct'
    if (-not $watch.Ok) {
        Show-Diagnostics 'case4' @($a, $b)
        return @{ status = 'fail'; detail = "链路没建起来 / 没稳住直连（观察到的路径序列：$($watch.Seen -join ' → ')；连续直连最长 $([int]($watch.Stable / 1000)) 秒；devices: $($watch.Json)）" }
    }
    $devices = Get-Devices $a
    $peer = Get-PeerDevice $devices 'B'
    if (-not $peer) {
        Show-Diagnostics 'case4' @($a, $b)
        return @{ status = 'fail'; detail = "看不到对端 B（devices --json: $($watch.Json)）" }
    }

    $listenPort = $Base + 200
    $r = Invoke-Meshlink $a.apiPort $a.token @('forward', 'add', "127.0.0.1:$listenPort", $peer.id, '127.0.0.1:19999')
    if ($r.Code -ne 0) {
        # 端口转发**已经实现**了（守护进程的 forward.rs），没有「待实现」这回事。
        # 所以这里不再有「跳过」分支：要么通，要么红。
        $why = "$($r.Err)$($r.Out)"
        Show-Diagnostics 'case4' @($a, $b)
        return @{ status = 'fail'; detail = "forward add 失败：$why" }
    }

    # 转发规则建好了 → 起本地回显服务，验证 TCP 隧道真的通
    $echo = Start-EchoService 'case4'
    $ok = Wait-Listen $listenPort 15000
    if ($ok) { $ok = Test-Tunnel $listenPort 'forward' }
    if (-not $ok) {
        Show-Diagnostics 'case4' @($a, $b)
        return @{ status = 'fail'; detail = "端口转发的 TCP 隧道不通（监听 127.0.0.1:$listenPort）" }
    }
    return @{ status = 'pass'; detail = "端口转发通了（127.0.0.1:$listenPort → $($peer.id) 的 127.0.0.1:19999）" }
}

# ── 用例 5：三节点同房间 ────────────────────────────────────────────────
Invoke-Case '三节点同房间' {
    $server = Start-SmokeServer 'case5'
    Start-Sleep -Milliseconds 800
    $a = Start-Node 'case5' 'A' $apiPorts[0]
    $b = Start-Node 'case5' 'B' $apiPorts[1]
    $c = Start-Node 'case5' 'C' $apiPorts[2]

    $nodes = @($a, $b, $c)
    $pairs = @(@('A', 'B'), @('A', 'C'), @('B', 'C'))
    # 6 个方向（3 条边 × 2 端）**每一个**都要「稳住直连」才算过。
    #
    # 以前这里是「先每条边看一个方向，再在最后把 devices 读一遍」——
    # 最后那次读只是一次瞬时快照：一条会回退到中继的链路，
    # 会在回退前被抓到一次 direct（就判 pass 了）。
    $stable = @()
    foreach ($p in $pairs) {
        foreach ($side in @(@($p[0], $p[1]), @($p[1], $p[0]))) {
            $from = $nodes | Where-Object { $_.alias -eq $side[0] } | Select-Object -First 1
            $watch = Watch-PeerPath $from $side[1] 90000 'direct'
            if (-not $watch.Ok) {
                Show-Diagnostics 'case5' $nodes
                return @{ status = 'fail'; detail = "$($side[0]) → $($side[1]) 没有**稳住**直连（观察到的路径序列：$($watch.Seen -join ' → ')；连续直连最长 $([int]($watch.Stable / 1000)) 秒；devices: $($watch.Json)）" }
            }
            $stable += "$($side[0])→$($side[1]) $([int]($watch.Stable / 1000)) 秒"
        }
    }
    return @{ status = 'pass'; detail = "三节点两两建连，6 个方向都**稳住**直连（$($stable -join '；')）" }
}

# ── 汇总 ─────────────────────────────────────────────────────────────────
Write-Host ''
$pass = 0
$fail = 0
$skip = 0
foreach ($r in $results) {
    switch ($r.status) {
        'pass' { $mark = '通过'; $color = 'Green'; $pass++ }
        'skip' { $mark = '跳过'; $color = 'Yellow'; $skip++ }
        default { $mark = '失败'; $color = 'Red'; $fail++ }
    }
    Write-Host ("{0,-18} {1}  {2}" -f $r.name, $mark, $r.detail) -ForegroundColor $color
}
Write-Host ''
if ($fail -eq 0 -and $skip -eq 0) {
    Write-Host "通过 $pass 个，跳过 $skip 个，失败 $fail 个。日志在 target\smoke-logs" -ForegroundColor Green
} else {
    Write-Host "通过 $pass 个，跳过 $skip 个，失败 $fail 个。日志在 target\smoke-logs" -ForegroundColor Red
}
# 限制声明（与脚本头部那段一模一样）：别把回环上的「直连」当成 NAT 能力的证据。
Write-Host ''
Write-Host '提醒：这套冒烟**全在 127.0.0.1 上跑**。' -ForegroundColor Yellow
Write-Host '      「直连」在回环上是**必然**成功的，它只证明链路层状态机与地址改写是通的，' -ForegroundColor Yellow
Write-Host '      **不构成任何 NAT 能力的证据**（对称 NAT / 端口映射稳定性 / NAT 画像分类 /' -ForegroundColor Yellow
Write-Host '      池式打洞的真实路径 / 入站 UDP 放行，这些路径一次都跑不到）。' -ForegroundColor Yellow
Write-Host '      NAT 相关必须按 docs/deploy.md 的『真机验收清单』在**两台真机**上验。' -ForegroundColor Yellow

if ($fail -gt 0) {
    Write-Host ''
    Write-Host "有 $fail 个用例失败。" -ForegroundColor Red
    exit 1
}
if ($skip -gt 0) {
    # CI 里出现 skip 必须红：跳过不是「通过」。
    Write-Host ''
    Write-Host "有 $skip 个用例被跳过 —— 跳过不算通过，CI 里必须红。" -ForegroundColor Red
    exit 1
}
exit 0
