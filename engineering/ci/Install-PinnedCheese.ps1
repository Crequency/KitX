#Requires -Version 7.2
<#
.SYNOPSIS
  按 engineering/ci/cheese.lock.json 获取固定 commit 的 Cheese 源码并安装 CLI。

.DESCRIPTION
  流程（M0 A / m0-cheese 已确认的目标接口，尚未在真实 CI 验证）：
    1. 读取 cheese.lock.json；status 不是 ready 时明确失败（exit 2），不做猜测性获取，
       不回退到旧 NuGet 版本，也不依赖旧 Reference/部署流程。
    2. 校验 .NET SDK：要求 major.minor 与清单 dotnetSdk 一致且 patch 不小于清单值。
    3. 把 repo 的固定 commit 浅取到 CHEESE_SOURCE_DIR（git init + fetch --depth 1 <sha>）。
    4. 调用该检出的 scripts/install-cheese.ps1 -Version <version> -ToolPath <tool dir>；
       脚本自行 dotnet pack + dotnet tool install；若 ToolPath 已有目标版本则直接跳过。
    5. 把 ToolPath 追加到 GITHUB_PATH，并验证 cheese 可执行文件存在。
  退出码：0 成功；2 清单未就绪或无效；3 dotnet 不可用或 SDK 不满足；
          4 git 获取/安装失败（安装脚本的退出码 2/3/4 原样传出）。
