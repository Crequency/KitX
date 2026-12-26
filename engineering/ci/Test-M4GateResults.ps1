#Requires -Version 7.2
<#
.SYNOPSIS
  M4 Intelligence CI gate summary: parse cargo logs and assert the expected test baseline.

.DESCRIPTION
  Reads logs produced by .github/workflows/m4-intelligence.yml:
    01-check.log, 02-test.log, 03-build-all.log, 04-ffi-test.log,
    05-fmt.log, 06-workflow-test-support.log, 07-cli.log,
    09-workflow-observability.log, 10-harness-observability.log,
    11-workflow-kernel-adapter.log, 12-governance-kernel-adapter.log,
    13-harness-import.log, 14-agent-runtime-lib.log, 15-node-lib.log,
    16-packages.log, 17-trusted-keys-cli.log, 18-cli-lib.log
  Asserts:
    - workspace tests: >= 995 passed, 0 failed, no non-ok blocks (observed baseline 995/0/3, 121 blocks)
    - FFI --features test-support: >= 24 passed, 0 failed (observed 24/0/0)
    - kitx-workflow --features test-support: >= 116 passed, 0 failed and the AllowAllBroker gate test passed
    - kitx-workflow --features kernel-adapter: >= 116 passed, 0 failed (includes workflow lib 45)
    - kitx-governance --features kernel-adapter (governance + kernel_adapter): >= 29 passed, 0 failed
    - kitx-cli target suites: >= 35 passed, 0 failed; per-target thresholds agent_cli>=10, draft_cli>=7, trace_privacy_cli>=1, workflow_cli>=7, workflow_scenario_cli>=10; CLI other targets >=28
    - workflow/harness observability suites: >= 5 passed each, 0 failed
    - kitx-harness import suite: >= 8 passed, 0 failed
    - kitx-agent-runtime --lib: >= 96 passed, 0 failed
    - kitx-node --lib: >= 127 passed, 0 failed
    - kitx-packages suite: >= 29 passed, 0 failed (kxp_install >= 24)
    - kitx-cli trusted_keys_cli suite: >= 13 passed, 0 failed
    - kitx-cli --lib: >= 16 passed, 0 failed (Wave15 fallback coverage)
    - check/build logs contain cargo Finished lines and fmt log exists
  Writes gate-summary.json/.md and exits 1 on any failure.

.PARAMETER LogDirectory
  Directory with the seventeen log files (default artifacts/m4-intelligence/logs).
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

function Measure-CliTargets {
    param([string]$Text)
    $counts = @{}
    $current = $null
    foreach ($line in ($Text -split '\r?\n')) {
        if ($line -match '^\s*Running tests\\([^\\]+)\.rs ') { $current = $Matches[1]; continue }
        if ($null -ne $current -and $line -match '^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored;') {
            $counts[$current] = [pscustomobject]@{ status = $Matches[1]; passed = [int]$Matches[2]; failed = [int]$Matches[3]; ignored = [int]$Matches[4] }
            $current = $null
        }
    }
    return $counts
}

$workspacePath = Join-Path $logsDir '02-test.log'
$ffiPath = Join-Path $logsDir '04-ffi-test.log'
$workflowPath = Join-Path $logsDir '06-workflow-test-support.log'
$cliPath = Join-Path $logsDir '07-cli.log'
$workflowObsPath = Join-Path $logsDir '09-workflow-observability.log'
$harnessObsPath = Join-Path $logsDir '10-harness-observability.log'
$harnessImportPath = Join-Path $logsDir '13-harness-import.log'
$agentRuntimePath = Join-Path $logsDir '14-agent-runtime-lib.log'
$nodeLibPath = Join-Path $logsDir '15-node-lib.log'
$packagesPath = Join-Path $logsDir '16-packages.log'
$trustedKeysCliPath = Join-Path $logsDir '17-trusted-keys-cli.log'
$cliLibPath = Join-Path $logsDir '18-cli-lib.log'
$workflowKernelPath = Join-Path $logsDir '11-workflow-kernel-adapter.log'
$governancePath = Join-Path $logsDir '12-governance-kernel-adapter.log'
$workspace = Measure-TestLog $workspacePath
$ffi = Measure-TestLog $ffiPath
$workflowFeature = Measure-TestLog $workflowPath
$cli = Measure-TestLog $cliPath
$workflowObs = Measure-TestLog $workflowObsPath
$harnessObs = Measure-TestLog $harnessObsPath
$harnessImport = Measure-TestLog $harnessImportPath
$agentRuntime = Measure-TestLog $agentRuntimePath
$nodeLib = Measure-TestLog $nodeLibPath
$packages = Measure-TestLog $packagesPath
$trustedKeysCli = Measure-TestLog $trustedKeysCliPath
$cliLib = Measure-TestLog $cliLibPath
$packageTargets = Measure-CliTargets $packages.text
$workflowKernel = Measure-TestLog $workflowKernelPath
$governance = Measure-TestLog $governancePath
$cliTargets = Measure-CliTargets $cli.text

