<#
.SYNOPSIS
	跟构建仓库（xinggaoya/meshlink-build）打交道的公共函数。

.DESCRIPTION
	质量门与产物构建都在构建仓库 xinggaoya/meshlink-build 上跑。

	这个文件是「发过去」与「等结果」的公共部分：
	`scripts/ci.ps1`（跑门禁）与 `scripts/publish-release.ps1`（发版）都用它。

	要装 `gh`（GitHub CLI）并登录：`gh auth login`。
#>

# 构建仓库（产物与版本清单都发在这儿）。
$script:MeshlinkBuildRepo = 'xinggaoya/meshlink-build'

function Get-MeshlinkBuildRepo {
    return $script:MeshlinkBuildRepo
}

<#
.SYNOPSIS
	在公开仓库里触发一个 workflow，返回那次运行的编号。

.PARAMETER Workflow
	workflow 文件名（`ci.yml` / `build-release.yml`）。

.PARAMETER Inputs
	workflow 的输入（键是输入名）。
#>
function Start-RemoteWorkflow {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Workflow,
        [hashtable]$Inputs = @{}
    )

    $repo = Get-MeshlinkBuildRepo

    # 记下**现在**有哪些运行 —— 触发之后新增的那个才是我们的。
    $before = @(Get-RemoteRunIds -Repo $repo -Workflow $Workflow)

    $arguments = @('workflow', 'run', $Workflow, '--repo', $repo)
    foreach ($key in $Inputs.Keys) {
        $arguments += @('-f', "$key=$($Inputs[$key])")
    }

    Write-Host "==> 触发 $repo 的 $Workflow" -ForegroundColor Cyan
    # **gh 的输出必须丢掉**：它成功时会在 stdout 打印一行「✓ Created workflow_dispatch
    # event …」，那行会**混进本函数的返回流** —— 调用方拿到的就成了数组而不是编号，
    # 喂给 Wait-RemoteWorkflow 的 [long]$RunId 直接报类型转换失败
    # （「无法将类型 System.Object[] 转换为 System.Int64」）。
    & gh @arguments | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "触发 $Workflow 失败（退出码 $LASTEXITCODE）。"
    }

    # 新运行要等 GitHub 建出来（几秒）。
    $runId = $null
    for ($i = 0; $i -lt 30 -and -not $runId; $i++) {
        Start-Sleep -Seconds 2
        $runId = Get-RemoteRunIds -Repo $repo -Workflow $Workflow |
            Where-Object { $_ -notin $before } |
            Select-Object -First 1
    }
    if (-not $runId) {
        throw "找不到刚触发的运行（$Workflow）。去 $repo 的 Actions 里看看。"
    }
    Write-Host "    运行编号 $runId" -ForegroundColor DarkGray
    # PowerShell 可能把「只有一个元素的管道结果」留在 Object[] 里，
    # 直接喂给 Wait-RemoteWorkflow 的 [long]$RunId 会报类型转换失败 ——
    # 这里显式收成标量。
    return [long]($runId | Select-Object -First 1)
}

<#
.SYNOPSIS
	列出某个 workflow 最近的运行编号（新的在前）。
#>
function Get-RemoteRunIds {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Repo,
        [Parameter(Mandatory)][string]$Workflow,
        [int]$Limit = 10
    )

    $json = & gh run list --repo $Repo --workflow $Workflow --limit $Limit --json databaseId 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $json) {
        return @()
    }
    try {
        $parsed = $json | ConvertFrom-Json
    }
    catch {
        return @()
    }
    return @($parsed | ForEach-Object { $_.databaseId })
}

<#
.SYNOPSIS
	等一次运行结束，返回它的结论（success / failure / cancelled）。

.PARAMETER RunId
	运行编号。

.PARAMETER TimeoutMinutes
	最多等多久（分钟）。超时按失败算。
#>
function Wait-RemoteWorkflow {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][long]$RunId,
        [int]$TimeoutMinutes = 90
    )

    $repo = Get-MeshlinkBuildRepo
    $deadline = (Get-Date).AddMinutes($TimeoutMinutes)

    Write-Host "==> 等运行 $RunId 结束" -ForegroundColor Cyan
    while ((Get-Date) -lt $deadline) {
        $json = & gh run view $RunId --repo $repo --json status,conclusion,url 2>$null
        if ($LASTEXITCODE -eq 0 -and $json) {
            $run = $json | ConvertFrom-Json
            if ($run.status -eq 'completed') {
                if ($run.conclusion -eq 'success') {
                    Write-Host "    成功：$($run.url)" -ForegroundColor Green
                }
                else {
                    Write-Host "    失败：$($run.url)" -ForegroundColor Red
                }
                return $run
            }
        }
        Start-Sleep -Seconds 15
    }

    throw "运行 $RunId 超过 $TimeoutMinutes 分钟还没结束。"
}
