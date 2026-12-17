#requires -Version 7
<#
.SYNOPSIS
  KitX-Cloud CAP live E2E (default Ed25519 identity signer): init -> serve -> examples/live_cap_ed25519 -> stop.

.DESCRIPTION
  Repeatable script for m3-review 5 "real Ed25519 HTTP integration" evidence.
  It runs against a loopback CAP with the DEFAULT Ed25519 identity signer (no --signer dev):
    init -> serve on 127.0.0.1:<Port> -> cargo run --example live_cap_ed25519 -> stop + clean data dir.
  The example drives: create account -> challenge -> Ed25519 register proof -> identity-verified cert
                    -> sync -> snapshot -> Ed25519 signed Device.Rename (accepted) -> duplicate -> snapshot
                    -> unknown_cursor -> /v1/revocations signature (empty, then revoke -> non-empty).

  Prereq: build KitX-Cloud first (target\debug\kitx-account.exe), or pass -Exe <path>.
    cd <KitX-Cloud>
    cargo build -j 4 --locked
  On this machine, if linking fails with LNK1104 msvcrt.lib set $env:LIB per M0 record 15.1
  in the invoking shell (this script does not hardcode machine paths or change system env).

.EXAMPLE
  pwsh -NoProfile -File runtime\account\scripts\live-cap-ed25519-e2e.ps1
  pwsh -NoProfile -File runtime\account\scripts\live-cap-ed25519-e2e.ps1 -Port 56898 -KeepData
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

if (-not $KitXDir) {
    $KitXDir = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path
}
if (-not $CloudDir) {
    $CloudDir = Join-Path (Split-Path -Parent $KitXDir) "KitX-Cloud"
}
if (-not $Exe) {
    $Exe = Join-Path $CloudDir "target\debug\kitx-account.exe"
}
if (-not (Test-Path -LiteralPath $Exe)) {
    Write-Host ("kitx-account.exe not found: " + $Exe) -ForegroundColor Yellow
    Write-Host 'Build it first (KitX-Cloud):'
    Write-Host ('  cd "' + $CloudDir + '"')
    Write-Host '  cargo build -j 4 --locked'
    Write-Host 'If linker fails with LNK1104 msvcrt.lib, set $env:LIB (M0 record 15.1) before building/running.'
    exit 2
}

if (-not $DataDir) {
    $DataDir = Join-Path $env:TEMP ("kitx-account-ed25519-e2e-" + [guid]::NewGuid().ToString("N").Substring(0, 10))
}
$DataDir = [System.IO.Path]::GetFullPath($DataDir)
New-Item -ItemType Directory -Force -Path $DataDir | Out-Null

$baseUrl = "http://127.0.0.1:$Port"
$serveOut = Join-Path $DataDir "serve.stdout.log"
$serveErr = Join-Path $DataDir "serve.stderr.log"
$service = $null
$exitCode = 1

function Get-CapHealth {
    param([string]$Url)
    $raw = & curl.exe --noproxy "*" -sS --max-time 3 $Url 2>$null
    if ($LASTEXITCODE -ne 0) { return $null }
    return $raw
}

try {
    Write-Host "== kitx-account init (default ed25519 identity signer, loopback only) =="
    & $Exe init --data-dir $DataDir --issuer-id "e2e.kitx.local" --issuer-name "KitX E2E CAP" --base-url $baseUrl --signer identity | Out-Null
    if ($LASTEXITCODE -ne 0) { throw ("kitx-account init failed with exit code " + $LASTEXITCODE) }

    Write-Host ("== serve on " + $baseUrl + " ==")
    $service = Start-Process -FilePath $Exe -ArgumentList @("serve", "--data-dir", $DataDir, "--signer", "identity", "--bind", ("127.0.0.1:" + $Port)) -PassThru -NoNewWindow -RedirectStandardOutput $serveOut -RedirectStandardError $serveErr

    $ready = $false
    $deadline = (Get-Date).AddSeconds(20)
    while ((Get-Date) -lt $deadline) {
        if ($service.HasExited) { break }
        $health = Get-CapHealth ("http://127.0.0.1:" + $Port + "/v1/health")
        if ($health) { $ready = $true; break }
        Start-Sleep -Milliseconds 200
    }
    if (-not $ready) {
        Write-Host "CAP did not become ready on $baseUrl"
        if (Test-Path -LiteralPath $serveErr) { Get-Content -LiteralPath $serveErr -Tail 20 | Out-Host }
        throw "CAP service not ready"
    }

    $env:KITX_ACCOUNT_E2E_BASE_URL = $baseUrl
    $started = Get-Date
    Push-Location $KitXDir
    try {
        & cargo run -j 4 --locked -p kitx-account --example live_cap_ed25519
        $exitCode = $LASTEXITCODE
    } finally {
        Pop-Location
    }
    if ($exitCode -ne 0) { throw ("live_cap_ed25519 exited with code " + $exitCode) }
    $seconds = [math]::Round(((Get-Date) - $started).TotalSeconds, 1)
    Write-Host ("== live_cap_ed25519 OK in " + $seconds + "s ==") -ForegroundColor Green
}
finally {
    if ($service -and -not $service.HasExited) {
        try { Stop-Process -Id $service.Id -Force -ErrorAction SilentlyContinue } catch { }
    }
    if ($service) {
        try { $null = $service.WaitForExit(5000) } catch { }
    }
    if (-not $KeepData) {
        $prefix = [System.IO.Path]::GetFullPath((Join-Path $env:TEMP "kitx-account-ed25519-e2e-"))
        if ($DataDir.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
            # Stop-Process 是异步的：等进程退出后再删；serve.stderr.log 句柄释放有延迟 → 小重试。
            for ($attempt = 0; $attempt -lt 30; $attempt++) {
                if (-not (Test-Path -LiteralPath $DataDir)) { break }
                try { Remove-Item -LiteralPath $DataDir -Recurse -Force -ErrorAction Stop } catch { }
                if (Test-Path -LiteralPath $DataDir) { Start-Sleep -Milliseconds 100 }
            }
            if (Test-Path -LiteralPath $DataDir) {
                Write-Host ("warning: could not fully remove temp data dir " + $DataDir) -ForegroundColor Yellow
            }
        }
    } else {
        Write-Host ("data kept at " + $DataDir)
    }
}
exit $exitCode