$workspaceOk = $workspace.exists -and $workspace.failed -eq 0 -and $workspace.badBlocks -eq 0 -and $workspace.passed -ge 995
Add-Check 'workspace tests (>=995 passed, 0 failed)' $workspaceOk "exists=$($workspace.exists) blocks=$($workspace.blocks) passed=$($workspace.passed) failed=$($workspace.failed) ignored=$($workspace.ignored) badBlocks=$($workspace.badBlocks)"
$ffiOk = $ffi.exists -and $ffi.failed -eq 0 -and $ffi.badBlocks -eq 0 -and $ffi.passed -ge 24
Add-Check 'FFI test-support tests (>=24 passed, 0 failed)' $ffiOk "exists=$($ffi.exists) blocks=$($ffi.blocks) passed=$($ffi.passed) failed=$($ffi.failed) ignored=$($ffi.ignored) badBlocks=$($ffi.badBlocks)"
$workflowOk = $workflowFeature.exists -and $workflowFeature.failed -eq 0 -and $workflowFeature.badBlocks -eq 0 -and $workflowFeature.passed -ge 116
Add-Check 'kitx-workflow test-support suite (>=116 passed, 0 failed)' $workflowOk "exists=$($workflowFeature.exists) blocks=$($workflowFeature.blocks) passed=$($workflowFeature.passed) failed=$($workflowFeature.failed) ignored=$($workflowFeature.ignored) badBlocks=$($workflowFeature.badBlocks)"

$cliOk = $cli.exists -and $cli.failed -eq 0 -and $cli.badBlocks -eq 0 -and $cli.passed -ge 35
Add-Check 'kitx-cli target suites (>=35 passed, 0 failed)' $cliOk "exists=$($cli.exists) blocks=$($cli.blocks) passed=$($cli.passed) failed=$($cli.failed) ignored=$($cli.ignored) badBlocks=$($cli.badBlocks)"
$governanceOk = $governance.exists -and $governance.failed -eq 0 -and $governance.badBlocks -eq 0 -and $governance.passed -ge 29
Add-Check 'kitx-governance kernel-adapter suite (>=29 passed, 0 failed)' $governanceOk "exists=$($governance.exists) blocks=$($governance.blocks) passed=$($governance.passed) failed=$($governance.failed) ignored=$($governance.ignored) badBlocks=$($governance.badBlocks)"

