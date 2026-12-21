#Requires -Version 7.2
<#
.SYNOPSIS
  M3 Network CI gate summary: parse cargo logs and assert the expected test baseline.

.DESCRIPTION
  Reads logs produced by .github/workflows/m3-network.yml:
    01-check.log, 02-test.log, 03-build-all.log, 04-ffi-test.log,
    05-fmt.log, 06-node-cli.log, 07-network.log, 08-discovery-live.log,
    09-multi-node-live.log, 10-discovery-remote-live.log,
    11-discover-invoke-cli.log, 12-operator-peer-grant.log, 13-ffi-release.log,
    14-cap-revocation-e2e.log, 15-kitx-remote.log, 16-lap-persistence.log,
    17-lap-cli.log, 18-account-offline-wp5.log,
    19-lap-wp4-real-cap-e2e.log, 20-lap-auth.log,
    21-lap-wp4-auth-e2e.log, 22-console-api.log,
    23-governance-revocation-audit.log, 24-governance-kernel-adapter.log,
    25-console-approvals-wire.log, 26-console-agent-approval-e2e.log,
    27-console-approvals-stdio-e2e.log, 28-agent-runtime-lib.log
  Asserts:
    - workspace tests: >= 886 passed, 0 failed, no non-ok blocks (observed baseline 886/0/2, 117 blocks)
    - FFI --features test-support: >= 40 passed, 0 failed (observed 40/0/0; lib 18, abi_v1 14, cap_revocation_e2e 6, network_listener 2)
    - kitx-node + kitx-cli suite: >= 195 passed, 0 failed (node lib >= 86) and both loopback e2e names passed
    - kitx-remote suite: >= 24 passed, 0 failed
    - kitx-account lap_persistence suite: >= 3 passed, 0 failed and all three test names present
    - kitx-cli lap_cli suite: >= 2 passed, 0 failed and both test names present
    - kitx-account lap_auth suite: >= 5 passed, 0 failed and all five test names present
    - kitx-node console_api suite: >= 4 passed, 0 failed and all four test names present
    - kitx-governance revocation_audit suite: >= 3 passed, 0 failed and all three test names present
    - kitx-governance --features kernel-adapter (governance + kernel_adapter + resource + revocation_audit): >= 40 passed, 0 failed
    - kitx-node console_approvals_wire suite: >= 3 passed, 0 failed and all three test names present
    - kitx-cli console_agent_approval_e2e suite: >= 7 passed, 0 failed and all seven test names present
    - kitx-cli console_approvals_stdio_e2e suite: >= 4 passed, 0 failed and all four test names present
    - kitx-agent-runtime lib suite: >= 96 passed, 0 failed
    - kitx-cli lap_wp4_auth_e2e: >= 1 passed, 0 failed; default CI is env-gated skip/pass (NOT proof of real CAP e2e) and expected test name present
    - kitx-cli account_offline_wp5_e2e: >= 1 passed, 0 failed; default CI is env-gated skip/pass (NOT proof of real CAP e2e)
    - kitx-cli lap_wp4_real_cap_e2e: >= 1 passed, 0 failed; default CI is env-gated skip/pass (NOT proof of real CAP e2e) and expected test name present
    - kitx-network: >= 104 passed, 0 failed
    - single-host live suites m3_discovery_live / m3_multi_node_live / m3_discovery_remote_live: each >= 1 passed, 0 failed; expected test names and snapshot endpoint evidence present
    - CLI discover_invoke_cli: >= 4 passed, 0 failed with all four test names present (incl. SimulatedCamera capture/download)
    - kitx-node operator_peer_grant: >= 4 passed, 0 failed with all four test names present
    - FFI release build: 13-ffi-release.log contains cargo Finished (built without test-support)
    - FFI cap_revocation_e2e: >= 6 passed, 0 failed (dedicated log 14-cap-revocation-e2e.log; names present)
    - check/build logs contain cargo Finished lines and fmt log exists
  Scope: single-host loopback and local state only; NOT roadmap M3 acceptance or security fault tolerance. R18P1-02 closed/downgraded only as authenticated coordinator scope (signed votes, quorum term certificate, signed lease, persistent local high-water), NOT consensus/BFT or production failover. Member book is a local caller-provided certificate list without account-authority signature; term certificate is not an independent quorum-signed object; fencing is local high-water only with no external CAP/Resource consumer; 3 state dirs are on one host (no 3 VM/LAN or network vote transport); legacy coordination remains explicit --coordination-only. Default CI lap_wp4_auth_e2e is env-gated skip/pass; the real auth CAP e2e was run via script (1 passed / 5.52s, not skip). Test-key artifacts live only under .meta. ResourceBytes has no total cap/eviction; SimulatedCamera testOnly has no compile-time gate; FFI LAN evidence is Linux x86_64 C harness + VM + testOnly SimulatedCamera; LAN revoked untested; release must not include test-support; phone/Flutter/Android/iOS and real devices not run.
  Writes gate-summary.json/.md and exits 1 on any failure.

.PARAMETER LogDirectory
  Directory with the twenty-eight log files (default artifacts/m3-network/logs).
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

function Measure-TestTargets {
    param([string]$Text)
    $counts = @{}
    $headers = [regex]::Matches($Text, '(?m)^\s*Running (?:unittests src\\lib\.rs|tests\\([^\\\r\n]+)\.rs) \(')
    $results = [regex]::Matches($Text, '(?m)^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored;')
    # cargo writes Running headers to stderr and test results to stdout; PowerShell
    # merges those streams with different buffering. Zip the two ordered sequences
    # instead of pairing a header with the next result line.
    $n = [Math]::Min($headers.Count, $results.Count)
    for ($i = 0; $i -lt $n; $i++) {
        if ($headers[$i].Groups[1].Success) { $name = $headers[$i].Groups[1].Value } else { $name = 'lib' }
        $r = $results[$i]
        $counts[$name] = [pscustomobject]@{ status = $r.Groups[1].Value; passed = [int]$r.Groups[2].Value; failed = [int]$r.Groups[3].Value; ignored = [int]$r.Groups[4].Value }
    }
    return $counts
}

function Measure-LibTestBlock {
    param([string]$Text, [string]$CratePrefix)
    $lines = $Text -split '\r?\n'
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match '^\s*Running unittests src\\lib\.rs \(' -and $lines[$i] -match ('\\' + [regex]::Escape($CratePrefix) + '-[0-9a-f]+\.exe\)')) {
            for ($j = $i + 1; $j -lt $lines.Count; $j++) {
                if ($lines[$j] -match '^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored;') {
                    return [pscustomobject]@{ exists = $true; status = $Matches[1]; passed = [int]$Matches[2]; failed = [int]$Matches[3]; ignored = [int]$Matches[4] }
                }
            }
        }
    }
    return [pscustomobject]@{ exists = $false; status = 'missing'; passed = 0; failed = 1; ignored = 0 }
}

$workspacePath = Join-Path $logsDir '02-test.log'
$ffiPath = Join-Path $logsDir '04-ffi-test.log'
$nodeCliPath = Join-Path $logsDir '06-node-cli.log'
$networkPath = Join-Path $logsDir '07-network.log'
$discoveryLivePath = Join-Path $logsDir '08-discovery-live.log'
$multiNodeLivePath = Join-Path $logsDir '09-multi-node-live.log'
$discoveryRemoteLivePath = Join-Path $logsDir '10-discovery-remote-live.log'
$discoverInvokePath = Join-Path $logsDir '11-discover-invoke-cli.log'
$operatorPeerGrantPath = Join-Path $logsDir '12-operator-peer-grant.log'
$ffiReleasePath = Join-Path $logsDir '13-ffi-release.log'
$capRevocationE2ePath = Join-Path $logsDir '14-cap-revocation-e2e.log'
$kitxRemotePath = Join-Path $logsDir '15-kitx-remote.log'
$lapPersistencePath = Join-Path $logsDir '16-lap-persistence.log'
$lapCliPath = Join-Path $logsDir '17-lap-cli.log'
$accountOfflineWp5Path = Join-Path $logsDir '18-account-offline-wp5.log'
$lapWp4RealCapPath = Join-Path $logsDir '19-lap-wp4-real-cap-e2e.log'
$lapAuthPath = Join-Path $logsDir '20-lap-auth.log'
$lapWp4AuthE2ePath = Join-Path $logsDir '21-lap-wp4-auth-e2e.log'
$consoleApiPath = Join-Path $logsDir '22-console-api.log'
$revocationAuditPath = Join-Path $logsDir '23-governance-revocation-audit.log'
$governanceKernelAdapterPath = Join-Path $logsDir '24-governance-kernel-adapter.log'
$consoleApprovalsWirePath = Join-Path $logsDir '25-console-approvals-wire.log'
$consoleAgentApprovalE2ePath = Join-Path $logsDir '26-console-agent-approval-e2e.log'
$consoleApprovalsStdioE2ePath = Join-Path $logsDir '27-console-approvals-stdio-e2e.log'
$agentRuntimeLibPath = Join-Path $logsDir '28-agent-runtime-lib.log'
$workspace = Measure-TestLog $workspacePath
$ffi = Measure-TestLog $ffiPath
$nodeCli = Measure-TestLog $nodeCliPath
$network = Measure-TestLog $networkPath
$discoveryLive = Measure-TestLog $discoveryLivePath
$multiNodeLive = Measure-TestLog $multiNodeLivePath
$discoveryRemoteLive = Measure-TestLog $discoveryRemoteLivePath
$discoverInvoke = Measure-TestLog $discoverInvokePath
$operatorPeerGrant = Measure-TestLog $operatorPeerGrantPath
$capRevocationE2e = Measure-TestLog $capRevocationE2ePath
$kitxRemote = Measure-TestLog $kitxRemotePath
$lapPersistence = Measure-TestLog $lapPersistencePath
$lapCli = Measure-TestLog $lapCliPath
$accountOfflineWp5 = Measure-TestLog $accountOfflineWp5Path
$lapWp4RealCap = Measure-TestLog $lapWp4RealCapPath
$lapAuth = Measure-TestLog $lapAuthPath
$lapWp4AuthE2e = Measure-TestLog $lapWp4AuthE2ePath
$consoleApi = Measure-TestLog $consoleApiPath
$revocationAudit = Measure-TestLog $revocationAuditPath
$governanceKernelAdapter = Measure-TestLog $governanceKernelAdapterPath
$consoleApprovalsWire = Measure-TestLog $consoleApprovalsWirePath
$consoleAgentApprovalE2e = Measure-TestLog $consoleAgentApprovalE2ePath
$consoleApprovalsStdioE2e = Measure-TestLog $consoleApprovalsStdioE2ePath
$agentRuntimeLib = Measure-TestLog $agentRuntimeLibPath
$ffiTargets = Measure-TestTargets $ffi.text
$nodeLib = Measure-LibTestBlock -Text $nodeCli.text -CratePrefix 'kitx_node'
$ffiLib = Measure-LibTestBlock -Text $ffi.text -CratePrefix 'kitx_node_ffi'

