<#
.SYNOPSIS
    meshlink 安卓构建：检查环境（SDK / NDK / Rust target / JDK），然后打 APK。

.DESCRIPTION
    把「安卓构建环境」固化成一个脚本，免得每次都手工设环境变量：

      ANDROID_HOME / ANDROID_SDK_ROOT  ->  环境变量没设（或指的地方不对）时自动扫常见安装位置
      NDK_HOME                         ->  ANDROID_HOME\ndk\<已装的最高版本>
      JAVA_HOME                        ->  Android Studio 自带的 jbr / mise / 各家 JDK

    探测规则见 scripts/android-env.ps1：环境变量优先，其次扫常见安装位置
    （%LOCALAPPDATA%\Android\Sdk、Android Studio 自带 SDK、其它盘根目录、
    mise / scoop / chocolatey 装的位置……），认不出就报错并列出探过的路径，不乱猜。

    Windows 上没开「开发者模式」时，创建符号链接需要管理员权限，
    而 tauri 的构建流程要把 libmeshlink_android_lib.so 符号链接进
    gen/android/app/src/main/jniLibs/<abi>/。这时脚本会自动走「手工模式」：
    直接把 .so 复制进去，再用 gradle 打包（跳过 tauri 的 rust 任务）。
    结果一样，只是 jniLibs 里放的是副本而不是链接。

.PARAMETER Profile
    release（默认）或 debug。

    release 用 `src-tauri/Cargo.toml` 里的 lto + strip，体积只有 debug 的几十分之一。
    签名走 `gen/android/keystore.properties`（默认就是调试证书）。

.PARAMETER Target
    打哪些 ABI：
      * 留空（默认）= 常见手机：aarch64（arm64-v8a）+ armv7（armeabi-v7a）
      * all          = 四个（含模拟器用的 x86_64 / x86）
      * 单个名字     = 只打那一个（`x86` 是 `i686` 的别名）

.PARAMETER SkipCheck
    跳过环境检查（只调构建）。

.EXAMPLE
    pwsh scripts/build-android.ps1                 # 常见 ABI 的 release APK（调试证书签名）
    pwsh scripts/build-android.ps1 -Target all      # 四个 ABI（模拟器也能装）
    pwsh scripts/build-android.ps1 -Target x86_64   # 只给模拟器
    pwsh scripts/build-android.ps1 -Profile debug    # 排障用：体积大、带符号
#>
[CmdletBinding()]
param(
    [ValidateSet('debug', 'release')]
    [string]$Profile = 'release',

    [ValidateSet('', 'all', 'aarch64', 'armv7', 'i686', 'x86_64', 'x86')]
    [string]$Target = '',

    [switch]$SkipCheck
)

$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

# 公共探测逻辑：Android SDK / NDK / JDK 的多候选自动探测
. (Join-Path $PSScriptRoot 'android-env.ps1')

$repoRoot = Split-Path -Parent $PSScriptRoot
$appDir = Join-Path $repoRoot 'apps/android'
$tauriDir = Join-Path $appDir 'src-tauri'
$genDir = Join-Path $tauriDir 'gen/android'

# 推荐的 NDK 版本（Tauri 2.x 在这个版本上验证过；其它 >= 25 的版本也能用）
$RecommendedNdk = '27.2.12479018'

# 常见手机 ABI（arm64 + 32 位 ARM）；模拟器用的 x86_64 / x86 要显式 `-Target all`。
$CommonTargets = @('aarch64', 'armv7')
$AllTargets = @('aarch64', 'armv7', 'i686', 'x86_64')

# tauri 的 ABI 名 -> (rust triple, android abi, gradle arch 名, NDK clang triple)
# 与 cargo-mobile2 的 Target 定义保持一致。
$TargetMap = @{
    'aarch64' = @{ triple = 'aarch64-linux-android'; abi = 'arm64-v8a'; arch = 'arm64'; clang = 'aarch64-linux-android' }
    'armv7'   = @{ triple = 'armv7-linux-androideabi'; abi = 'armeabi-v7a'; arch = 'arm'; clang = 'armv7a-linux-androideabi' }
    'i686'    = @{ triple = 'i686-linux-android'; abi = 'x86'; arch = 'x86'; clang = 'i686-linux-android' }
    'x86_64'  = @{ triple = 'x86_64-linux-android'; abi = 'x86_64'; arch = 'x86_64'; clang = 'x86_64-linux-android' }
}

