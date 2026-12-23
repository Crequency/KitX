#requires -Version 7
<#
.SYNOPSIS
  WP4 coordination-only legacy 真实 CAP 三方回归（3 state dirs A/B/C 共享同一个真实 Ed25519 TLS CAP）。
  不是安全验收主证据；认证协调器 e2e 见 lap-wp4-auth-e2e.ps1。

.DESCRIPTION
  运行 clients/cli/tests/lap_wp4_real_cap_e2e.rs。测试自己 init / spawn 真实
  KitX-Cloud kitx-account.exe（--signer identity --self-signed，文件存储，TLS），然后走：
    account init+sync A/B/C -> A 离线 rename(Ed25519 pending)
    -> lap init(from-account) A/B/C -> lap elect --coordination-only term1 + grant lease(A)
    -> lap lease heartbeat(A) -> 时间推进到租约过期 -> 三节点 observe 失效
    -> B lap recover --coordination-only --from A C --term 2 (pending 不丢) -> B elect --coordination-only term2 + grant lease
    (status 必须带 securityModel=coordination-only / signedVotes=false / signedLeases=false / fencing=none)
    -> B lap sync 真实 CAP (pendingBefore=1 accepted=1 pendingAfter=0 revision 前进)
    -> 再 sync 一次 (accepted=0 changesReceived=0 revision 不变)
    -> C 重新 account sync 后 devices 看到 A 的离线改名。
  这是旧的无签名 coordination-only 协调提议（非安全、test-only），不是安全选举；--vote 是显式注入。
  缺 --coordination-only 会 exit2；--grant-lease 会 stderr WARN。

  环境变量由本脚本设置：
    KITX_ACCOUNT_WP4_CAP_EXE  = 已构建的 kitx-account.exe
    KITX_ACCOUNT_WP4_E2E_ROOT = 本次运行的工件目录（state/identity/cap 数据，均在 -ArtifactRoot 下）

.PARAMETER ArtifactRoot
  基目录；缺省解析为 <repo 上两级的 .meta>\crequency\kitx\relaunch\records\logs\m3-wp4。
  每次运行创建 run-<UTC 时间> 子目录：state-a/b/c、identity-*.json、cap/ 与 e2e.log。
  这些含测试私钥/CAP seed 的工件只能留在 .meta，禁止入库。

.EXAMPLE
  pwsh -NoProfile -File clients\cli\scripts\lap-wp4-real-cap-e2e.ps1
#>
param(
    [string]$Exe = "",
    [string]$CloudDir = "",
    [string]$KitXDir = "",
    [string]$ArtifactRoot = ""
)

$ErrorActionPreference = "Stop"
try { (Get-Process -Id $PID).PriorityClass = "BelowNormal" } catch { }

if (-not $KitXDir) { $KitXDir = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path }
if (-not $CloudDir) { $CloudDir = Join-Path (Split-Path -Parent $KitXDir) "KitX-Cloud" }
if (-not $Exe) { $Exe = Join-Path $CloudDir "target\debug\kitx-account.exe" }
if (-not (Test-Path -LiteralPath $Exe)) {
    Write-Host ("kitx-account.exe not found: " + $Exe) -ForegroundColor Yellow
    Write-Host "Build KitX-Cloud first (cargo build -j 4 --locked) or pass -Exe <path>"
    exit 2
}
if (-not $ArtifactRoot) {
    $projects = Split-Path -Parent (Split-Path -Parent $KitXDir)
    $ArtifactRoot = Join-Path $projects ".meta\crequency\kitx\relaunch\records\logs\m3-wp4"
}
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$runDir = Join-Path $ArtifactRoot ("run-" + $stamp)
if (Test-Path -LiteralPath $runDir) { $runDir = $runDir + "-" + $PID }
New-Item -ItemType Directory -Force -Path $runDir | Out-Null
$logPath = Join-Path $runDir "e2e.log"

$env:KITX_ACCOUNT_WP4_CAP_EXE = (Resolve-Path -LiteralPath $Exe).Path
$env:KITX_ACCOUNT_WP4_E2E_ROOT = (Resolve-Path -LiteralPath $runDir).Path

Push-Location $KitXDir
try {
    Write-Host ("[wp4-script] runDir=" + $runDir)
    Write-Host ("[wp4-script] capExe=" + $env:KITX_ACCOUNT_WP4_CAP_EXE)
    & cargo test -j 4 --locked -p kitx-cli --test lap_wp4_real_cap_e2e -- --nocapture --test-threads=1 2>&1 |
        Tee-Object -FilePath $logPath
    $exitCode = $LASTEXITCODE
}
finally {
    Pop-Location
}
if ($exitCode -eq 0) {
    $skipHit = Select-String -Path $logPath -Pattern 'skip lap_wp4' -Quiet
    if ($skipHit) {
        Write-Host "== WP4 coordination-only legacy e2e FAILED: test skipped (CAP env not set); skip does NOT count as pass ==" -ForegroundColor Red
        $exitCode = 3
    }
}
if ($exitCode -eq 0) {
    Write-Host "== WP4 coordination-only legacy three-state-dir real CAP takeover e2e PASS ==" -ForegroundColor Green
    Write-Host ("artifacts+log: " + $runDir)
} else {
    Write-Host "== WP4 real CAP LAP e2e FAILED (see log) ==" -ForegroundColor Red
    Write-Host ("log: " + $logPath)
}
exit $exitCode