$workspaceOk = $workspace.exists -and $workspace.failed -eq 0 -and $workspace.badBlocks -eq 0 -and $workspace.passed -ge 886
Add-Check 'workspace tests (>=886 passed, 0 failed)' $workspaceOk "exists=$($workspace.exists) blocks=$($workspace.blocks) passed=$($workspace.passed) failed=$($workspace.failed) ignored=$($workspace.ignored) badBlocks=$($workspace.badBlocks)"
$ffiOk = $ffi.exists -and $ffi.failed -eq 0 -and $ffi.badBlocks -eq 0 -and $ffi.passed -ge 40
Add-Check 'FFI test-support tests (>=40 passed, 0 failed)' $ffiOk "exists=$($ffi.exists) blocks=$($ffi.blocks) passed=$($ffi.passed) failed=$($ffi.failed) ignored=$($ffi.ignored) badBlocks=$($ffi.badBlocks)"
$ffiLibOk = $ffiLib.exists -and $ffiLib.status -eq 'ok' -and $ffiLib.failed -eq 0 -and $ffiLib.passed -ge 18
Add-Check 'FFI lib suite (>=18 passed, 0 failed)' $ffiLibOk "exists=$($ffiLib.exists) status=$($ffiLib.status) passed=$($ffiLib.passed) failed=$($ffiLib.failed) ignored=$($ffiLib.ignored)"
$nodeCliOk = $nodeCli.exists -and $nodeCli.failed -eq 0 -and $nodeCli.badBlocks -eq 0 -and $nodeCli.passed -ge 195
Add-Check 'kitx-node + kitx-cli suite (>=195 passed, 0 failed)' $nodeCliOk "exists=$($nodeCli.exists) blocks=$($nodeCli.blocks) passed=$($nodeCli.passed) failed=$($nodeCli.failed) ignored=$($nodeCli.ignored) badBlocks=$($nodeCli.badBlocks)"
$nodeLibOk = $nodeLib.exists -and $nodeLib.status -eq 'ok' -and $nodeLib.failed -eq 0 -and $nodeLib.passed -ge 86
Add-Check 'kitx-node lib suite (>=86 passed, 0 failed)' $nodeLibOk "exists=$($nodeLib.exists) status=$($nodeLib.status) passed=$($nodeLib.passed) failed=$($nodeLib.failed) ignored=$($nodeLib.ignored)"
$kitxRemoteOk = $kitxRemote.exists -and $kitxRemote.failed -eq 0 -and $kitxRemote.badBlocks -eq 0 -and $kitxRemote.passed -ge 24
Add-Check 'kitx-remote suite (>=24 passed, 0 failed)' $kitxRemoteOk "exists=$($kitxRemote.exists) blocks=$($kitxRemote.blocks) passed=$($kitxRemote.passed) failed=$($kitxRemote.failed) ignored=$($kitxRemote.ignored) badBlocks=$($kitxRemote.badBlocks)"
$lapPersistenceOk = $lapPersistence.exists -and $lapPersistence.failed -eq 0 -and $lapPersistence.badBlocks -eq 0 -and $lapPersistence.passed -ge 3
Add-Check 'kitx-account lap_persistence suite (>=3 passed, 0 failed)' $lapPersistenceOk "exists=$($lapPersistence.exists) blocks=$($lapPersistence.blocks) passed=$($lapPersistence.passed) failed=$($lapPersistence.failed) ignored=$($lapPersistence.ignored) badBlocks=$($lapPersistence.badBlocks)"
$hasLapPersistenceNames = $lapPersistence.text.Contains('test lap_state_roundtrip_preserves_term_pending_election_lease_and_sequence ... ok') -and $lapPersistence.text.Contains('test lease_monitor_cooldown_and_expiry_survive_roundtrip ... ok') -and $lapPersistence.text.Contains('test recovery_from_persisted_sources_merges_best_snapshot_and_all_pending ... ok')
Add-Check 'lap_persistence test names present (3/3)' $hasLapPersistenceNames 'expected all three lap_persistence test names in 16-lap-persistence.log'
$lapCliOk = $lapCli.exists -and $lapCli.failed -eq 0 -and $lapCli.badBlocks -eq 0 -and $lapCli.passed -ge 2
Add-Check 'kitx-cli lap_cli suite (>=2 passed, 0 failed)' $lapCliOk "exists=$($lapCli.exists) blocks=$($lapCli.blocks) passed=$($lapCli.passed) failed=$($lapCli.failed) ignored=$($lapCli.ignored) badBlocks=$($lapCli.badBlocks)"
$hasLapCliName = $lapCli.text.Contains('test lap_cli_init_elect_submit_status_and_recover_keep_pending ... ok') -and $lapCli.text.Contains('test lap_elect_and_recover_require_explicit_coordination_only ... ok')
Add-Check 'lap_cli test names present (2/2)' $hasLapCliName 'expected both lap_cli test names in 17-lap-cli.log'
$lapAuthOk = $lapAuth.exists -and $lapAuth.failed -eq 0 -and $lapAuth.badBlocks -eq 0 -and $lapAuth.passed -ge 5
Add-Check 'kitx-account lap_auth suite (>=5 passed, 0 failed)' $lapAuthOk "exists=$($lapAuth.exists) blocks=$($lapAuth.blocks) passed=$($lapAuth.passed) failed=$($lapAuth.failed) ignored=$($lapAuth.ignored) badBlocks=$($lapAuth.badBlocks)"
$hasLapAuthNames = $lapAuth.text.Contains('test signed_vote_binds_scope_term_candidate_voter_and_clock_window ... ok') -and $lapAuth.text.Contains('test member_book_validation_rejects_expired_revoked_account_mismatch_and_nonmember ... ok') -and $lapAuth.text.Contains('test quorum_term_certificate_duplicate_change_vote_nonce_replay_and_signed_lease ... ok') -and $lapAuth.text.Contains('test auth_state_roundtrip_preserves_all_and_rejects_old_lease_term_and_election_replay ... ok') -and $lapAuth.text.Contains('test old_unsigned_lap_state_is_coordination_only_and_rejected_by_auth_require ... ok')
Add-Check 'lap_auth test names present (5/5)' $hasLapAuthNames 'expected all five lap_auth test names in 20-lap-auth.log'
$lapWp4AuthE2eOk = $lapWp4AuthE2e.exists -and $lapWp4AuthE2e.failed -eq 0 -and $lapWp4AuthE2e.badBlocks -eq 0 -and $lapWp4AuthE2e.passed -ge 1
Add-Check 'lap_wp4_auth_e2e suite (>=1 passed, 0 failed; env-gated skip/pass)' $lapWp4AuthE2eOk "exists=$($lapWp4AuthE2e.exists) blocks=$($lapWp4AuthE2e.blocks) passed=$($lapWp4AuthE2e.passed) failed=$($lapWp4AuthE2e.failed) ignored=$($lapWp4AuthE2e.ignored) badBlocks=$($lapWp4AuthE2e.badBlocks)"
$hasLapWp4AuthName = $lapWp4AuthE2e.text.Contains('test wp4_auth_real_cap_three_state_dirs_signed_quorum_lease_recover_sync ... ok')
Add-Check 'lap_wp4_auth_e2e test name present' $hasLapWp4AuthName 'expected wp4_auth_real_cap_three_state_dirs_signed_quorum_lease_recover_sync in 21-lap-wp4-auth-e2e.log'
$lapWp4AuthEnvGatedSkip = $lapWp4AuthE2e.text.Contains('skip lap_wp4_auth_e2e: KITX_ACCOUNT_WP4_CAP_EXE not set')
$consoleApiOk = $consoleApi.exists -and $consoleApi.failed -eq 0 -and $consoleApi.badBlocks -eq 0 -and $consoleApi.passed -ge 4
Add-Check 'kitx-node console_api suite (>=4 passed, 0 failed)' $consoleApiOk "exists=$($consoleApi.exists) blocks=$($consoleApi.blocks) passed=$($consoleApi.passed) failed=$($consoleApi.failed) ignored=$($consoleApi.ignored) badBlocks=$($consoleApi.badBlocks)"
$hasConsoleApiNames = $consoleApi.text.Contains('test grants_list_revoke_and_audit_list_use_real_authorizer ... ok') -and $consoleApi.text.Contains('test invocations_list_is_newest_first_filtered_and_paginated ... ok') -and $consoleApi.text.Contains('test invocations_list_retains_at_most_200_newest_first ... ok') -and $consoleApi.text.Contains('test concurrent_grants_revoke_writes_exactly_one_revoked_audit ... ok')
Add-Check 'console_api test names present (4/4)' $hasConsoleApiNames 'expected all four console_api test names in 22-console-api.log'
$revocationAuditOk = $revocationAudit.exists -and $revocationAudit.failed -eq 0 -and $revocationAudit.badBlocks -eq 0 -and $revocationAudit.passed -ge 3
Add-Check 'kitx-governance revocation_audit suite (>=3 passed, 0 failed)' $revocationAuditOk "exists=$($revocationAudit.exists) blocks=$($revocationAudit.blocks) passed=$($revocationAudit.passed) failed=$($revocationAudit.failed) ignored=$($revocationAudit.ignored) badBlocks=$($revocationAudit.badBlocks)"
$hasRevocationAuditNames = $revocationAudit.text.Contains('test record_revocation_appends_operator_audit_record ... ok') -and $revocationAudit.text.Contains('test record_revocation_uses_the_same_bounded_audit_ring ... ok') -and $revocationAudit.text.Contains('test concurrent_revoke_with_outcome_has_exactly_one_winner ... ok')
Add-Check 'revocation_audit test names present (3/3)' $hasRevocationAuditNames 'expected all three revocation_audit test names in 23-governance-revocation-audit.log'
$governanceKernelAdapterOk = $governanceKernelAdapter.exists -and $governanceKernelAdapter.failed -eq 0 -and $governanceKernelAdapter.badBlocks -eq 0 -and $governanceKernelAdapter.passed -ge 40
Add-Check 'kitx-governance kernel-adapter suite (>=40 passed, 0 failed)' $governanceKernelAdapterOk "exists=$($governanceKernelAdapter.exists) blocks=$($governanceKernelAdapter.blocks) passed=$($governanceKernelAdapter.passed) failed=$($governanceKernelAdapter.failed) ignored=$($governanceKernelAdapter.ignored) badBlocks=$($governanceKernelAdapter.badBlocks)"
$consoleApprovalsWireOk = $consoleApprovalsWire.exists -and $consoleApprovalsWire.failed -eq 0 -and $consoleApprovalsWire.badBlocks -eq 0 -and $consoleApprovalsWire.passed -ge 3
Add-Check 'kitx-node console_approvals_wire suite (>=3 passed, 0 failed)' $consoleApprovalsWireOk "exists=$($consoleApprovalsWire.exists) blocks=$($consoleApprovalsWire.blocks) passed=$($consoleApprovalsWire.passed) failed=$($consoleApprovalsWire.failed) ignored=$($consoleApprovalsWire.ignored) badBlocks=$($consoleApprovalsWire.badBlocks)"
$hasConsoleApprovalsWireNames = $consoleApprovalsWire.text.Contains('test approvals_list_and_resolve_use_registry_with_one_shot_resolution ... ok') -and $consoleApprovalsWire.text.Contains('test legacy_resolve_approval_uses_unique_request_id_alias_and_denies_once ... ok') -and $consoleApprovalsWire.text.Contains('test without_agent_run_host_approvals_and_runs_are_unsupported ... ok')
Add-Check 'console_approvals_wire test names present (3/3)' $hasConsoleApprovalsWireNames 'expected all three console_approvals_wire test names in 25-console-approvals-wire.log'
$consoleAgentApprovalE2eOk = $consoleAgentApprovalE2e.exists -and $consoleAgentApprovalE2e.failed -eq 0 -and $consoleAgentApprovalE2e.badBlocks -eq 0 -and $consoleAgentApprovalE2e.passed -ge 7
Add-Check 'kitx-cli console_agent_approval_e2e suite (>=7 passed, 0 failed)' $consoleAgentApprovalE2eOk "exists=$($consoleAgentApprovalE2e.exists) blocks=$($consoleAgentApprovalE2e.blocks) passed=$($consoleAgentApprovalE2e.passed) failed=$($consoleAgentApprovalE2e.failed) ignored=$($consoleAgentApprovalE2e.ignored) badBlocks=$($consoleAgentApprovalE2e.badBlocks)"
$hasConsoleAgentApprovalE2eNames = $consoleAgentApprovalE2e.text.Contains('test console_agent_run_approval_through_real_assembly_executes_tool_success ... ok') -and $consoleAgentApprovalE2e.text.Contains('test console_agent_run_denied_approval_does_not_execute_tool ... ok') -and $consoleAgentApprovalE2e.text.Contains('test console_agent_run_cancelled_approval_does_not_execute_tool ... ok') -and $consoleAgentApprovalE2e.text.Contains('test run_authorize_rejects_stale_digest_and_cross_run_approval ... ok') -and $consoleAgentApprovalE2e.text.Contains('test approval_without_run_authorize_is_denied_by_governance ... ok') -and $consoleAgentApprovalE2e.text.Contains('test run_cancel_after_authorize_revokes_grant_and_never_executes_tool ... ok') -and $consoleAgentApprovalE2e.text.Contains('test console_agent_run_side_effect_tool_authorization_uses_contract_resource_scope ... ok')
Add-Check 'console_agent_approval_e2e test names present (7/7)' $hasConsoleAgentApprovalE2eNames 'expected all seven console_agent_approval_e2e test names in 26-console-agent-approval-e2e.log'
$consoleApprovalsStdioE2eOk = $consoleApprovalsStdioE2e.exists -and $consoleApprovalsStdioE2e.failed -eq 0 -and $consoleApprovalsStdioE2e.badBlocks -eq 0 -and $consoleApprovalsStdioE2e.passed -ge 4
Add-Check 'kitx-cli console_approvals_stdio_e2e suite (>=4 passed, 0 failed)' $consoleApprovalsStdioE2eOk "exists=$($consoleApprovalsStdioE2e.exists) blocks=$($consoleApprovalsStdioE2e.blocks) passed=$($consoleApprovalsStdioE2e.passed) failed=$($consoleApprovalsStdioE2e.failed) ignored=$($consoleApprovalsStdioE2e.ignored) badBlocks=$($consoleApprovalsStdioE2e.badBlocks)"
$hasConsoleApprovalsStdioE2eNames = $consoleApprovalsStdioE2e.text.Contains('test stdio_ndjson_approval_success_executes_tool ... ok') -and $consoleApprovalsStdioE2e.text.Contains('test stdio_ndjson_deny_and_cancel_never_execute_tool ... ok') -and $consoleApprovalsStdioE2e.text.Contains('test stdio_oversize_input_line_returns_frame_too_large_and_closes ... ok') -and $consoleApprovalsStdioE2e.text.Contains('test stdio_bounded_reader_accepts_exact_boundary_and_eof_still_works ... ok')
Add-Check 'console_approvals_stdio_e2e test names present (4/4)' $hasConsoleApprovalsStdioE2eNames 'expected all four console_approvals_stdio_e2e test names in 27-console-approvals-stdio-e2e.log'
$agentRuntimeLibOk = $agentRuntimeLib.exists -and $agentRuntimeLib.failed -eq 0 -and $agentRuntimeLib.badBlocks -eq 0 -and $agentRuntimeLib.passed -ge 96
Add-Check 'kitx-agent-runtime lib suite (>=96 passed, 0 failed)' $agentRuntimeLibOk "exists=$($agentRuntimeLib.exists) blocks=$($agentRuntimeLib.blocks) passed=$($agentRuntimeLib.passed) failed=$($agentRuntimeLib.failed) ignored=$($agentRuntimeLib.ignored) badBlocks=$($agentRuntimeLib.badBlocks)"
$accountOfflineWp5Ok = $accountOfflineWp5.exists -and $accountOfflineWp5.failed -eq 0 -and $accountOfflineWp5.badBlocks -eq 0 -and $accountOfflineWp5.passed -ge 1
Add-Check 'account_offline_wp5_e2e suite (>=1 passed, 0 failed; env-gated skip/pass)' $accountOfflineWp5Ok "exists=$($accountOfflineWp5.exists) blocks=$($accountOfflineWp5.blocks) passed=$($accountOfflineWp5.passed) failed=$($accountOfflineWp5.failed) ignored=$($accountOfflineWp5.ignored) badBlocks=$($accountOfflineWp5.badBlocks)"
$accountOfflineWp5EnvGatedSkip = $accountOfflineWp5.text.Contains('skip account_offline_wp5_e2e: KITX_ACCOUNT_WP5_CAP_EXE not set')
$lapWp4RealCapOk = $lapWp4RealCap.exists -and $lapWp4RealCap.failed -eq 0 -and $lapWp4RealCap.badBlocks -eq 0 -and $lapWp4RealCap.passed -ge 1
Add-Check 'lap_wp4_real_cap_e2e suite (>=1 passed, 0 failed; env-gated skip/pass)' $lapWp4RealCapOk "exists=$($lapWp4RealCap.exists) blocks=$($lapWp4RealCap.blocks) passed=$($lapWp4RealCap.passed) failed=$($lapWp4RealCap.failed) ignored=$($lapWp4RealCap.ignored) badBlocks=$($lapWp4RealCap.badBlocks)"
$hasLapWp4RealCapName = $lapWp4RealCap.text.Contains('test wp4_real_cap_three_state_dirs_coordination_only_takeover_recovers_pending_and_sync_is_idempotent ... ok')
Add-Check 'lap_wp4_real_cap_e2e test name present' $hasLapWp4RealCapName 'expected wp4_real_cap_three_state_dirs_takeover_recovers_pending_and_sync_is_idempotent in 19-lap-wp4-real-cap-e2e.log'
$lapWp4EnvGatedSkip = $lapWp4RealCap.text.Contains('skip lap_wp4_real_cap_e2e: KITX_ACCOUNT_WP4_CAP_EXE not set')
$networkOk = $network.exists -and $network.failed -eq 0 -and $network.badBlocks -eq 0 -and $network.passed -ge 104
Add-Check 'kitx-network suite (>=104 passed, 0 failed)' $networkOk "exists=$($network.exists) blocks=$($network.blocks) passed=$($network.passed) failed=$($network.failed) ignored=$($network.ignored) badBlocks=$($network.badBlocks)"
$discoveryLiveOk = $discoveryLive.exists -and $discoveryLive.failed -eq 0 -and $discoveryLive.badBlocks -eq 0 -and $discoveryLive.passed -ge 1
Add-Check 'm3_discovery_live single-host UDP discovery (>=1 passed, 0 failed)' $discoveryLiveOk "exists=$($discoveryLive.exists) blocks=$($discoveryLive.blocks) passed=$($discoveryLive.passed) failed=$($discoveryLive.failed) ignored=$($discoveryLive.ignored) badBlocks=$($discoveryLive.badBlocks)"
$multiNodeLiveOk = $multiNodeLive.exists -and $multiNodeLive.failed -eq 0 -and $multiNodeLive.badBlocks -eq 0 -and $multiNodeLive.passed -ge 1
Add-Check 'm3_multi_node_live remote-call demo (>=1 passed, 0 failed)' $multiNodeLiveOk "exists=$($multiNodeLive.exists) blocks=$($multiNodeLive.blocks) passed=$($multiNodeLive.passed) failed=$($multiNodeLive.failed) ignored=$($multiNodeLive.ignored) badBlocks=$($multiNodeLive.badBlocks)"
$discoveryRemoteLiveOk = $discoveryRemoteLive.exists -and $discoveryRemoteLive.failed -eq 0 -and $discoveryRemoteLive.badBlocks -eq 0 -and $discoveryRemoteLive.passed -ge 1
Add-Check 'm3_discovery_remote_live integrated library demo (>=1 passed, 0 failed)' $discoveryRemoteLiveOk "exists=$($discoveryRemoteLive.exists) blocks=$($discoveryRemoteLive.blocks) passed=$($discoveryRemoteLive.passed) failed=$($discoveryRemoteLive.failed) ignored=$($discoveryRemoteLive.ignored) badBlocks=$($discoveryRemoteLive.badBlocks)"

