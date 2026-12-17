#Requires -Version 7.2
<#
.SYNOPSIS
  收集 M0 CI 的源提交、运行环境与工具链版本，写出 context-<Phase>.json / .md。

.DESCRIPTION
  只记录证据，不安装工具、不修改仓库。所有版本探测都容错：工具缺失或 --version
  返回非 0 时记录 found/exitCode，不会让 CI 失败。
  由 .github/workflows/m0-ci.yml 的 “Record pre/post-run context” 步骤调用。
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('before', 'after')]
    [string]$Phase,

    [string]$OutputDirectory = 'artifacts/ci',

    [string]$RepositoryRoot = (Get-Location).Path
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Continue'

$outDir = [System.IO.Path]::GetFullPath($OutputDirectory, (Get-Location).Path)
New-Item -ItemType Directory -Path $outDir -Force | Out-Null

function Invoke-ToolProbe {
    param(
        [Parameter(Mandatory = $true)][string]$Name,
        [Parameter(Mandatory = $true)][string[]]$VersionArguments
    )

    $command = Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -eq $command) {
        return [ordered]@{ name = $Name; found = $false; version = $null; source = $null; exitCode = $null }
    }

    $version = $null
    $exitCode = $null
    try {
        $previous = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            $output = & $command.Source @VersionArguments 2>&1
            $exitCode = $LASTEXITCODE
        }
        finally {
            $ErrorActionPreference = $previous
        }
        if ($null -eq $exitCode) { $exitCode = 0 }
        if ($exitCode -eq 0) {
            $lines = @($output | ForEach-Object { $_.ToString().Trim() } | Where-Object { $_ -ne '' })
            if ($lines.Count -gt 0) { $version = $lines[0] }
        }
    }
    catch {
        $version = $null
        if ($null -eq $exitCode) { $exitCode = 1 }
    }

    return [ordered]@{
        name = $Name
        found = $true
        version = $version
        source = $command.Source
        exitCode = $exitCode
    }
}

function Invoke-GitCapture {
    param([Parameter(Mandatory = $true)][string[]]$GitArguments)

    try {
        $previous = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            $output = & git -C $RepositoryRoot @GitArguments 2>$null
            $code = $LASTEXITCODE
        }
        finally {
            $ErrorActionPreference = $previous
        }
        if ($code -ne 0) { return $null }
        return (@($output) -join "`n").Trim()
    }
    catch {
        return $null
    }
}

$now = [DateTimeOffset]::UtcNow
$head = Invoke-GitCapture @('rev-parse', 'HEAD')
$branch = Invoke-GitCapture @('rev-parse', '--abbrev-ref', 'HEAD')
$commitTime = Invoke-GitCapture @('log', '-1', '--format=%cI')
$dirtyText = Invoke-GitCapture @('status', '--porcelain')
$dirtyPaths = @()
if ($null -ne $dirtyText -and $dirtyText -ne '') {
    $dirtyPaths = @($dirtyText -split "`n" | Where-Object { $_.Trim() -ne '' })
}

$probes = @(
    (Invoke-ToolProbe -Name 'git' -VersionArguments @('--version')),
    (Invoke-ToolProbe -Name 'dotnet' -VersionArguments @('--version')),
    (Invoke-ToolProbe -Name 'rustc' -VersionArguments @('--version')),
    (Invoke-ToolProbe -Name 'cargo' -VersionArguments @('--version')),
    (Invoke-ToolProbe -Name 'rustup' -VersionArguments @('--version')),
    (Invoke-ToolProbe -Name 'dart' -VersionArguments @('--version'))
)

