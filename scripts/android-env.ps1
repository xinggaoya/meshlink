<#
.SYNOPSIS
    安卓构建环境探测：环境变量缺失时自动扫常见安装位置。

.DESCRIPTION
    build-android.ps1 / verify-e2e-android.ps1 共用的探测逻辑：

      Resolve-AndroidSdk   —— 找 Android SDK 根目录
      Resolve-AndroidNdk   —— 找 NDK
      Resolve-JavaHome     —— 找 JDK

    探测顺序：

      1. 环境变量（ANDROID_HOME / ANDROID_SDK_ROOT / NDK_HOME / JAVA_HOME）
      2. 常见安装位置：%LOCALAPPDATA%\Android\Sdk、Android Studio 自带 SDK、
         用户目录下的 Android\Sdk、其它盘根目录、mise / scoop / chocolatey 装的位置……
      3. 认不出来就不猜 —— 返回 $null，由调用方报「都探了哪些路径」的错。

    目录算不算 SDK / NDK / JDK，由目录里的标志物判定（不是只看路径存不存在），
    免得把一个空壳目录当成 SDK。

    兼容性：Windows PowerShell 5.1 与 PowerShell 7 都能跑。
    文件必须是 UTF-8 带 BOM —— 5.1 不认无 BOM 的 UTF-8，会把中文读成乱码。
#>

# ------------------------------------------------------------------ 内部工具

# 把版本号目录名（如 27.2.12479018）转成可比较的版本；不是版本号就排最后。
function Get-VersionSortKey([string]$Name) {
    if (-not $Name) { return [version]'0.0' }
    $m = [regex]::Match($Name, '\d+(\.\d+)*')
    if ($m.Success) {
        try { return [version]$m.Value } catch { }
    }
    return [version]'0.0'
}

