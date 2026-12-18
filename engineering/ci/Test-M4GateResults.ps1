#Requires -Version 7.2
<#
.SYNOPSIS
  M4 Intelligence CI gate summary: parse cargo logs and assert the expected test baseline.

.DESCRIPTION
  Reads logs produced by .github/workflows/m4-intelligence.yml:
    01-check.log, 02-test.log, 03-build-all.log, 04-ffi-test.log,
    05-fmt.log, 06-workflow-test-support.log, 07-cli.log
  Asserts:
    - workspace tests: >= 640 passed, 0 failed, no non-ok blocks (observed baseline 640/0/2, 92 blocks)
    - FFI --features test-support: >= 24 passed, 0 failed (observed 24/0/0)
    - kitx-workflow --features test-support: >= 104 passed, 0 failed and the AllowAllBroker gate test passed
    - kitx-cli workflow suites --lib --test workflow_cli --test workflow_scenario_cli: >= 31 passed, 0 failed
    - check/build logs contain cargo Finished lines and fmt log exists
  Writes gate-summary.json/.md and exits 1 on any failure.

.PARAMETER LogDirectory
  Directory with the seven log files (default artifacts/m4-intelligence/logs).
.PARAMETER OutputDirectory
  Directory for gate-summary.json/.md (default artifacts/m4-intelligence).
#>
[CmdletBinding()]
param(
    [string]$LogDirectory = 'artifacts/m4-intelligence/logs',
    [string]$OutputDirectory = 'artifacts/m4-intelligence'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$logsDir = [System.IO.Path]::GetFullPath($LogDirectory, $repoRoot)
$outDir = [System.IO.Path]::GetFullPath($OutputDirectory, $repoRoot)
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

$script:checks = [System.Collections.Generic.List[object]]::new()
$script:failures = [System.Collections.Generic.List[string]]::new()

function Add-Check {
    param([string]$Name, [bool]$Condition, [string]$Detail = '')
    [void]$script:checks.Add([ordered]@{ name = $Name; ok = [bool]$Condition; detail = $Detail })
    if ($Condition) {
        Write-Host "PASS  $Name"
    }
    else {
        Write-Host "FAIL  $Name :: $Detail"
        [void]$script:failures.Add("$Name :: $Detail")
    }
}

function Measure-TestLog {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return [pscustomobject]@{ exists = $false; blocks = 0; passed = 0; failed = 0; ignored = 0; badBlocks = 0; text = '' }
    }
    $text = Get-Content -Raw -LiteralPath $Path
    if ($null -eq $text) { $text = '' }
    $found = [regex]::Matches($text, '(?m)^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored;')
    $blocks = 0
    $passed = 0
    $failed = 0
    $ignored = 0
    $badBlocks = 0
    foreach ($match in $found) {
        $blocks++
        if ($match.Groups[1].Value -ne 'ok') { $badBlocks++ }
        $passed += [int]$match.Groups[2].Value
        $failed += [int]$match.Groups[3].Value
        $ignored += [int]$match.Groups[4].Value
    }
    return [pscustomobject]@{ exists = $true; blocks = $blocks; passed = $passed; failed = $failed; ignored = $ignored; badBlocks = $badBlocks; text = $text }
}

$workspacePath = Join-Path $logsDir '02-test.log'
$ffiPath = Join-Path $logsDir '04-ffi-test.log'
$workflowPath = Join-Path $logsDir '06-workflow-test-support.log'
$cliPath = Join-Path $logsDir '07-cli.log'
$workspace = Measure-TestLog $workspacePath
$ffi = Measure-TestLog $ffiPath
$workflowFeature = Measure-TestLog $workflowPath
$cli = Measure-TestLog $cliPath

