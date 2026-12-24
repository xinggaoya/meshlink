<#
.SYNOPSIS
    管理员权限自检：验证 meshlink 的特权链路（虚拟网卡、系统路由、主机路由、防火墙、令牌 ACL）

.DESCRIPTION
    用法：**以管理员身份**打开 PowerShell，然后
        pwsh -ExecutionPolicy Bypass -File scripts/verify-admin.ps1

    它做五件事：
      1. 检查当前是不是管理员（不是就直接退出并说明）
      2. 构建 release 版二进制、取 wintun.dll
      3. **先记一份网卡快照** → 起一个本地会合/中继服务器 + 两个 meshlinkd
         （一个建虚拟网卡，一个不建）
      4. 检查：本次**新建**的虚拟网卡在不在、虚拟 IP 对不对、虚拟网段路由加没加、
         主机路由加没加、防火墙规则在不在、自己的虚拟 IP 能不能 ping 通、
         令牌文件的 ACL 是不是只有 SYSTEM / Administrators / 当前用户能读
      5. 收摊：先让守护进程「离开网络」（它自己删路由、关网卡），再停进程

    ## 断言怎么写的（别再写恒假的）

    **主机路由不能拿 `route print -4 | Select-String "127.0.0.1:7000"` 判**：
    `route print` 的表头是「网络目标 / 掩码 / 网关 / 接口 / 度量」，
    里面**根本不会出现 `IP:端口` 这种形式** → 那条断言恒为假 → 脚本永远非零退出。
    现在一律用 `Get-NetRoute -DestinationPrefix <前缀>` 查（结构化、可判定）：
      * 虚拟网段：`Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '100.66.0.0/16'`
      * 主机路由：实测加一条 /32 → `Get-NetRoute -DestinationPrefix '198.18.0.1/32'` 查得到 → 删掉
    每一项检查都是「查得到 / 查不到」的确定判据，都有可能通过。

    ## 主机路由这一项为什么是「实测加一条」而不是「查 127.0.0.1/32」

    Windows **本来就有一条** 127.0.0.1/32（挂在 Loopback Pseudo-Interface 上）：
    拿它当断言等于什么都没验（恒真，验的是 Windows 自带的路由）；
    而「一条指向物理网关的 127.0.0.1/32」是恒假的（那条 /32 已存在，
    守护进程的 `route add` 必然失败：对象已存在）。本机自测的会合/中继全在回环上，
    两种写法都不成立 → 改成验**能力**：以管理员身份能不能加 /32 主机路由。

    ## 哪些项需要管理员

    全部检查都要管理员（脚本第一步就卡这个）：
      * 建 WinTun 虚拟网卡、改系统路由、放行 ICMP 防火墙规则 → 都要提权；
      * 主机路由 / 网段路由的查询（`Get-NetRoute`）本身不需要，但**守护进程要能加上**它们；
      * 令牌 ACL 的 `icacls` 查询不需要提权（改才需要）。

    注意：两个节点在同一台机器上会各建一块 100.66.0.0/16 的网卡，路由会打架，
    所以「跨节点互 ping」必须用第二台机器验（见 docs/deploy.md 的真机验收清单）。

    注意（本机自测的一个坑）：这里的会合/中继服务器跑在 **127.0.0.1** 上，
    而守护进程会把会合地址用 `/32` 主机路由钉在**物理网关**上（防代理 TUN 截包）。
    Windows 本来就有 127.0.0.1/32 → 守护进程那条 `route add` 必然失败
    （「对象已存在」），它会在日志里打一条 warn。**这是本机自测的预期现象**，
    不影响链路（真机部署时会合服务器在别的机器上，那里没有这条 /32）。
#>

$ErrorActionPreference = 'Stop'
# 输出统一用 UTF-8（中文 Windows 的控制台默认 GBK，日志会乱码）
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch {}
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

function Step($msg) { Write-Host "`n=== $msg ===" -ForegroundColor Cyan }
function Ok($msg)   { Write-Host "  [OK]   $msg" }
function Warn($msg) { Write-Host "  [WARN] $msg" -ForegroundColor Yellow }
function Die($msg)  { Write-Host "  [FAIL] $msg" -ForegroundColor Red; exit 1 }

