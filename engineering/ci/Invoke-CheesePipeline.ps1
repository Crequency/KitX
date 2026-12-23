#Requires -Version 7.2
<#
.SYNOPSIS
  顺序执行 Cheese 的 M0 工程命令，记录每一步的命令、退出码、耗时与日志，并原样传递失败退出码。

.DESCRIPTION
  默认步骤：bootstrap → restore → check → build → test。
  - 每个步骤的 stdout/stderr 合并写入 logs/NN-<step>.log 并转发到当前控制台。
  - 任一步骤非 0：立即停止后续步骤，result.json / summary.md 记录失败步骤与日志位置，
    脚本以该步骤的退出码退出（不吞错、不改成 1）。
  - 找不到 Cheese：退出码 127。
  - -CleanRebuild：主步骤全部成功后追加 clean → build → test（验证清理复建）。
  - 不执行隐式安装；Cheese 由 workflow 的获取步骤先行安装并放入 PATH。
  - 日志目录默认 artifacts/ci（.gitignore 已忽略 artifacts/）。

.PARAMETER Cheese
  Cheese 命令名或可执行文件路径，默认 cheese。
.PARAMETER Steps
  要执行的 Cheese 子命令（不含 cheese 前缀），默认 bootstrap,restore,check,build,test。
.PARAMETER LogDirectory
  证据与日志输出目录，默认 artifacts/ci。
.PARAMETER ExtraArgs
  追加到每个 cheese 调用的参数。M0 的 7 个命令无必需参数，保留该口给后续阶段。
.PARAMETER CleanRebuild
  主步骤成功后追加 clean → build → test。
#>
[CmdletBinding()]
param(
    [string]$Cheese = 'cheese',
    [string[]]$Steps = @('bootstrap', 'restore', 'check', 'build', 'test'),
    [string]$LogDirectory = 'artifacts/ci',
    [string[]]$ExtraArgs = @(),
    [switch]$CleanRebuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (Test-Path variable:PSNativeCommandUseErrorActionPreference) {
    $PSNativeCommandUseErrorActionPreference = $false
}

function Get-GitCapture {
    param([Parameter(Mandatory = $true)][string[]]$GitArguments)

    try {
        $previous = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            $output = & git -C $script:repoRoot @GitArguments 2>$null
            $code = $LASTEXITCODE
        }
        finally {
            $ErrorActionPreference = $previous
        }
        if ($code -ne 0) { return $null }
        return (@($output) -join "`n").Trim()
    }
    catch {
        return $null
    }
}

$repoRoot = (Get-Location).Path
$logRoot = [System.IO.Path]::GetFullPath($LogDirectory, $repoRoot)
$logDir = Join-Path $logRoot 'logs'
New-Item -ItemType Directory -Path $logDir -Force | Out-Null

$startedAt = [DateTimeOffset]::UtcNow
$runTimer = [System.Diagnostics.Stopwatch]::StartNew()
$records = [System.Collections.Generic.List[object]]::new()

$plannedSteps = [System.Collections.Generic.List[string]]::new()
# pwsh -File 传入的 -Steps a,b 会被当成单个字符串，这里统一按逗号拆分。
foreach ($s in $Steps) {
    foreach ($part in ($s -split ',')) {
        $trimmed = $part.Trim()
        if ($trimmed -ne '') { $plannedSteps.Add($trimmed) }
    }
}
if ($CleanRebuild) {
    foreach ($s in @('clean', 'build', 'test')) { $plannedSteps.Add($s) }
}

$exitCode = 0
$status = 'success'
$failure = $null

$resolved = $null
try {
    $resolved = Get-Command $Cheese -CommandType Application, ExternalScript -ErrorAction SilentlyContinue | Select-Object -First 1
}
catch {
    $resolved = $null
}