$workspaceOk = $workspace.exists -and $workspace.failed -eq 0 -and $workspace.badBlocks -eq 0 -and $workspace.passed -ge 640
Add-Check 'workspace tests (>=640 passed, 0 failed)' $workspaceOk "exists=$($workspace.exists) blocks=$($workspace.blocks) passed=$($workspace.passed) failed=$($workspace.failed) ignored=$($workspace.ignored) badBlocks=$($workspace.badBlocks)"
$ffiOk = $ffi.exists -and $ffi.failed -eq 0 -and $ffi.badBlocks -eq 0 -and $ffi.passed -ge 24
Add-Check 'FFI test-support tests (>=24 passed, 0 failed)' $ffiOk "exists=$($ffi.exists) blocks=$($ffi.blocks) passed=$($ffi.passed) failed=$($ffi.failed) ignored=$($ffi.ignored) badBlocks=$($ffi.badBlocks)"
$workflowOk = $workflowFeature.exists -and $workflowFeature.failed -eq 0 -and $workflowFeature.badBlocks -eq 0 -and $workflowFeature.passed -ge 104
Add-Check 'kitx-workflow test-support suite (>=104 passed, 0 failed)' $workflowOk "exists=$($workflowFeature.exists) blocks=$($workflowFeature.blocks) passed=$($workflowFeature.passed) failed=$($workflowFeature.failed) ignored=$($workflowFeature.ignored) badBlocks=$($workflowFeature.badBlocks)"

$cliOk = $cli.exists -and $cli.failed -eq 0 -and $cli.badBlocks -eq 0 -and $cli.passed -ge 31
Add-Check 'kitx-cli workflow suites (>=31 passed, 0 failed)' $cliOk "exists=$($cli.exists) blocks=$($cli.blocks) passed=$($cli.passed) failed=$($cli.failed) ignored=$($cli.ignored) badBlocks=$($cli.badBlocks)"

$allowAllTest = 'test ports::tests::allow_all_broker_is_test_only_and_keeps_its_semantics ... ok'
$hasAllowAllTest = $workflowFeature.text.Contains($allowAllTest)
Add-Check 'AllowAllBroker test-support gate test passed' $hasAllowAllTest 'expected allow_all_broker_is_test_only_and_keeps_its_semantics line not found in 06-workflow-test-support.log'

$checkLogPath = Join-Path $logsDir '01-check.log'
$buildLogPath = Join-Path $logsDir '03-build-all.log'
$fmtLogPath = Join-Path $logsDir '05-fmt.log'
$checkText = ''
if (Test-Path -LiteralPath $checkLogPath) { $checkText = Get-Content -Raw -LiteralPath $checkLogPath }
if ($null -eq $checkText) { $checkText = '' }
$buildText = ''
if (Test-Path -LiteralPath $buildLogPath) { $buildText = Get-Content -Raw -LiteralPath $buildLogPath }
if ($null -eq $buildText) { $buildText = '' }
$checkOk = $checkText.Contains('Finished')
$buildOk = $buildText.Contains('Finished')
$fmtOk = Test-Path -LiteralPath $fmtLogPath -PathType Leaf
Add-Check 'check log has cargo Finished line' $checkOk 'expected Finished in 01-check.log'
Add-Check 'build-all log has cargo Finished line' $buildOk 'expected Finished in 03-build-all.log'
Add-Check 'fmt check log exists (exit 0 checked by workflow step)' $fmtOk 'missing 05-fmt.log'

