#requires -Version 5.1
<#
.SYNOPSIS
	下载 WinTun（Windows 上的 TUN 驱动），把 wintun.dll 放到 target\debug\ 与 target\release\。

.DESCRIPTION
	meshlink 的虚拟网卡在 Windows 上靠 WinTun（<https://www.wintun.net/>）。
	WinTun 的**预编译二进制**是单独授权的（不是开源许可），
	条款原文要点见 docs\deploy.md 的「WinTun 驱动（Windows）」一节。

	按那儿的结论，`wintun.dll` **可以**随本项目的二进制/安装包一起分发，但必须：
	  * 原样分发官方 DLL（不许改，改了 Authenticode 签名就废了）；
	  * 随附官方 LICENSE.txt；
	  * 只通过 wintun.h 的公开 API 使用它（tun-rs 正是这么做的）。

	本脚本做四件事：
	  1. 从 wintun.net 下官方 zip（默认 0.14.1）；
	  2. 校验 sha256 —— 对不上就**停下来**，不装不明来源的文件；
	  3. 按当前架构挑 wintun.dll，放到 target\debug\ 与 target\release\；
	  4. 把 LICENSE.txt **放到每个 DLL 旁边**（发行时必须随 DLL 一起分发），
	     并另存一份到 target\wintun-LICENSE.txt。

	**不需要管理员权限**（只是往 target\ 里写文件）。
	真跑起来建网卡才要管理员（而且驱动是 WinTun 自己装的，不用手工装）。

.PARAMETER Version
	WinTun 版本，默认 0.14.1。

.PARAMETER Force
	已经下载过也重新下一份。

.EXAMPLE
	pwsh scripts/fetch-wintun.ps1

.EXAMPLE
	pwsh scripts/fetch-wintun.ps1 -Version 0.14.1 -Force
#>
[CmdletBinding()]
param(
	[string]$Version = '0.14.1',
	[switch]$Force
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# 控制台按 UTF-8 输出（中文系统默认 GBK，中文提示会变花）
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

# 已知版本的 sha256（官方站点不公布哈希，这里记的是我们自己下过的那一份）。
# 换了版本记得同步更新；哈希对不上宁可停下来问人，也不要装不明来源的驱动。
$KnownHashes = @{
	'0.14.1' = '07c256185d6ee3652e09fa55c0b673e2624b565e02c4b9091c79ca7d2f24ef51'
}

$repoRoot = Split-Path -Parent $PSScriptRoot
$targetDir = Join-Path $repoRoot 'target'
$url = "https://www.wintun.net/builds/wintun-$Version.zip"

Write-Host "==> 仓库根目录：$repoRoot"

# ---- 1. 下载 ---------------------------------------------------------------
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) "wintun-$Version"
$zip = Join-Path $tmp "wintun-$Version.zip"

if ((Test-Path $zip) -and -not $Force) {
	Write-Host "==> 已经下过了：$zip（要重新下加 -Force）"
}
else {
	Write-Host "==> 下载 $url"
	New-Item -ItemType Directory -Force -Path $tmp | Out-Null
	if (Get-Command Invoke-WebRequest -ErrorAction SilentlyContinue) {
		Invoke-WebRequest -Uri $url -OutFile $zip -UseBasicParsing
	}
	else {
		# 老 PowerShell 上没有 -UseBasicParsing 会报错，去掉它再试。
		Invoke-WebRequest -Uri $url -OutFile $zip
	}
}

# ---- 2. 校验 sha256 --------------------------------------------------------
$hash = (Get-FileHash -Path $zip -Algorithm SHA256).Hash.ToLowerInvariant()
$known = $KnownHashes[$Version]
if ($known) {
	if ($hash -ne $known) {
		Write-Error @"
sha256 对不上，不装不明来源的驱动。
  期望：$known
  实际：$hash
要么是下载被中间人改了，要么官方重发了这个版本。
确认无误的话，把新哈希填进 scripts\fetch-wintun.ps1 的 `$KnownHashes 再跑。
"@
	}
	Write-Host "==> sha256 校验通过：$hash"
}
else {
	Write-Warning "版本 $Version 没有登记 sha256（实际是 $hash），不校验直接用。"
}

# ---- 3. 解压 ---------------------------------------------------------------
$extract = Join-Path $tmp 'extract'
if (Test-Path $extract) { Remove-Item -Recurse -Force $extract }
Expand-Archive -Path $zip -DestinationPath $extract -Force

# 按当前架构挑 DLL
$arch = switch ($env:PROCESSOR_ARCHITECTURE) {
	'AMD64' { 'amd64' }
	'ARM64' { 'arm64' }
	'x86'   { 'x86' }
	'ARM'   { 'arm' }
	default {
		Write-Error "不认识的架构：$env:PROCESSOR_ARCHITECTURE"
	}
}
$dll = Join-Path $extract "wintun\bin\$arch\wintun.dll"
if (-not (Test-Path $dll)) {
	Write-Error "包里没有 $arch 的 wintun.dll：$dll"
}
Write-Host "==> 架构：$arch"

# ---- 4. 放到 target\ 里 ----------------------------------------------------
# examples\ 也要放：cargo 跑例子时 exe 在 target\debug\examples\ 里。
$destDirs = @(
	(Join-Path $targetDir 'debug'),
	(Join-Path $targetDir 'debug\examples'),
	(Join-Path $targetDir 'release'),
	(Join-Path $targetDir 'release\examples')
)
foreach ($dir in $destDirs) {
	New-Item -ItemType Directory -Force -Path $dir | Out-Null
	Copy-Item -Path $dll -Destination (Join-Path $dir 'wintun.dll') -Force
	Write-Host "==> 已放到 $(Join-Path $dir 'wintun.dll')"
}

# LICENSE 另存一份（发行时必须随 DLL 一起分发）。
#
# **为什么每个目录都要放一份**：许可要求「随附官方 LICENSE.txt」——
# 打包脚本（prepare-resources.mjs）是从 target\release\ 里取文件的，
# 许可没放在 DLL 旁边，打包时就会漏掉它（漏了就等于违反许可）。
$license = Join-Path $extract 'wintun\LICENSE.txt'
if (Test-Path $license) {
	foreach ($dir in $destDirs) {
		Copy-Item -Path $license -Destination (Join-Path $dir 'wintun-LICENSE.txt') -Force
	}
	Copy-Item -Path $license -Destination (Join-Path $targetDir 'wintun-LICENSE.txt') -Force
	Write-Host "==> 许可条款已放到各 DLL 旁边，并存到 $(Join-Path $targetDir 'wintun-LICENSE.txt')"
}
else {
	# 许可文件不在 = 不能分发（打包时会因为缺它而失败）。
	Write-Error "官方 zip 里没有 LICENSE.txt：不能分发这个 DLL（许可要求随附官方许可）"
}

Write-Host ''
Write-Host '搞定。接下来：'
Write-Host '  cargo run --example tun_ping --features tun   （要管理员权限）'
Write-Host '  另一个窗口 ping 10.250.0.2'
