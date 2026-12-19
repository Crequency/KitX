#requires -Version 7
<#
.SYNOPSIS
  M3 single-host two-process live demo: real kitx node --listen + real RemoteClient -> kitx.system.info@1.

.DESCRIPTION
  Runs clients/cli/tests/m3_multi_node_live.rs:
    - server process: real kitx node --listen 127.0.0.1:0 (NodeListener, KSH-1 SoftwareCrypto, ephemeral loopback identity);
    - client: separate node identity (own DeviceCertificate/IdentityAdapter) in the test process, real TCP + KSH-1 handshake,
      then NetworkTransport + RemoteClient.call("kitx.system.info", 1);
    - the test-only --listen-e2e-grant-peer flag injects the Grant; no external Cloud/CAP is needed.
  Output (with --nocapture): server/client nodeIds, endpoint, sessionId, transcriptDigest, invocationId,
  result, contractDigest, resultDigest.

  This is single-host loopback, NOT real LAN/two-device acceptance. It does not do UDP discovery
  (see m3-session's m3-discovery-live.ps1).

.EXAMPLE
  pwsh -NoProfile -File clients\cli\scripts\m3-multi-node-live.ps1
  pwsh -NoProfile -File clients\cli\scripts\m3-multi-node-live.ps1 -LogPath .\m3-live.log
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
$cargoArgs += @("-p", "kitx-cli", "--test", "m3_multi_node_live", "--", "--nocapture", "--test-threads=1")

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
        Write-Host "== m3 multi-node live PASS ==" -ForegroundColor Green
    } else {
        Write-Host ("== m3 multi-node live FAIL (exit " + $exitCode + ") ==") -ForegroundColor Red
    }
} finally {
    Pop-Location
}
exit $exitCode
