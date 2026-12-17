#Requires -Version 7.2
<#
.SYNOPSIS
  M2 Kernel integration acceptance smoke for Windows CI.

.DESCRIPTION
  Uses the already built target/debug/kitx.exe (cargo build --workspace --locked -j 4).
  Runs the M2 CLI acceptance path with a fresh package store under a runner-temp directory:
    capabilities (JSON) -> invoke kitx.system.info@1
      -> packages install runtime/packages/examples/hello-kitx-0.2.0-m2.kxp
      -> capabilities after install -> invoke kitx.example.greet@1 --name Dynesshely
      -> invoke kitx.system.info@1 --grant none (expects exit 8, permission.denied)
      -> invoke kitx.example.greet@1 --input {} (expects exit 2, invalid_argument)

  It asserts the expected exit codes and key JSON fields, writes per-command stdout/stderr
  logs plus acceptance-summary.json/.md, and exits 0 only if every check passes.
  The store is always under WorkRoot (CI: RUNNER_TEMP), never under the repository.

.PARAMETER OutputDirectory
  Artifact directory relative to the repository root (default artifacts/m2-kernel).
.PARAMETER WorkRoot
  Base directory for the unique temp work directory. CI passes $env:RUNNER_TEMP;
  default is the system temp directory.
.PARAMETER KitxExe
  Optional explicit kitx.exe path. Default <repo>/target/debug/kitx.exe.