# 跑原生程序（cargo / route / icacls / 我们的 CLI）。
#
# **为什么要这么写**：PowerShell 7.3+ 的 $PSNativeCommandUseErrorActionPreference 默认打开，
# 原生程序返回非零会被 $ErrorActionPreference='Stop' 变成**终止性错误** —— 脚本当场退出，
# 后面的检查一条也跑不到。所以调用原生程序时先把 ErrorActionPreference 降下来，退出码自己判。
function Invoke-Native {
    param([string]$Exe, [string[]]$Arguments)
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $out = & $Exe @Arguments 2>&1
        return @{ Code = $LASTEXITCODE; Out = (($out | ForEach-Object { [string]$_ }) -join "`n") }
    } catch {
        return @{ Code = -1; Out = $_.Exception.Message }
    } finally {
        $ErrorActionPreference = $prev
    }
}

# ---------------------------------------------------------------- 1. 提权检查
Step "1/5 检查管理员权限"
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
             ).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Die "当前不是管理员。请以管理员身份打开 PowerShell 再跑一次（右键 PowerShell → 以管理员身份运行）。"
}
Ok "管理员权限正常"

# ---------------------------------------------------------------- 2. 构建
Step "2/5 构建 release 二进制并取 wintun.dll"
$build = Invoke-Native 'cargo' @('build', '--release', '-p', 'meshlink-daemon', '-p', 'meshlink-cli',
                                 '-p', 'meshlink-server', '--features', 'meshlink-core/tun')
if ($build.Code -ne 0) {
    Write-Host $build.Out -ForegroundColor Red
    Die "cargo build 失败"
}
Ok "二进制已构建"

if (-not (Test-Path "target\release\wintun.dll")) {
    Write-Host "  取 wintun.dll ..."
    $fetch = Invoke-Native 'pwsh' @('-ExecutionPolicy', 'Bypass', '-File', 'scripts/fetch-wintun.ps1')
    if ($fetch.Code -ne 0) { Write-Host $fetch.Out -ForegroundColor Red }
}
if (-not (Test-Path "target\release\wintun.dll")) { Die "wintun.dll 不在 target\release，WinTun 网卡建不起来" }
Ok "wintun.dll 就位"

$daemon = "$repo\target\release\meshlinkd.exe"
$cli    = "$repo\target\release\meshlink.exe"
$server = "$repo\target\release\meshlink-server.exe"

# ---------------------------------------------------------------- 3. 起进程
Step "3/5 起本地服务器与两个守护进程"

# 跑之前先记一份网卡快照：跑完做差集，就知道「哪些网卡是**这次**建的」。
# （不记快照的话，只能看到「系统里有 Wintun 网卡」——
#   上一次跑剩下来的残留网卡会被算成这次的，差集就失真了。）
$adaptersBefore = @(Get-NetAdapter -ErrorAction SilentlyContinue | ForEach-Object {
    "$($_.ifIndex)|$($_.Name)|$($_.InterfaceDescription)"
})
Ok "已记录跑之前的网卡快照（$($adaptersBefore.Count) 块）"

$tmp = Join-Path $env:TEMP "meshlink-verify"
Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path "$tmp\server", "$tmp\a", "$tmp\b" | Out-Null

$relayPorts = @(7001) + (7011..7017)
$relayArgs = ($relayPorts | ForEach-Object { "127.0.0.1:$_" }) -join ","
$serverProc = Start-Process -FilePath $server -PassThru -WindowStyle Hidden -ArgumentList @(
    "--listen", "127.0.0.1:7000,127.0.0.1:7002",
    "--relay",  $relayArgs,
    "--public-ip", "127.0.0.1",
    "--data-dir", "$tmp\server"
)
Ok "服务器已启动 (pid $($serverProc.Id))"