#>
[CmdletBinding()]
param(
    [string]$Manifest = (Join-Path $PSScriptRoot 'cheese.lock.json'),
    [string]$SourceDirectory = '',
    [string]$ToolDirectory = '',
    [string]$EvidenceDirectory = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (Test-Path variable:PSNativeCommandUseErrorActionPreference) {
    $PSNativeCommandUseErrorActionPreference = $false
}

function Get-Prop {
    param($Object, [string]$Name, $Default = $null)
    if ($null -ne $Object -and ($Object.PSObject.Properties.Name -contains $Name)) {
        return $Object.$Name
    }
    return $Default
}

$tempRoot = if (-not [string]::IsNullOrWhiteSpace($env:RUNNER_TEMP)) { $env:RUNNER_TEMP } else { [System.IO.Path]::GetTempPath() }
if ([string]::IsNullOrWhiteSpace($SourceDirectory)) {
    $SourceDirectory = if (-not [string]::IsNullOrWhiteSpace($env:CHEESE_SOURCE_DIR)) { $env:CHEESE_SOURCE_DIR } else { Join-Path $tempRoot 'kitx-cheese-src' }
}
if ([string]::IsNullOrWhiteSpace($ToolDirectory)) {
    $ToolDirectory = if (-not [string]::IsNullOrWhiteSpace($env:CHEESE_TOOL_DIR)) { $env:CHEESE_TOOL_DIR } else { Join-Path $tempRoot 'kitx-cheese-tool' }
}
if ([string]::IsNullOrWhiteSpace($EvidenceDirectory)) {
    $EvidenceDirectory = if (-not [string]::IsNullOrWhiteSpace($env:CI_LOG_DIR)) { $env:CI_LOG_DIR } else { 'artifacts/ci' }
}
$SourceDirectory = [System.IO.Path]::GetFullPath($SourceDirectory, (Get-Location).Path)
$ToolDirectory = [System.IO.Path]::GetFullPath($ToolDirectory, (Get-Location).Path)
$EvidenceDirectory = [System.IO.Path]::GetFullPath($EvidenceDirectory, (Get-Location).Path)
New-Item -ItemType Directory -Path $EvidenceDirectory -Force | Out-Null

$manifestPath = [System.IO.Path]::GetFullPath($Manifest, (Get-Location).Path)
$lock = $null
try {
    $lock = Get-Content -Raw -LiteralPath $manifestPath -ErrorAction Stop | ConvertFrom-Json -ErrorAction Stop
}
catch {
    Write-Host "::error title=Cheese manifest unreadable::无法读取 $manifestPath : $_"
    exit 2
}

$statusField = [string](Get-Prop $lock 'status' 'pending')
$pendingReason = [string](Get-Prop $lock 'pendingReason' '')
$repo = [string](Get-Prop $lock 'repo' '')
$commit = [string](Get-Prop $lock 'commit' '')
$version = [string](Get-Prop $lock 'version' '')
$dotnetSdk = [string](Get-Prop $lock 'dotnetSdk' '')
$installScript = [string](Get-Prop $lock 'installScript' 'scripts/install-cheese.ps1')

function Write-InstallEvidence {
    param(
        [string]$Status,
        [string]$Reason,
        $InstallExitCode = $null,
        [string]$DotnetVersion = $null,
        [string]$CheesePath = $null,
        [string]$InstallLog = $null
    )
    try {
        $evidence = [ordered]@{
            schemaVersion = 1
            generatedAtUtc = [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
            status = $Status
            reason = $Reason
            manifest = $manifestPath
            repo = $repo
            commit = $commit
            version = $version
            dotnetSdkRequested = $dotnetSdk
            dotnetVersion = $DotnetVersion
            sourceDirectory = $SourceDirectory
            toolDirectory = $ToolDirectory
            installScript = $installScript
            installExitCode = $InstallExitCode
            cheesePath = $CheesePath
            installLog = $InstallLog
        }
        $evidencePath = Join-Path $EvidenceDirectory 'cheese-install.json'
        $evidence | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $evidencePath -Encoding utf8
    }
    catch {
        Write-Host "::warning title=Cheese install evidence::无法写入证据: $_"
    }
}

# —— 接点 1：清单未固定（M0 A 提交前）则快速、明确地失败 ——
$manifestReady = ($statusField -eq 'ready') -and ($commit -match '^[0-9a-fA-F]{40}$') -and (-not [string]::IsNullOrWhiteSpace($version)) -and (-not [string]::IsNullOrWhiteSpace($repo))
if (-not $manifestReady) {
    $reasonText = if (-not [string]::IsNullOrWhiteSpace($pendingReason)) { $pendingReason } else { 'commit 不是 40 位十六进制，或 version/repo 为空。' }
    Write-Host "::error title=Cheese pin pending::Cheese 固定获取清单尚未就绪（$manifestPath）。$reasonText"
    Write-Host '请先完成 M0 A：把 Cheese 改动提交到远端并回填 commit/version，再把 status 改为 ready（见 engineering/ci/README.md）。'
    Write-InstallEvidence -Status 'pending' -Reason $reasonText
    exit 2
}

# —— 接点 2：.NET SDK（setup-dotnet 固定 8.0.414） ——
# GitHub runner 上有多个 SDK；KitX 根没有 global.json，dotnet --version 会取最新 SDK
# （CI 首跑 run 50091925670 实测 11.0.101），不能代表 Cheese 源码根 global.json
# 选中的 SDK。这里用 dotnet --list-sdks 判断是否安装了满足清单的 SDK；
# 实际使用哪个由 Cheese 源码根的 global.json（8.0.414 / rollForward latestPatch）决定。
$dotnetVersion = $null
$dotnetCommand = Get-Command dotnet -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
if ($null -eq $dotnetCommand) {
    $msg = '未找到 dotnet。需要 .NET SDK ' + $dotnetSdk + '（actions/setup-dotnet 应在 Acquire 之前执行）。'
    Write-Host "::error title=.NET SDK missing::$msg"
    Write-InstallEvidence -Status 'failed' -Reason $msg
    exit 3
}

$dotnetListOutput = @()
$dotnetListExit = 1
try {
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $dotnetListOutput = @(& $dotnetCommand.Source --list-sdks 2>&1)
        $dotnetListExit = $LASTEXITCODE
    }
    finally {
        $ErrorActionPreference = $previous
    }
}
catch {
    $dotnetListOutput = @()
    $dotnetListExit = 1
}

$installedSdks = @()
foreach ($line in $dotnetListOutput) {
    $match = [regex]::Match($line.ToString().Trim(), '^(\d+)\.(\d+)\.(\d+)')
    if ($match.Success) { $installedSdks += $match.Value }
}
if ($dotnetListExit -ne 0 -or $installedSdks.Count -eq 0) {
    $msg = 'dotnet --list-sdks 失败或没有列出 SDK；需要 .NET SDK ' + $dotnetSdk + '。'
    Write-Host "::error title=.NET SDK unavailable::$msg"
    Write-InstallEvidence -Status 'failed' -Reason $msg
    exit 3
}

$want = [regex]::Match($dotnetSdk, '^(\d+)\.(\d+)\.(\d+)')
$matchingSdks = @()
foreach ($sdk in $installedSdks) {
    $have = [regex]::Match($sdk, '^(\d+)\.(\d+)\.(\d+)')
    if (-not ($want.Success -and $have.Success)) { continue }
    $sameSeries = ([int]$have.Groups[1].Value -eq [int]$want.Groups[1].Value) -and ([int]$have.Groups[2].Value -eq [int]$want.Groups[2].Value)
    if ($sameSeries -and ([int]$have.Groups[3].Value -ge [int]$want.Groups[3].Value)) {
        $matchingSdks += $sdk
    }
}
if ($matchingSdks.Count -eq 0) {
    $msg = "dotnet --list-sdks 中没有满足清单要求的 SDK（>=$dotnetSdk，同一 major.minor）；已安装: $($installedSdks -join ', ')。"
    Write-Host "::error title=.NET SDK mismatch::$msg"
    Write-InstallEvidence -Status 'failed' -Reason $msg
    exit 3
}
$dotnetVersion = [string](@($matchingSdks | Sort-Object { [version]$_ } -Descending) | Select-Object -First 1)
Write-Host "[Install-PinnedCheese] dotnet SDKs: $($installedSdks -join ', ') · 匹配清单的 $dotnetVersion（实际由 Cheese global.json 选择）"

# —— 接点 3：按固定 commit 浅取 Cheese 源码 ——
function Invoke-GitHere {
    param([string[]]$GitArguments)
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $output = & git -C $SourceDirectory @GitArguments 2>&1
        $code = $LASTEXITCODE
    }
    finally {
        $ErrorActionPreference = $previous
    }
    foreach ($line in @($output)) { Write-Host $line }
    return $code
}