if ($null -eq $resolved) {
    $status = 'failed'
    $exitCode = 127
    $failure = [ordered]@{
        stage = 'resolve-command'
        step = $null
        exitCode = 127
        log = 'logs/00-pipeline-error.log'
        message = "无法解析 Cheese 命令 '$Cheese'。请确认获取步骤已安装 cheese 并加入 PATH。"
    }
    $line = '[Invoke-CheesePipeline] ' + $failure.message
    Set-Content -LiteralPath (Join-Path $logRoot $failure.log) -Value $line -Encoding utf8
    Write-Host "::error title=Cheese command not found::$($failure.message)"
}
else {
    $index = 0
    foreach ($step in $plannedSteps) {
        $index++
        $slug = ($step -replace '[^A-Za-z0-9_.-]', '-')
        $logRelative = 'logs/{0:D2}-{1}.log' -f $index, $slug
        $logFile = Join-Path $logRoot $logRelative
        # 预先创建空日志，保证即使该步骤没有任何输出也有一份可定位的日志文件。
        New-Item -ItemType File -Path $logFile -Force | Out-Null
        $stepStarted = [DateTimeOffset]::UtcNow
        $stepTimer = [System.Diagnostics.Stopwatch]::StartNew()

        $arguments = @($step) + @($ExtraArgs | Where-Object { $null -ne $_ -and $_ -ne '' })
        $displayArgs = @($arguments | ForEach-Object { if ($_ -match '\s') { '"' + $_ + '"' } else { $_ } })
        $display = 'cheese ' + ($displayArgs -join ' ')

        Write-Host ''
        Write-Host ("=== [{0}/{1}] {2} ===" -f $index, $plannedSteps.Count, $display)
        Write-Host "::group::$display"

        $code = 1
        $caughtMessage = $null
        try {
            # 原生程序 stderr 经 2>&1 合并时，不应因 ErrorActionPreference=Stop 被当作终止错误；
            # 退出码显式读取 $LASTEXITCODE，不依赖 PowerShell 的错误流语义。
            $previous = $ErrorActionPreference
            $ErrorActionPreference = 'Continue'
            try {
                & $resolved.Source @arguments 2>&1 | Tee-Object -FilePath $logFile | ForEach-Object { Write-Host $_ }
                $nativeExit = $LASTEXITCODE
            }
            finally {
                $ErrorActionPreference = $previous
            }
            if ($null -eq $nativeExit) { $nativeExit = 0 }
            $code = [int]$nativeExit
        }
        catch {
            $caughtMessage = $_.Exception.Message
            $code = 1
            try {
                ('[Invoke-CheesePipeline] 终止错误: ' + ($_ | Out-String)) | Add-Content -LiteralPath $logFile -Encoding utf8
            }
            catch { }
        }
        $stepTimer.Stop()
        $stepFinished = [DateTimeOffset]::UtcNow

        Write-Host '::endgroup::'

        $records.Add([ordered]@{
            index = $index
            command = $display
            exitCode = $code
            startedAtUtc = $stepStarted.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
            finishedAtUtc = $stepFinished.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
            durationMs = $stepTimer.ElapsedMilliseconds
            log = $logRelative
        })

        if ($code -ne 0) {
            $status = 'failed'
            $exitCode = $code
            $message = if ($null -ne $caughtMessage) { "cheese $step 执行异常: $caughtMessage" } else { "cheese $step 退出码 $code" }
            $failure = [ordered]@{
                stage = 'cheese-step'
                step = $step
                exitCode = $code
                log = $logRelative
                message = $message
            }
            Write-Host "::error title=Cheese step failed ($step)::$message；日志: $logFile"
            break
        }

        Write-Host ("[Invoke-CheesePipeline] exit=0 · {0} ms · {1}" -f $stepTimer.ElapsedMilliseconds, $logFile)
    }
}

$runTimer.Stop()
$finishedAt = [DateTimeOffset]::UtcNow