# 'x86' 是 'i686' 的别名；留空 = 常见 ABI，'all' = 四个
$targetKey = if ($Target -eq 'x86') { 'i686' } else { $Target }
$targets = if ($targetKey -eq 'all') { $AllTargets } elseif ($targetKey) { @($targetKey) } else { $CommonTargets }

# Rust 需要交叉编译到的 Android target（只查这次要打的那几个）
$RequiredTargets = @($targets | ForEach-Object { $TargetMap[$_].triple } | Select-Object -Unique)

function Write-Step([string]$msg) {
    Write-Host "==> $msg" -ForegroundColor Cyan
}

function Write-Ok([string]$msg) {
    Write-Host "    $msg" -ForegroundColor Green
}

function Write-Warn([string]$msg) {
    Write-Host "    $msg" -ForegroundColor Yellow
}

# 标出哪些值是自动检测出来的（跟原始环境变量不一样就是）
function Format-Source([string]$Value, [string]$Original) {
    if ($Value -and $Original -and $Value -ne $Original) { return "$Value（自动检测）" }
    return $Value
}

# ---------------------------------------------------------------- 环境变量
#
# 环境变量没设、或指的地方不是个正经 SDK/NDK/JDK 时，自动扫常见安装位置。
# 探测规则在 scripts/android-env.ps1。

# 原始环境变量（输出时好标明哪些是自动检测出来的）
$origJavaHome = $env:JAVA_HOME
$origSdkHome  = $env:ANDROID_HOME
$origNdkHome  = $env:NDK_HOME

# JAVA_HOME：环境变量优先，否则找 Android Studio 自带的 jbr / mise / 各家 JDK
if (-not (Test-JavaHomeRoot $env:JAVA_HOME)) {
    $javaHome = Resolve-JavaHome
    if ($javaHome) { $env:JAVA_HOME = $javaHome }
}

# ANDROID_HOME / ANDROID_SDK_ROOT：环境变量优先，其次扫常见安装位置
if (-not (Test-AndroidSdkRoot $env:ANDROID_HOME)) {
    $sdkHome = Resolve-AndroidSdk
    if ($sdkHome) { $env:ANDROID_HOME = $sdkHome }
}
if ($env:ANDROID_HOME) {
    $env:ANDROID_SDK_ROOT = $env:ANDROID_HOME
}

# NDK_HOME：环境变量优先，否则取 ANDROID_HOME\ndk 下已装的最高版本
if (-not (Test-AndroidNdkRoot $env:NDK_HOME)) {
    $ndkHome = Resolve-AndroidNdk -SdkRoot $env:ANDROID_HOME
    if ($ndkHome) { $env:NDK_HOME = $ndkHome }
}

# ---------------------------------------------------------------- 签名
#
# 正式证书没配的话自动用调试证书（~/.android/debug.keystore）：
# 不签名的 APK 装不上，调试证书至少能装、能跑。

$keystorePropsFile = Join-Path $genDir 'keystore.properties'
$debugKeystore = if ($env:USERPROFILE) { Join-Path $env:USERPROFILE '.android\debug.keystore' } else { '' }

function New-DebugKeystore([string]$Path) {
    if (Test-Path $Path) { return $true }
    $keytool = Join-Path $env:JAVA_HOME 'bin\keytool.exe'
    if (-not (Test-Path $keytool)) { return $false }
    Write-Step "生成调试证书 $Path"
    & $keytool -genkeypair -v -keystore $Path -storepass android -keypass android `
        -alias androiddebugkey -keyalg RSA -keysize 2048 -validity 10000 `
        -dname 'CN=Android Debug,O=Android,C=US' 2>&1 | Out-Null
    return (Test-Path $Path)
}

# keystore.properties 是 Tauri 的签名入口（已在 .gitignore 里）。
# 已有就不动 —— 用户自己配的证书优先。
if (-not (Test-Path $keystorePropsFile)) {
    $store = $null
    $alias = 'androiddebugkey'
    $pass = 'android'

    if ($env:TAURI_ANDROID_KEYSTORE_PATH -and (Test-Path $env:TAURI_ANDROID_KEYSTORE_PATH)) {
        $store = $env:TAURI_ANDROID_KEYSTORE_PATH
        if ($env:TAURI_ANDROID_KEY_ALIAS) { $alias = $env:TAURI_ANDROID_KEY_ALIAS }
        if ($env:TAURI_ANDROID_KEYSTORE_PASSWORD) { $pass = $env:TAURI_ANDROID_KEYSTORE_PASSWORD }
    }
    elseif ($debugKeystore -and (New-DebugKeystore $debugKeystore)) {
        $store = $debugKeystore
    }

    if ($store) {
        # Properties 格式里反斜杠是转义符，路径要写成双反斜杠
        $storeEscaped = $store -replace '\\', '\\'
        [System.IO.File]::WriteAllLines($keystorePropsFile, @(
            "storeFile=$storeEscaped",
            "password=$pass",
            "keyAlias=$alias"
        ))
    }
}