$ffiAbi = [pscustomobject]@{ status = 'missing'; passed = 0; failed = 1; ignored = 0 }
$ffiNetworkListener = [pscustomobject]@{ status = 'missing'; passed = 0; failed = 1; ignored = 0 }
$ffiCapRevocation = [pscustomobject]@{ status = 'missing'; passed = 0; failed = 1; ignored = 0 }
if ($ffiTargets.ContainsKey('abi_v1')) { $ffiAbi = $ffiTargets['abi_v1'] }
if ($ffiTargets.ContainsKey('network_listener')) { $ffiNetworkListener = $ffiTargets['network_listener'] }
if ($ffiTargets.ContainsKey('cap_revocation_e2e')) { $ffiCapRevocation = $ffiTargets['cap_revocation_e2e'] }
$ffiAbiOk = $ffiTargets.ContainsKey('abi_v1') -and $ffiAbi.status -eq 'ok' -and $ffiAbi.failed -eq 0 -and $ffiAbi.passed -ge 14
Add-Check 'FFI abi_v1 suite (>=14 passed, 0 failed)' $ffiAbiOk "status=$($ffiAbi.status) passed=$($ffiAbi.passed) failed=$($ffiAbi.failed) ignored=$($ffiAbi.ignored)"
$ffiNetworkListenerOk = $ffiTargets.ContainsKey('network_listener') -and $ffiNetworkListener.status -eq 'ok' -and $ffiNetworkListener.failed -eq 0 -and $ffiNetworkListener.passed -ge 2
Add-Check 'FFI network_listener suite (>=2 passed, 0 failed)' $ffiNetworkListenerOk "status=$($ffiNetworkListener.status) passed=$($ffiNetworkListener.passed) failed=$($ffiNetworkListener.failed) ignored=$($ffiNetworkListener.ignored)"
$ffiCapRevocationOk = $ffiTargets.ContainsKey('cap_revocation_e2e') -and $ffiCapRevocation.status -eq 'ok' -and $ffiCapRevocation.failed -eq 0 -and $ffiCapRevocation.passed -ge 6
Add-Check 'FFI feature cap_revocation_e2e target (>=6 passed, 0 failed)' $ffiCapRevocationOk "status=$($ffiCapRevocation.status) passed=$($ffiCapRevocation.passed) failed=$($ffiCapRevocation.failed) ignored=$($ffiCapRevocation.ignored)"
$hasFfiNetworkName = $ffi.text.Contains('test ffi_node_listener_accepts_real_tcp_remote_system_info ... ok') -and $ffi.text.Contains('test ffi_node_listener_capture_resource_download_digest_and_max_calls ... ok')
Add-Check 'FFI network_listener loopback e2e test names (2/2)' $hasFfiNetworkName 'expected both network_listener test names in 04-ffi-test.log'
$discoverInvokeOk = $discoverInvoke.exists -and $discoverInvoke.failed -eq 0 -and $discoverInvoke.badBlocks -eq 0 -and $discoverInvoke.passed -ge 4
Add-Check 'discover_invoke_cli suite (>=4 passed, 0 failed)' $discoverInvokeOk "exists=$($discoverInvoke.exists) blocks=$($discoverInvoke.blocks) passed=$($discoverInvoke.passed) failed=$($discoverInvoke.failed) ignored=$($discoverInvoke.ignored) badBlocks=$($discoverInvoke.badBlocks)"
$hasDiscoverInvokeNames = $discoverInvoke.text.Contains('discover_invoke_cli_consumes_snapshot_then_operator_grant_authorizes') -and $discoverInvoke.text.Contains('discover_invoke_help_documents_product_path_and_operator_grant') -and $discoverInvoke.text.Contains('discover_invoke_rejects_revoked_peer_via_signed_cap_revocation_list') -and $discoverInvoke.text.Contains('discover_invoke_simulated_camera_captures_downloads_and_counts_grant')
Add-Check 'discover_invoke_cli test names present (4/4)' $hasDiscoverInvokeNames 'expected all four discover_invoke_cli test names in 11-discover-invoke-cli.log'
$operatorPeerGrantOk = $operatorPeerGrant.exists -and $operatorPeerGrant.failed -eq 0 -and $operatorPeerGrant.badBlocks -eq 0 -and $operatorPeerGrant.passed -ge 4
Add-Check 'operator_peer_grant suite (>=4 passed, 0 failed)' $operatorPeerGrantOk "exists=$($operatorPeerGrant.exists) blocks=$($operatorPeerGrant.blocks) passed=$($operatorPeerGrant.passed) failed=$($operatorPeerGrant.failed) ignored=$($operatorPeerGrant.ignored) badBlocks=$($operatorPeerGrant.badBlocks)"
$hasOperatorPeerGrantNames = $operatorPeerGrant.text.Contains('test operator_peer_grant_required_and_scoped_calls_and_max_calls ... ok') -and $operatorPeerGrant.text.Contains('test operator_peer_grant_revocation_and_expiry_are_denied ... ok') -and $operatorPeerGrant.text.Contains('test operator_peer_grant_max_bytes_limits_resource_reads ... ok') -and $operatorPeerGrant.text.Contains('test operator_peer_grant_file_rejects_wildcards_and_accepts_concrete_values ... ok')
Add-Check 'operator_peer_grant test names present (4/4)' $hasOperatorPeerGrantNames 'expected all four operator_peer_grant test names in 12-operator-peer-grant.log'