# 往候选列表里加一条（去重、忽略空值）。
function Add-Candidate {
    param(
        [System.Collections.ArrayList]$List,
        [string]$Path
    )
    if (-not $Path) { return }
    $full = $Path.TrimEnd('\', '/')
    if (-not $List.Contains($full)) { [void]$List.Add($full) }
}

# 目录是不是一个 Android SDK 根目录：有下面任一标志物就算。
function Test-AndroidSdkRoot([string]$Path) {
    if (-not $Path -or -not (Test-Path -LiteralPath $Path -PathType Container)) { return $false }
    $markers = @('platform-tools', 'build-tools', 'platforms', 'cmdline-tools', 'ndk', 'licenses')
    foreach ($m in $markers) {
        if (Test-Path -LiteralPath (Join-Path $Path $m)) { return $true }
    }
    return $false
}

# 目录是不是一个 NDK：有 source.properties 就算。
function Test-AndroidNdkRoot([string]$Path) {
    if (-not $Path -or -not (Test-Path -LiteralPath $Path -PathType Container)) { return $false }
    return (Test-Path -LiteralPath (Join-Path $Path 'source.properties'))
}

# 目录是不是一个 JDK：有 bin\java.exe（或 bin/java）就算。
function Test-JavaHomeRoot([string]$Path) {
    if (-not $Path -or -not (Test-Path -LiteralPath $Path -PathType Container)) { return $false }
    return (Test-Path -LiteralPath (Join-Path $Path 'bin\java.exe')) -or
           (Test-Path -LiteralPath (Join-Path $Path 'bin/java'))
}

# 文件系统里除了 C: 以外的盘（根目录常被拿来放 SDK）。
function Get-OtherDriveRoot {
    $roots = @()
    try {
        foreach ($d in (Get-PSDrive -PSProvider FileSystem -ErrorAction SilentlyContinue)) {
            if ($d.Root -match '^[A-Za-z]:\\$') { $roots += $d.Root }
        }
    }
    catch { }
    return $roots
}

# ------------------------------------------------------------------ Android SDK

<#
.SYNOPSIS
    列出 Android SDK 根目录的候选路径（按优先级）。
#>
function Get-AndroidSdkCandidate {
    $c = New-Object System.Collections.ArrayList

    # 1) 环境变量优先
    Add-Candidate $c $env:ANDROID_HOME
    Add-Candidate $c $env:ANDROID_SDK_ROOT

    # 2) 常见安装位置
    $appData = $env:LOCALAPPDATA
    $userHome = $env:USERPROFILE
    $bases = @()
    if ($appData)   { $bases += $appData }
    if ($userHome)  { $bases += $userHome; $bases += (Join-Path $userHome 'AppData\Local') }

    foreach ($b in $bases) {
        Add-Candidate $c (Join-Path $b 'Android\Sdk')
        Add-Candidate $c (Join-Path $b 'Programs\Android Studio\sdk')
        Add-Candidate $c (Join-Path $b 'scoop\apps\android-sdk\current')
    }
    if ($userHome) {
        Add-Candidate $c (Join-Path $userHome '.local\share\mise\installs\android')
    }

    foreach ($pf in @($env:ProgramFiles, ${env:ProgramFiles(x86)}, $env:ProgramData)) {
        if (-not $pf) { continue }
        Add-Candidate $c (Join-Path $pf 'Android\Sdk')
        Add-Candidate $c (Join-Path $pf 'Android\Android Studio\sdk')
        Add-Candidate $c (Join-Path $pf 'chocolatey\lib\android-sdk\tools')
    }

    # 3) 其它盘根目录（Android SDK 常被装在 D:\Android\Sdk）
    foreach ($root in (Get-OtherDriveRoot)) {
        Add-Candidate $c (Join-Path $root 'Android\Sdk')
    }

    # 4) mise 装的 android（每个版本目录就是一个 SDK 根目录）
    $miseRoots = @()
    if ($appData) { $miseRoots += (Join-Path $appData 'mise\installs\android') }
    if ($userHome) { $miseRoots += (Join-Path $userHome '.local\share\mise\installs\android') }
    if ($env:MISE_DATA_DIR) { $miseRoots += (Join-Path $env:MISE_DATA_DIR 'installs\android') }
    foreach ($m in $miseRoots) {
        if (-not (Test-Path -LiteralPath $m)) { continue }
        foreach ($d in (Get-ChildItem -LiteralPath $m -Directory -ErrorAction SilentlyContinue)) {
            Add-Candidate $c $d.FullName
        }
    }

    return @($c)
}

<#
.SYNOPSIS
    找到可用的 Android SDK 根目录；找不到返回 $null。
#>
function Resolve-AndroidSdk {
    foreach ($p in (Get-AndroidSdkCandidate)) {
        if (Test-AndroidSdkRoot $p) { return $p }
    }
    return $null
}

# ------------------------------------------------------------------ NDK

<#
.SYNOPSIS
    列出 NDK 的候选路径（按优先级）。
#>
function Get-AndroidNdkCandidate {
    param([string]$SdkRoot)

    $c = New-Object System.Collections.ArrayList

    Add-Candidate $c $env:NDK_HOME

    if ($SdkRoot) {
        $ndkDir = Join-Path $SdkRoot 'ndk'
        if (Test-Path -LiteralPath $ndkDir) {
            $dirs = Get-ChildItem -LiteralPath $ndkDir -Directory -ErrorAction SilentlyContinue |
                    Where-Object { Test-AndroidNdkRoot $_.FullName } |
                    Sort-Object { Get-VersionSortKey $_.Name } -Descending
            foreach ($d in $dirs) { Add-Candidate $c $d.FullName }
        }
        # 老版本的 NDK 目录名
        Add-Candidate $c (Join-Path $SdkRoot 'ndk-bundle')
    }

    # 独立装的 NDK（scoop / chocolatey）
    if ($env:USERPROFILE) {
        Add-Candidate $c (Join-Path $env:USERPROFILE 'scoop\apps\android-ndk\current')
    }
    if ($env:ProgramData) {
        Add-Candidate $c (Join-Path $env:ProgramData 'chocolatey\lib\android-ndk\current')
    }

    return @($c)
}

<#
.SYNOPSIS
    找到可用的 NDK 目录；找不到返回 $null。
#>
function Resolve-AndroidNdk {
    param([string]$SdkRoot)

    foreach ($p in (Get-AndroidNdkCandidate -SdkRoot $SdkRoot)) {
        if (Test-AndroidNdkRoot $p) { return $p }
    }
    return $null
}

# ------------------------------------------------------------------ JDK

<#
.SYNOPSIS
    列出 JDK 根目录的候选路径（按优先级）。
#>
function Get-JavaHomeCandidate {
    $c = New-Object System.Collections.ArrayList

    Add-Candidate $c $env:JAVA_HOME

    # Android Studio 自带的 JBR
    foreach ($base in @($env:ProgramFiles, ${env:ProgramFiles(x86)}, (Join-Path $env:LOCALAPPDATA 'Programs'))) {
        if (-not $base) { continue }
        Add-Candidate $c (Join-Path $base 'Android\Android Studio\jbr')
    }

    # mise 装的 java（按版本从新到旧）
    $miseRoots = @()
    if ($env:LOCALAPPDATA) { $miseRoots += (Join-Path $env:LOCALAPPDATA 'mise\installs\java') }
    if ($env:USERPROFILE)  { $miseRoots += (Join-Path $env:USERPROFILE '.local\share\mise\installs\java') }
    if ($env:MISE_DATA_DIR) { $miseRoots += (Join-Path $env:MISE_DATA_DIR 'installs\java') }
    foreach ($m in $miseRoots) {
        if (-not (Test-Path -LiteralPath $m)) { continue }
        $dirs = Get-ChildItem -LiteralPath $m -Directory -ErrorAction SilentlyContinue |
                Sort-Object { Get-VersionSortKey $_.Name } -Descending
        foreach ($d in $dirs) { Add-Candidate $c $d.FullName }
    }

    # Program Files / ProgramData 下各家的 JDK
    foreach ($base in @($env:ProgramFiles, ${env:ProgramFiles(x86)}, $env:ProgramData)) {
        if (-not $base) { continue }
        $patterns = @(
            'Microsoft\jdk-*',
            'Eclipse Adoptium\jdk-*',
            'Java\jdk-*',
            'Amazon Corretto\*',
            'Zulu\*',
            'BellSoft\*',
            'JetBrains\*\jbr',
            'Android\Android Studio\jbr'
        )
        foreach ($pat in $patterns) {
            $full = Join-Path $base $pat
            foreach ($d in (Get-ChildItem -Path $full -Directory -ErrorAction SilentlyContinue)) {
                Add-Candidate $c $d.FullName
            }
        }
    }

    # scoop / chocolatey
    if ($env:USERPROFILE) {
        Add-Candidate $c (Join-Path $env:USERPROFILE 'scoop\apps\openjdk\current')
    }

    # PATH 上的 java
    $java = Get-Command 'java.exe' -ErrorAction SilentlyContinue
    if (-not $java) { $java = Get-Command 'java' -ErrorAction SilentlyContinue }
    if ($java -and $java.Source) {
        Add-Candidate $c (Split-Path -Parent (Split-Path -Parent $java.Source))
    }

    return @($c)
}

<#
.SYNOPSIS
    找到可用的 JDK 根目录；找不到返回 $null。
#>
function Resolve-JavaHome {
    foreach ($p in (Get-JavaHomeCandidate)) {
        if (Test-JavaHomeRoot $p) { return $p }
    }
    return $null
}