$daemonA = Start-Process -FilePath $daemon -PassThru -WindowStyle Hidden -ArgumentList @(
    "run", "--data-dir", "$tmp\a", "--server", "127.0.0.1:7000", "--room", "verify", "--alias", "台机A",
    "--api-port", "47832"
)
$daemonB = Start-Process -FilePath $daemon -PassThru -WindowStyle Hidden -ArgumentList @(
    "run", "--no-tun", "--data-dir", "$tmp\b", "--server", "127.0.0.1:7000", "--room", "verify", "--alias", "台机B",
    "--api-port", "47833"
)
Ok "守护进程已启动 (A pid $($daemonA.Id) / B pid $($daemonB.Id))"
Start-Sleep -Seconds 8

# ---------------------------------------------------------------- 4. 检查
Step "4/5 检查结果"
$fail = 0

# ---- 4.1 虚拟网卡：必须是「本次新建」的 -------------------------------
$adaptersAfter = @(Get-NetAdapter -ErrorAction SilentlyContinue)
$newAdapters = @()
foreach ($ad in $adaptersAfter) {
    $key = "$($ad.ifIndex)|$($ad.Name)|$($ad.InterfaceDescription)"
    if ($adaptersBefore -notcontains $key) { $newAdapters += $ad }
}
$allVirtual = @($adaptersAfter | Where-Object {
    $_.InterfaceDescription -like "*Wintun*" -or $_.Name -like "*meshlink*"
})
$newVirtual = @($newAdapters | Where-Object {
    $_.InterfaceDescription -like "*Wintun*" -or $_.Name -like "*meshlink*"
})
Ok "网卡：系统里一共 $($allVirtual.Count) 块 Wintun/meshlink 网卡，本次新建 $($newVirtual.Count) 块"
if ($newVirtual.Count -gt 0) {
    foreach ($ad in $newVirtual) {
        $ip = (Get-NetIPAddress -InterfaceIndex $ad.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue |
               Where-Object { $_.IPAddress -like "100.66.*" }).IPAddress
        if ($ip) { Ok "本次新建的虚拟网卡 $($ad.Name)：$ip" }
        else { Warn "本次新建的虚拟网卡 $($ad.Name) 上没有 100.66.x.x 地址"; $fail++ }
    }
} else {
    Warn "本次没有新建出 Wintun 虚拟网卡（守护进程可能建网卡失败，看它的日志）"
    $fail++
}

# ---- 4.2 虚拟网段路由（100.66.0.0/16）-------------------------------
# 用 Get-NetRoute 查，**不**用 `route print | Select-String`：
# route print 的表格是「网络目标 / 掩码 / 网关 / 接口 / 度量」，
# 拿它做子串匹配很容易误匹配（100.66 也会命中别的行）。
$cidrRoutes = @(Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '100.66.0.0/16' -ErrorAction SilentlyContinue)
if ($cidrRoutes.Count -gt 0) {
    $r = $cidrRoutes[0]
    Ok "虚拟网段路由已加：100.66.0.0/16 → 接口 $($r.InterfaceAlias)（索引 $($r.InterfaceIndex)）"
} else {
    Warn "没找到 100.66.0.0/16 的路由（虚拟 IP 之间可能不通）"
    $fail++
}

