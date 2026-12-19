#Requires -Version 7.2
<#
.SYNOPSIS
  M3 Network CI gate summary: parse cargo logs and assert the expected test baseline.

.DESCRIPTION
  Reads logs produced by .github/workflows/m3-network.yml:
    01-check.log, 02-test.log, 03-build-all.log, 04-ffi-test.log,
    05-fmt.log, 06-node-cli.log, 07-network.log, 08-discovery-live.log,
    09-multi-node-live.log, 10-discovery-remote-live.log
  Asserts:
    - workspace tests: >= 691 passed, 0 failed, no non-ok blocks (observed baseline 691/0/2, 100 blocks)
    - FFI --features test-support: >= 24 passed, 0 failed (observed 24/0/0)
    - kitx-node + kitx-cli suite: >= 81 passed, 0 failed and both loopback e2e names passed
    - kitx-network: >= 104 passed, 0 failed
    - single-host live suites m3_discovery_live / m3_multi_node_live / m3_discovery_remote_live: each >= 1 passed, 0 failed; expected test names and snapshot endpoint evidence present
    - check/build logs contain cargo Finished lines and fmt log exists
  Scope: the live suites cover a single-host discovery API + integrated library demo + independent remote-call demo only; they do not establish roadmap M3 acceptance or CLI automatic discovery dialing.
  Writes gate-summary.json/.md and exits 1 on any failure.

.PARAMETER LogDirectory
  Directory with the ten log files (default artifacts/m3-network/logs).
.PARAMETER OutputDirectory
  Directory for gate-summary.json/.md (default artifacts/m3-network).