$status = if ($script:failures.Count -eq 0) { 'pass' } else { 'fail' }
$suites = @(
    [ordered]@{ name = 'workspace'; log = 'logs/02-test.log'; blocks = $workspace.blocks; passed = $workspace.passed; failed = $workspace.failed; ignored = $workspace.ignored; minimumPassed = 640; ok = $workspaceOk }
    [ordered]@{ name = 'ffi-test-support'; log = 'logs/04-ffi-test.log'; blocks = $ffi.blocks; passed = $ffi.passed; failed = $ffi.failed; ignored = $ffi.ignored; minimumPassed = 24; ok = $ffiOk }
    [ordered]@{ name = 'workflow-test-support'; log = 'logs/06-workflow-test-support.log'; blocks = $workflowFeature.blocks; passed = $workflowFeature.passed; failed = $workflowFeature.failed; ignored = $workflowFeature.ignored; minimumPassed = 104; ok = $workflowOk }
    [ordered]@{ name = 'cli-workflow'; log = 'logs/07-cli.log'; blocks = $cli.blocks; passed = $cli.passed; failed = $cli.failed; ignored = $cli.ignored; minimumPassed = 31; ok = $cliOk }
)
$summary = [ordered]@{
    schemaVersion = 1
    generatedAtUtc = [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
    status = $status
    commit = $env:GITHUB_SHA
    checkCount = $script:checks.Count
    passedChecks = @($script:checks | Where-Object { $_.ok -eq $true }).Count
    failures = @($script:failures)
    checks = @($script:checks)
    suites = $suites
    allowAllBrokerGateTest = $hasAllowAllTest
    logs = [ordered]@{ check = 'logs/01-check.log'; workspaceTest = 'logs/02-test.log'; buildAll = 'logs/03-build-all.log'; ffiTest = 'logs/04-ffi-test.log'; fmt = 'logs/05-fmt.log'; workflowTestSupport = 'logs/06-workflow-test-support.log'; cli = 'logs/07-cli.log' }
}
$summaryJsonPath = Join-Path $outDir 'gate-summary.json'
$summaryMdPath = Join-Path $outDir 'gate-summary.md'
$summary | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $summaryJsonPath -Encoding utf8

$md = [System.Collections.Generic.List[string]]::new()
$md.Add('# M4 Intelligence CI gate summary')
$md.Add('')
$md.Add("- **Status:** $status  ")
$md.Add("- **Checks:** $(@($script:checks | Where-Object { $_.ok -eq $true }).Count) / $($script:checks.Count) passed  ")
$md.Add("- **Commit:** $env:GITHUB_SHA")
$md.Add('')
$md.Add('| Suite | blocks | passed | failed | ignored | minimumPassed | ok |')
$md.Add('|---|---:|---:|---:|---:|---:|---|')
foreach ($s in $suites) { $md.Add("| $($s.name) | $($s.blocks) | $($s.passed) | $($s.failed) | $($s.ignored) | $($s.minimumPassed) | $($s.ok) |") }
$md.Add('')
$md.Add("- AllowAllBroker test-support gate test passed: **$hasAllowAllTest**")
if ($script:failures.Count -gt 0) {
    $md.Add('')
    $md.Add("## Failures ($($script:failures.Count))")
    $md.Add('')
    foreach ($f in $script:failures) { $md.Add("- $f") }
}
$md.Add('')
Set-Content -LiteralPath $summaryMdPath -Value ($md -join [Environment]::NewLine) -Encoding utf8
if (-not [string]::IsNullOrWhiteSpace($env:GITHUB_STEP_SUMMARY)) {
    Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value (($md -join [Environment]::NewLine) + [Environment]::NewLine) -Encoding utf8
}

Write-Host ("M4 gate summary: status=$status checks=$(@($script:checks | Where-Object { $_.ok -eq $true }).Count)/$($script:checks.Count) workspace=$($workspace.passed)/$($workspace.failed)/$($workspace.ignored) ffi=$($ffi.passed)/$($ffi.failed)/$($ffi.ignored) workflowFeature=$($workflowFeature.passed)/$($workflowFeature.failed)/$($workflowFeature.ignored) cli=$($cli.passed)/$($cli.failed)/$($cli.ignored)")
Write-Host "Summary: $summaryJsonPath"
if ($script:failures.Count -gt 0) {
    Write-Host "::error title=M4 gate summary failed::$($script:failures.Count) check(s) failed"
    exit 1
}
Write-Host 'M4 gate summary: PASS'
exit 0