$stepArray = @($records | ForEach-Object { $_ })
$plannedArray = @($plannedSteps | ForEach-Object { $_ })
$sourceInfo = [ordered]@{
    repository = $env:GITHUB_REPOSITORY
    workflow = $env:GITHUB_WORKFLOW
    runId = $env:GITHUB_RUN_ID
    runAttempt = $env:GITHUB_RUN_ATTEMPT
    eventName = $env:GITHUB_EVENT_NAME
    ref = $env:GITHUB_REF
    sha = $env:GITHUB_SHA
    head = (Get-GitCapture @('rev-parse', 'HEAD'))
    branch = (Get-GitCapture @('rev-parse', '--abbrev-ref', 'HEAD'))
    runnerOs = $env:RUNNER_OS
    runnerArch = $env:RUNNER_ARCH
    runnerImage = $env:ImageVersion
}
$resolvedPath = if ($null -ne $resolved) { $resolved.Source } else { $null }

$result = [ordered]@{
    schemaVersion = 1
    status = $status
    exitCode = $exitCode
    startedAtUtc = $startedAt.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
    finishedAtUtc = $finishedAt.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
    durationMs = $runTimer.ElapsedMilliseconds
    cheeseCommand = $Cheese
    resolvedCheese = $resolvedPath
    plannedSteps = $plannedArray
    steps = $stepArray
    failure = $failure
    source = $sourceInfo
    logDirectory = $LogDirectory
    summaryFile = 'summary.md'
}

$summary = [System.Collections.Generic.List[string]]::new()
$summary.Add('# M0 CI · Cheese pipeline result')
$summary.Add('')
$summary.Add("- **Status:** $status")
$summary.Add("- **Exit code:** $exitCode")
$summary.Add("- **Cheese command:** $Cheese")
$summary.Add("- **Resolved:** $resolvedPath")
$summary.Add("- **Commit:** $($sourceInfo.head) · ref $($sourceInfo.ref) · event $($sourceInfo.eventName)")
$summary.Add("- **Runner:** $($sourceInfo.runnerOs)/$($sourceInfo.runnerArch) · image $($sourceInfo.runnerImage)")
$summary.Add("- **Started (UTC):** $($result.startedAtUtc) · **Duration:** $($result.durationMs) ms")
$summary.Add('- **Artifacts:** this directory (logs/, result.json, summary.md, context-*.json)')
$summary.Add('')
$summary.Add('| # | Command | Exit code | Duration (ms) | Log |')
$summary.Add('|---|---|---|---|---|')
foreach ($r in $stepArray) {
    $summary.Add("| $($r.index) | $($r.command) | $($r.exitCode) | $($r.durationMs) | $($r.log) |")
}
if ($null -ne $failure) {
    $summary.Add('')
    $summary.Add("**Failure:** stage $($failure.stage) · step $($failure.step) · exit $($failure.exitCode) · log $($failure.log)")
    $summary.Add('')
    $summary.Add($failure.message)
}

$resultPath = Join-Path $logRoot 'result.json'
$summaryPath = Join-Path $logRoot 'summary.md'
try {
    $result | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $resultPath -Encoding utf8
    Set-Content -LiteralPath $summaryPath -Value ($summary -join "`n") -Encoding utf8
    if (-not [string]::IsNullOrWhiteSpace($env:GITHUB_STEP_SUMMARY)) {
        Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value (($summary -join "`n") + "`n") -Encoding utf8
    }
}
catch {
    Write-Host "::error title=CI evidence write failed::$_"
    if ($exitCode -eq 0) { $exitCode = 1 }
    $status = 'failed'
}

if ($status -eq 'failed') {
    Write-Host ("[Invoke-CheesePipeline] FAILED · exit={0} · step={1}" -f $exitCode, $(if ($null -ne $failure) { $failure.step } else { 'evidence' }))
    Write-Host ("[Invoke-CheesePipeline] result: {0}" -f $resultPath)
    Write-Host ("[Invoke-CheesePipeline] failure log: {0}" -f (Join-Path $logRoot ($(if ($null -ne $failure -and $null -ne $failure.log) { $failure.log } else { 'summary.md' }))))
}
else {
    Write-Host '[Invoke-CheesePipeline] OK · exit=0'
    Write-Host ("[Invoke-CheesePipeline] summary: {0}" -f $summaryPath)
}

exit $exitCode