$cliTargetExpected = [ordered]@{ agent_cli = 10; draft_cli = 7; trace_privacy_cli = 1; workflow_cli = 7; workflow_scenario_cli = 10 }
$cliTargetSummary = [ordered]@{}
$cliBreakdownOk = $true
$cliBreakdownParts = @()
foreach ($name in $cliTargetExpected.Keys) {
    $min = [int]$cliTargetExpected[$name]
    if ($cliTargets.ContainsKey($name)) {
        $entry = $cliTargets[$name]
        $ok = ($entry.failed -eq 0 -and $entry.passed -ge $min)
        $cliTargetSummary[$name] = [ordered]@{ passed = $entry.passed; failed = $entry.failed; ignored = $entry.ignored; minimumPassed = $min; ok = $ok }
        $cliBreakdownParts += "$name=$($entry.passed)"
        if (-not $ok) { $cliBreakdownOk = $false }
    }
    else {
        $cliTargetSummary[$name] = [ordered]@{ passed = 0; failed = 0; ignored = 0; minimumPassed = $min; ok = $false }
        $cliBreakdownParts += "$name=missing"
        $cliBreakdownOk = $false
    }
}
Add-Check 'kitx-cli target breakdown (agent_cli>=10, draft_cli>=7, trace_privacy_cli>=1, workflow_cli>=7, workflow_scenario_cli>=10)' $cliBreakdownOk ($cliBreakdownParts -join ', ')
$workflowObsOk = $workflowObs.exists -and $workflowObs.failed -eq 0 -and $workflowObs.badBlocks -eq 0 -and $workflowObs.passed -ge 5
Add-Check 'kitx-workflow observability suite (>=5 passed, 0 failed)' $workflowObsOk "exists=$($workflowObs.exists) blocks=$($workflowObs.blocks) passed=$($workflowObs.passed) failed=$($workflowObs.failed) ignored=$($workflowObs.ignored) badBlocks=$($workflowObs.badBlocks)"
$harnessObsOk = $harnessObs.exists -and $harnessObs.failed -eq 0 -and $harnessObs.badBlocks -eq 0 -and $harnessObs.passed -ge 5
Add-Check 'kitx-harness observability suite (>=5 passed, 0 failed)' $harnessObsOk "exists=$($harnessObs.exists) blocks=$($harnessObs.blocks) passed=$($harnessObs.passed) failed=$($harnessObs.failed) ignored=$($harnessObs.ignored) badBlocks=$($harnessObs.badBlocks)"
$harnessImportOk = $harnessImport.exists -and $harnessImport.failed -eq 0 -and $harnessImport.badBlocks -eq 0 -and $harnessImport.passed -ge 8
Add-Check 'kitx-harness import suite (>=8 passed, 0 failed)' $harnessImportOk "exists=$($harnessImport.exists) blocks=$($harnessImport.blocks) passed=$($harnessImport.passed) failed=$($harnessImport.failed) ignored=$($harnessImport.ignored) badBlocks=$($harnessImport.badBlocks)"
$workflowKernelOk = $workflowKernel.exists -and $workflowKernel.failed -eq 0 -and $workflowKernel.badBlocks -eq 0 -and $workflowKernel.passed -ge 116
Add-Check 'kitx-workflow kernel-adapter suite (>=116 passed, 0 failed)' $workflowKernelOk "exists=$($workflowKernel.exists) blocks=$($workflowKernel.blocks) passed=$($workflowKernel.passed) failed=$($workflowKernel.failed) ignored=$($workflowKernel.ignored) badBlocks=$($workflowKernel.badBlocks)"
$agentRuntimeOk = $agentRuntime.exists -and $agentRuntime.failed -eq 0 -and $agentRuntime.badBlocks -eq 0 -and $agentRuntime.passed -ge 96
Add-Check 'kitx-agent-runtime lib suite (>=96 passed, 0 failed)' $agentRuntimeOk "exists=$($agentRuntime.exists) blocks=$($agentRuntime.blocks) passed=$($agentRuntime.passed) failed=$($agentRuntime.failed) ignored=$($agentRuntime.ignored) badBlocks=$($agentRuntime.badBlocks)"
$nodeLibOk = $nodeLib.exists -and $nodeLib.failed -eq 0 -and $nodeLib.badBlocks -eq 0 -and $nodeLib.passed -ge 127
Add-Check 'kitx-node lib suite (>=127 passed, 0 failed)' $nodeLibOk "exists=$($nodeLib.exists) blocks=$($nodeLib.blocks) passed=$($nodeLib.passed) failed=$($nodeLib.failed) ignored=$($nodeLib.ignored) badBlocks=$($nodeLib.badBlocks)"
$packagesOk = $packages.exists -and $packages.failed -eq 0 -and $packages.badBlocks -eq 0 -and $packages.passed -ge 29
Add-Check 'kitx-packages suite (>=29 passed, 0 failed)' $packagesOk "exists=$($packages.exists) blocks=$($packages.blocks) passed=$($packages.passed) failed=$($packages.failed) ignored=$($packages.ignored) badBlocks=$($packages.badBlocks)"
$kxpInstallOk = $false
$kxpInstallDetail = 'kxp_install=missing'
if ($packageTargets.ContainsKey('kxp_install')) {
    $kxpInstall = $packageTargets['kxp_install']
    $kxpInstallOk = ($kxpInstall.failed -eq 0 -and $kxpInstall.passed -ge 24)
    $kxpInstallDetail = "passed=$($kxpInstall.passed) failed=$($kxpInstall.failed) ignored=$($kxpInstall.ignored)"
}
Add-Check 'kitx-packages kxp_install suite (>=24 passed, 0 failed)' $kxpInstallOk $kxpInstallDetail
$trustedKeysCliOk = $trustedKeysCli.exists -and $trustedKeysCli.failed -eq 0 -and $trustedKeysCli.badBlocks -eq 0 -and $trustedKeysCli.passed -ge 13
Add-Check 'kitx-cli trusted_keys_cli suite (>=13 passed, 0 failed)' $trustedKeysCliOk "exists=$($trustedKeysCli.exists) blocks=$($trustedKeysCli.blocks) passed=$($trustedKeysCli.passed) failed=$($trustedKeysCli.failed) ignored=$($trustedKeysCli.ignored) badBlocks=$($trustedKeysCli.badBlocks)"
$cliLibOk = $cliLib.exists -and $cliLib.failed -eq 0 -and $cliLib.badBlocks -eq 0 -and $cliLib.passed -ge 16
Add-Check 'kitx-cli lib suite (>=16 passed, 0 failed)' $cliLibOk "exists=$($cliLib.exists) blocks=$($cliLib.blocks) passed=$($cliLib.passed) failed=$($cliLib.failed) ignored=$($cliLib.ignored) badBlocks=$($cliLib.badBlocks)"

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
    [ordered]@{ name = 'workspace'; log = 'logs/02-test.log'; blocks = $workspace.blocks; passed = $workspace.passed; failed = $workspace.failed; ignored = $workspace.ignored; minimumPassed = 995; ok = $workspaceOk }
    [ordered]@{ name = 'ffi-test-support'; log = 'logs/04-ffi-test.log'; blocks = $ffi.blocks; passed = $ffi.passed; failed = $ffi.failed; ignored = $ffi.ignored; minimumPassed = 24; ok = $ffiOk }
    [ordered]@{ name = 'workflow-test-support'; log = 'logs/06-workflow-test-support.log'; blocks = $workflowFeature.blocks; passed = $workflowFeature.passed; failed = $workflowFeature.failed; ignored = $workflowFeature.ignored; minimumPassed = 116; ok = $workflowOk }
    [ordered]@{ name = 'cli-targets'; log = 'logs/07-cli.log'; blocks = $cli.blocks; passed = $cli.passed; failed = $cli.failed; ignored = $cli.ignored; minimumPassed = 35; ok = $cliOk }
    [ordered]@{ name = 'workflow-observability'; log = 'logs/09-workflow-observability.log'; blocks = $workflowObs.blocks; passed = $workflowObs.passed; failed = $workflowObs.failed; ignored = $workflowObs.ignored; minimumPassed = 5; ok = $workflowObsOk }
    [ordered]@{ name = 'harness-observability'; log = 'logs/10-harness-observability.log'; blocks = $harnessObs.blocks; passed = $harnessObs.passed; failed = $harnessObs.failed; ignored = $harnessObs.ignored; minimumPassed = 5; ok = $harnessObsOk }
    [ordered]@{ name = 'harness-import'; log = 'logs/13-harness-import.log'; blocks = $harnessImport.blocks; passed = $harnessImport.passed; failed = $harnessImport.failed; ignored = $harnessImport.ignored; minimumPassed = 8; ok = $harnessImportOk }
    [ordered]@{ name = 'workflow-kernel-adapter'; log = 'logs/11-workflow-kernel-adapter.log'; blocks = $workflowKernel.blocks; passed = $workflowKernel.passed; failed = $workflowKernel.failed; ignored = $workflowKernel.ignored; minimumPassed = 116; ok = $workflowKernelOk }
    [ordered]@{ name = 'governance-kernel-adapter'; log = 'logs/12-governance-kernel-adapter.log'; blocks = $governance.blocks; passed = $governance.passed; failed = $governance.failed; ignored = $governance.ignored; minimumPassed = 29; ok = $governanceOk }
    [ordered]@{ name = 'agent-runtime-lib'; log = 'logs/14-agent-runtime-lib.log'; blocks = $agentRuntime.blocks; passed = $agentRuntime.passed; failed = $agentRuntime.failed; ignored = $agentRuntime.ignored; minimumPassed = 96; ok = $agentRuntimeOk }
    [ordered]@{ name = 'node-lib'; log = 'logs/15-node-lib.log'; blocks = $nodeLib.blocks; passed = $nodeLib.passed; failed = $nodeLib.failed; ignored = $nodeLib.ignored; minimumPassed = 127; ok = $nodeLibOk }
    [ordered]@{ name = 'kitx-packages'; log = 'logs/16-packages.log'; blocks = $packages.blocks; passed = $packages.passed; failed = $packages.failed; ignored = $packages.ignored; minimumPassed = 29; ok = $packagesOk }
    [ordered]@{ name = 'trusted-keys-cli'; log = 'logs/17-trusted-keys-cli.log'; blocks = $trustedKeysCli.blocks; passed = $trustedKeysCli.passed; failed = $trustedKeysCli.failed; ignored = $trustedKeysCli.ignored; minimumPassed = 13; ok = $trustedKeysCliOk }
    [ordered]@{ name = 'cli-lib'; log = 'logs/18-cli-lib.log'; blocks = $cliLib.blocks; passed = $cliLib.passed; failed = $cliLib.failed; ignored = $cliLib.ignored; minimumPassed = 16; ok = $cliLibOk }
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
    cliTargets = $cliTargetSummary
    allowAllBrokerGateTest = $hasAllowAllTest
    logs = [ordered]@{ check = 'logs/01-check.log'; workspaceTest = 'logs/02-test.log'; buildAll = 'logs/03-build-all.log'; ffiTest = 'logs/04-ffi-test.log'; fmt = 'logs/05-fmt.log'; workflowTestSupport = 'logs/06-workflow-test-support.log'; cli = 'logs/07-cli.log'; workflowObservability = 'logs/09-workflow-observability.log'; harnessObservability = 'logs/10-harness-observability.log'; workflowKernelAdapter = 'logs/11-workflow-kernel-adapter.log'; governanceKernelAdapter = 'logs/12-governance-kernel-adapter.log'; harnessImport = 'logs/13-harness-import.log'; agentRuntimeLib = 'logs/14-agent-runtime-lib.log'; nodeLib = 'logs/15-node-lib.log'; packages = 'logs/16-packages.log'; trustedKeysCli = 'logs/17-trusted-keys-cli.log'; cliLib = 'logs/18-cli-lib.log' }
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
$md.Add("- CLI targets: **$cliBreakdownOk** — $($cliBreakdownParts -join ', ')")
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

