# 跨设备实测：安卓端（VpnService）↔ 本机（WinTun 虚拟网卡），经公网服务器会合。
#
# 用法：**以管理员身份**运行
#     pwsh -ExecutionPolicy Bypass -File scripts/verify-e2e-android.ps1
#
# 做的事：
#   1. 起安卓模拟器（AVD Medium_Phone），装 APK
#   2. 用 run-as 把配置写进 App 的私有目录（服务器 / 房间口令 / 别名）
#   3. 启动 App，自动点掉系统 VPN 授权框，等它拿到虚拟 IP
#   4. 本机起一个 meshlinkd（带虚拟网卡），进同一个房间
#   5. 双向 ping 对方的虚拟 IP；打印设备表与链路状态
#   6. 收尾：停守护进程、关模拟器
#
# 前提：模拟器能访问公网（本机在 Wi-Fi 下）；安卓 App 是 debug 包（run-as 需要）。
#       debug 包不是默认产物了，先跑：
#           pwsh scripts/build-android.ps1 -Profile debug -Target all

$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch {}
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

# SDK 探测：环境变量没设时自动扫常见安装位置（规则见 scripts/android-env.ps1）
. (Join-Path $PSScriptRoot 'android-env.ps1')

# 默认是文档示例地址（203.0.113.10）；跑真实服务器前用 MESHLINK_E2E_SERVER 覆盖。
$Server   = if ($env:MESHLINK_E2E_SERVER) { $env:MESHLINK_E2E_SERVER } else { "203.0.113.10:7000" }
$Room     = if ($env:MESHLINK_E2E_ROOM)   { $env:MESHLINK_E2E_ROOM }   else { "e2e" }
$Avd      = if ($env:MESHLINK_E2E_AVD)    { $env:MESHLINK_E2E_AVD }    else { "Medium_Phone" }
$ApkPath  = "$repo\apps\android\src-tauri\gen\android\app\build\outputs\apk\universal\debug\app-universal-debug.apk"
$Pkg      = "cn.meshlink.android"
$Sdk      = Resolve-AndroidSdk
if (-not $Sdk) {
    Write-Host "  [FAIL] 找不到 Android SDK。已探测：$((Get-AndroidSdkCandidate) -join '、')" -ForegroundColor Red
    exit 1
}
$adb      = "$Sdk\platform-tools\adb.exe"
$emu      = "$Sdk\emulator\emulator.exe"
$ApiPort  = 47990

function Step($m) { Write-Host "`n=== $m ===" -ForegroundColor Cyan }
function Ok($m)   { Write-Host "  [OK]   $m" }
function Warn($m) { Write-Host "  [WARN] $m" -ForegroundColor Yellow }
function Die($m)  { Write-Host "  [FAIL] $m" -ForegroundColor Red; exit 1 }
function Adb { & $adb @args }

# ------------------------------------------------------------ 0. 前置
Step "0/6 前置检查"
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
             ).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) { Die "本机这一侧要建虚拟网卡，必须以管理员身份运行。" }
Ok "管理员权限正常"

if (-not (Test-Path $ApkPath)) { Die "找不到 APK：$ApkPath（先跑 pwsh scripts/build-android.ps1 -Profile debug -Target all）" }
Ok "APK 就位"

# ------------------------------------------------------------ 1. 模拟器
Step "1/6 启动安卓模拟器"
$devices = (Adb devices) -join "`n"
if ($devices -notmatch "emulator-\d+") {
    Write-Host "  启动 AVD $Avd ..."
    Start-Process -FilePath $emu -ArgumentList @("-avd", $Avd, "-no-snapshot", "-gpu", "swiftshader_indirect") -WindowStyle Minimized | Out-Null
    Adb wait-for-device | Out-Null
}
$boot = $null
for ($i = 0; $i -lt 60; $i++) {
    $boot = (Adb shell getprop sys.boot_completed).Trim()
    if ($boot -eq "1") { break }
    Start-Sleep -Seconds 5
}
if ($boot -ne "1") { Die "模拟器 5 分钟内没启动完" }
Ok "模拟器已就绪：$((Adb shell getprop ro.build.version.sdk).Trim())"

# ------------------------------------------------------------ 2. 装 APK + 写配置
Step "2/6 安装 APK 并写入配置"
$installed = (Adb shell pm list packages $Pkg) -join ""
if ($installed -notmatch $Pkg) {
    Adb install -r $ApkPath | Out-Null
}
Ok "APK 已安装"

$cfgJson = "{`"server`":`"$Server`",`"room`":`"$Room`",`"alias`":`"安卓`"}"
$tmpCfg = "$env:TEMP\meshlink-android-config.json"
Set-Content -Path $tmpCfg -Value $cfgJson -Encoding utf8 -NoNewline
Adb push $tmpCfg /data/local/tmp/ml-config.json | Out-Null
Adb shell "run-as $Pkg sh -c 'mkdir -p files/meshlink && cp /data/local/tmp/ml-config.json files/meshlink/config.json'" | Out-Null
$check = (Adb shell "run-as $Pkg cat files/meshlink/config.json").Trim()
if ($check -notmatch $Room) { Die "配置没写进去（读到：$check）" }
Ok "配置已写入：$check"

