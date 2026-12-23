#requires -Version 7
<#
.SYNOPSIS
  WP4 认证 LAP（方案 B）真实 CAP 三状态目录 e2e 验收（3 state dirs A/B/C + 真实 Ed25519 TLS CAP）。

.DESCRIPTION
  运行 clients/cli/tests/lap_wp4_auth_e2e.rs。测试自己 init / spawn 真实 KitX-Cloud kitx-account.exe
  （--signer identity --self-signed，文件存储，TLS），然后走：
    account init+sync A/B/C -> A 离线 rename(Ed25519 pending)
    -> 3 台真实 CAP 注册的设备证书组成 pinned member book
    -> lap init --security-mode authenticated --members-file ... (A/B/C)
    -> 每节点 lap auth-vote（真实 identity key 签 kitx.lap.vote/1）
    -> lap elect term1 用 3 张签名票（quorum TermCertificate）-> 仅 winner A 签 SignedLapLease
    -> lap lease --heartbeat --identity-file（重新签 leaseId）
    -> 租约到期 --observe 清 auth.lease -> B recover (authenticated 来源, term 2 > lastSeenTerm)
    -> 3 张 term2 签名票 -> elect B term2 + grant lease
    -> B lap sync 真实 CAP (pendingBefore=1 accepted=1 pendingAfter=0 revision 前进)
    -> 再 sync 一次 (accepted=0 changesReceived=0 revision 不变)
    -> C 重新 account sync 后 devices 看到 A 的离线改名。
  同时覆盖 CLI 负例：authenticated state 拒绝 raw --members/--vote；篡改 candidate/term/voter、伪造签名、
  nonmember 签名票、重复/改票、低 term 被拒；旧 unsigned coordination state 走认证路径被 insecure_state 拒。

  认证模式不是共识/BFT：fencing 仅本机 high-water，不约束 CAP/资源消费方；成员证书/簿由调用方提供。
  本脚本给测试设置：
    KITX_ACCOUNT_WP4_CAP_EXE       = 已构建的 kitx-account.exe
    KITX_ACCOUNT_WP4_AUTH_E2E_ROOT = 本次运行的工件目录（state/identity/cap 数据，均在 -ArtifactRoot 下）

.PARAMETER ArtifactRoot
  基目录；缺省解析为 <repo 上两级的 .meta>\crequency\kitx\relaunch\records\logs\m3-wp4-auth。
  每次运行创建 run-<UTC 时间> 子目录。这些含测试私钥/CAP seed 的工件只能留在 .meta，禁止入库。

.EXAMPLE
  pwsh -NoProfile -File clients\cli\scripts\lap-wp4-auth-e2e.ps1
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
    $ArtifactRoot = Join-Path $projects ".meta\crequency\kitx\relaunch\records\logs\m3-wp4-auth"
}
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$runDir = Join-Path $ArtifactRoot ("run-" + $stamp)
if (Test-Path -LiteralPath $runDir) { $runDir = $runDir + "-" + $PID }
New-Item -ItemType Directory -Force -Path $runDir | Out-Null
$logPath = Join-Path $runDir "e2e.log"

$env:KITX_ACCOUNT_WP4_CAP_EXE = (Resolve-Path -LiteralPath $Exe).Path
$env:KITX_ACCOUNT_WP4_AUTH_E2E_ROOT = (Resolve-Path -LiteralPath $runDir).Path

Push-Location $KitXDir
try {
    Write-Host ("[wp4-auth-script] runDir=" + $runDir)
    Write-Host ("[wp4-auth-script] capExe=" + $env:KITX_ACCOUNT_WP4_CAP_EXE)
    & cargo test -j 4 --locked -p kitx-cli --test lap_wp4_auth_e2e -- --nocapture --test-threads=1 2>&1 |
        Tee-Object -FilePath $logPath
    $exitCode = $LASTEXITCODE
}
finally {
    Pop-Location
}
if ($exitCode -eq 0) {
    $skipHit = Select-String -Path $logPath -Pattern 'skip lap_wp4' -Quiet
    if ($skipHit) {
        Write-Host "== WP4 authenticated LAP e2e FAILED: test skipped (CAP env not set); skip does NOT count as pass ==" -ForegroundColor Red
        $exitCode = 3
    }
}
if ($exitCode -eq 0) {
    Write-Host "== WP4 authenticated 3-state-dir real CAP e2e PASS ==" -ForegroundColor Green
    Write-Host ("artifacts+log: " + $runDir)
} else {
    Write-Host "== WP4 authenticated LAP e2e FAILED (see log) ==" -ForegroundColor Red
    Write-Host ("log: " + $logPath)
}
exit $exitCode