$capRevocationE2eOk = $capRevocationE2e.exists -and $capRevocationE2e.failed -eq 0 -and $capRevocationE2e.badBlocks -eq 0 -and $capRevocationE2e.passed -ge 6
Add-Check 'cap_revocation_e2e suite (>=6 passed, 0 failed)' $capRevocationE2eOk "exists=$($capRevocationE2e.exists) blocks=$($capRevocationE2e.blocks) passed=$($capRevocationE2e.passed) failed=$($capRevocationE2e.failed) ignored=$($capRevocationE2e.ignored) badBlocks=$($capRevocationE2e.badBlocks)"
$hasCapRevocationNames = $capRevocationE2e.text.Contains('test cap_revocation_allows_unrevoked_peer_and_system_info ... ok') -and $capRevocationE2e.text.Contains('test cap_revocation_rejects_revoked_device_peer ... ok') -and $capRevocationE2e.text.Contains('test cap_revocation_stale_page_rejects_network_start ... ok') -and $capRevocationE2e.text.Contains('test cap_revocation_bad_signature_rejects_network_start ... ok') -and $capRevocationE2e.text.Contains('test cap_revocation_seq_rollback_fails_closed ... ok') -and $capRevocationE2e.text.Contains('test cap_revocation_client_rejects_revoked_server_device ... ok')
Add-Check 'cap_revocation_e2e test names present (6/6)' $hasCapRevocationNames 'expected all six cap_revocation_e2e test names in 14-cap-revocation-e2e.log'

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

$ffiReleaseText = ''
if (Test-Path -LiteralPath $ffiReleasePath -PathType Leaf) { $ffiReleaseText = Get-Content -Raw -LiteralPath $ffiReleasePath }
if ($null -eq $ffiReleaseText) { $ffiReleaseText = '' }
$ffiReleaseOk = $ffiReleaseText.Contains('Finished')
Add-Check 'FFI release build has cargo Finished line (no test-support)' $ffiReleaseOk 'expected Finished in 13-ffi-release.log'

