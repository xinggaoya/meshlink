#requires -Version 5.1
<#
.SYNOPSIS
	核对「版本号」在各处是否一致（发版前跑一遍）。

.DESCRIPTION
	版本号散在好几个地方：根 Cargo.toml（workspace）、桌面端 / 安卓端的 Cargo.toml、
	三个 package.json。**打 tag 之前必须核对** ——
	tag 是 v0.2.0、装出来的程序却说自己 0.1.0，这种事一旦发出去就得重发。

	用法：
	  pwsh scripts/check-version.ps1                 # 只核对「各处是否一致」
	  pwsh scripts/check-version.ps1 -Expected 0.2.0 # 再核对「是不是这个版本」

	退出码：0 = 一致；1 = 不一致（并把差在哪一行打出来）。
.PARAMETER Expected
	期望的版本号（通常是 tag 去掉 v 前缀）。不给就只核对各处是否一致。
#>
[CmdletBinding()]
param(
	[string]$Expected = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

$repoRoot = Split-Path -Parent $PSScriptRoot

# 要核对的地方：路径 + 取版本号的方式。
$targets = @(
	@{ name = 'Cargo.toml（workspace）'; path = 'Cargo.toml'; kind = 'cargo' }
	@{ name = 'apps/desktop/src-tauri/Cargo.toml'; path = 'apps/desktop/src-tauri/Cargo.toml'; kind = 'cargo' }
	@{ name = 'apps/android/src-tauri/Cargo.toml'; path = 'apps/android/src-tauri/Cargo.toml'; kind = 'cargo' }
	@{ name = 'apps/desktop/package.json'; path = 'apps/desktop/package.json'; kind = 'json' }
	@{ name = 'apps/android/package.json'; path = 'apps/android/package.json'; kind = 'json' }
	@{ name = 'packages/ui/package.json'; path = 'packages/ui/package.json'; kind = 'json' }
)

function Get-Version([string]$path, [string]$kind) {
	$text = Get-Content -Path $path -Raw -Encoding UTF8
	if ($kind -eq 'json') {
		return ($text | ConvertFrom-Json).version
	}
	# Cargo.toml：`version.workspace = true` 说明它跟着 workspace 走，
	# 真正说了算的是根 Cargo.toml 的 `[workspace.package] version`。
	if ($text -match 'version\.workspace\s*=\s*true') {
		return $null
	}
	if ($text -match '(?m)^\s*version\s*=\s*"([^"]+)"') {
		return $Matches[1]
	}
	return $null
}

$found = @()
foreach ($target in $targets) {
	$full = Join-Path $repoRoot $target.path
	if (-not (Test-Path $full)) {
		Write-Host "找不到 $($target.path)" -ForegroundColor Red
		exit 1
	}
	$version = Get-Version $full $target.kind
	if ($null -eq $version) {
		# 跟着 workspace 走的（version.workspace = true）→ 用 workspace 的版本。
		$version = Get-Version (Join-Path $repoRoot 'Cargo.toml') 'cargo'
	}
	$found += [pscustomobject]@{ name = $target.name; version = $version }
}

Write-Host '版本号核对：'
foreach ($item in $found) {
	Write-Host ("  {0,-34} {1}" -f $item.name, $item.version)
}

$distinct = @($found.version | Sort-Object -Unique)
if ($distinct.Count -ne 1) {
	Write-Host ''
	Write-Host '各处版本号不一致 —— 发版前先把它们改成同一个。' -ForegroundColor Red
	exit 1
}

if ($Expected) {
	$expected = $Expected.TrimStart('v')
	if ($distinct[0] -ne $expected) {
		Write-Host ''
		Write-Host "tag 是 v$expected，但各处版本号是 $($distinct[0]) —— 不一致。" -ForegroundColor Red
		Write-Host '改完 Cargo.toml / package.json 的版本号，或者换个 tag。' -ForegroundColor Red
		exit 1
	}
	Write-Host ''
	Write-Host "一致：$($distinct[0])（与 tag v$expected 相符）" -ForegroundColor Green
}
else {
	Write-Host ''
	Write-Host "一致：$($distinct[0])" -ForegroundColor Green
}
exit 0