#>
[CmdletBinding()]
param(
    [string]$LogDirectory = 'artifacts/m3-network/logs',
    [string]$OutputDirectory = 'artifacts/m3-network'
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
$nodeCliPath = Join-Path $logsDir '06-node-cli.log'
$networkPath = Join-Path $logsDir '07-network.log'
$discoveryLivePath = Join-Path $logsDir '08-discovery-live.log'
$multiNodeLivePath = Join-Path $logsDir '09-multi-node-live.log'
$discoveryRemoteLivePath = Join-Path $logsDir '10-discovery-remote-live.log'
$workspace = Measure-TestLog $workspacePath
$ffi = Measure-TestLog $ffiPath
$nodeCli = Measure-TestLog $nodeCliPath
$network = Measure-TestLog $networkPath
$discoveryLive = Measure-TestLog $discoveryLivePath
$multiNodeLive = Measure-TestLog $multiNodeLivePath
$discoveryRemoteLive = Measure-TestLog $discoveryRemoteLivePath

$workspaceOk = $workspace.exists -and $workspace.failed -eq 0 -and $workspace.badBlocks -eq 0 -and $workspace.passed -ge 691
Add-Check 'workspace tests (>=691 passed, 0 failed)' $workspaceOk "exists=$($workspace.exists) blocks=$($workspace.blocks) passed=$($workspace.passed) failed=$($workspace.failed) ignored=$($workspace.ignored) badBlocks=$($workspace.badBlocks)"
$ffiOk = $ffi.exists -and $ffi.failed -eq 0 -and $ffi.badBlocks -eq 0 -and $ffi.passed -ge 24
Add-Check 'FFI test-support tests (>=24 passed, 0 failed)' $ffiOk "exists=$($ffi.exists) blocks=$($ffi.blocks) passed=$($ffi.passed) failed=$($ffi.failed) ignored=$($ffi.ignored) badBlocks=$($ffi.badBlocks)"
$nodeCliOk = $nodeCli.exists -and $nodeCli.failed -eq 0 -and $nodeCli.badBlocks -eq 0 -and $nodeCli.passed -ge 81
Add-Check 'kitx-node + kitx-cli suite (>=81 passed, 0 failed)' $nodeCliOk "exists=$($nodeCli.exists) blocks=$($nodeCli.blocks) passed=$($nodeCli.passed) failed=$($nodeCli.failed) ignored=$($nodeCli.ignored) badBlocks=$($nodeCli.badBlocks)"
$networkOk = $network.exists -and $network.failed -eq 0 -and $network.badBlocks -eq 0 -and $network.passed -ge 104
Add-Check 'kitx-network suite (>=104 passed, 0 failed)' $networkOk "exists=$($network.exists) blocks=$($network.blocks) passed=$($network.passed) failed=$($network.failed) ignored=$($network.ignored) badBlocks=$($network.badBlocks)"
$discoveryLiveOk = $discoveryLive.exists -and $discoveryLive.failed -eq 0 -and $discoveryLive.badBlocks -eq 0 -and $discoveryLive.passed -ge 1
Add-Check 'm3_discovery_live single-host UDP discovery (>=1 passed, 0 failed)' $discoveryLiveOk "exists=$($discoveryLive.exists) blocks=$($discoveryLive.blocks) passed=$($discoveryLive.passed) failed=$($discoveryLive.failed) ignored=$($discoveryLive.ignored) badBlocks=$($discoveryLive.badBlocks)"
$multiNodeLiveOk = $multiNodeLive.exists -and $multiNodeLive.failed -eq 0 -and $multiNodeLive.badBlocks -eq 0 -and $multiNodeLive.passed -ge 1
Add-Check 'm3_multi_node_live remote-call demo (>=1 passed, 0 failed)' $multiNodeLiveOk "exists=$($multiNodeLive.exists) blocks=$($multiNodeLive.blocks) passed=$($multiNodeLive.passed) failed=$($multiNodeLive.failed) ignored=$($multiNodeLive.ignored) badBlocks=$($multiNodeLive.badBlocks)"
$discoveryRemoteLiveOk = $discoveryRemoteLive.exists -and $discoveryRemoteLive.failed -eq 0 -and $discoveryRemoteLive.badBlocks -eq 0 -and $discoveryRemoteLive.passed -ge 1
Add-Check 'm3_discovery_remote_live integrated library demo (>=1 passed, 0 failed)' $discoveryRemoteLiveOk "exists=$($discoveryRemoteLive.exists) blocks=$($discoveryRemoteLive.blocks) passed=$($discoveryRemoteLive.passed) failed=$($discoveryRemoteLive.failed) ignored=$($discoveryRemoteLive.ignored) badBlocks=$($discoveryRemoteLive.badBlocks)"

$cliE2e = 'test cli_node_listen_accepts_ephemeral_loopback_handshake_and_signed_cancel ... ok'
$nodeE2e = 'test listener_granted_camera_call_and_resource_download_succeed ... ok'
$hasCliE2e = $nodeCli.text.Contains($cliE2e)
$hasNodeE2e = $nodeCli.text.Contains($nodeE2e)
Add-Check 'loopback e2e: CLI node --listen handshake + signed cancel' $hasCliE2e 'expected test line not found in 06-node-cli.log'
Add-Check 'loopback e2e: NodeListener camera call + resource digest' $hasNodeE2e 'expected test line not found in 06-node-cli.log'

$hasDiscoveryName = $discoveryLive.text.Contains('test two_cli_node_processes_discover_each_other_over_real_udp ...')
$hasMultiNodeName = $multiNodeLive.text.Contains('test m3_two_process_live_system_info_call ...')
$hasDiscoveryRemoteName = $discoveryRemoteLive.text.Contains('test m3_discovery_remote_live_system_info_call ...')
$hasLiveNames = $hasDiscoveryName -and $hasMultiNodeName -and $hasDiscoveryRemoteName
Add-Check 'single-host live test names present (3/3)' $hasLiveNames "discovery=$hasDiscoveryName multiNode=$hasMultiNodeName discoveryRemote=$hasDiscoveryRemoteName"
$hasSnapshotEvidence = $discoveryRemoteLive.text.Contains('dialing discovered endpoint') -and $discoveryRemoteLive.text.Contains('(from DiscoveryRunner::snapshot, not listener stderr)') -and $discoveryRemoteLive.text.Contains('snapshot trust after handshake=verified') -and $discoveryRemoteLive.text.Contains('remote call kitx.system.info@1 OK')
Add-Check 'm3_discovery_remote_live uses DiscoveryRunner snapshot and verified trust' $hasSnapshotEvidence 'expected snapshot dialing / verified / system.info evidence lines in 10-discovery-remote-live.log'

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
    [ordered]@{ name = 'workspace'; log = 'logs/02-test.log'; blocks = $workspace.blocks; passed = $workspace.passed; failed = $workspace.failed; ignored = $workspace.ignored; minimumPassed = 691; ok = $workspaceOk }
    [ordered]@{ name = 'ffi-test-support'; log = 'logs/04-ffi-test.log'; blocks = $ffi.blocks; passed = $ffi.passed; failed = $ffi.failed; ignored = $ffi.ignored; minimumPassed = 24; ok = $ffiOk }
    [ordered]@{ name = 'node-cli-loopback'; log = 'logs/06-node-cli.log'; blocks = $nodeCli.blocks; passed = $nodeCli.passed; failed = $nodeCli.failed; ignored = $nodeCli.ignored; minimumPassed = 81; ok = $nodeCliOk }
    [ordered]@{ name = 'kitx-network'; log = 'logs/07-network.log'; blocks = $network.blocks; passed = $network.passed; failed = $network.failed; ignored = $network.ignored; minimumPassed = 104; ok = $networkOk }
    [ordered]@{ name = 'm3-discovery-live'; log = 'logs/08-discovery-live.log'; blocks = $discoveryLive.blocks; passed = $discoveryLive.passed; failed = $discoveryLive.failed; ignored = $discoveryLive.ignored; minimumPassed = 1; ok = $discoveryLiveOk }
    [ordered]@{ name = 'm3-multi-node-live'; log = 'logs/09-multi-node-live.log'; blocks = $multiNodeLive.blocks; passed = $multiNodeLive.passed; failed = $multiNodeLive.failed; ignored = $multiNodeLive.ignored; minimumPassed = 1; ok = $multiNodeLiveOk }
    [ordered]@{ name = 'm3-discovery-remote-live'; log = 'logs/10-discovery-remote-live.log'; blocks = $discoveryRemoteLive.blocks; passed = $discoveryRemoteLive.passed; failed = $discoveryRemoteLive.failed; ignored = $discoveryRemoteLive.ignored; minimumPassed = 1; ok = $discoveryRemoteLiveOk }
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
    loopbackE2e = [ordered]@{ cli = $hasCliE2e; nodeListener = $hasNodeE2e }
    singleHostLive = [ordered]@{ discovery = $hasDiscoveryName; multiNode = $hasMultiNodeName; discoveryRemote = $hasDiscoveryRemoteName; snapshotEndpointEvidence = $hasSnapshotEvidence }
    scope = 'Single-host loopback discovery API + integrated library demo + independent remote-call demo only; NOT roadmap M3 acceptance; CLI automatic discovery dialing is not implemented.'
    logs = [ordered]@{ check = 'logs/01-check.log'; workspaceTest = 'logs/02-test.log'; buildAll = 'logs/03-build-all.log'; ffiTest = 'logs/04-ffi-test.log'; fmt = 'logs/05-fmt.log'; nodeCli = 'logs/06-node-cli.log'; network = 'logs/07-network.log'; discoveryLive = 'logs/08-discovery-live.log'; multiNodeLive = 'logs/09-multi-node-live.log'; discoveryRemoteLive = 'logs/10-discovery-remote-live.log' }
}
$summaryJsonPath = Join-Path $outDir 'gate-summary.json'
$summaryMdPath = Join-Path $outDir 'gate-summary.md'
$summary | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $summaryJsonPath -Encoding utf8