$status = if ($script:failures.Count -eq 0) { 'pass' } else { 'fail' }
$suites = @(
    [ordered]@{ name = 'workspace'; log = 'logs/02-test.log'; blocks = $workspace.blocks; passed = $workspace.passed; failed = $workspace.failed; ignored = $workspace.ignored; minimumPassed = 886; ok = $workspaceOk }
    [ordered]@{ name = 'ffi-test-support'; log = 'logs/04-ffi-test.log'; blocks = $ffi.blocks; passed = $ffi.passed; failed = $ffi.failed; ignored = $ffi.ignored; minimumPassed = 40; ok = $ffiOk }
    [ordered]@{ name = 'ffi-lib'; log = 'logs/04-ffi-test.log'; blocks = 1; passed = $ffiLib.passed; failed = $ffiLib.failed; ignored = $ffiLib.ignored; minimumPassed = 18; ok = $ffiLibOk }
    [ordered]@{ name = 'ffi-abi-v1'; log = 'logs/04-ffi-test.log'; blocks = 1; passed = $ffiAbi.passed; failed = $ffiAbi.failed; ignored = $ffiAbi.ignored; minimumPassed = 14; ok = $ffiAbiOk }
    [ordered]@{ name = 'ffi-network-listener'; log = 'logs/04-ffi-test.log'; blocks = 1; passed = $ffiNetworkListener.passed; failed = $ffiNetworkListener.failed; ignored = $ffiNetworkListener.ignored; minimumPassed = 2; ok = $ffiNetworkListenerOk }
    [ordered]@{ name = 'node-cli-loopback'; log = 'logs/06-node-cli.log'; blocks = $nodeCli.blocks; passed = $nodeCli.passed; failed = $nodeCli.failed; ignored = $nodeCli.ignored; minimumPassed = 195; ok = $nodeCliOk }
    [ordered]@{ name = 'node-lib'; log = 'logs/06-node-cli.log'; blocks = 1; passed = $nodeLib.passed; failed = $nodeLib.failed; ignored = $nodeLib.ignored; minimumPassed = 86; ok = $nodeLibOk }
    [ordered]@{ name = 'kitx-remote'; log = 'logs/15-kitx-remote.log'; blocks = $kitxRemote.blocks; passed = $kitxRemote.passed; failed = $kitxRemote.failed; ignored = $kitxRemote.ignored; minimumPassed = 24; ok = $kitxRemoteOk }
    [ordered]@{ name = 'lap-persistence'; log = 'logs/16-lap-persistence.log'; blocks = $lapPersistence.blocks; passed = $lapPersistence.passed; failed = $lapPersistence.failed; ignored = $lapPersistence.ignored; minimumPassed = 3; ok = $lapPersistenceOk }
    [ordered]@{ name = 'lap-cli'; log = 'logs/17-lap-cli.log'; blocks = $lapCli.blocks; passed = $lapCli.passed; failed = $lapCli.failed; ignored = $lapCli.ignored; minimumPassed = 2; ok = $lapCliOk }
    [ordered]@{ name = 'account-offline-wp5-e2e'; log = 'logs/18-account-offline-wp5.log'; blocks = $accountOfflineWp5.blocks; passed = $accountOfflineWp5.passed; failed = $accountOfflineWp5.failed; ignored = $accountOfflineWp5.ignored; minimumPassed = 1; ok = $accountOfflineWp5Ok }
    [ordered]@{ name = 'lap-wp4-real-cap-e2e'; log = 'logs/19-lap-wp4-real-cap-e2e.log'; blocks = $lapWp4RealCap.blocks; passed = $lapWp4RealCap.passed; failed = $lapWp4RealCap.failed; ignored = $lapWp4RealCap.ignored; minimumPassed = 1; ok = $lapWp4RealCapOk }
    [ordered]@{ name = 'lap-auth'; log = 'logs/20-lap-auth.log'; blocks = $lapAuth.blocks; passed = $lapAuth.passed; failed = $lapAuth.failed; ignored = $lapAuth.ignored; minimumPassed = 5; ok = $lapAuthOk }
    [ordered]@{ name = 'lap-wp4-auth-e2e'; log = 'logs/21-lap-wp4-auth-e2e.log'; blocks = $lapWp4AuthE2e.blocks; passed = $lapWp4AuthE2e.passed; failed = $lapWp4AuthE2e.failed; ignored = $lapWp4AuthE2e.ignored; minimumPassed = 1; ok = $lapWp4AuthE2eOk }
    [ordered]@{ name = 'console-api'; log = 'logs/22-console-api.log'; blocks = $consoleApi.blocks; passed = $consoleApi.passed; failed = $consoleApi.failed; ignored = $consoleApi.ignored; minimumPassed = 4; ok = $consoleApiOk }
    [ordered]@{ name = 'governance-revocation-audit'; log = 'logs/23-governance-revocation-audit.log'; blocks = $revocationAudit.blocks; passed = $revocationAudit.passed; failed = $revocationAudit.failed; ignored = $revocationAudit.ignored; minimumPassed = 3; ok = $revocationAuditOk }
    [ordered]@{ name = 'governance-kernel-adapter'; log = 'logs/24-governance-kernel-adapter.log'; blocks = $governanceKernelAdapter.blocks; passed = $governanceKernelAdapter.passed; failed = $governanceKernelAdapter.failed; ignored = $governanceKernelAdapter.ignored; minimumPassed = 40; ok = $governanceKernelAdapterOk }
    [ordered]@{ name = 'console-approvals-wire'; log = 'logs/25-console-approvals-wire.log'; blocks = $consoleApprovalsWire.blocks; passed = $consoleApprovalsWire.passed; failed = $consoleApprovalsWire.failed; ignored = $consoleApprovalsWire.ignored; minimumPassed = 3; ok = $consoleApprovalsWireOk }
    [ordered]@{ name = 'console-agent-approval-e2e'; log = 'logs/26-console-agent-approval-e2e.log'; blocks = $consoleAgentApprovalE2e.blocks; passed = $consoleAgentApprovalE2e.passed; failed = $consoleAgentApprovalE2e.failed; ignored = $consoleAgentApprovalE2e.ignored; minimumPassed = 7; ok = $consoleAgentApprovalE2eOk }
    [ordered]@{ name = 'console-approvals-stdio-e2e'; log = 'logs/27-console-approvals-stdio-e2e.log'; blocks = $consoleApprovalsStdioE2e.blocks; passed = $consoleApprovalsStdioE2e.passed; failed = $consoleApprovalsStdioE2e.failed; ignored = $consoleApprovalsStdioE2e.ignored; minimumPassed = 4; ok = $consoleApprovalsStdioE2eOk }
    [ordered]@{ name = 'agent-runtime-lib'; log = 'logs/28-agent-runtime-lib.log'; blocks = $agentRuntimeLib.blocks; passed = $agentRuntimeLib.passed; failed = $agentRuntimeLib.failed; ignored = $agentRuntimeLib.ignored; minimumPassed = 96; ok = $agentRuntimeLibOk }
    [ordered]@{ name = 'kitx-network'; log = 'logs/07-network.log'; blocks = $network.blocks; passed = $network.passed; failed = $network.failed; ignored = $network.ignored; minimumPassed = 104; ok = $networkOk }
    [ordered]@{ name = 'm3-discovery-live'; log = 'logs/08-discovery-live.log'; blocks = $discoveryLive.blocks; passed = $discoveryLive.passed; failed = $discoveryLive.failed; ignored = $discoveryLive.ignored; minimumPassed = 1; ok = $discoveryLiveOk }
    [ordered]@{ name = 'm3-multi-node-live'; log = 'logs/09-multi-node-live.log'; blocks = $multiNodeLive.blocks; passed = $multiNodeLive.passed; failed = $multiNodeLive.failed; ignored = $multiNodeLive.ignored; minimumPassed = 1; ok = $multiNodeLiveOk }
    [ordered]@{ name = 'm3-discovery-remote-live'; log = 'logs/10-discovery-remote-live.log'; blocks = $discoveryRemoteLive.blocks; passed = $discoveryRemoteLive.passed; failed = $discoveryRemoteLive.failed; ignored = $discoveryRemoteLive.ignored; minimumPassed = 1; ok = $discoveryRemoteLiveOk }
    [ordered]@{ name = 'discover-invoke-cli'; log = 'logs/11-discover-invoke-cli.log'; blocks = $discoverInvoke.blocks; passed = $discoverInvoke.passed; failed = $discoverInvoke.failed; ignored = $discoverInvoke.ignored; minimumPassed = 4; ok = $discoverInvokeOk }
    [ordered]@{ name = 'operator-peer-grant'; log = 'logs/12-operator-peer-grant.log'; blocks = $operatorPeerGrant.blocks; passed = $operatorPeerGrant.passed; failed = $operatorPeerGrant.failed; ignored = $operatorPeerGrant.ignored; minimumPassed = 4; ok = $operatorPeerGrantOk }
    [ordered]@{ name = 'cap-revocation-e2e'; log = 'logs/14-cap-revocation-e2e.log'; blocks = $capRevocationE2e.blocks; passed = $capRevocationE2e.passed; failed = $capRevocationE2e.failed; ignored = $capRevocationE2e.ignored; minimumPassed = 6; ok = $capRevocationE2eOk }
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
    accountOfflineWp5EnvGatedSkip = $accountOfflineWp5EnvGatedSkip
    lapWp4EnvGatedSkip = $lapWp4EnvGatedSkip
    lapWp4AuthEnvGatedSkip = $lapWp4AuthEnvGatedSkip
    scope = 'Single-host loopback only and local state; NOT roadmap M3 acceptance or security fault tolerance. R18P1-02 is closed/downgraded only as authenticated coordinator scope: signed votes, quorum term certificate, signed lease and persistent local high-water; this is not consensus/BFT and not a claim of security-fixed or production failover. Member book is a local caller-provided certificate list without account-authority signature; term certificate derives from signed votes but is not an independent quorum-signed object; fencing is local high-water only with no external CAP/Resource consumer; 3 state dirs are on one host, with no 3 VM/LAN or network vote transport; legacy coordination remains explicit --coordination-only. Default CI lap_wp4_auth_e2e is env-gated skip/pass; the real auth CAP e2e was run via clients/cli/scripts/lap-wp4-auth-e2e.ps1 (1 passed / 5.52s, not skip). WP5 default account e2e and legacy WP4 e2e are env-gated skip/pass. Test-key artifacts live only under .meta and are not committed. ResourceBytes has no total cap/eviction; SimulatedCamera testOnly has no compile-time gate; FFI LAN evidence is Linux x86_64 C harness + VM + testOnly SimulatedCamera (not a real phone or camera); LAN revoked untested; release builds must not include test-support; round23 lan_probe Learning fix is covered by copied provider/mock CAP; phone/Flutter/Android/iOS and real devices not run. Console Node API (round37): grants.list/revoke, audit.list and invocations.list are over stdio; grants.revoke has no caller authentication or connection-principal check and relies on the explicit same-OS-user local trust boundary; actor is a local_user/local-stdio label, not authentication; revoke audit is decision=revoked (capability grants.revoke, major 0), not an authorize decision; GrantStore revoke_with_outcome is atomic under its write lock and only NewlyRevoked writes one revoked audit; other revoke paths are not audited; invocations are in-memory VecDeque cap 200 and not persistent; Console client/UI is wired and Audit UI distinguishes revoked; no events.poll; grants.list has no pagination; ProbeRunner hard-asserts revoke semantics; visual/click-level acceptance remains unverified. Console approvals Phase1+2 (round39): ApprovalRegistry+AgentRunHost+stdio-only wire; one-shot TTL/limits, ApprovalView explicit whitelist + Debug redaction; real assembly approval->tool success e2e calls Node methods directly (not stdio NDJSON); per-run Grant is test-only; run.cancel pending only; Console approvals/run UI is wired in round40 (FakeNode 24; no real-Node pending UI e2e, no click/visual acceptance). Round42: serve_stdio_io uses bounded fill_buf/consume with a 4MiB+1 raw limit; oversized input yields protocol.frame_too_large with omitted id then closes; ApprovalView whitelist plus Debug redaction; workflow prompt/description remain free-text approval summaries (not tool input); e2e uses in-memory pipes; per-run Grant test-only; Console UI real pending/visual still unverified. Round43: Console paging limit50/filter and strict KITX_CONSOLE_SMOKE gate with --probe-expect. Round44: approvals always-poll every 2s even when pending0, explicit rearm on Render/refresh/actions, OnClosing immediate Stop and _closing guard; test-only fake host via KITX_CONSOLE_FAKE_NODE enables populated 120 approval smoke (paging/filter/tick). Round45: OnAutoRefreshTimerTick finally checks _closed/_closing, Stops and skips Render; close-during-tick fake slow exits0 6.3s; --auto-agent is env-gated and drives fake running->completed through the real OnAgentStartClick handler with timer rearm/stop; Smoke26 includes the new run.authorize fake test (was 24). Round46: real Node pending approval observed in Console default u-local Ask (no grant) via probe-approval and --auto-approval window handler; only Console deny resolved (no auto approve), terminal completed exit0 with audit0/inv0 proves the tool was not executed; --probe-approval/--auto-approval require KITX_CONSOLE_SMOKE=1. Round47: real approve attempt under dev-test identity clears Ask only, then governance fail-closed permission.denied (run exitCode8 pending0; audit deny grantId null; invocations0; wildcard usage0->0); local_user wildcard is not inherited by agent_session. --probe-approval-approve exit0 means governance_denied blocker confirmed, not approve success. Auto-approval window smoke hard-asserts and failures exit1. Round48: run.authorize gives an explicit narrow one-time agent_session Grant (maxCalls1, requireApproval true, exact capability/resources, subject agent_session(runId).on_behalf_of(default), issuer grant_issuer, expiresAt card expiry, no wildcard inheritance); same card reused=true, lifecycle revokes on finished/cancel/fail/expiry, approvalId raw-runId unique namespace, e2e approve success Allow exactly1 usage1 revokedAt. Round49: Console wires real run.authorize+approve success with default u-local; two-step confirm, no wildcard, audit2=Allow1+waiting1, usage1+revokedAt; advanced approve-only not auto-tested; grant audit ring not wired UI, run.authorize stdio trust no caller auth; Smoke26 (Round52 fixes the authorize/worker race via global lifecycle lock). Round50: agent tool calls recorded in the same invocations ring via terminal trace observer (tool_call_finished; Weak<NodeCore>; cap200; no input/output; success/approve-only-failed/deny/cancel/stdio/ring e2e); no live observation, no dedup, synthetic requestId agent-{invocationId}. Round51: agentRunId exact AND filter on invocations.list; DTO optional agentRunId + UI badge/filter (full runId exact); ordinary invocations nil; fake fixture3 + Smoke26; real probe terminal invocations.total1=runId; terminal-only, no dedup/persistence; Round52: global lifecycle Mutex serializes authorize/finish/cancel/mark_failed with lock order lifecycle→run table/registry/authorizations→GrantStore, Barrier race test no active grant/binding; side_effect_tool/resource e2e via test-only set-wallpaper provider excludes scope-only desktop.wallpaper.write from resources, no wildcard, Allow1/usage1/revokedAt/invocation set-wallpaper no IO; e2e7/node lib86/workspace886; P2 global serialization/one-shot Barrier/test-only provider/terminal-only/no Console现场 tap; not M3 roadmap completion.'
    caveats = @('R14P1-01/R14P1-02 closed: FFI concrete grants and CAP-revocation behavior tests are present', 'Mock CAP is loopback HTTP only; the real CAP TLS path is not covered by e2e', 'R16P2-01: FFI ResourceBytes has no total byte cap or TTL/revocation eviction', 'SimulatedCamera testOnly is an explicit --with-simulated-camera release CLI flag without a compile-time feature gate', 'WP3 CLI camera/download evidence is loopback simulated-camera only; the VM/WSL LAN re-test has not been run', 'FFI LAN evidence is Linux x86_64 C harness + VM + testOnly SimulatedCamera (synthetic 165B PNG), not a real phone or real camera', 'LAN revoked-peer rejection was not tested; revoked/stale/bad-sig are covered only by loopback cap_revocation_e2e', 'Release builds must not include test-support (crate compile_error); camera evidence uses debug+test-support', 'Android/iOS/Dart/Flutter, real devices and real cameras were not run', 'download_resource collects the whole response and ResourceBytes is unbounded', 'R13P1-03: operator grant runtime revoke has no CLI path', 'FFI network.grants subject does not enforce operator-style accountId/deviceId consistency', 'R18P1-02 closed/downgraded only as authenticated coordinator scope: signed votes, quorum term certificate, signed lease and persistent local high-water; not consensus/BFT, not security-fixed and not production failover', 'Auth LAP member book is a local caller-provided certificate list without account-authority signature; term certificate derives from signed votes but is not an independent quorum-signed object', 'Auth LAP fencing is local high-water only with no external CAP/Resource consumer; 3 state dirs are on one host, with no 3 VM/LAN or network vote transport; legacy coordination remains explicit --coordination-only', 'Default CI lap_wp4_auth_e2e is env-gated skip/pass when KITX_ACCOUNT_WP4_CAP_EXE is unset; the real auth CAP e2e was run via clients/cli/scripts/lap-wp4-auth-e2e.ps1 (1 passed / 5.52s, not skip) and is not claimed by default CI', 'WP4 default CI lap_wp4_real_cap_e2e is env-gated skip/pass when KITX_ACCOUNT_WP4_CAP_EXE is unset; the real 3-state-dir e2e was run via clients/cli/scripts/lap-wp4-real-cap-e2e.ps1 in the local .meta logs and is not claimed by default CI', 'The real WP4 e2e uses 3 state dirs on one host, loopback CAP and synthetic --now-ms time (no 3 VM/LAN, no daemon kill)', 'WP5 default CI account_offline_wp5_e2e is env-gated skip/pass when KITX_ACCOUNT_WP5_CAP_EXE is unset; the real CAP e2e was run locally via clients/cli/scripts/account-cli-wp5-e2e.ps1 and is not claimed by default CI', 'Test-key artifacts (issuer seed/private keys) live only under .meta and are not committed', 'LapStore has no cross-process lock or fsync', 'The round23 lan_probe Learning fix is covered by a copied LearningTestProvider and mock CAP (loopback HTTP), not by the actual lan_probe example; real CAP/LAN re-run is pending', 'Console scaffold (clients/console round31-40, incl. the Avalonia App and grants/audit/invocations plus approvals/run UI) is not covered by this m3-network gate or workflow; local dotnet App+Smoke builds passed and Smoke 26/26; adding dotnet CI is follow-up work', 'grants.revoke has no caller auth or connection-principal check on the stdio control plane; accepted only under the explicit same-OS-user local trust boundary (P2 in that scope, P1 if exposed to multi-client, cross-user or network). actor=local_user/local-stdio is only a label, not authentication; the revoked audit row is not authorization', 'grants.revoke now writes a decision=revoked audit record on first actual revoke (alreadyRevoked does not duplicate); grants.list has no pagination; invocations.list is an in-memory VecDeque capped at 200 and not persistent; no events.poll or automatic invocation refresh', 'Console grants/audit/invocations client DTOs and UI are wired in round34 (mapping aligned; revoke requires selected grant then explicit Confirm, Cancel sends no request), but no pixel or click-level acceptance was performed; Smoke 26/26 includes the round40 approvals/run additions and the round49 run.authorize fake case', '--auto-invoke, --auto-pages, --auto-close-ms and --auto-agent are smoke-only flags gated by KITX_CONSOLE_SMOKE exactly "1" after trim; missing or any other value exits 2 before Avalonia/Node creation. Any auto flag triggers the gate; --probe and --probe-expect are not UI-gated. They do not auto-revoke or auto-authorize', 'The UI revoke confirmation only mitigates accidental clicks; it is not caller authentication. grants.revoke still has no caller auth or connection-principal check on the stdio control plane and relies on the same-user local trust boundary', 'The revoked audit row uses capability grants.revoke and major 0 (not an invocable capability), reason operator_revoked, binding local-stdio; it is not an authorize allow/deny decision and does not modify grant usage', 'GrantStore revoke_with_outcome is atomic under its write lock: only the one NewlyRevoked caller writes the revoked audit row; a 2-thread Node console_api test and an 8-thread store revocation_audit test assert exactly one winner. Other revoke paths are not audited. The Audit UI now distinguishes revoked rows; visual and click-level acceptance remains unverified', 'ProbeRunner hard-asserts revoke/approval/run and --probe-expect outcome (denied|succeeded only, requires --probe; mismatch exit1; unset warns and remains exit0); README states the first-success revoked audit accurately; no pixel or click-level acceptance was performed', 'Console approvals Phase1+2: ApprovalRegistry+AgentRunHost+wire; approval pending/TTL default 300s in assembly (register accepts caller expiry with no global upper bound), pending cap 64 / per-run 16, terminal ring 256, one-shot resolve with same-decision idempotency and different-decision conflict, stale card digest rejected', 'ApprovalView now uses explicit whitelists (sanitize_agent_action and sanitize_workflow_card): input and unknown fields are not copied; to_json and digest_material re-sanitize; manual Debug impls do not print action/workflow/summary; ActionRequest Debug is digest-only and AgentRunStartRequest Debug is length-only. Workflow prompt/description/source remain free-text approval summaries (not tool input) and would need tightening if raw input ever enters them', 'The console_agent_approval_e2e success fixture uses real assembly RecorderRegistry+dispatcher but calls Node methods directly; console_approvals_stdio_e2e separately drives real serve_stdio_io with in-memory full-duplex channel pipes (not an OS pipe) over NDJSON frames', 'Console approvals e2e proves approval->tool success (exit0/error null/Allow audit/calls_used>=1) and deny/cancel non-execution; run.start fails closed without provider/manifests/grant store; no global concurrent run cap; no caller auth beyond the same-OS-user stdio trust boundary', 'Round40 Console approvals/run UI: GetApprovals/ResolveApproval/StartAgentRun/GetRunStatus/CancelAgentRun DTO mapping; approve/deny require selected pending card then confirmation with expectedCardDigest then Confirm, Cancel sends no request, terminal cards cannot resolve; default u-local path is safe; finish-only completed is not authorization success. FakeNode scenarios are a real child-process set (Smoke26 includes the new run.authorize fake case); round46 --probe-approval and --auto-approval exercised a real Node pending approval in Console default u-local (grants0) through handler paths (deny only), but no mouse click/pixel/visual acceptance was performed; round43 approvals list uses limit50 with offset/filter/hasMore and a 2s auto-refresh DispatcherTimer on the UI thread (busy guard); no persistence; real pending placement is verified; round49 Console probe/auto-authorize run.authorize -> approve path is verified; visual acceptance remains unverified', 'console_approvals_stdio_e2e: serve_stdio wrapper unchanged (stdin/stdout, no auth); e2e uses serve_stdio_io with in-memory pipes and real NDJSON request/frame parsing; success run.start/pending ping/approve/run.status completed exit0/pending0/Allow audit once and deny/cancel no kernel; per-run Grant directly inserted (test-only); no raw input; unknown approval uses real ErrorFrame approval.not_found', 'read_frame_bounded replaces unbounded read_until with fill_buf/consume and a 4MiB+1 raw limit (no buffered oversized line); oversized input yields ErrorFrame protocol.frame_too_large with id omitted and the server closes; exactly MAX+CRLF is accepted. Tests still use in-memory pipes (not OS pipes); Console real pending approval was verified round46 (deny only, handler-driven); Round49 Console probe-approval-authorize and auto-approval-authorize now exercise run.authorize (default u-local, read_only system.info@1, resources[]); UI click/pixel/visual acceptance remains unverified; no persistence; round43 UI paging limit50/filter/2s timer; --auto-* gated by KITX_CONSOLE_SMOKE=1', 'Round42 frame tests: 3 frame_limit unit tests (normal/blank/exact boundary/oversize does not consume rest) are part of node lib (74 at round42; now 81); console_approvals_stdio_e2e grew 2->4 with oversized close and exact MAX+CRLF cases; ApprovalView Debug/whitelist covered by agent-runtime lib96', 'Round44/45 Console timer: approvals always-polls every 2s while connected and data loaded (not gated on Pending>0); it skips ticks while a pending card is selected/confirming and keeps the timer enabled; leave/disconnect/error/no data stops. Agentrun polls only nonterminal. UpdateAutoRefreshTimer is re-armed at Render end, after refresh methods and in confirm/start/cancel click finally. OnClosing immediately Stops the timer and sets _closing; OnClosed and CloseAfterCleanup also Stop. Round45: after each await and in finally OnAutoRefreshTimerTick checks _closed/_closing, Stops and skips Render; OnSessionChanged renders only when !_closed && !_closing. Close-during-tick fake approvals-slow (first list instant, later list 3s) exits0 6.3s with skip Render log, tickObserved false and no leftover. --auto-agent is inside the auto gate and drives agentrun page -> default goal/script -> real OnAgentStartClick handler; fake agentrun-polls returns running twice then completed exit0 endedAt (timer ON, ticks2, then OFF). Fake host is test-only; round46 real Node default u-local pending approval was observed running/pending1 and denied via Console probe/auto-approval handlers; Console round46 only deny path; Round48 Node e2e adds run.authorize narrow agent_session Grant + approve success; round49 Console adds probe-approval-authorize/auto-approval-authorize real success; no click/pixel; Smoke26 (one run.authorize fake case added)', 'Round43/44 gate and probe-expect remain: KITX_CONSOLE_SMOKE missing or not exactly 1 exits 2 before Avalonia/Node; --probe-expect only denied|succeeded and requires --probe, mismatch prints actual/FAIL and exits 1, unset warns but stays exit0; --probe is outside the auto gate. Populated fake host smoke is not real Node pending and has no UI click/visual acceptance; no persistence; still not Console completion', 'Round45 fake host: only Smoke executable with --stdio and non-empty KITX_CONSOLE_FAKE_NODE enters FakeNode.Run(scenario); App reaches it only when --node points at Smoke exe; production Node path unaffected. approvals-many gives 120 pending with limit/offset/runId/source/includeResolved filtering (runId40/source60), approvals-slow delays later list calls 3s for close-during-tick, agentrun-polls returns running twice then completed exit0 via --auto-agent. Fake lacks capabilities/grants/audit/invocations on non-approval pages. Populated fake is still test-only; real pending approval is covered separately in round46 via probe-approval/auto-approval (deny only), not via this fake; no click/pixel; Smoke26 includes the run.authorize fake test (was 24)', 'Round46 Console real pending approval: default u-local grants0 real kitx-node --stdio; run.start search_capabilities -> call_tool kitx.system.info@1 -> finish gives pendingApprovals1 and real ApprovalView card apr-0001 (read_only_tool, pending, system.info@1, reason Ask, effects pure, permissions0, requiresApproval false, cardDigest, no input field). No grant/require_approval recorder and no auto approve; 500ms later still pending/running pending1; only Console deny resolves (denied/decision deny/scope once/resolvedBy local-stdio/alreadyResolved false). run terminal completed exit0 pending0 error null, but audit.total=0 invocations.total=0 proves the tool was not executed; exit0 comes from finish and is not tool success. --probe-approval requires KITX_CONSOLE_SMOKE=1, cannot combine with --probe, exits2 without env, and has explicit fail exit1 assertions', 'Round46/47 --auto-approval window smoke requires KITX_CONSOLE_SMOKE=1 (exits2 without env). It drives real OnAgentStartClick -> pending1 -> real ApprovalRow -> BeginApprovalConfirmation deny with digest -> OnConfirmApprovalClick -> denied -> terminal -> audit0/inv0; deny only, no auto approve. Round47: auto-approval smoke now hard-asserts connected/run.start/pending1/card/no input/digest/capability/ApprovalRow/confirmPanel deny digestMatches/rowStillPending/resolution denied/terminal pending0/audit0/inv0; failures set Program.SmokeExitCode=1 through the lifetime return override. Fake duplicate run.start fails with FAIL and exit1 (12.6s); real default auto-approval PASS exit0 (13.1s). No mouse click/pixel; Smoke26 includes the new run.authorize fake case (was 24)', 'Round47 Console approve attempt (dev-test identity console-ui): ready local_user/u-kitx-test-console-ui grants1 wildcard grant-test-console-ui subject local_user usage0; run.start pending1/running; 500ms still pending; approvals.resolve approve+expectedDigest -> approved/decision approve/scope once/resolvedBy local-stdio/alreadyResolved false; run terminal completed exitCode8 pending0 error null; audit.total1 decision deny errorCode permission.denied missing kitx.system.info@1 grantId null principal agent_session/run-... onBehalfOf local_user; invocations.total0; wildcard grant usage callsUsed 0->0. Approve only lifts Agent Ask; governance still requires a matching agent_session Grant, and local_user wildcard is NOT inherited to agent_session (fail closed expected). Do not auto-expand local_user wildcard; Round48 implements the explicit narrow agent_session grant flow via run.authorize; Console --probe-approval-approve still does not call it (blocker remains)', 'Round47 --probe-approval-approve requires KITX_CONSOLE_SMOKE=1 and --dev-test-identity, cannot combine with --probe/--probe-approval; no env, no dev identity, or with --probe exits2. It exits0 for outcome success (Allow+invocations>=1) OR outcome governance_denied (known blocker); unexpected result exits1. Therefore exit0 here means blocker confirmed, NOT approve success; the command name can be misread by CI (P2). This probe covers only deny or approve-blocker; separate --probe-approval-authorize / --auto-approval-authorize add the Console run.authorize+approve success path; no mouse click/pixel; no persistence', 'Round48 run.authorize: authorize_pending under ApprovalRegistry lock rechecks pending/digest/expiry then issue (GrantStore insert) and records authorized_grant_id; second call on same card returns reused=true and the original grantId; terminal/expired cards are not reused. AgentRunHost authorizes only running card with matching run_id/digest and agent read_only/side_effect_tool kind; subject=agent_session(runId).on_behalf_of(default), issuer=grant_issuer (local_user/account), exact capability id@major, resources from kernel contract, maxCalls=1, requireApproval=true, expiresAt=card expiry, delegable=false; no wildcard. AuthorizationScopeHint is pending/UI-only and not in cardDigest; run.authorize does not trust it and rederives exact scope from view capability + kernel contract; local_user wildcard is NOT inherited. Lifecycle revokes run grants on run_finished/cancel/fail/expiry sweep with revoke_with_outcome; independent grant.issued/grant.revoked ring256 (not wired to Console UI). e2e approve+run.authorize -> completed exit0 -> Allow exactly1 -> usage.callsUsed1 -> revokedAt nonnull; cancel/deny/without-authorize/stale negatives pass. Round52 fixes the authorize vs worker finish race with a global lifecycle mutex serializing authorize/finish/cancel/mark_failed in a consistent lock order lifecycle -> run table/registry/authorizations -> GrantStore; Barrier race test asserts no active grant/binding left. P2 now: global lifecycle mutex throughput limited; one-shot Barrier not stress loop; run.authorize still stdio trust without caller auth; Console round49 now wires run.authorize in probe/auto paths (advanced approve-only not auto-tested)', 'Round48 approvalId namespace fix: wire approvalId = raw_approval_id-run_id and request_id the same, avoiding AgentRuntime per-run apr-0001 collisions in the global Node registry. Cross-run concurrent/duplicate registration tests reproduce the old conflict; same-run raw apr-0001 request_id remains compatible. e2e at round48: console_agent_approval_e2e 6 (added run_authorize_rejects_stale_digest_and_cross_run_approval, approval_without_run_authorize_is_denied_by_governance, run_cancel_after_authorize_revokes_grant_and_never_executes_tool), node lib 83/workspace 882; later round51 node lib84/workspace883; round52 node lib86/workspace886, console_agent_approval_e2e 7 (set-wallpaper)', 'Round49 Console real run.authorize + approve success (default u-local grants0): pending card authorizationScope eligible=true subject agent_session/run-... onBehalfOf local_user/u-local capabilities=[kitx.system.info@1] resources=[] maxCalls1 expiresAt=card; wrong digest run.authorize -> approval.stale, no grant, card still pending; correct digest run.authorize strict 3 fields -> grant reused=false issuer local_user/u-local subject agent_session onBehalfOf local_user capability only kitx.system.info@1 resources[] maxCalls1 expiry same requireApproval true delegable false; repeat -> reused=true same grantId; grants.total1 no wildcard callsUsed0; resolve approve same digest -> approved/once -> run completed exit0 pending0; audit.total2 = Allow exactly1 grantId match + waiting_for_approval; usage.callsUsed1; revokedAt nonnull. UI two-step: main Authorize-this-run-and-approve only when scope eligible, second confirm shows scope/order; grants.total0 until confirm; --auto-approval-authorize drives real OnAgentStartClick -> pending1 -> real ApprovalRow -> BeginApprovalConfirmation(authorize_approve) -> run.authorize then approvals.resolve approve; advanced approve-only remains not auto-tested; deny unchanged', 'Round49 gates/bounds: --probe-approval-authorize requires KITX_CONSOLE_SMOKE=1, only default u-local (no --dev-test-identity), cannot combine with --probe/--probe-approval/--probe-approval-approve; no env, dev identity, or combined probe exits2; --auto-approval-authorize is inside the auto gate and exits2 without env. Round50 closes the earlier invocations.total0 ring gap for agent tool calls through the terminal trace observer; success evidence now includes the invocation ring entry plus Allow record + usage1 + revokedAt. Round52 adds side_effect_tool/resource coverage via test-only kitx.desktop.set-wallpaper@1 (effects writes; resource.read media:image/* plus scope-only desktop.wallpaper.write; scope-only NOT resource; capabilities only set-wallpaper@1; resources only media:image/*; Allow1, usage1, revokedAt, invocation set-wallpaper no IO). No mouse click/pixel/visual; no grants.create/persistence; Smoke26', 'Round50 agent invocation observability: AgentRunHost terminal trace observer parses report.payload.trace.envelopes[] kind=tool_call_finished (falls back events), fields invocationId/capability/status/failure.code/durationMs; writes summary only, no input/output; policy/cancel with no tool_call_finished create no entry; observer installed via Node::set_agent_run_host. NodeInvocationObserver holds Weak<NodeCore> (avoids cycle), push_front into the SAME recent_invocations ring capped 200 with pop_back; ordinary invoke has no agentRunId, agent entries carry optional agentRunId JSON. e2e success yields one invocation: agentRunId=runId, capability kitx.system.info@1 major1, status succeeded, traceId, startedAt>0, durationMs, principal agent_session onBehalfOf, error absent, no input/includeProcess; approve-only without authorize => failed+errorCode; deny/cancel => no agent entry; stdio real NDJSON success likewise. Ring test 205->200 newest first; same cap as ordinary invokes. Limits: terminal trace only so no live in-flight agent invocation; no dedup for repeated invocationId envelope; synthetic requestId agent-{invocationId} (not original request); only tool_call_finished (policy/cancel no fake entry); Round51 adds agentRunId exact filter + DTO/UI badge/filter + fake fixture3; terminal-only/no dedup/no persistence remain', 'Round51 agentRunId invocation filter & UI: InvocationsListWire.agent_run_id Option (protocol read_optional_text rejects empty string); Node filter agentRunId exact-match AND with status/capability/major/traceId; normal invocations have None and do not match; total/offset/hasMore computed after filtering; protocol tests + node multiple-run filter/paging tests. NodeInvocationSummary.AgentRunId optional; client sends agentRunId only when non-blank after trim; InvocationRow AgentRunId/HasAgentRunId/badge/details; UI filter box and exact full runId input; FakeNode fixture3 mixed with exact AND + unknown/trace; Smoke26 asserts agentRunId parsed, ordinary nil, failed nil, filter/AND/unknown/trace. Real probe-authorize terminal invocations.total1 with agentRunId=runId/succeeded/system.info; audit Allow1+waiting1; usage1/revokedAt. P2: exact-only/no prefix/fuzzy, UI requires full runId manual input, terminal-only observer, no dedup/persistence', 'Round52 lifecycle lock order: HostInner.lifecycle global Mutex serializes authorize (running check -> scope -> registry.authorize_pending insert -> binding) with run_worker finish (terminal+revoke), cancel, mark_failed; lock order lifecycle -> run table/registry/authorizations -> GrantStore with no reverse; authorize failure/binding poison revokes grant. Race test authorize_and_terminal_finish_race_never_leaves_active_grant uses Barrier authorize vs mark_failed and asserts no active grant/binding. P2: global lifecycle mutex serializes all runs for correctness first (throughput limited); Barrier race test is single-shot, not a stress loop; observer remains terminal-only; no Console现场 tap; set-wallpaper provider test-only', 'Round52 side_effect_tool/resource derivation e2e: test-only scenario provider kitx.desktop.set-wallpaper@1; effects writes => side_effect_tool; permissions resource.read media:image/* + scope-only desktop.wallpaper.write; pending hint capabilities [set-wallpaper@1], resources media:image/*, maxCalls1, expiry card; run.authorize result same; GrantStore caps only set-wallpaper@1, resources only media:image/* (scope-only excluded), maxCalls1, requireApproval true, expiry card, delegable false; approve -> completed exit0, Allow exactly1 grantId, matched_requested/matched_resources media:image/*, no Deny, usage1, revokedAt, invocations_for_run1 set-wallpaper succeeded no input/output; no wildcard. e2e now 7 (console_agent_run_side_effect_tool_authorization_uses_contract_resource_scope added), node lib86, workspace886, node-cli195; observer terminal-only; no click/pixel')
    logs = [ordered]@{ check = 'logs/01-check.log'; workspaceTest = 'logs/02-test.log'; buildAll = 'logs/03-build-all.log'; ffiTest = 'logs/04-ffi-test.log'; fmt = 'logs/05-fmt.log'; nodeCli = 'logs/06-node-cli.log'; network = 'logs/07-network.log'; discoveryLive = 'logs/08-discovery-live.log'; multiNodeLive = 'logs/09-multi-node-live.log'; discoveryRemoteLive = 'logs/10-discovery-remote-live.log'; discoverInvokeCli = 'logs/11-discover-invoke-cli.log'; operatorPeerGrant = 'logs/12-operator-peer-grant.log'; ffiRelease = 'logs/13-ffi-release.log'; capRevocationE2e = 'logs/14-cap-revocation-e2e.log'; kitxRemote = 'logs/15-kitx-remote.log'; lapPersistence = 'logs/16-lap-persistence.log'; lapCli = 'logs/17-lap-cli.log'; accountOfflineWp5 = 'logs/18-account-offline-wp5.log'; lapWp4RealCap = 'logs/19-lap-wp4-real-cap-e2e.log'; lapAuth = 'logs/20-lap-auth.log'; lapWp4AuthE2e = 'logs/21-lap-wp4-auth-e2e.log'; consoleApi = 'logs/22-console-api.log'; revocationAudit = 'logs/23-governance-revocation-audit.log'; governanceKernelAdapter = 'logs/24-governance-kernel-adapter.log'; consoleApprovalsWire = 'logs/25-console-approvals-wire.log'; consoleAgentApprovalE2e = 'logs/26-console-agent-approval-e2e.log'; consoleApprovalsStdioE2e = 'logs/27-console-approvals-stdio-e2e.log'; agentRuntimeLib = 'logs/28-agent-runtime-lib.log' }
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
$md.Add("- New: discover_invoke_cli **$discoverInvokeOk** ($($discoverInvoke.passed) passed); operator_peer_grant **$operatorPeerGrantOk** ($($operatorPeerGrant.passed) passed); FFI abi_v1 **$ffiAbiOk** ($($ffiAbi.passed)); FFI network_listener **$ffiNetworkListenerOk** ($($ffiNetworkListener.passed)); FFI release build **$ffiReleaseOk**")
$md.Add("- cap_revocation_e2e **$capRevocationE2eOk** ($($capRevocationE2e.passed) passed); FFI feature cap target **$ffiCapRevocationOk** ($($ffiCapRevocation.passed)); FFI lib **$ffiLibOk** ($($ffiLib.passed)); node lib **$nodeLibOk** ($($nodeLib.passed))")
$md.Add("- LAP persistence **$lapPersistenceOk** ($($lapPersistence.passed) passed); lap_cli **$lapCliOk** ($($lapCli.passed) passed); account_offline_wp5_e2e **$accountOfflineWp5Ok** ($($accountOfflineWp5.passed) passed; envGatedSkip=$accountOfflineWp5EnvGatedSkip)")
$md.Add("- lap_wp4_real_cap_e2e **$lapWp4RealCapOk** ($($lapWp4RealCap.passed) passed; envGatedSkip=$lapWp4EnvGatedSkip)")
$md.Add("- lap_auth **$lapAuthOk** ($($lapAuth.passed) passed); lap_wp4_auth_e2e **$lapWp4AuthE2eOk** ($($lapWp4AuthE2e.passed) passed; envGatedSkip=$lapWp4AuthEnvGatedSkip)")
$md.Add("- console_api **$consoleApiOk** ($($consoleApi.passed) passed)")
$md.Add("- revocation_audit **$revocationAuditOk** ($($revocationAudit.passed) passed); governance kernel-adapter **$governanceKernelAdapterOk** ($($governanceKernelAdapter.passed) passed)")
$md.Add("- console_approvals_wire **$consoleApprovalsWireOk** ($($consoleApprovalsWire.passed) passed); console_agent_approval_e2e **$consoleAgentApprovalE2eOk** ($($consoleAgentApprovalE2e.passed) passed)")
$md.Add("- console_approvals_stdio_e2e **$consoleApprovalsStdioE2eOk** ($($consoleApprovalsStdioE2e.passed) passed)")
$md.Add("- agent-runtime lib **$agentRuntimeLibOk** ($($agentRuntimeLib.passed) passed)")
$md.Add("- Scope: single-host loopback/local state only; **not roadmap M3 acceptance or security fault tolerance**. R18P1-02 closed/downgraded only as authenticated coordinator scope (signed votes, quorum term certificate, signed lease, local high-water), not consensus/BFT or production failover. Member book is a local caller-provided certificate list without account-authority signature; term cert not independent quorum-signed; fencing local high-water only, no external CAP/Resource consumer; 3 state dirs same host, no 3 VM/LAN; legacy coordination explicit --coordination-only; default CI auth e2e env-gated skip, real auth e2e via script 5.52s; test-key artifacts only .meta; ResourceBytes no cap; testOnly no compile-time gate; FFI LAN is Linux x86_64+VM+testOnly sim camera; LAN revoked untested; release no test-support; phone/Android/iOS not run.")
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

Write-Host ("M3 gate summary: status=$status checks=$(@($script:checks | Where-Object { $_.ok -eq $true }).Count)/$($script:checks.Count) workspace=$($workspace.passed)/$($workspace.failed)/$($workspace.ignored) ffi=$($ffi.passed)/$($ffi.failed)/$($ffi.ignored) nodeCli=$($nodeCli.passed)/$($nodeCli.failed)/$($nodeCli.ignored) network=$($network.passed)/$($network.failed)/$($network.ignored) discoveryLive=$($discoveryLive.passed)/$($discoveryLive.failed)/$($discoveryLive.ignored) multiNodeLive=$($multiNodeLive.passed)/$($multiNodeLive.failed)/$($multiNodeLive.ignored) discoveryRemoteLive=$($discoveryRemoteLive.passed)/$($discoveryRemoteLive.failed)/$($discoveryRemoteLive.ignored) discoverInvokeCli=$($discoverInvoke.passed)/$($discoverInvoke.failed)/$($discoverInvoke.ignored) operatorPeerGrant=$($operatorPeerGrant.passed)/$($operatorPeerGrant.failed)/$($operatorPeerGrant.ignored) ffiAbi=$($ffiAbi.passed) ffiNetworkListener=$($ffiNetworkListener.passed) ffiCapRevocation=$($ffiCapRevocation.passed) ffiLib=$($ffiLib.passed) nodeLib=$($nodeLib.passed) ffiRelease=$ffiReleaseOk capRevocationE2e=$($capRevocationE2e.passed)/$($capRevocationE2e.failed)/$($capRevocationE2e.ignored) kitxRemote=$($kitxRemote.passed)/$($kitxRemote.failed)/$($kitxRemote.ignored) lapPersistence=$($lapPersistence.passed)/$($lapPersistence.failed)/$($lapPersistence.ignored) lapCli=$($lapCli.passed)/$($lapCli.failed)/$($lapCli.ignored) accountOfflineWp5=$($accountOfflineWp5.passed)/$($accountOfflineWp5.failed)/$($accountOfflineWp5.ignored) accountOfflineWp5Skip=$accountOfflineWp5EnvGatedSkip lapWp4=$($lapWp4RealCap.passed)/$($lapWp4RealCap.failed)/$($lapWp4RealCap.ignored) lapWp4Skip=$lapWp4EnvGatedSkip lapAuth=$($lapAuth.passed)/$($lapAuth.failed)/$($lapAuth.ignored) lapWp4Auth=$($lapWp4AuthE2e.passed)/$($lapWp4AuthE2e.failed)/$($lapWp4AuthE2e.ignored) lapWp4AuthSkip=$lapWp4AuthEnvGatedSkip consoleApi=$($consoleApi.passed)/$($consoleApi.failed)/$($consoleApi.ignored) revocationAudit=$($revocationAudit.passed)/$($revocationAudit.failed)/$($revocationAudit.ignored) governanceKernel=$($governanceKernelAdapter.passed)/$($governanceKernelAdapter.failed)/$($governanceKernelAdapter.ignored) consoleApprovalsWire=$($consoleApprovalsWire.passed)/$($consoleApprovalsWire.failed)/$($consoleApprovalsWire.ignored) consoleAgentApprovalE2e=$($consoleAgentApprovalE2e.passed)/$($consoleAgentApprovalE2e.failed)/$($consoleAgentApprovalE2e.ignored) consoleApprovalsStdioE2e=$($consoleApprovalsStdioE2e.passed)/$($consoleApprovalsStdioE2e.failed)/$($consoleApprovalsStdioE2e.ignored) agentRuntimeLib=$($agentRuntimeLib.passed)/$($agentRuntimeLib.failed)/$($agentRuntimeLib.ignored)")
Write-Host "Summary: $summaryJsonPath"
if ($script:failures.Count -gt 0) {
    Write-Host "::error title=M3 gate summary failed::$($script:failures.Count) check(s) failed"
    exit 1
}
Write-Host 'M3 gate summary: PASS'
exit 0