$github = [ordered]@{
    actions = $env:GITHUB_ACTIONS
    repository = $env:GITHUB_REPOSITORY
    workflow = $env:GITHUB_WORKFLOW
    job = $env:GITHUB_JOB
    runId = $env:GITHUB_RUN_ID
    runAttempt = $env:GITHUB_RUN_ATTEMPT
    eventName = $env:GITHUB_EVENT_NAME
    ref = $env:GITHUB_REF
    refName = $env:GITHUB_REF_NAME
    refType = $env:GITHUB_REF_TYPE
    sha = $env:GITHUB_SHA
    headRef = $env:GITHUB_HEAD_REF
    baseRef = $env:GITHUB_BASE_REF
    runnerName = $env:RUNNER_NAME
    runnerOs = $env:RUNNER_OS
    runnerArch = $env:RUNNER_ARCH
    runnerImage = $env:ImageVersion
}

$context = [ordered]@{
    schemaVersion = 1
    phase = $Phase
    capturedAtUtc = $now.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
    repositoryRoot = $RepositoryRoot
    host = [ordered]@{
        pwsh = $PSVersionTable.PSVersion.ToString()
        os = [System.Runtime.InteropServices.RuntimeInformation]::OSDescription
        osArchitecture = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
        processorCount = [Environment]::ProcessorCount
    }
    github = $github
    git = [ordered]@{
        head = $head
        branch = $branch
        commitTime = $commitTime
        dirty = ($dirtyPaths.Count -gt 0)
        dirtyPaths = $dirtyPaths
    }
    ci = [ordered]@{
        logDirectory = $outDir
        cheeseToolCacheHit = $env:CI_CHEESE_CACHE_HIT
        dependencyCacheHit = $env:CI_DEPS_CACHE_HIT
        cleanRebuildRequested = $env:CI_CLEAN_REBUILD
        cheeseToolDirectory = $env:CHEESE_TOOL_DIR
    }
    tools = $probes
}

$jsonPath = Join-Path $outDir ("context-{0}.json" -f $Phase)
$mdPath = Join-Path $outDir ("context-{0}.md" -f $Phase)

$context | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $jsonPath -Encoding utf8

$md = [System.Collections.Generic.List[string]]::new()
$md.Add("# CI context · $Phase")
$md.Add('')
$md.Add("- Captured (UTC): ``$($context.capturedAtUtc)``")
$md.Add("- GitHub: ``$($github.repository)`` · workflow ``$($github.workflow)`` · run ``$($github.runId)#$($github.runAttempt)`` · event ``$($github.eventName)``")
$md.Add("- Ref: ``$($github.ref)`` · SHA: ``$($github.sha)``")
$md.Add("- Checked-out HEAD: ``$head`` · branch ``$branch`` · commit time ``$commitTime``")
$md.Add("- Dirty working tree: ``$(if ($dirtyPaths.Count -gt 0) { 'YES (' + $dirtyPaths.Count + ' paths)' } else { 'no' })``")
$md.Add("- Runner: ``$($github.runnerName)`` · ``$($github.runnerOs)/$($github.runnerArch)`` · image ``$($github.runnerImage)``")
$md.Add("- Host: $($context.host.os) · pwsh $($context.host.pwsh) · $($context.host.processorCount) logical CPUs")
$md.Add("- Cache hits: cheese tool ``$($context.ci.cheeseToolCacheHit)`` · dependencies ``$($context.ci.dependencyCacheHit)``")
$md.Add('')
$md.Add('| Tool | Found | Version | Exit | Path |')
$md.Add('|---|---|---|---|---|')
foreach ($p in $probes) {
    $ver = if ($null -ne $p.version) { $p.version } else { '—' }
    $src = if ($null -ne $p.source) { $p.source } else { '—' }
    $md.Add("| ``$($p.name)`` | $($p.found) | ``$ver`` | ``$($p.exitCode)`` | ``$src`` |")
}
if ($dirtyPaths.Count -gt 0) {
    $md.Add('')
    $md.Add('Dirty paths:')
    $md.Add('```text')
    foreach ($line in $dirtyPaths) { $md.Add($line) }
    $md.Add('```')
}

Set-Content -LiteralPath $mdPath -Value ($md -join "`n") -Encoding utf8
Write-Host "CI context written: $jsonPath"
Write-Host "CI context written: $mdPath"