New-Item -ItemType Directory -Path $SourceDirectory -Force | Out-Null
if (-not (Test-Path -LiteralPath (Join-Path $SourceDirectory '.git'))) {
    $code = Invoke-GitHere @('init', '--quiet')
    if ($code -ne 0) { Write-Host "::error title=git init failed::exit $code"; Write-InstallEvidence -Status 'failed' -Reason 'git init failed' -DotnetVersion $dotnetVersion -InstallExitCode $code; exit 4 }
}
# 确保 origin 指向清单 repo（不 fetch 其他分支）
$originCode = Invoke-GitHere @('remote', 'get-url', 'origin')
if ($originCode -ne 0) {
    $code = Invoke-GitHere @('remote', 'add', 'origin', $repo)
} else {
    $code = Invoke-GitHere @('remote', 'set-url', 'origin', $repo)
}
if ($code -ne 0) { Write-Host "::error title=git remote failed::exit $code"; Write-InstallEvidence -Status 'failed' -Reason 'git remote failed' -DotnetVersion $dotnetVersion -InstallExitCode $code; exit 4 }

$fetchCode = Invoke-GitHere @('fetch', '--depth', '1', 'origin', $commit)
if ($fetchCode -ne 0) {
    $msg = "git fetch origin $commit 失败（exit $fetchCode）。请确认 commit 已推送到公开远端 $repo。"
    Write-Host "::error title=Cheese source fetch failed::$msg"
    Write-InstallEvidence -Status 'failed' -Reason $msg -DotnetVersion $dotnetVersion -InstallExitCode $fetchCode
    exit 4
}
$checkoutCode = Invoke-GitHere @('checkout', '--quiet', '--detach', 'FETCH_HEAD')
if ($checkoutCode -ne 0) {
    Write-Host "::error title=Cheese source checkout failed::exit $checkoutCode"
    Write-InstallEvidence -Status 'failed' -Reason 'git checkout failed' -DotnetVersion $dotnetVersion -InstallExitCode $checkoutCode
    exit 4
}
$headOutput = & git -C $SourceDirectory rev-parse HEAD 2>$null
if ($LASTEXITCODE -ne 0 -or ([string]$headOutput).Trim() -ne $commit.ToLowerInvariant()) {
    $msg = "Cheese 检出 HEAD 与清单 commit 不一致：$(([string]$headOutput).Trim()) != $commit"
    Write-Host "::error title=Cheese commit mismatch::$msg"
    Write-InstallEvidence -Status 'failed' -Reason $msg -DotnetVersion $dotnetVersion
    exit 4
}

