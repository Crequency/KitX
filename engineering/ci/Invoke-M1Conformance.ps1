#Requires -Version 7.2
<#
.SYNOPSIS
  Run kitx-conformance for the Rust, C# and Dart adapters (once each) and write reports/logs.

.DESCRIPTION
  Precondition: the M1 workflow has built:
    - tools/kitx-conformance/target/release/kitx-conformance.exe
    - sdk/rust/target/release/kitx-adapter.exe
    - sdk/dotnet/KitX.Conformance.Adapter/bin/Release/net10.0/KitX.Conformance.Adapter.exe
    - sdk/dart/build/kitx_conformance_adapter.exe
  Each language is run once through the same runner with --standard <repo>/standard.
  The runner sets KITX_STANDARD / KITX_STANDARD_DIR for its adapter child. No --index is passed
  (it would write standard/conformance/index.json). Output:
    <OutputDirectory>/reports/{rust,dotnet,dart}.json
    <OutputDirectory>/logs/{rust,dotnet,dart}.log
    <OutputDirectory>/runs.json
  Exit code: 0 only when all three runner invocations exit 0; otherwise 1. A missing
  adapter/runner is reported with an ::error annotation and counted as a failed lane.
#>
[CmdletBinding()]
param(
    [string]$OutputDirectory = 'artifacts/m1-standard',
    [string]$Standard = 'standard',
    [string]$Runner = 'tools/kitx-conformance/target/release/kitx-conformance.exe'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (Test-Path variable:PSNativeCommandUseErrorActionPreference) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$repoRoot = (Get-Location).Path
$outRoot = [System.IO.Path]::GetFullPath($OutputDirectory, $repoRoot)
$reportsDir = Join-Path $outRoot 'reports'
$logsDir = Join-Path $outRoot 'logs'
New-Item -ItemType Directory -Force -Path $reportsDir, $logsDir | Out-Null

$runnerFull = [System.IO.Path]::GetFullPath($Runner, $repoRoot)
$standardFull = [System.IO.Path]::GetFullPath($Standard, $repoRoot)

$lanes = @(
    [ordered]@{ name = 'rust';   adapter = 'sdk/rust/target/release/kitx-adapter.exe' }
    [ordered]@{ name = 'dotnet'; adapter = 'sdk/dotnet/KitX.Conformance.Adapter/bin/Release/net10.0/KitX.Conformance.Adapter.exe' }
    [ordered]@{ name = 'dart';   adapter = 'sdk/dart/build/kitx_conformance_adapter.exe' }
)

$runnerOk = Test-Path -LiteralPath $runnerFull -PathType Leaf
$standardOk = Test-Path -LiteralPath $standardFull -PathType Container
if (-not $runnerOk) { Write-Host "::error title=M1 runner missing::not found: $Runner" }
if (-not $standardOk) { Write-Host "::error title=M1 standard dir missing::not found: $Standard" }
$commonOk = $runnerOk -and $standardOk

$records = [System.Collections.Generic.List[object]]::new()

foreach ($lane in $lanes) {
    $name = [string]$lane.name
    $adapterFull = [System.IO.Path]::GetFullPath([string]$lane.adapter, $repoRoot)
    $adapterOk = Test-Path -LiteralPath $adapterFull -PathType Leaf
    $reportRelative = "reports/$name.json"
    $logRelative = "logs/$name.log"
    $reportFile = Join-Path $outRoot $reportRelative
    $logFile = Join-Path $outRoot $logRelative
    $exitCode = 127
    if (-not $commonOk -or -not $adapterOk) {
        Write-Host "::error title=M1 $name lane cannot run::runner=$runnerOk standard=$standardOk adapter=$adapterOk (expected $($lane.adapter))"
    }
    else {
        if (Test-Path -LiteralPath $reportFile) { Remove-Item -LiteralPath $reportFile -Force }
        if (Test-Path -LiteralPath $logFile) { Remove-Item -LiteralPath $logFile -Force }
        New-Item -ItemType File -Force -Path $logFile | Out-Null
        $adapterArg = $adapterFull.Replace('\', '/')
        $standardArg = $standardFull.Replace('\', '/')
        Write-Host ''
        Write-Host "=== M1 conformance: $name ==="
        Write-Host "adapter: $adapterArg"
        Write-Host "::group::kitx-conformance $name"
        $previous = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            & $runnerFull run --standard $standardArg --adapter $adapterArg --out $reportFile 2>&1 | Tee-Object -FilePath $logFile | ForEach-Object { Write-Host $_ }
            $nativeExit = $LASTEXITCODE
        }
        finally {
            $ErrorActionPreference = $previous
        }
        if ($null -eq $nativeExit) { $nativeExit = 1 }
        $exitCode = [int]$nativeExit
        Write-Host '::endgroup::'
        if ($exitCode -ne 0) {
            Write-Host "::error title=M1 $name conformance runner failed::exit=$exitCode; log=$logFile"
        }
    }
    $records.Add([ordered]@{
        language = $name
        adapter = [string]$lane.adapter
        adapterExists = $adapterOk
        exitCode = $exitCode
        report = $reportRelative
        log = $logRelative
    })
}

$runs = [ordered]@{
    schemaVersion = 1
    generatedAtUtc = [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
    commit = $env:GITHUB_SHA
    runner = $Runner
    standard = $Standard
    lanes = @($records | ForEach-Object { $_ })
}
$runs | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $outRoot 'runs.json') -Encoding utf8

$bad = @($records | Where-Object { $_.exitCode -ne 0 })
if ($bad.Count -gt 0) {
    Write-Host "::error title=M1 conformance runs failed::$($bad.Count) of $($records.Count) language run(s) failed"
    exit 1
}
Write-Host '[M1] Rust, C#, Dart conformance runners all exited 0'
exit 0
