<#
.SYNOPSIS
    安卓构建环境探测的回归测试。

.DESCRIPTION
    验证 scripts/android-env.ps1 在「环境变量全空」时也能找到 SDK / NDK / JDK，
    并且只认有标志物的目录。

    用法：
        powershell -ExecutionPolicy Bypass -File scripts/test-android-env.ps1
        pwsh -ExecutionPolicy Bypass -File scripts/test-android-env.ps1

    退出码 0 = 全过，1 = 有用例失败。
#>

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

. (Join-Path $PSScriptRoot 'android-env.ps1')

$script:Fail = 0

function Assert-True([bool]$Condition, [string]$Message) {
    if ($Condition) {
        Write-Host "  [OK]   $Message" -ForegroundColor Green
    }
    else {
        Write-Host "  [FAIL] $Message" -ForegroundColor Red
        $script:Fail++
    }
}

function Assert-NotNull($Value, [string]$Message) {
    Assert-True ($null -ne $Value -and "$Value".Length -gt 0) "$Message（得到：$Value）"
}

# 环境变量先存后清，测完还原。
$saved = @{}
foreach ($n in 'ANDROID_HOME', 'ANDROID_SDK_ROOT', 'NDK_HOME', 'JAVA_HOME') {
    $saved[$n] = [Environment]::GetEnvironmentVariable($n)
    [Environment]::SetEnvironmentVariable($n, $null)
}

try {
    Write-Host '== 1/5 环境变量全空时也要找得到 ==' -ForegroundColor Cyan

    $sdk = Resolve-AndroidSdk
    Assert-NotNull $sdk 'Resolve-AndroidSdk 找到 SDK'
    if ($sdk) {
        Assert-True (Test-Path (Join-Path $sdk 'cmdline-tools')) "SDK 里有 cmdline-tools：$sdk"
    }

    $ndk = Resolve-AndroidNdk -SdkRoot $sdk
    Assert-NotNull $ndk 'Resolve-AndroidNdk 找到 NDK'
    if ($ndk) {
        Assert-True (Test-Path (Join-Path $ndk 'source.properties')) "NDK 里有 source.properties：$ndk"
    }

    $java = Resolve-JavaHome
    Assert-NotNull $java 'Resolve-JavaHome 找到 JDK'
    if ($java) {
        Assert-True (Test-Path (Join-Path $java 'bin\java.exe')) "JDK 里有 bin\java.exe：$java"
    }

    Write-Host '== 2/5 只认有标志物的目录 ==' -ForegroundColor Cyan

    $empty = Join-Path $env:TEMP ('meshlink-empty-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $empty | Out-Null
    try {
        Assert-True (-not (Test-AndroidSdkRoot $empty)) '空目录不算 SDK 根目录'
        Assert-True (-not (Test-AndroidNdkRoot $empty)) '空目录不算 NDK'
        Assert-True (-not (Test-JavaHomeRoot $empty)) '空目录不算 JDK'

        # 造一个「装在别处」的 SDK，看能不能被认出来
        $fake = Join-Path $empty 'FakeSdk'
        New-Item -ItemType Directory -Force -Path (Join-Path $fake 'platform-tools') | Out-Null
        Assert-True (Test-AndroidSdkRoot $fake) '有 platform-tools 的目录算 SDK 根目录'
    }
    finally {
        Remove-Item $empty -Recurse -Force -ErrorAction SilentlyContinue
    }

    Write-Host '== 3/5 环境变量指向的目录无效时要回退 ==' -ForegroundColor Cyan

    [Environment]::SetEnvironmentVariable('ANDROID_HOME', (Join-Path $env:TEMP 'meshlink-not-exist'))
    $sdk2 = Resolve-AndroidSdk
    Assert-NotNull $sdk2 'ANDROID_HOME 无效时回退到自动检测'
    if ($sdk2) {
        Assert-True (-not $sdk2.Contains('meshlink-not-exist')) '回退后不是那个无效目录'
    }
    [Environment]::SetEnvironmentVariable('ANDROID_HOME', $null)

    Write-Host '== 4/5 环境变量有效时优先用它 ==' -ForegroundColor Cyan

    $fakeHome = Join-Path $env:TEMP ('meshlink-fakehome-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path (Join-Path $fakeHome 'platform-tools') | Out-Null
    try {
        [Environment]::SetEnvironmentVariable('ANDROID_HOME', $fakeHome)
        $sdk3 = Resolve-AndroidSdk
        Assert-True ($sdk3 -eq $fakeHome) "ANDROID_HOME 有效时直接用它：$sdk3"
    }
    finally {
        [Environment]::SetEnvironmentVariable('ANDROID_HOME', $null)
        Remove-Item $fakeHome -Recurse -Force -ErrorAction SilentlyContinue
    }

    Write-Host '== 5/5 SDK 装在默认位置之外也能找到 ==' -ForegroundColor Cyan

    # 冒充一个只有 SDK、没有默认安装位置的 HOME：SDK 装在 <HOME>\Android\Sdk
    $fakeRoot = Join-Path $env:TEMP ('meshlink-fakeroot-' + [guid]::NewGuid().ToString('N'))
    $fakeSdk = Join-Path $fakeRoot 'Android\Sdk'
    New-Item -ItemType Directory -Force -Path (Join-Path $fakeSdk 'platform-tools') | Out-Null
    $savedLocal = $env:LOCALAPPDATA
    $savedUser = $env:USERPROFILE
    try {
        $env:LOCALAPPDATA = $fakeRoot
        $env:USERPROFILE = $fakeRoot
        $sdk4 = Resolve-AndroidSdk
        Assert-True ($sdk4 -eq $fakeSdk) "非默认位置也能找到：$sdk4"
    }
    finally {
        $env:LOCALAPPDATA = $savedLocal
        $env:USERPROFILE = $savedUser
        Remove-Item $fakeRoot -Recurse -Force -ErrorAction SilentlyContinue
    }

    # 候选列表要覆盖各盘根目录（<盘>:\Android\Sdk 这种常见装法）
    $candidates = Get-AndroidSdkCandidate
    $driveRoots = @(Get-PSDrive -PSProvider FileSystem | Where-Object { $_.Root -match '^[A-Za-z]:\\$' })
    foreach ($d in $driveRoots) {
        Assert-True ($candidates -contains (Join-Path $d.Root 'Android\Sdk')) "候选里有 $($d.Root)Android\Sdk"
    }
}
finally {
    foreach ($n in $saved.Keys) {
        [Environment]::SetEnvironmentVariable($n, $saved[$n])
    }
}

if ($script:Fail -gt 0) {
    Write-Host "`n$script:Fail 个用例失败。" -ForegroundColor Red
    exit 1
}
Write-Host "`n全部用例通过。" -ForegroundColor Green
exit 0