# —— 接点 4：调用 Cheese 自己的安装脚本（pack + dotnet tool install/update） ——
$installerPath = Join-Path $SourceDirectory $installScript
if (-not (Test-Path -LiteralPath $installerPath)) {
    $msg = "Cheese 检出中缺少安装脚本 $installScript（commit $commit）。"
    Write-Host "::error title=Cheese install script missing::$msg"
    Write-InstallEvidence -Status 'failed' -Reason $msg -DotnetVersion $dotnetVersion
    exit 4
}

$installLog = Join-Path $EvidenceDirectory 'cheese-install.log'
$previous = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
try {
    & pwsh -NoProfile -File $installerPath -Version $version -ToolPath $ToolDirectory 2>&1 | Tee-Object -FilePath $installLog | ForEach-Object { Write-Host $_ }
    $installExit = $LASTEXITCODE
}
finally {
    $ErrorActionPreference = $previous
}
if ($null -eq $installExit) { $installExit = 1 }
if ($installExit -ne 0) {
    $msg = "Cheese 安装脚本失败，退出码 $installExit（日志 $installLog）。"
    Write-Host "::error title=Cheese install failed::$msg"
    Write-InstallEvidence -Status 'failed' -Reason $msg -DotnetVersion $dotnetVersion -InstallExitCode $installExit -InstallLog $installLog
    exit ([int]$installExit)
}

# —— 接点 5：让后续步骤能解析 cheese，并确认可执行文件存在 ——
$exeName = if ($IsWindows) { 'cheese.exe' } else { 'cheese' }
$cheesePath = Join-Path $ToolDirectory $exeName
if (-not (Test-Path -LiteralPath $cheesePath)) {
    $msg = "安装脚本返回 0，但未找到 $cheesePath。"
    Write-Host "::error title=Cheese executable missing::$msg"
    Write-InstallEvidence -Status 'failed' -Reason $msg -DotnetVersion $dotnetVersion -InstallExitCode 0 -InstallLog $installLog
    exit 4
}
if (-not [string]::IsNullOrWhiteSpace($env:GITHUB_PATH)) {
    Add-Content -LiteralPath $env:GITHUB_PATH -Value $ToolDirectory -Encoding utf8
}
$env:PATH = $ToolDirectory + [System.IO.Path]::PathSeparator + $env:PATH

Write-InstallEvidence -Status 'success' -Reason '' -DotnetVersion $dotnetVersion -InstallExitCode 0 -CheesePath $cheesePath -InstallLog $installLog
Write-Host "[Install-PinnedCheese] OK · Cheese $version @ $commit · $cheesePath"
exit 0
