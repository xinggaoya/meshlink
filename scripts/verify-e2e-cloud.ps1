# 真实公网实测（不需要管理员）：三个节点经**线上服务器**会合、建连、拿虚拟 IP。
#
# 用法：
#     pwsh -ExecutionPolicy Bypass -File scripts/verify-e2e-cloud.ps1
#
# 验的是「线上真链路」，不是回环：
#   - 走会合服务器的会合端口与中继端口组（用环境变量 MESHLINK_E2E_SERVER 指定）
#   - 每个节点拿到自己的虚拟 IP（服务端按节点 ID 稳定分配）
#   - 任意两个节点两两建连，并从「中继」升级到「直连」（真实 NAT 打洞）
#   - 停掉一个节点再起来，虚拟 IP 不变（服务端 vip.json 持久化）
#
# 端口转发、虚拟网卡（WinTun）那部分在 verify-admin.ps1 / verify-e2e-android.ps1 里。

$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch {}
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

# 默认是文档示例地址（203.0.113.10）；跑真实服务器前用 MESHLINK_E2E_SERVER 覆盖。
$Server  = if ($env:MESHLINK_E2E_SERVER) { $env:MESHLINK_E2E_SERVER } else { "203.0.113.10:7000" }
$Room    = if ($env:MESHLINK_E2E_ROOM)   { $env:MESHLINK_E2E_ROOM }   else { "cloud-e2e" }
$Base    = if ($env:MESHLINK_E2E_APIS)   { $env:MESHLINK_E2E_APIS }   else { 47950 }
$Nodes   = @("A", "B", "C")
$fail    = 0

function Step($m) { Write-Host "`n=== $m ===" -ForegroundColor Cyan }
function Ok($m)   { Write-Host "  [OK]   $m" }
function Warn($m) { Write-Host "  [WARN] $m" -ForegroundColor Yellow }
function Die($m)  { Write-Host "  [FAIL] $m" -ForegroundColor Red; exit 1 }

Step "0/4 构建"
cargo build -p meshlink-daemon -p meshlink-cli
if ($LASTEXITCODE -ne 0) { Die "cargo build 失败" }
Ok "二进制就绪"

$tmp = Join-Path $env:TEMP "meshlink-cloud-e2e"
Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue

Step "1/4 起三个节点（--no-tun，不建虚拟网卡）"
$procs = @{}
foreach ($n in $Nodes) {
    $dir = Join-Path $tmp $n
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $port = $Base + [array]::IndexOf($Nodes, $n)
    $p = Start-Process -FilePath "$repo\target\debug\meshlinkd.exe" -PassThru -WindowStyle Hidden -ArgumentList @(
        "run", "--no-tun", "--data-dir", $dir, "--server", $Server, "--room", $Room, "--alias", $n, "--api-port", "$port"
    )
    $procs[$n] = @{ proc = $p; port = $port; dir = $dir }
    Ok "节点 $n 已启动 (pid $($p.Id), api $port)"
}

function Devices($n) {
    $info = $procs[$n]
    (& "$repo\target\debug\meshlink.exe" --socket "127.0.0.1:$($info.port)" --token-file "$($info.dir)\api-token" devices --json 2>$null) -join "`n"
}

Start-Sleep -Seconds 12

Step "2/4 三节点两两建连"
$vips = @{}
foreach ($n in $Nodes) {
    $json = Devices $n
    if ($json -match '"vip":\s*"(100\.66\.\d+\.\d+)"') { $vips[$n] = $matches[1] }
}
if ($vips.Count -ne 3) { Die "没拿到三个虚拟 IP（拿到 $($vips.Count) 个）" }
Ok "虚拟 IP：$(($vips.GetEnumerator() | Sort-Object Name | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join '  ')"
if (($vips.Values | Select-Object -Unique).Count -ne 3) { Die "虚拟 IP 有重复：$($vips.Values -join ',')" }
Ok "三个虚拟 IP 互不相同"

$deadline = (Get-Date).AddSeconds(60)
$allDirect = $false
while ((Get-Date) -lt $deadline) {
    $ok = $true
    foreach ($n in $Nodes) {
        $json = Devices $n
        $others = ($json | ConvertFrom-Json) | Where-Object { -not $_.is_self }
        foreach ($o in $others) {
            if ($o.path -ne "direct") { $ok = $false }
        }
    }
    if ($ok) { $allDirect = $true; break }
    Start-Sleep -Seconds 3
}
if ($allDirect) {
    Ok "三节点两两直连（6 个方向全是 direct）"
} else {
    Warn "60 秒内没能全部升级到直连，看下面的设备表"
    foreach ($n in $Nodes) { Write-Host "  节点 $n : $(Devices $n)" }
    $fail++
}

Step "3/4 重启一个节点，虚拟 IP 不变"
$before = $vips["B"]
Stop-Process -Id $procs["B"].proc.Id -Force
Start-Sleep -Seconds 3
$port = $procs["B"].port
$p = Start-Process -FilePath "$repo\target\debug\meshlinkd.exe" -PassThru -WindowStyle Hidden -ArgumentList @(
    "run", "--no-tun", "--data-dir", $procs["B"].dir, "--server", $Server, "--room", $Room, "--alias", "B", "--api-port", "$port"
)
$procs["B"].proc = $p
Start-Sleep -Seconds 12
$after = $null
$json = Devices "B"
if ($json -match '"vip":\s*"(100\.66\.\d+\.\d+)"') { $after = $matches[1] }
if ($after -eq $before) { Ok "重启后虚拟 IP 不变：$after" } else { Warn "重启后虚拟 IP 变了：$before → $after"; $fail++ }

Step "4/4 收尾"
foreach ($n in $Nodes) {
    $p = $procs[$n].proc
    if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
}
Ok "进程已停"
Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue

if ($fail -eq 0) { Write-Host "`n真实公网实测通过。" -ForegroundColor Green } else { Write-Host "`n$fail 项没通过。" -ForegroundColor Yellow }
exit $fail