#>
[CmdletBinding()]
param(
    [string]$OutputDirectory = 'artifacts/m2-kernel',
    [string]$WorkRoot = '',
    [string]$KitxExe = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (Test-Path variable:PSNativeCommandUseErrorActionPreference) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$repoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$outDir = [System.IO.Path]::GetFullPath($OutputDirectory, $repoRoot)
$logsDir = Join-Path $outDir 'logs'
New-Item -ItemType Directory -Force -Path $outDir, $logsDir | Out-Null

if ([string]::IsNullOrWhiteSpace($WorkRoot)) {
    $WorkRoot = [System.IO.Path]::GetTempPath()
}
$workRootFull = [System.IO.Path]::GetFullPath($WorkRoot, $repoRoot)
$workDir = Join-Path $workRootFull ('kitx-m2-acceptance-' + [Guid]::NewGuid().ToString('N'))
$storeDir = Join-Path $workDir 'store'
New-Item -ItemType Directory -Force -Path $workDir, $storeDir | Out-Null

$repoPrefix = $repoRoot.TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
if ($storeDir.StartsWith($repoPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "refusing to use a package store inside the repository: $storeDir"
}

if ([string]::IsNullOrWhiteSpace($KitxExe)) {
    $KitxExe = Join-Path $repoRoot 'target\debug\kitx.exe'
}
$kitxFull = [System.IO.Path]::GetFullPath($KitxExe, $repoRoot)
if (-not (Test-Path -LiteralPath $kitxFull -PathType Leaf)) {
    throw "kitx executable not found: $kitxFull (run cargo build --workspace --locked -j 4 first)"
}

$kxpPath = Join-Path $repoRoot 'runtime\packages\examples\hello-kitx-0.2.0-m2.kxp'
if (-not (Test-Path -LiteralPath $kxpPath -PathType Leaf)) {
    throw "example KXP not found: $kxpPath"
}

$standardDir = Join-Path $repoRoot 'standard'
$env:KITX_STANDARD = $standardDir
$env:KITX_STANDARD_DIR = $standardDir
Set-Location -LiteralPath $repoRoot

$script:checks = [System.Collections.Generic.List[object]]::new()
$script:commands = [System.Collections.Generic.List[object]]::new()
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

function Get-Prop {
    param($Object, [string]$Name, $Default = $null)
    if ($null -eq $Object) { return $Default }
    $prop = $Object.PSObject.Properties[$Name]
    if ($null -eq $prop) { return $Default }
    return $prop.Value
}

function Get-ShortText {
    param([string]$Text, [int]$Max = 300)
    if ($null -eq $Text) { return '' }
    $oneLine = ($Text -replace '\s+', ' ').Trim()
    if ($oneLine.Length -le $Max) { return $oneLine }
    return $oneLine.Substring(0, $Max) + '...'
}

function Invoke-KitxCase {
    param([string]$Name, [string[]]$Arguments, [int]$ExpectedExitCode)

    $stdoutFile = Join-Path $logsDir ($Name + '.stdout.log')
    $stderrFile = Join-Path $logsDir ($Name + '.stderr.log')
    foreach ($f in @($stdoutFile, $stderrFile)) {
        if (Test-Path -LiteralPath $f) { Remove-Item -LiteralPath $f -Force }
    }

    Write-Host ''
    Write-Host "RUN   $Name :: kitx $($Arguments -join ' ')"
    $global:LASTEXITCODE = 0
    $oldEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $exitCode = -1
    try {
        & $kitxFull @Arguments 1> $stdoutFile 2> $stderrFile
        $exitCode = $LASTEXITCODE
    }
    finally {
        $ErrorActionPreference = $oldEap
    }
    if ($null -eq $exitCode) { $exitCode = -1 }

    $stdout = ''
    if (Test-Path -LiteralPath $stdoutFile) { $stdout = Get-Content -Raw -LiteralPath $stdoutFile }
    if ($null -eq $stdout) { $stdout = '' }
    $stderr = ''
    if (Test-Path -LiteralPath $stderrFile) { $stderr = Get-Content -Raw -LiteralPath $stderrFile }
    if ($null -eq $stderr) { $stderr = '' }

    $exitOk = ([int]$exitCode -eq $ExpectedExitCode)
    Add-Check "$Name exit code" $exitOk ("expected $ExpectedExitCode, got $exitCode; stdout=$(Get-ShortText $stdout 220); stderr=$(Get-ShortText $stderr 220)")

    [void]$script:commands.Add([ordered]@{
        name = $Name
        arguments = @($Arguments)
        expectedExitCode = $ExpectedExitCode
        exitCode = [int]$exitCode
        exitCodeOk = $exitOk
        stdout = "logs/$Name.stdout.log"
        stderr = "logs/$Name.stderr.log"
    })

    return [pscustomobject]@{
        Name = $Name
        ExitCode = [int]$exitCode
        Stdout = $stdout
        Stderr = $stderr
        Ok = $exitOk
    }
}

function ConvertFrom-CaseJson {
    param([string]$CaseName, [string]$Text)
    if ([string]::IsNullOrWhiteSpace($Text)) {
        Add-Check "$CaseName JSON output" $false 'stdout was empty'
        return $null
    }
    try {
        return ($Text | ConvertFrom-Json -ErrorAction Stop)
    }
    catch {
        Add-Check "$CaseName JSON output" $false ("invalid JSON: $($_.Exception.Message); stdout=$(Get-ShortText $Text 220)")
        return $null
    }
}

# 1) capabilities before install
$r1 = Invoke-KitxCase '01-capabilities-before' @('capabilities', '--identity', 'tester', '--store', $storeDir, '--json') 0
$j1 = ConvertFrom-CaseJson '01-capabilities-before' $r1.Stdout
if ($null -ne $j1) {
    $stdVersion = [string](Get-Prop $j1 'standardVersion' '')
    Add-Check 'capabilities-before standardVersion' ($stdVersion -eq '1.0.0-draft.1') "got '$stdVersion'"
    $capsVal = Get-Prop $j1 'capabilities' $null
    $caps = if ($null -ne $capsVal) { @($capsVal) } else { @() }
    $sysCaps = @($caps | Where-Object { (Get-Prop $_ 'id') -eq 'kitx.system.info@1' })
    Add-Check 'capabilities-before contains kitx.system.info@1' ($sysCaps.Count -ge 1) "count=$($sysCaps.Count)"
    if ($sysCaps.Count -ge 1) {
        $available = Get-Prop $sysCaps[0] 'available' $false
        Add-Check 'capabilities-before system.info available' ($available -eq $true) "available=$available"
        $systemProvider = [string](Get-Prop $sysCaps[0] 'providerId' '')
        Add-Check 'capabilities-before system.info providerId' ($systemProvider -eq 'kitx.builtin.system') "providerId='$systemProvider'"
    }
    $greetBefore = @($caps | Where-Object { (Get-Prop $_ 'id') -eq 'kitx.example.greet@1' -and (Get-Prop $_ 'available' $false) -eq $true })
    Add-Check 'capabilities-before greet is not installed yet' ($greetBefore.Count -eq 0) "available greet entries=$($greetBefore.Count)"
}

# 2) invoke built-in system.info
$r2 = Invoke-KitxCase '02-system-info' @('invoke', 'kitx.system.info@1', '--identity', 'tester', '--store', $storeDir, '--json') 0
$j2 = ConvertFrom-CaseJson '02-system-info' $r2.Stdout
if ($null -ne $j2) {
    $status = [string](Get-Prop $j2 'status' '')
    Add-Check 'system.info status succeeded' ($status -eq 'succeeded') "status='$status'"
    $output = Get-Prop $j2 'output' $null
    if ($null -eq $output) {
        Add-Check 'system.info output present' $false 'missing output'
    }
    else {
        $os = [string](Get-Prop $output 'os' '')
        Add-Check 'system.info output.os == windows' ($os -eq 'windows') "os='$os'"
        $arch = [string](Get-Prop $output 'arch' '')
        Add-Check 'system.info output.arch == x86_64' ($arch -eq 'x86_64') "arch='$arch'"
        $bits = [int](Get-Prop $output 'pointerWidthBits' 0)
        Add-Check 'system.info output.pointerWidthBits == 64' ($bits -eq 64) "pointerWidthBits=$bits"
        $byteOrder = [string](Get-Prop $output 'byteOrder' '')
        Add-Check 'system.info output.byteOrder == little' ($byteOrder -eq 'little') "byteOrder='$byteOrder'"
        $cpuCount = [int](Get-Prop $output 'cpuCount' 0)
        Add-Check 'system.info output.cpuCount > 0' ($cpuCount -gt 0) "cpuCount=$cpuCount"
    }
    $binding = Get-Prop $j2 'binding' $null
    $bindingCap = [string](Get-Prop $binding 'capability' '')
    $bindingMajor = [int](Get-Prop $binding 'major' 0)
    $bindingProvider = [string](Get-Prop $binding 'providerId' '')
    Add-Check 'system.info binding capability/major/providerId' ($bindingCap -eq 'kitx.system.info' -and $bindingMajor -eq 1 -and $bindingProvider -eq 'kitx.builtin.system') "capability='$bindingCap' major=$bindingMajor providerId='$bindingProvider'"
}

# 3) install the example KXP into the temp store
$r3 = Invoke-KitxCase '03-packages-install' @('packages', 'install', $kxpPath, '--store', $storeDir, '--json') 0
$j3 = ConvertFrom-CaseJson '03-packages-install' $r3.Stdout
if ($null -ne $j3) {
    $packageId = [string](Get-Prop $j3 'packageId' '')
    $packageVersion = [string](Get-Prop $j3 'version' '')
    Add-Check 'install packageId/version' ($packageId -eq 'kitx.example.hello-kitx' -and $packageVersion -eq '0.2.0-m2') "packageId='$packageId' version='$packageVersion'"
    $already = Get-Prop $j3 'alreadyInstalled' $null
    Add-Check 'install fresh store alreadyInstalled=false' ($already -eq $false) "alreadyInstalled=$already"
    $providersVal = Get-Prop $j3 'providers' $null
    $providers = if ($null -ne $providersVal) { @($providersVal) } else { @() }
    $helloProviders = @($providers | Where-Object { (Get-Prop $_ 'id') -eq 'kitx.example.hello-kitx' })
    Add-Check 'install includes provider kitx.example.hello-kitx' ($helloProviders.Count -ge 1) "matching providers=$($helloProviders.Count)"
    $installedDir = [string](Get-Prop $j3 'installDir' '')
    if (-not [string]::IsNullOrWhiteSpace($installedDir)) {
        $storePrefix = $storeDir.TrimEnd('\') + '\'
        $underStore = $installedDir.StartsWith($storePrefix, [System.StringComparison]::OrdinalIgnoreCase)
        Add-Check 'installDir is under the temp store' $underStore "installDir='$installedDir'"
    }
    $signature = Get-Prop $j3 'signature' $null
    $sigStatus = [string](Get-Prop $signature 'status' '')
    Add-Check 'install unsigned package status is absent (M2 accepts unsigned)' ($sigStatus -eq 'absent') "signature.status='$sigStatus'"
}

# 4) capabilities after install: greet becomes available from the installed provider
$r4 = Invoke-KitxCase '04-capabilities-installed' @('capabilities', '--identity', 'tester', '--store', $storeDir, '--json') 0
$j4 = ConvertFrom-CaseJson '04-capabilities-installed' $r4.Stdout
if ($null -ne $j4) {
    $capsVal = Get-Prop $j4 'capabilities' $null
    $caps = if ($null -ne $capsVal) { @($capsVal) } else { @() }
    $greetAfter = @($caps | Where-Object { (Get-Prop $_ 'id') -eq 'kitx.example.greet@1' })
    Add-Check 'capabilities-after contains greet@1' ($greetAfter.Count -ge 1) "count=$($greetAfter.Count)"
    if ($greetAfter.Count -ge 1) {
        $greetAvailable = Get-Prop $greetAfter[0] 'available' $false
        $greetProvider = [string](Get-Prop $greetAfter[0] 'providerId' '')
        Add-Check 'capabilities-after greet is available from the installed provider' ($greetAvailable -eq $true -and $greetProvider -eq 'kitx.example.hello-kitx') "available=$greetAvailable providerId='$greetProvider'"
    }
}

# 5) invoke installed greet provider
$r5 = Invoke-KitxCase '05-greet' @('invoke', 'kitx.example.greet@1', '--name', 'Dynesshely', '--identity', 'tester', '--store', $storeDir, '--json') 0
$j5 = ConvertFrom-CaseJson '05-greet' $r5.Stdout
if ($null -ne $j5) {
    $status = [string](Get-Prop $j5 'status' '')
    Add-Check 'greet status succeeded' ($status -eq 'succeeded') "status='$status'"
    $output = Get-Prop $j5 'output' $null
    $message = [string](Get-Prop $output 'message' '')
    Add-Check 'greet output.message == Hello, Dynesshely!' ($message -eq 'Hello, Dynesshely!') "message='$message'"
    $binding = Get-Prop $j5 'binding' $null
    $greetProvider = [string](Get-Prop $binding 'providerId' '')
    $greetCap = [string](Get-Prop $binding 'capability' '')
    Add-Check 'greet binding capability/providerId' ($greetCap -eq 'kitx.example.greet' -and $greetProvider -eq 'kitx.example.hello-kitx') "capability='$greetCap' providerId='$greetProvider'"
}

# 6) permission denied: exit 8
$r6 = Invoke-KitxCase '06-permission-denied' @('invoke', 'kitx.system.info@1', '--identity', 'tester', '--grant', 'none', '--store', $storeDir, '--json') 8
$j6 = ConvertFrom-CaseJson '06-permission-denied' $r6.Stdout
if ($null -ne $j6) {
    $status = [string](Get-Prop $j6 'status' '')
    Add-Check 'permission-denied status failed' ($status -eq 'failed') "status='$status'"
    $errorObj = Get-Prop $j6 'error' $null
    $errorCode = [string](Get-Prop $errorObj 'code' '')
    $errorLayer = [string](Get-Prop $errorObj 'layer' '')
    Add-Check 'permission-denied error.code/layer' ($errorCode -eq 'permission.denied' -and $errorLayer -eq 'permission') "code='$errorCode' layer='$errorLayer'"
    $details = Get-Prop $errorObj 'details' $null
    $missingVal = Get-Prop $details 'missing' $null
    $missing = if ($null -ne $missingVal) { @($missingVal) } else { @() }
    $hasMissing = @($missing | Where-Object { [string]$_ -eq 'kitx.system.info@1' }).Count -ge 1
    Add-Check 'permission-denied details.missing contains kitx.system.info@1' $hasMissing "missing=$($missing -join ', ')"
}

# 7) invalid argument: exit 2
$r7 = Invoke-KitxCase '07-invalid-input' @('invoke', 'kitx.example.greet@1', '--input', '{}', '--identity', 'tester', '--store', $storeDir, '--json') 2
$j7 = ConvertFrom-CaseJson '07-invalid-input' $r7.Stdout
if ($null -ne $j7) {
    $status = [string](Get-Prop $j7 'status' '')
    Add-Check 'invalid-input status failed' ($status -eq 'failed') "status='$status'"
    $errorObj = Get-Prop $j7 'error' $null
    $errorCode = [string](Get-Prop $errorObj 'code' '')
    $errorLayer = [string](Get-Prop $errorObj 'layer' '')
    Add-Check 'invalid-input error.code/layer' ($errorCode -eq 'invalid_argument' -and $errorLayer -eq 'contract') "code='$errorCode' layer='$errorLayer'"
    $details = Get-Prop $errorObj 'details' $null
    $reason = [string](Get-Prop $details 'reason' '')
    Add-Check 'invalid-input details.reason == missing' ($reason -eq 'missing') "reason='$reason'"
    $errorMessage = [string](Get-Prop $errorObj 'message' '')
    Add-Check 'invalid-input message names missing field name' ($errorMessage -like '*missing required field: name*') "message='$errorMessage'"
}

$status = if ($script:failures.Count -eq 0) { 'pass' } else { 'fail' }
$passedChecks = @($script:checks | Where-Object { $_.ok -eq $true }).Count
$summary = [ordered]@{
    schemaVersion = 1
    generatedAtUtc = [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
    status = $status
    commit = $env:GITHUB_SHA
    kitxExe = 'target/debug/kitx.exe'
    workDirectory = $workDir
    storeDirectory = $storeDir
    commandCount = $script:commands.Count
    checkCount = $script:checks.Count
    passedChecks = $passedChecks
    failures = @($script:failures)
    checks = @($script:checks)
    commands = @($script:commands)
}
$summaryJsonPath = Join-Path $outDir 'acceptance-summary.json'
$summaryMdPath = Join-Path $outDir 'acceptance-summary.md'
$summary | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $summaryJsonPath -Encoding utf8

$md = [System.Collections.Generic.List[string]]::new()
$md.Add('# M2 Kernel acceptance smoke')
$md.Add('')
$md.Add("- **Status:** $status")
$md.Add("- **Checks:** $passedChecks passed / $($script:checks.Count) total")
$md.Add("- **Commands:** $($script:commands.Count) (expected exit codes: 0,0,0,0,0,8,2)")
$md.Add("- **Kitx executable:** target/debug/kitx.exe")
$md.Add("- **Store (runner temp):** $storeDir")
$md.Add('')
$md.Add('| # | Command case | Expected exit | Actual exit | Result |')
$md.Add('|---|---|---:|---:|---|')
$n = 0
foreach ($cmd in $script:commands) {
    $n++
    $md.Add("| $n | $($cmd.name) | $($cmd.expectedExitCode) | $($cmd.exitCode) | $($cmd.exitCodeOk) |")
}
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

Write-Host ''
Write-Host ("M2 acceptance result: $status  checks=$passedChecks/$($script:checks.Count)  commands=$($script:commands.Count)")
Write-Host "Summary: $summaryJsonPath"
if ($script:failures.Count -gt 0) {
    Write-Host "::error title=M2 Kernel acceptance smoke failed::$($script:failures.Count) check(s) failed"
    foreach ($f in $script:failures) { Write-Host "  FAIL $f" }
    exit 1
}
Write-Host 'M2 Kernel acceptance smoke: PASS'
exit 0
