#requires -Version 7
<#
.SYNOPSIS
  WP5 e2e: real Ed25519 TLS CAP offline rename -> restart pending -> reconnect bidirectional sync / idempotent.

.DESCRIPTION
  Runs clients/cli/tests/account_offline_wp5_e2e.rs. The test itself inits/spawns/stops/restarts a real
  kitx-account.exe CAP (identity signer, self-signed TLS 1.3, file store) and drives the real kitx CLI:
    sync A/B -> stop CAP -> kitx account rename (offline Ed25519 signature -> pending persisted)
    -> fresh CLI show/pending still pending=1 -> restart CAP -> sync A accepted=1 -> B sees rename
    -> sync again accepted=0 changesReceived=0 -> B-signed rename -> A sees it.
  This script only locates kitx-account.exe and sets KITX_ACCOUNT_WP5_CAP_EXE before cargo test.

  Prereq: KitX-Cloud target\debug\kitx-account.exe exists (cargo build -j 4 --locked in KitX-Cloud).

.EXAMPLE
  pwsh -NoProfile -File clients\cli\scripts\account-cli-wp5-e2e.ps1
  pwsh -NoProfile -File clients\cli\scripts\account-cli-wp5-e2e.ps1 -Exe D:\path\kitx-account.exe
#>
param(
    [string]$Exe = "",
    [string]$CloudDir = "",
    [string]$KitXDir = ""
)

$ErrorActionPreference = "Stop"

if (-not $KitXDir) { $KitXDir = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path }
if (-not $CloudDir) { $CloudDir = Join-Path (Split-Path -Parent $KitXDir) "KitX-Cloud" }
if (-not $Exe) { $Exe = Join-Path $CloudDir "target\debug\kitx-account.exe" }
if (-not (Test-Path -LiteralPath $Exe)) {
    Write-Host ("kitx-account.exe not found: " + $Exe) -ForegroundColor Yellow
    Write-Host "Build KitX-Cloud first: cd <KitX-Cloud>; cargo build -j 4 --locked"
    exit 2
}

$env:KITX_ACCOUNT_WP5_CAP_EXE = (Resolve-Path -LiteralPath $Exe).Path
Push-Location $KitXDir
try {
    & cargo test -j 4 --locked -p kitx-cli --test account_offline_wp5_e2e -- --nocapture --test-threads=1
    $exitCode = $LASTEXITCODE
} finally {
    Pop-Location
}
if ($exitCode -eq 0) { Write-Host "== CLI account WP5 offline-rename e2e PASS ==" -ForegroundColor Green }
exit $exitCode