# ---- 4.3 主机路由（/32）能力 ---------------------------------------
# 守护进程把会合服务器、中继、对端公网地址用 /32 主机路由钉在物理网关上（防代理 TUN 截包）。
#
# **为什么这里不查「系统里有没有 127.0.0.1/32」**：
# Windows **本来就有一条** 127.0.0.1/32（挂在 Loopback Pseudo-Interface 上），
# 拿它当断言等于什么都没验（恒真，验的是 Windows 自带的路由）；
# 而「一条指向物理网关的 127.0.0.1/32」又是恒假的 ——
# 那条 /32 已经存在，守护进程那条 `route add` 必然失败（对象已存在）。
# 本机自测的会合/中继全在回环上，两种写法都不成立。
#
# 所以验的是**能力**（守护进程真正依赖的那个）：以管理员身份能不能加一条 /32 主机路由。
# 加 → Get-NetRoute 查得到 → 删掉。用的就是守护进程那条命令
# （route add <ip> mask 255.255.255.255 <gw> metric 1）。
$testRouteIp = '198.18.0.1'   # RFC 2544 基准测试网段，不会撞上真实路由
$gw = $null
foreach ($r in @(Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue)) {
    if ($r.NextHop -and $r.NextHop -ne '0.0.0.0' -and
        $r.InterfaceAlias -notmatch '(?i)tun|tap|wintun|utun|meshlink') { $gw = $r; break }
}
if (-not $gw) {
    Warn "查不到物理默认网关（0.0.0.0/0），主机路由这一项没法验（没接网关的机器 / 默认路由全被代理 TUN 抢了？）"
    $fail++
} else {
    $routeAdd = Invoke-Native 'route.exe' @('add', $testRouteIp, 'mask', '255.255.255.255', $gw.NextHop, 'metric', '1')
    $added = @(Get-NetRoute -AddressFamily IPv4 -DestinationPrefix "$testRouteIp/32" -ErrorAction SilentlyContinue)
    if ($added.Count -gt 0) {
        Ok "能加 /32 主机路由（实测 $testRouteIp/32 → $($added[0].NextHop)，接口 $($added[0].InterfaceAlias)）—— 守护进程防代理 TUN 靠的就是这个能力"
    } else {
        Warn "加 /32 主机路由失败（以管理员身份也加不上）：$testRouteIp/32 → $($gw.NextHop)（route.exe：$($routeAdd.Out)）"
        $fail++
    }
    Invoke-Native 'route.exe' @('delete', $testRouteIp) | Out-Null
}

# 顺带把守护进程自己加主机路由的记录报出来（它把成功加的记在 <data-dir>\host-routes.json）。
$routesFile = Join-Path $tmp 'a\host-routes.json'
if (Test-Path $routesFile) {
    $recorded = (Get-Content $routesFile -Raw -ErrorAction SilentlyContinue)
    Write-Host "  守护进程记下的主机路由：$recorded" -ForegroundColor DarkGray
}

# ---- 4.4 防火墙规则 --------------------------------------------------
$fw = Get-NetFirewallRule -DisplayName "meshlink-icmp" -ErrorAction SilentlyContinue
if ($fw) { Ok "ICMP 放行规则已加" } else { Warn "没找到 meshlink-icmp 防火墙规则"; $fail++ }

# ---- 4.5 设备表里有虚拟 IP ------------------------------------------
$dev = Invoke-Native $cli @('--socket', '127.0.0.1:47832', '--token-file', "$tmp\a\api-token", 'devices', '--json')
Write-Host "  设备表：$($dev.Out)"
if ($dev.Out -match "100\.66\.") { Ok "守护进程拿到了虚拟 IP" } else { Warn "设备表里没有虚拟 IP"; $fail++ }

# ---- 4.6 ping 自己的虚拟 IP -----------------------------------------
$ownVip = (Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue |
           Where-Object { $_.IPAddress -like "100.66.*" } | Select-Object -First 1).IPAddress
if ($ownVip) {
    $ping = Test-Connection -TargetName $ownVip -Count 2 -Quiet -ErrorAction SilentlyContinue
    if ($ping) { Ok "ping $ownVip 通（虚拟网卡 + 防火墙放行都正常）" }
    else { Warn "ping $ownVip 不通——先查防火墙规则与网段路由"; $fail++ }
} else {
    Warn "本机没有 100.66.x.x 的地址（虚拟网卡没建起来？）"
    $fail++
}

