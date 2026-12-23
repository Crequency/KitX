#requires -Version 7
<#
.SYNOPSIS
  M3 single-host integrated live: real UDP discovery snapshot -> discovered endpoint -> KSH-1 -> RemoteClient kitx.system.info@1.

.DESCRIPTION
  Runs clients/cli/tests/m3_discovery_remote_live.rs:
    - server process: real kitx node --listen 127.0.0.1:0 --listen-e2e-grant-peer ... --discover
      --discover-bind 127.0.0.1:<serverUdp> --discover-peer 127.0.0.1:<clientUdp>;
    - client (test process): separate node identity, real DiscoveryRunner over a real UDP socket (passive),
      polls runner.snapshot() until the server NodeId appears, asserts trust=discovered, and uses
      snapshot.endpoints[0] (NOT listener stderr) to dial: TcpFrameParts::connect -> handshake_as_client
      -> NetworkTransport -> RemoteClient.call("kitx.system.info", 1);
    - after handshake it calls runner.mark_session_verified and checks the snapshot trust upgrade.
  Output (with --nocapture): discovered snapshot endpoint, sessionId/transcriptDigest, invocationId,
  status, contractDigest, resultDigest, output.

  Single-host loopback only; NOT real LAN/two-device acceptance. Test-only --listen-e2e-grant-peer is used.

.EXAMPLE
  pwsh -NoProfile -File clients\cli\scripts\m3-discovery-remote-live.ps1
  pwsh -NoProfile -File clients\cli\scripts\m3-discovery-remote-live.ps1 -LogPath .\m3-discovery-remote-live.log
#>
param(
    [string]$KitXDir = "",
    [string]$LogPath = "",
    [switch]$NoLocked
)

$ErrorActionPreference = "Stop"
if (-not $KitXDir) { $KitXDir = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path }

$cargoArgs = @("test", "-j", "4")
if (-not $NoLocked) { $cargoArgs += "--locked" }
$cargoArgs += @("-p", "kitx-cli", "--test", "m3_discovery_remote_live", "--", "--nocapture", "--test-threads=1")

Push-Location $KitXDir
$exitCode = 1
try {
    (Get-Process -Id $PID).PriorityClass = "BelowNormal"
    Write-Host ("== cargo " + ($cargoArgs -join " ") + " ==")
    if ($LogPath) {
        & cargo @cargoArgs 2>&1 | Tee-Object -FilePath $LogPath
        $exitCode = $LASTEXITCODE
    } else {
        & cargo @cargoArgs
        $exitCode = $LASTEXITCODE
    }
    if ($exitCode -eq 0) {
        Write-Host "== m3 discovery remote live PASS ==" -ForegroundColor Green
    } else {
        Write-Host ("== m3 discovery remote live FAIL (exit " + $exitCode + ") ==") -ForegroundColor Red
    }
} finally {
    Pop-Location
}
exit $exitCode