# ------------------------------------------------------------ 3. 启动 App + 点授权
Step "3/6 启动 App 并确认 VPN 授权"
Adb logcat -c | Out-Null
Adb shell am force-stop $Pkg | Out-Null
Adb shell am start -n "$Pkg/.MainActivity" | Out-Null
Start-Sleep -Seconds 4

# 系统 VPN 授权框：找到 "android:id/button1"（确定/OK）并点掉
$tapped = $false
for ($i = 0; $i -lt 20; $i++) {
    Adb shell uiautomator dump /sdcard/ui.xml 2>$null | Out-Null
    $xml = (Adb shell cat /sdcard/ui.xml 2>$null) -join ""
    if ($xml -match 'resource-id="android:id/button1"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"') {
        $x = [int](($matches[1] + $matches[3]) / 2)
        $y = [int](($matches[2] + $matches[4]) / 2)
        Adb shell input tap $x $y | Out-Null
        $tapped = $true
        break
    }
    Start-Sleep -Seconds 2
}
if ($tapped) { Ok "已点掉系统 VPN 授权框" } else { Warn "没找到授权框（可能已经授权过）" }

$phoneVip = $null
for ($i = 0; $i -lt 30; $i++) {
    $logs = (Adb logcat -d -s RustStdoutStderr 2>$null) -join "`n"
    if ($logs -match "虚拟\s*IP\s*[=:：]?\s*(100\.66\.\d+\.\d+)") { $phoneVip = $matches[1]; break }
    if ($logs -match "(100\.66\.\d+\.\d+)") { $phoneVip = $matches[1]; break }
    Start-Sleep -Seconds 2
}
if (-not $phoneVip) {
    Write-Host (Adb logcat -d -s RustStdoutStderr 2>$null | Select-Object -Last 25)
    Die "安卓端 60 秒内没拿到虚拟 IP"
}
Ok "安卓端虚拟 IP：$phoneVip"

# ------------------------------------------------------------ 4. 本机守护进程
Step "4/6 启动本机守护进程（带虚拟网卡）"
$tmp = Join-Path $env:TEMP "meshlink-e2e-pc"
Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $tmp | Out-Null

cargo build --release -p meshlink-daemon -p meshlink-cli --features meshlink-core/tun
if ($LASTEXITCODE -ne 0) { Die "cargo build 失败" }
if (-not (Test-Path "target\release\wintun.dll")) { pwsh -ExecutionPolicy Bypass -File scripts/fetch-wintun.ps1 }

$daemon = Start-Process -FilePath "$repo\target\release\meshlinkd.exe" -PassThru -WindowStyle Hidden -ArgumentList @(
    "run", "--data-dir", $tmp, "--server", $Server, "--room", $Room, "--alias", "台机", "--api-port", "$ApiPort"
)
Ok "守护进程已启动 (pid $($daemon.Id))"

$pcVip = $null
for ($i = 0; $i -lt 30; $i++) {
    Start-Sleep -Seconds 2
    $dev = (& "$repo\target\release\meshlink.exe" --socket "127.0.0.1:$ApiPort" --token-file "$tmp\api-token" devices --json 2>$null) -join "`n"
    if ($dev -match '"vip":\s*"(100\.66\.\d+\.\d+)"') { $pcVip = $matches[1]; break }
}
if (-not $pcVip) { Die "本机 60 秒内没拿到虚拟 IP" }
Ok "本机虚拟 IP：$pcVip"

# ------------------------------------------------------------ 5. 互 ping
Step "5/6 互 ping"
$pingPhone = Test-Connection -TargetName $phoneVip -Count 3 -Quiet -ErrorAction SilentlyContinue
if ($pingPhone) { Ok "本机 → 安卓 $phoneVip 通" } else { Warn "本机 → 安卓 $phoneVip 不通" }

$pingPc = (Adb shell "ping -c 3 -W 2 $pcVip") -join "`n"
if ($pingPc -match "3 received|2 received") { Ok "安卓 → 本机 $pcVip 通" } else { Warn "安卓 → 本机 $pcVip 不通" }

Write-Host "`n  设备表："
& "$repo\target\release\meshlink.exe" --socket "127.0.0.1:$ApiPort" --token-file "$tmp\api-token" devices --json

# ------------------------------------------------------------ 6. 收尾
Step "6/6 收尾"
if ($daemon -and -not $daemon.HasExited) { Stop-Process -Id $daemon.Id -Force -ErrorAction SilentlyContinue }
Ok "守护进程已停"
Adb emu kill 2>$null | Out-Null
Ok "模拟器已关"

if ($pingPhone -and $pingPc -match "3 received|2 received") {
    Write-Host "`n跨设备实测通过：虚拟 IP 双向可达。" -ForegroundColor Green
} else {
    Write-Host "`n部分没通，看上面的 WARN。" -ForegroundColor Yellow
}