# ---- 4.7 令牌文件的 ACL ----------------------------------------------
# 令牌是本地 API 的钥匙：除了 SYSTEM / Administrators / 当前用户，别人不该能读。
#
# 用 `icacls` 看 ACL：在令牌所在目录里跑相对路径（`api-token`），
# 这样输出第一行的前缀是固定的一个词，不用去猜路径被回显成什么样子。
$tokenFile = Join-Path $tmp 'a\api-token'
if (-not (Test-Path $tokenFile)) {
    Warn "令牌文件不在：$tokenFile（守护进程没写出来？）"
    $fail++
} else {
    $whoAmI = (Invoke-Native 'whoami.exe' @()).Out.Trim()
    # 允许读的主体：SYSTEM、Administrators、当前用户（whoami / 域\用户名 / 用户名）。
    # SID 形式也认（中文 Windows 上 icacls 有时打的是名字，有时打 SID）。
    $allowed = @(
        'NT AUTHORITY\SYSTEM', 'SYSTEM', 'S-1-5-18',
        'BUILTIN\Administrators', 'Administrators', 'S-1-5-32-544',
        $whoAmI,
        "$env:USERDOMAIN\$env:USERNAME",
        $env:USERNAME
    ) | Where-Object { $_ } | ForEach-Object { $_.ToLowerInvariant() }

    $aclText = ''
    Push-Location (Split-Path -Parent $tokenFile)
    try {
        $aclText = (Invoke-Native 'icacls.exe' @('api-token')).Out
    } finally {
        Pop-Location
    }
    Write-Host "  icacls："
    foreach ($l in ($aclText -split "`r?`n" | Where-Object { $_.Trim() -ne '' })) {
        Write-Host "    | $($l.Trim())" -ForegroundColor DarkGray
    }

    $unexpected = @()
    foreach ($line in ($aclText -split "`r?`n" | Where-Object { $_.Trim() -ne '' })) {
        $text = $line.Trim()
        # 第一行前面带路径（在令牌目录里用相对路径跑的，所以前缀就是 'api-token'），去掉它。
        if ($text -match '^api-token\s+(?<rest>.+)$') { $text = $Matches['rest'].Trim() }
        # 形状：<主体>:(<权限>)；拒绝项是 <主体>:(DENY)(<权限>)；继承项是 <主体>:(OI)(CI)(IO)(...)
        if ($text -notmatch '^(?<who>[^:]+):(?<rest>\(.*\)\s*)$') { continue }
        $who = $Matches['who'].Trim()
        $rest = $Matches['rest'].Trim()
        if ($who -eq '') { continue }
        # 拒绝项与「只对子对象生效」的继承项（IO）都不构成「别人能读这个令牌」，跳过。
        if ($rest -match '^\(DENY\)') { continue }
        if ($rest -match '\(IO\)') { continue }
        if ($allowed -contains $who.ToLowerInvariant()) { continue }
        $unexpected += "$who $rest"
    }
    if ($unexpected.Count -eq 0) {
        Ok "令牌文件 ACL 正常：只有 SYSTEM / Administrators / 当前用户能读"
    } else {
        Warn "令牌文件 ACL 里出现了别的主体：$($unexpected -join '、')"
        Write-Host "         （继承自父目录的 ACE 也会列在上面：令牌写在 %TEMP% 下，父目录的 ACL 会带进来）" -ForegroundColor DarkGray
        $fail++
    }
}

# ---------------------------------------------------------------- 清理
Step "5/5 清理"
# 先让守护进程「离开网络」：它会走正常收摊流程（删主机路由、删网段路由、关虚拟网卡）。
# 直接强杀（TerminateProcess）的话这些都留在系统里 —— 虚拟网卡会变成孤儿。
if ($daemonA -and -not $daemonA.HasExited) {
    Invoke-Native $cli @('--socket', '127.0.0.1:47832', '--token-file', "$tmp\a\api-token", 'leave') | Out-Null
    Start-Sleep -Seconds 2
}
foreach ($p in @($daemonA, $daemonB, $serverProc)) {
    if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
}
Ok "进程已停止"
Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue

Write-Host ""
if ($fail -eq 0) {
    Write-Host "全部检查通过。" -ForegroundColor Green
    Write-Host "跨节点互 ping 需要第二台机器：见 docs/deploy.md 的『真机验收清单』。"
    exit 0
} else {
    Write-Host "$fail 项没通过，上面每条 WARN 后面是排查线索。" -ForegroundColor Yellow
    exit $fail
}