# ---------------------------------------------------------------- 环境检查

if (-not $SkipCheck) {
    Write-Step '检查安卓构建环境'

    # JDK
    if (-not (Test-JavaHomeRoot $env:JAVA_HOME)) {
        $probed = (Get-JavaHomeCandidate) -join '、'
        throw "找不到 JDK。已探测：$probed。装一个 JDK（Android Studio 自带的 jbr，或 Temurin / Microsoft Build of OpenJDK），或设 JAVA_HOME 指向它。"
    }
    # `java -version` 把版本信息写在 stderr 上 —— 在 `$ErrorActionPreference='Stop'`
    # 下会被当成致命错误（NativeCommandError），这里临时放宽再还原。
    $javaVersion = {
        $old = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            & (Join-Path $env:JAVA_HOME 'bin/java.exe') -version 2>&1 | Select-Object -First 1
        } finally {
            $ErrorActionPreference = $old
        }
    }
    Write-Ok "JAVA_HOME = $(Format-Source $env:JAVA_HOME $origJavaHome)"
    Write-Ok (& $javaVersion)

    # Android SDK
    if (-not (Test-AndroidSdkRoot $env:ANDROID_HOME)) {
        $probed = (Get-AndroidSdkCandidate) -join '、'
        throw "找不到 Android SDK。已探测：$probed。装一个（Android Studio 的 SDK Manager，或把 commandlinetools-win-*.zip 解压到上面任一路径），或设 ANDROID_HOME 指向它。"
    }
    Write-Ok "ANDROID_HOME = $(Format-Source $env:ANDROID_HOME $origSdkHome)"

    # cmdline-tools（sdkmanager）
    $sdkmanager = Join-Path $env:ANDROID_HOME 'cmdline-tools/latest/bin/sdkmanager.bat'
    if (-not (Test-Path $sdkmanager)) {
        $sdkmanager = Join-Path $env:ANDROID_HOME 'cmdline-tools/bin/sdkmanager.bat'
    }
    if (Test-Path $sdkmanager) {
        Write-Ok "sdkmanager = $sdkmanager"
    }
    else {
        Write-Warn '没找到 cmdline-tools/sdkmanager：装 NDK 或新平台时会用到。装法见 docs/deploy.md 的安卓一节。'
    }

    # NDK
    if (-not (Test-AndroidNdkRoot $env:NDK_HOME)) {
        $probed = (Get-AndroidNdkCandidate -SdkRoot $env:ANDROID_HOME) -join '、'
        throw "找不到 Android NDK。已探测：$probed。装一个：sdkmanager --install `"ndk/$RecommendedNdk`""
    }
    Write-Ok "NDK_HOME = $(Format-Source $env:NDK_HOME $origNdkHome)"
    $ndkVersion = ''
    $propFile = Join-Path $env:NDK_HOME 'source.properties'
    if (Test-Path $propFile) {
        $rev = Get-Content $propFile | Where-Object { $_ -match '^\s*Pkg\.Revision\s*=' } | Select-Object -First 1
        if ($rev -and $rev -match '=\s*(.+)$') { $ndkVersion = $matches[1].Trim() }
    }
    if ($ndkVersion -and $ndkVersion -ne $RecommendedNdk) {
        Write-Warn "NDK 版本 $ndkVersion（推荐 $RecommendedNdk）"
    }

    # 签名
    if (Test-Path $keystorePropsFile) {
        $props = @{}
        foreach ($line in (Get-Content $keystorePropsFile)) {
            # Properties 格式：双反斜杠才是转义后的单反斜杠
            if ($line -match '^([^=]+)=(.*)$') { $props[$matches[1]] = ($matches[2] -replace '\\\\', '\') }
        }
        $kind = if ($props['storeFile'] -eq $debugKeystore) { '调试证书' } else { '指定证书' }
        Write-Ok "签名 = $kind（$($props['storeFile'])，别名 $($props['keyAlias'])）"
        if ($kind -eq '调试证书' -and $Profile -eq 'release') {
            Write-Warn '调试证书签的 release 包能装能跑；但将来换正式证书必须先卸载才能覆盖安装。'
        }
    }
    else {
        Write-Warn '没有 keystore.properties：release 包会未签名，装不上。'
    }

    # Rust target
    $installed = rustup target list --installed
    $missing = $RequiredTargets | Where-Object { $installed -notcontains $_ }
    if ($missing) {
        throw "缺少 Rust target：$($missing -join ', ')。装上：rustup target add $($missing -join ' ')"
    }
    Write-Ok "Rust target 齐了：$($RequiredTargets -join ', ')"

    # pnpm / 工程
    if (-not (Test-Path (Join-Path $appDir 'package.json'))) {
        throw "找不到 apps/android 工程（$appDir）。"
    }
}

# ---------------------------------------------------------------- 能不能建符号链接

function Test-SymlinkAllowed {
    $dir = Join-Path $env:TEMP ('meshlink-symlink-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $target = Join-Path $dir 'target.txt'
    $link = Join-Path $dir 'link.txt'
    Set-Content -Path $target -Value 'x' -Force
    $ok = $false
    try {
        New-Item -ItemType SymbolicLink -Path $link -Target $target -ErrorAction Stop | Out-Null
        $ok = $true
    }
    catch {
        $ok = $false
    }
    Remove-Item $link -Force -ErrorAction SilentlyContinue
    Remove-Item $target -Force -ErrorAction SilentlyContinue
    Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue
    return $ok
}

# ---------------------------------------------------------------- 手工模式（没有符号链接权限时）

function Invoke-ManualAndroidBuild([string[]]$Targets) {
    $cargoProfile = if ($Profile -eq 'debug') { 'debug' } else { 'release' }
    $buildTy = if ($Profile -eq 'debug') { 'Debug' } else { 'Release' }

    # 前端要先构建出来（tauri.conf.json 的 beforeBuildCommand）
    Write-Step '构建前端'
    Push-Location $appDir
    try {
        & pnpm build
        if ($LASTEXITCODE -ne 0) { throw '前端构建失败' }
    }
    finally {
        Pop-Location
    }

    # NDK 里的 clang / ar（cargo 需要显式指定 linker，否则报 "linker `cc` not found"）
    $ndkBin = Join-Path $env:NDK_HOME "toolchains/llvm/prebuilt/windows-x86_64/bin"
    $minSdk = 24

    $abiList = @()
    $archList = @()
    $targetList = @()
    $excludeTasks = @("rustBuildUniversal$buildTy")

    foreach ($t in $Targets) {
        $info = $TargetMap[$t]
        Write-Step "cargo build --target $($info.triple)"

        # 和 tauri CLI 的 configure_cargo 保持一致
        $env:ANDROID_NATIVE_API_LEVEL = "$minSdk"
        $targetVar = $info.triple.Replace('-', '_').ToUpper()
        Set-Item -Path "env:CARGO_TARGET_${targetVar}_LINKER" -Value (Join-Path $ndkBin "$($info.clang)$minSdk-clang.cmd")
        Set-Item -Path "env:CARGO_TARGET_${targetVar}_RUSTFLAGS" -Value '-Clink-arg=-landroid -Clink-arg=-llog -Clink-arg=-lOpenSLES'
        $env:TARGET_CC = Join-Path $ndkBin "$($info.clang)$minSdk-clang.cmd"
        $env:TARGET_CXX = Join-Path $ndkBin "$($info.clang)$minSdk-clang++.cmd"
        $env:TARGET_AR = Join-Path $ndkBin 'llvm-ar.exe'

        # **profile 必须传给 cargo**：不传的话它按默认的 debug 构建，
        # 产物落在 `target/<triple>/debug/`，而下面找的是 `release/` → 「找不到 .so」。
        & cargo build --package meshlink-android --manifest-path (Join-Path $tauriDir 'Cargo.toml') `
            --profile $cargoProfile `
            --target $info.triple --features tauri/custom-protocol --lib
        if ($LASTEXITCODE -ne 0) { throw "cargo build ($($info.triple)) 失败" }

        $so = Join-Path $tauriDir "target/$($info.triple)/$cargoProfile/libmeshlink_android_lib.so"
        if (-not (Test-Path $so)) { throw "找不到 $so" }

        $dest = Join-Path $genDir "app/src/main/jniLibs/$($info.abi)"
        New-Item -ItemType Directory -Force -Path $dest | Out-Null
        # **先删掉旧的那份再复制**：
        # 之前这里放过符号链接（指向 target/…），`Copy-Item -Force` 会跟着链接
        # 写到 target 里的文件上 → 「文件正被另一个进程使用」。
        $destSo = Join-Path $dest 'libmeshlink_android_lib.so'
        if (Test-Path $destSo) {
            Remove-Item -Path $destSo -Force -ErrorAction SilentlyContinue
        }
        Copy-Item -Path $so -Destination $destSo -Force
        Write-Ok "复制到 $dest"

        $abiList += $info.abi
        $archList += $info.arch
        $targetList += $info.triple.Split('-')[0]
        # gradle 的任务名：rustBuild<Arch 首字母大写><Debug|Release>
        $archCap = $info.arch.Substring(0, 1).ToUpper() + $info.arch.Substring(1)
        $excludeTasks += "rustBuild$archCap$buildTy"
    }

    # **只打一个 ABI 时用单 ABI 的任务**（`assembleArm64Release`）：
    # universal 任务会连带触发其它 ABI 的 rust 编译（-x 只排除了已打的那些）。
    $taskName = if ($targets.Count -eq 1) {
        # **gradle 的任务名用的是 arch 名**（aarch64 → Arm64），不是 ABI 名。
        $onlyArch = $TargetMap[$targets[0]].arch
        $archCap = $onlyArch.Substring(0, 1).ToUpper() + $onlyArch.Substring(1)
        "assemble$archCap$buildTy"
    } else {
        "assembleUniversal$buildTy"
    }
    Write-Step "gradlew $taskName"
    Push-Location $genDir
    try {
        $gradleArgs = @($taskName,
            "-PabiList=$($abiList -join ',')",
            "-ParchList=$($archList -join ',')",
            "-PtargetList=$($targetList -join ',')")
        foreach ($task in $excludeTasks) { $gradleArgs += @('-x', $task) }
        $gradleArgs += '--warn'

        & ./gradlew.bat @gradleArgs
        if ($LASTEXITCODE -ne 0) { throw "gradle 打包失败（退出码 $LASTEXITCODE）" }
    }
    finally {
        Pop-Location
    }
}

# ---------------------------------------------------------------- 构建

Write-Step "构建安卓 APK（$Profile，$($targets -join ' + ')）"

if (Test-SymlinkAllowed) {
    Push-Location $appDir
    try {
        $tauriArgs = @('exec', 'tauri', 'android', 'build')
        if ($Profile -eq 'debug') { $tauriArgs += '--debug' }
        $tauriArgs += '--apk'
        $tauriArgs += '--ci'
        $tauriArgs += @('--target') + $targets

        Write-Host "    pnpm $($tauriArgs -join ' ')"
        & pnpm @tauriArgs
        if ($LASTEXITCODE -ne 0) {
            throw "tauri android build 失败（退出码 $LASTEXITCODE）"
        }
    }
    finally {
        Pop-Location
    }
}
else {
    Write-Warn '这台机器不能建符号链接（Windows 开发者模式没开 / 不是管理员）。'
    Write-Warn '改走手工模式：cargo build + 复制 .so 到 jniLibs + gradle 打包。'
    Invoke-ManualAndroidBuild $targets
}

# APK 落在 src-tauri/gen/android/app/build/outputs/apk/<abi 或 universal>/<profile>/
$apkRoot = Join-Path $genDir 'app/build/outputs/apk'
Write-Step '产物'
if (Test-Path $apkRoot) {
    $apks = Get-ChildItem -Path $apkRoot -Recurse -Filter '*.apk' -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match "[\\/]($Profile)[\\/]" } |
            Sort-Object LastWriteTime -Descending
    if ($apks) {
        foreach ($apk in $apks) {
            $size = '{0:N1} MB' -f ($apk.Length / 1MB)
            if ($apk.Name -like '*-unsigned.apk') {
                Write-Warn "$($apk.FullName)  ($size，未签名，装不上)"
            }
            else {
                Write-Ok "$($apk.FullName)  ($size)"
            }
        }
    }
    else {
        Write-Warn "没找到 $Profile 的 APK"
    }
}
else {
    Write-Warn "没找到 $apkRoot"
}
