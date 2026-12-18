#requires -Version 7
<#
.SYNOPSIS
  Real CAP revocation live E2E: Cloud TLS CAP -> CLI kitx node --listen (CAP-issued identity) -> success -> CAP revoke -> permission.revoked.

.DESCRIPTION
  Starts a fresh Ed25519 KitX-Cloud CAP with self-signed TLS 1.3 (init --self-signed, serve --tls-cert/--tls-key),
  then runs clients/cli/tests/revocation_live_e2e.rs with:
    KITX_REVOCATION_E2E_BASE_URL=https://127.0.0.1:<port>
    KITX_REVOCATION_E2E_CA_FILE=<data-dir>\tls-cert.pem
  The test drives the real kitx binary with a CAP-issued DeviceCertificate identity file, does a granted
  kitx.system.info call, revokes the client device at the CAP, waits for HttpRevocationSource refresh and
  asserts the next in-session call fails with permission.revoked.

  Prereq: KitX-Cloud\target\debug\kitx-account.exe exists (built separately).
  On this machine, set $env:LIB to a toolset that has msvcrt.lib before running (see m0-runtime 15.1).

.EXAMPLE
  pwsh -NoProfile -File clients\cli\scripts\revocation-live-e2e.ps1
  pwsh -NoProfile -File clients\cli\scripts\revocation-live-e2e.ps1 -Port 56897 -KeepData
#>
param(
    [string]$Exe = "",
    [string]$CloudDir = "",
    [string]$KitXDir = "",
    [int]$Port = 56897,
    [string]$DataDir = "",
    [switch]$KeepData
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
if (-not $DataDir) {
    $DataDir = Join-Path $env:TEMP ("kitx-revocation-live-e2e-" + [guid]::NewGuid().ToString("N").Substring(0, 10))
}
$DataDir = [System.IO.Path]::GetFullPath($DataDir)
New-Item -ItemType Directory -Force -Path $DataDir | Out-Null

$baseUrl = "https://127.0.0.1:$Port"
$tlsCert = Join-Path $DataDir "tls-cert.pem"
$tlsKey = Join-Path $DataDir "tls-key.pem"
$serveOut = Join-Path $DataDir "serve.stdout.log"
$serveErr = Join-Path $DataDir "serve.stderr.log"
$service = $null
$exitCode = 1

try {
    Write-Host "== kitx-account init (Ed25519 identity signer, self-signed TLS) =="
    & $Exe init --data-dir $DataDir --issuer-id "e2e.revocation.live" --issuer-name "KitX revocation live E2E" --base-url $baseUrl --signer identity --self-signed | Out-Null
    if ($LASTEXITCODE -ne 0) { throw ("kitx-account init failed: " + $LASTEXITCODE) }
    if (-not (Test-Path -LiteralPath $tlsCert) -or -not (Test-Path -LiteralPath $tlsKey)) {
        throw ("init --self-signed did not produce TLS materials under " + $DataDir)
    }

    Write-Host ("== serve " + $baseUrl + " ==")
    $service = Start-Process -FilePath $Exe -ArgumentList @("serve", "--data-dir", $DataDir, "--signer", "identity", "--bind", ("127.0.0.1:" + $Port), "--tls-cert", $tlsCert, "--tls-key", $tlsKey) -PassThru -NoNewWindow -RedirectStandardOutput $serveOut -RedirectStandardError $serveErr
    $ready = $false
    $deadline = (Get-Date).AddSeconds(20)
    while ((Get-Date) -lt $deadline) {
        if ($service.HasExited) { break }
        $health = & curl.exe --noproxy "*" --cacert $tlsCert -sS --max-time 3 ($baseUrl + "/v1/health") 2>$null
        if ($LASTEXITCODE -eq 0 -and $health) { $ready = $true; break }
        Start-Sleep -Milliseconds 200
    }
    if (-not $ready) { throw "CAP did not become ready (see $serveErr)" }

    $env:KITX_REVOCATION_E2E_BASE_URL = $baseUrl
    $env:KITX_REVOCATION_E2E_CA_FILE = $tlsCert
    Push-Location $KitXDir
    try {
        Write-Host "== cargo test -p kitx-cli --test revocation_live_e2e -- --nocapture =="
        & cargo test -j 4 --locked -p kitx-cli --test revocation_live_e2e -- --nocapture --test-threads=1
        $exitCode = $LASTEXITCODE
    } finally {
        Pop-Location
    }
    if ($exitCode -ne 0) { throw ("revocation_live_e2e failed: exit " + $exitCode) }
    Write-Host "== revocation live e2e PASS ==" -ForegroundColor Green
}
finally {
    if ($service -and -not $service.HasExited) {
        try { Stop-Process -Id $service.Id -Force -ErrorAction SilentlyContinue } catch { }
    }
    if ($service) { try { $null = $service.WaitForExit(5000) } catch { } }
    if (-not $KeepData) {
        $prefix = [System.IO.Path]::GetFullPath((Join-Path $env:TEMP "kitx-revocation-live-e2e-"))
        if ($DataDir.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
            for ($attempt = 0; $attempt -lt 30; $attempt++) {
                if (-not (Test-Path -LiteralPath $DataDir)) { break }
                try { Remove-Item -LiteralPath $DataDir -Recurse -Force -ErrorAction Stop } catch { }
                if (Test-Path -LiteralPath $DataDir) { Start-Sleep -Milliseconds 100 }
            }
        }
    } else {
        Write-Host ("data kept at " + $DataDir)
    }
}
exit $exitCode
