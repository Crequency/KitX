#Requires -Version 7.2
<#
.SYNOPSIS
  Compare the Rust / C# / Dart kitx.conformance-report/1 reports.

.DESCRIPTION
  For every report, validate schema, per-report summary counts, then compare the
  three conclusion sets { id, result, observed.code } and the summary block.
  Any failed case, summary mismatch, missing/extra case id, or triple mismatch
  fails the script (exit 1). Missing report directory / files exit 2.

.PARAMETER ReportDirectory
  Directory containing rust.json, dotnet.json, dart.json (default artifacts/m1-standard/reports).
.PARAMETER OutputDirectory
  Directory for comparison.json and comparison.md (default artifacts/m1-standard).
.PARAMETER ExpectedLabels
  Report base names expected in ReportDirectory; default dart,dotnet,rust.
#>
[CmdletBinding()]
param(
    [string]$ReportDirectory = 'artifacts/m1-standard/reports',
    [string]$OutputDirectory = 'artifacts/m1-standard',
    [string[]]$ExpectedLabels = @('dart', 'dotnet', 'rust')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-PropValue {
    param($Object, [string]$Name, $Default = $null)
    if ($null -eq $Object) { return $Default }
    $prop = $Object.PSObject.Properties[$Name]
    if ($null -eq $prop) { return $Default }
    return $prop.Value
}

function Get-SummaryInt {
    param($Summary, [string]$Name)
    $v = Get-PropValue $Summary $Name $null
    if ($null -eq $v) { return -1 }
    try { return [int]$v } catch { return -1 }
}

$repoRoot = (Get-Location).Path
$reportDirFull = [System.IO.Path]::GetFullPath($ReportDirectory, $repoRoot)
$outDir = [System.IO.Path]::GetFullPath($OutputDirectory, $repoRoot)

$problems = [System.Collections.Generic.List[string]]::new()
$differences = [System.Collections.Generic.List[object]]::new()

if (-not (Test-Path -LiteralPath $reportDirFull -PathType Container)) {
    Write-Host "::error title=M1 comparison input missing::report directory not found: $ReportDirectory"
    exit 2
}
New-Item -ItemType Directory -Path $outDir -Force | Out-Null

$files = @(Get-ChildItem -LiteralPath $reportDirFull -Filter '*.json' -File | Sort-Object Name)
$fileMap = @{}
foreach ($file in $files) { $fileMap[$file.BaseName] = $file }

$labels = @($ExpectedLabels)
if ($labels.Count -eq 0) { $labels = @($files | ForEach-Object { $_.BaseName }) }
foreach ($label in $labels) {
    if (-not $fileMap.ContainsKey($label)) { $problems.Add("missing report: $label.json") }
}
$extra = @($fileMap.Keys | Where-Object { $labels -notcontains $_ } | Sort-Object)
if ($extra.Count -gt 0) { $problems.Add("unexpected report files: $($extra -join ', ')") }

$reportsMeta = [ordered]@{}
$caseMaps = @{}
$summaries = @{}
$standardVersions = @{}

foreach ($label in $labels) {
    if (-not $fileMap.ContainsKey($label)) { continue }
    $file = $fileMap[$label]
    try {
        $report = Get-Content -Raw -LiteralPath $file.FullName -ErrorAction Stop | ConvertFrom-Json -ErrorAction Stop
    }
    catch {
        $problems.Add("${label}: report is not valid JSON: $($_.Exception.Message)")
        continue
    }

    $schema = [string](Get-PropValue $report 'schema' '')
    if ($schema -ne 'kitx.conformance-report/1') {
        $problems.Add("${label}: schema is '$schema' (expected kitx.conformance-report/1)")
    }

    $stdVersion = [string](Get-PropValue $report 'standardVersion' '')
    $standardVersions[$label] = $stdVersion

    $summaryObj = Get-PropValue $report 'summary' $null
    $casesVal = Get-PropValue $report 'cases' $null
    $cases = if ($null -eq $casesVal) { @() } else { @($casesVal) }

    $counts = @{ pass = 0; fail = 0; skip = 0; other = 0 }
    $caseMap = @{}
    foreach ($c in $cases) {
        $id = [string](Get-PropValue $c 'id' '')
        if ([string]::IsNullOrWhiteSpace($id)) { $problems.Add("${label}: a case has no id"); continue }
        if ($caseMap.ContainsKey($id)) { $problems.Add("${label}: duplicate case id '$id'"); continue }
        $result = [string](Get-PropValue $c 'result' '')
        $observed = Get-PropValue $c 'observed' $null
        $code = $null
        if ($null -ne $observed) { $code = Get-PropValue $observed 'code' $null }
        if ($null -ne $code) { $code = [string]$code }

        switch ($result) {
            'pass' { $counts.pass++ }
            'fail' { $counts.fail++ }
            'skip' { $counts.skip++ }
            default {
                $counts.other++
                $problems.Add("${label}: case '$id' has unexpected result '$result'")
            }
        }
        $sig = ConvertTo-Json -InputObject ([ordered]@{ id = $id; result = $result; code = $code }) -Compress -Depth 5
        $caseMap[$id] = [ordered]@{ id = $id; result = $result; code = $code; signature = $sig }
    }

    $sumTotal = Get-SummaryInt $summaryObj 'total'
    $sumPassed = Get-SummaryInt $summaryObj 'passed'
    $sumFailed = Get-SummaryInt $summaryObj 'failed'
    $sumSkipped = Get-SummaryInt $summaryObj 'skipped'

    if ($null -eq $summaryObj) { $problems.Add("${label}: missing summary") }
    if ($sumTotal -ne $cases.Count) { $problems.Add("${label}: summary.total=$sumTotal but cases=$($cases.Count)") }
    if ($sumPassed -ne $counts.pass) { $problems.Add("${label}: summary.passed=$sumPassed but pass cases=$($counts.pass)") }
    if ($sumFailed -ne $counts.fail) { $problems.Add("${label}: summary.failed=$sumFailed but fail cases=$($counts.fail)") }
    if ($sumSkipped -ne $counts.skip) { $problems.Add("${label}: summary.skipped=$sumSkipped but skip cases=$($counts.skip)") }
    if (($sumPassed + $sumFailed + $sumSkipped) -ne $sumTotal) { $problems.Add("${label}: summary counts do not add up to total") }
    if ($sumFailed -gt 0 -or $counts.fail -gt 0) { $problems.Add("${label}: failed=$sumFailed (any failed case blocks CI)") }

    $summaryNorm = [ordered]@{ total = $sumTotal; passed = $sumPassed; failed = $sumFailed; skipped = $sumSkipped }
    $summaries[$label] = $summaryNorm
    $caseMaps[$label] = $caseMap
    $reportsMeta[$label] = [ordered]@{
        file = $file.Name
        schema = $schema
        standardVersion = $stdVersion
        adapter = [string](Get-PropValue $report 'adapter' '')
        platform = [string](Get-PropValue $report 'platform' '')
        summary = $summaryNorm
    }
}

$presentLabels = @($labels | Where-Object { $caseMaps.ContainsKey($_) })
$allIds = @()
if ($presentLabels.Count -gt 0) {
    $allIds = @($presentLabels | ForEach-Object { $caseMaps[$_].Keys } | Sort-Object -Unique)

    $distinctVersions = @($presentLabels | ForEach-Object { $standardVersions[$_] } | Sort-Object -Unique)
    if ($distinctVersions.Count -gt 1) {
        $problems.Add("standardVersion differs across reports: " + (($presentLabels | ForEach-Object { "$_=$($standardVersions[$_])" }) -join '; '))
    }

    $summarySigs = @($presentLabels | ForEach-Object { ConvertTo-Json -InputObject $summaries[$_] -Compress -Depth 4 } | Sort-Object -Unique)
    if ($summarySigs.Count -gt 1) {
        $problems.Add("summary differs across reports: " + (($presentLabels | ForEach-Object { "$_=$(ConvertTo-Json -InputObject $summaries[$_] -Compress -Depth 4)" }) -join '; '))
    }

    foreach ($id in $allIds) {
        $byLabel = [ordered]@{}
        $sigs = @()
        foreach ($label in $presentLabels) {
            if ($caseMaps[$label].ContainsKey($id)) {
                $entry = $caseMaps[$label][$id]
                $byLabel[$label] = [ordered]@{ result = $entry.result; code = $entry.code }
                $sigs += $entry.signature
            }
            else {
                $byLabel[$label] = $null
                $sigs += '<missing>'
                $problems.Add("${label}: missing case '$id'")
            }
        }
        if (@($sigs | Sort-Object -Unique).Count -gt 1) {
            $differences.Add([ordered]@{ id = $id; byLabel = $byLabel })
        }
    }

    foreach ($label in $presentLabels) {
        $missing = @($allIds | Where-Object { -not $caseMaps[$label].ContainsKey($_) })
        if ($missing.Count -gt 0) { $problems.Add("${label}: missing $($missing.Count) case id(s) present in other reports") }
    }
}

$aggregate = $null
if ($presentLabels.Count -gt 0) { $aggregate = $summaries[$presentLabels[0]] }
$status = if ($problems.Count -eq 0 -and $differences.Count -eq 0) { 'pass' } else { 'fail' }

$comparison = [ordered]@{
    schemaVersion = 1
    generatedAtUtc = [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
    status = $status
    reportDirectory = $ReportDirectory
    labels = @($labels)
    reports = $reportsMeta
    caseCount = $allIds.Count
    aggregateSummary = $aggregate
    differences = @($differences)
    problems = @($problems)
}

$comparisonJsonPath = Join-Path $outDir 'comparison.json'
$comparisonMdPath = Join-Path $outDir 'comparison.md'
$comparison | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $comparisonJsonPath -Encoding utf8

$md = [System.Collections.Generic.List[string]]::new()
$md.Add('# M1 Standard conformance comparison')
$md.Add('')
$md.Add("- **Status:** $status")
$md.Add("- **Reports:** $($presentLabels -join ', ') · **cases:** $($allIds.Count)")
$md.Add("- **Summary:** total $($aggregate.total) · passed $($aggregate.passed) · failed $($aggregate.failed) · skipped $($aggregate.skipped)")
$md.Add('')
$md.Add('| Report | schema | standardVersion | total | passed | failed | skipped | adapter |')
$md.Add('|---|---|---|---|---|---|---|---|')
foreach ($label in $presentLabels) {
    $m = $reportsMeta[$label]
    $s = $m.summary
    $md.Add("| $label | $($m.schema) | $($m.standardVersion) | $($s.total) | $($s.passed) | $($s.failed) | $($s.skipped) | $($m.adapter) |")
}
if ($differences.Count -gt 0) {
    $md.Add('')
    $md.Add("## Cross-language differences ($($differences.Count))")
    $md.Add('')
    $md.Add('| id | ' + ($presentLabels -join ' | ') + ' |')
    $md.Add('|---|' + (($presentLabels | ForEach-Object { '---' }) -join '|') + '|')
    foreach ($d in ($differences | Select-Object -First 50)) {
        $cells = @()
        foreach ($label in $presentLabels) {
            $v = $d.byLabel[$label]
            if ($null -eq $v) { $cells += 'MISSING' } else { $cells += "$($v.result) / $($v.code)" }
        }
        $md.Add("| $($d.id) | " + ($cells -join ' | ') + ' |')
    }
}
if ($problems.Count -gt 0) {
    $md.Add('')
    $md.Add("## Problems ($($problems.Count))")
    $md.Add('')
    foreach ($p in $problems) { $md.Add("- $p") }
}
$md.Add('')

Set-Content -LiteralPath $comparisonMdPath -Value ($md -join "`n") -Encoding utf8
if (-not [string]::IsNullOrWhiteSpace($env:GITHUB_STEP_SUMMARY)) {
    Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value (($md -join "`n") + "`n") -Encoding utf8
}

foreach ($label in $presentLabels) {
    $s = $summaries[$label]
    Write-Host ("[M1] $label total=$($s.total) passed=$($s.passed) failed=$($s.failed) skipped=$($s.skipped)")
}
Write-Host ("[M1] cases=$($allIds.Count) cross-language differences=$($differences.Count) problems=$($problems.Count) status=$status")
Write-Host ("[M1] comparison: $comparisonJsonPath")

if ($status -ne 'pass') {
    Write-Host "::error title=M1 conformance comparison failed::$($problems.Count) problem(s), $($differences.Count) cross-language difference(s)"
    foreach ($p in ($problems | Select-Object -First 20)) { Write-Host "  problem: $p" }
    foreach ($d in ($differences | Select-Object -First 20)) { Write-Host "  difference: $($d.id)" }
    exit 1
}
Write-Host '[M1] PASS: all three languages agree on {id,result,observed.code} and summary'
exit 0
