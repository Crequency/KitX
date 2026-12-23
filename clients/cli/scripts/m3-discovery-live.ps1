# M3 live 自发现演示：两个真实 kitx node 进程，通过真实 UDP loopback 互相发现。
#
# 运行（先构建二进制一次）：
#   cargo build -j 4 -p kitx-cli --bin kitx
#   pwsh -NoProfile -File clients/cli/scripts/m3-discovery-live.ps1
# 或让脚本先构建：
#   pwsh -NoProfile -File clients/cli/scripts/m3-discovery-live.ps1 -Build
#
# 脚本执行 cargo test `m3_discovery_live`（--nocapture）：
#   - 测试自身用 CARGO_BIN_EXE_kitx 启动两个真实 `kitx node --listen 127.0.0.1:0 --discover ...` 进程；
#   - 每个进程绑定独立 UDP 端口（--discover-bind）并互相 --discover-peer；
#   - 输出里应看到两个方向各一条：
#       [discovery] peer <对方的 43 字符 nodeId> discovered endpoints=127.0.0.1:<对方 TCP 端口> ...
#   - 关闭 stdin 后两进程正常退出。
#
# 注意：这不是「两机验收」，只是单机双进程真实 UDP + 真实签名的 live 链路；两机 LAN 需第二台设备。

param(
    [switch]$Build,
    [int]$TestThreads = 4
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
Push-Location $repo
try {
    (Get-Process -Id $PID).PriorityClass = 'BelowNormal'

    if ($Build) {
        Write-Host '== cargo build -p kitx-cli --bin kitx =='
        & cargo build -j 4 -p kitx-cli --bin kitx
        if ($LASTEXITCODE -ne 0) {
            Write-Host '== m3 discovery live: BUILD FAILED =='
            exit 1
        }
    }

    $exe = Join-Path $repo 'target\debug\kitx.exe'
    if (-not (Test-Path -LiteralPath $exe)) {
        Write-Host "missing $exe - run: cargo build -j 4 -p kitx-cli --bin kitx (or pass -Build)"
        exit 2
    }

    $env:KITX_STANDARD = Join-Path $repo 'standard'
    Write-Host '== cargo test -p kitx-cli --test m3_discovery_live (--nocapture) =='
    & cargo test -j 4 -p kitx-cli --test m3_discovery_live -- --nocapture --test-threads=1
    if ($LASTEXITCODE -ne 0) {
        Write-Host '== m3 discovery live FAIL =='
        exit 1
    }
    Write-Host '== m3 discovery live PASS =='
}
finally {
    Pop-Location
}