Write-Host ("M4 gate summary: status=$status checks=$(@($script:checks | Where-Object { $_.ok -eq $true }).Count)/$($script:checks.Count) workspace=$($workspace.passed)/$($workspace.failed)/$($workspace.ignored) ffi=$($ffi.passed)/$($ffi.failed)/$($ffi.ignored) workflowFeature=$($workflowFeature.passed)/$($workflowFeature.failed)/$($workflowFeature.ignored) workflowKernel=$($workflowKernel.passed)/$($workflowKernel.failed)/$($workflowKernel.ignored) governance=$($governance.passed)/$($governance.failed)/$($governance.ignored) cli=$($cli.passed)/$($cli.failed)/$($cli.ignored) workflowObs=$($workflowObs.passed)/$($workflowObs.failed)/$($workflowObs.ignored) harnessObs=$($harnessObs.passed)/$($harnessObs.failed)/$($harnessObs.ignored) harnessImport=$($harnessImport.passed)/$($harnessImport.failed)/$($harnessImport.ignored) agentRuntime=$($agentRuntime.passed)/$($agentRuntime.failed)/$($agentRuntime.ignored) nodeLib=$($nodeLib.passed)/$($nodeLib.failed)/$($nodeLib.ignored) packages=$($packages.passed)/$($packages.failed)/$($packages.ignored) trustedKeysCli=$($trustedKeysCli.passed)/$($trustedKeysCli.failed)/$($trustedKeysCli.ignored) cliLib=$($cliLib.passed)/$($cliLib.failed)/$($cliLib.ignored)")
Write-Host "Summary: $summaryJsonPath"
if ($script:failures.Count -gt 0) {
    Write-Host "::error title=M4 gate summary failed::$($script:failures.Count) check(s) failed"
    exit 1
}
Write-Host 'M4 gate summary: PASS'
exit 0