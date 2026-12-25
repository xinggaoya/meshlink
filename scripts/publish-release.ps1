<#
.SYNOPSIS
	发版：核对版本号 → 打 tag → 触发本仓库的发版 workflow → 等结果。

.DESCRIPTION
	产物构建在本仓库的 `.github/workflows/build-release.yml` 里做。这个脚本是「发布机」：

	1. 核对版本号（散在 6 处，`scripts/check-version.ps1` 盯着）；
	2. 确认工作区干净、分支已推上去；
	3. 打 tag（`v<版本号>`）并推上去；
	4. 在本仓库里触发 `build-release.yml`；
	5. 等结果，报告 Release 的地址。

	用法：
	  pwsh scripts/publish-release.ps1               # 用当前版本号发
	  pwsh scripts/publish-release.ps1 -Version 0.2.0
	  pwsh scripts/publish-release.ps1 -NoTag        # 不打 tag（重出一次同一个版本）
	  pwsh scripts/publish-release.ps1 -NoWait       # 触发完就走

	要装 `gh`（GitHub CLI）并登录：`gh auth login`。
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [switch]$NoTag,
    [switch]$NoWait
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

$repoRoot = Split-Path -Parent $PSScriptRoot

. (Join-Path $PSScriptRoot 'remote-actions.ps1')

# ── 版本号 ─────────────────────────────────────────────────────
# 版本号散在 6 处（根 Cargo.toml、两个 src-tauri/Cargo.toml、三个 package.json）。
# 不核对就发版，装出来的程序会说自己 0.1.0 —— 这种事发出去就得重发。
if (-not $Version) {
    Write-Host '==> 核对版本号' -ForegroundColor Cyan
    & pwsh (Join-Path $PSScriptRoot 'check-version.ps1')
    if ($LASTEXITCODE -ne 0) {
        throw '各处版本号不一致 —— 先把它们改成同一个。'
    }
    # check-version.ps1 的输出里有一行「一致：0.2.0」，版本号从那儿取。
    $line = & pwsh (Join-Path $PSScriptRoot 'check-version.ps1') | Where-Object { $_ -match '一致：' } | Select-Object -Last 1
    if (-not $line) {
        throw '从 check-version.ps1 的输出里取不到版本号。'
    }
    $Version = ($line -replace '.*一致：\s*', '').Trim()
}
$Version = $Version.TrimStart('v')
Write-Host "==> 版本号 $Version" -ForegroundColor Cyan

# ── 工作区与分支 ───────────────────────────────────────────────
$dirty = & git -C $repoRoot status --porcelain
if ($dirty) {
    Write-Host '工作区有未提交的改动 —— 发出去的必须是提交过的代码。' -ForegroundColor Yellow
    $dirty | Select-Object -First 10 | ForEach-Object { Write-Host "    $_" -ForegroundColor DarkYellow }
    throw '工作区不干净。'
}

$branch = (& git -C $repoRoot rev-parse --abbrev-ref HEAD).Trim()
$local = (& git -C $repoRoot rev-parse HEAD).Trim()
$remote = (& git -C $repoRoot rev-parse "origin/$branch" 2>$null)
if ($LASTEXITCODE -eq 0 -and $remote -and $remote.Trim() -ne $local) {
    throw "分支 $branch 有没推上去的提交（本地 $local，远端 $($remote.Trim())）。先 push。"
}

# ── 打 tag ─────────────────────────────────────────────────────
$tag = "v$Version"
if (-not $NoTag) {
    $existing = & git -C $repoRoot tag --list $tag
    if (-not $existing) {
        Write-Host "==> 打 tag $tag" -ForegroundColor Cyan
        & git -C $repoRoot tag -a $tag -m "meshlink $Version"
        if ($LASTEXITCODE -ne 0) {
            throw "打 tag $tag 失败。"
        }
    }
    else {
        Write-Host "    tag $tag 已经有了（不重打）。" -ForegroundColor DarkGray
    }
    & git -C $repoRoot push origin $tag
    if ($LASTEXITCODE -ne 0) {
        throw "推 tag $tag 失败。"
    }
}

# ── 触发本仓库的发版构建 ───────────────────────────────────────
Write-Host '==> 触发本仓库出包' -ForegroundColor Cyan
$runId = Start-RemoteWorkflow -Workflow 'build-release.yml' -Inputs @{
    ref     = $tag
    version = $Version
}
if ($NoWait) {
    Write-Host "==> 已触发，运行编号 $runId" -ForegroundColor Green
    exit 0
}

$run = Wait-RemoteWorkflow -RunId $runId -TimeoutMinutes 90
if ($run.conclusion -ne 'success') {
    Write-Host "构建没过：$($run.url)" -ForegroundColor Red
    exit 1
}

$releaseUrl = "https://github.com/$(Get-MeshlinkRepo)/releases/tag/$tag"
Write-Host ''
Write-Host "发布完成：$releaseUrl" -ForegroundColor Green
Write-Host '客户端的自动更新从这里的 manifest.json 取版本信息。' -ForegroundColor DarkGray
exit 0