$md = [System.Collections.Generic.List[string]]::new()
$md.Add('# M3 Network CI gate summary')
$md.Add('')
$md.Add("- **Status:** $status  ")
$md.Add("- **Checks:** $(@($script:checks | Where-Object { $_.ok -eq $true }).Count) / $($script:checks.Count) passed  ")
$md.Add("- **Commit:** $env:GITHUB_SHA")
$md.Add('')
$md.Add('| Suite | blocks | passed | failed | ignored | minimumPassed | ok |')
$md.Add('|---|---:|---:|---:|---:|---:|---|')
foreach ($s in $suites) { $md.Add("| $($s.name) | $($s.blocks) | $($s.passed) | $($s.failed) | $($s.ignored) | $($s.minimumPassed) | $($s.ok) |") }
$md.Add('')
$md.Add("- Loopback e2e — CLI node --listen handshake/cancel: **$hasCliE2e**")
$md.Add("- Loopback e2e — NodeListener granted camera call/resource digest: **$hasNodeE2e**")
$md.Add("- Single-host live names — discovery: **$hasDiscoveryName**; multi-node: **$hasMultiNodeName**; discovery-remote: **$hasDiscoveryRemoteName**")
$md.Add("- Integrated live snapshot endpoint evidence (DiscoveryRunner snapshot, verified trust, system.info OK): **$hasSnapshotEvidence**")
$md.Add("- Scope: single-host loopback discovery API + integrated library demo + independent remote-call demo only; **not roadmap M3 acceptance**; CLI automatic discovery dialing is **not implemented**.")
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

Write-Host ("M3 gate summary: status=$status checks=$(@($script:checks | Where-Object { $_.ok -eq $true }).Count)/$($script:checks.Count) workspace=$($workspace.passed)/$($workspace.failed)/$($workspace.ignored) ffi=$($ffi.passed)/$($ffi.failed)/$($ffi.ignored) nodeCli=$($nodeCli.passed)/$($nodeCli.failed)/$($nodeCli.ignored) network=$($network.passed)/$($network.failed)/$($network.ignored) discoveryLive=$($discoveryLive.passed)/$($discoveryLive.failed)/$($discoveryLive.ignored) multiNodeLive=$($multiNodeLive.passed)/$($multiNodeLive.failed)/$($multiNodeLive.ignored) discoveryRemoteLive=$($discoveryRemoteLive.passed)/$($discoveryRemoteLive.failed)/$($discoveryRemoteLive.ignored)")
Write-Host "Summary: $summaryJsonPath"
if ($script:failures.Count -gt 0) {
    Write-Host "::error title=M3 gate summary failed::$($script:failures.Count) check(s) failed"
    exit 1
}
Write-Host 'M3 gate summary: PASS'
exit 0