<#
.SYNOPSIS
	把质量门发到构建仓库去跑。

.DESCRIPTION
	本仓库没有 `.github/workflows` —— 质量门在构建仓库（xinggaoya/meshlink-build）跑。
	所以 push 之后不会自动跑门禁，用这个脚本手动触发。

	它做的事：
	1. 看当前分支（没提交的话用 HEAD 的 sha）；
	2. 在构建仓库 xinggaoya/meshlink-build 里触发 `ci.yml`；
	3. 等结果。

	用法：
	  pwsh scripts/ci.ps1                 # 验当前分支
	  pwsh scripts/ci.ps1 -Ref main       # 验某个 ref
	  pwsh scripts/ci.ps1 -NoWait         # 触发完就走（不等结果）

	要装 `gh`（GitHub CLI）并登录：`gh auth login`。
#>
[CmdletBinding()]
param(
    [string]$Ref = '',
    [switch]$NoWait
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

$repoRoot = Split-Path -Parent $PSScriptRoot

. (Join-Path $PSScriptRoot 'remote-actions.ps1')

# ── 要验哪个 ref ───────────────────────────────────────────────
if (-not $Ref) {
    $branch = & git -C $repoRoot rev-parse --abbrev-ref HEAD
    if ($LASTEXITCODE -ne 0) {
        throw "拿不到当前分支。"
    }
    $Ref = $branch.Trim()
    if ($Ref -eq 'HEAD') {
        # 分离头指针：拿具体的 sha。
        $Ref = (& git -C $repoRoot rev-parse HEAD).Trim()
    }
}
Write-Host "==> 要验的 ref：$Ref" -ForegroundColor Cyan

# ── 工作区要干净 ───────────────────────────────────────────────
# 门禁验的是**推上去的**代码：本地改了没提交，门禁跑的是旧的，白跑。
$dirty = & git -C $repoRoot status --porcelain
if ($dirty) {
    Write-Host '工作区有未提交的改动 —— 门禁验的是推上去的代码，先提交再跑。' -ForegroundColor Yellow
    $dirty | Select-Object -First 10 | ForEach-Object { Write-Host "    $_" -ForegroundColor DarkYellow }
    throw '工作区不干净。'
}

# ── 触发 + 等 ──────────────────────────────────────────────────
$runId = Start-RemoteWorkflow -Workflow 'ci.yml' -Inputs @{ ref = $Ref }
if ($NoWait) {
    Write-Host "==> 已触发，运行编号 $runId" -ForegroundColor Green
    exit 0
}

$run = Wait-RemoteWorkflow -RunId $runId -TimeoutMinutes 60
if ($run.conclusion -ne 'success') {
    Write-Host "门禁没过：$($run.url)" -ForegroundColor Red
    exit 1
}
Write-Host "门禁过了：$($run.url)" -ForegroundColor Green
exit 0
