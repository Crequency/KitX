# KitX.Dashboard.Node.Smoke · M0 最小验证工程

**用途**：在完整 Dashboard 仍引用 9 条缺失旧 ProjectReference 的情况下，给桌面 ↔ Rust Node 边界一条**零旧依赖、可独立构建/运行**的验证路径。

- 独立 `net10.0` console（`OutputType=Exe`），**不引用** `KitX.Dashboard.csproj`，不引用 `KitX.Core` / `KitX.Workflow` / `KitX.Standard` / `Reference`，**零 NuGet 包引用**（仓库根 `nuget.config` 只配了 dotnet-experimental 源；本工程无需拉包）。
- 用 `Compile Include` 链接 `../KitX Dashboard/Node/*.cs`（同一份源码，不复制）：`NodeClientContracts.cs`、`NodeApiModels.cs`、`NodeClientOptions.cs`、`StdioNodeClient.cs`、`UnavailableNodeClient.cs`。
- **不加入**旧 `KitX Dashboard.sln`（旧 sln 仍有缺失引用）；本工程单独 `dotnet build/run`，完整 Dashboard 工程与其旧引用原样保留。
- 不引用 Avalonia / ReactiveUI / xunit（旧 `KitX.Dashboard.Test.Xunit` 里的 `NodeClientBoundaryTests.cs` 仍留在那里，需完整工程可构建后才可跑；本 runner 的 `--self-check` 覆盖等价的纯边界断言）。

## 运行（在仓库根目录执行；已实测通过，见 records/m0-desktop.md §13）

先由 Rust 构建产出 `kitx-node`（`target/debug/kitx-node.exe`，见 records/m0-runtime.md §6 / §13）。

以下命令均在 KitX 仓库根目录执行：

```powershell
# 1) 最小 compile path（不需要 kitx-node，也不需要旧工程）
dotnet build 'clients/desktop/KitX.Dashboard.Node.Smoke/KitX.Dashboard.Node.Smoke.csproj' -m:4

# 2) 纯边界自检（不需要 kitx-node）
dotnet run --project 'clients/desktop/KitX.Dashboard.Node.Smoke/KitX.Dashboard.Node.Smoke.csproj' --no-build -- --self-check

# 3) 真实 kitx-node 冒烟
dotnet run --project 'clients/desktop/KitX.Dashboard.Node.Smoke/KitX.Dashboard.Node.Smoke.csproj' --no-build -- --node 'target/debug/kitx-node.exe'
# 或设 KITX_NODE_PATH 后省略 --node
# 单测某一项：追加 --case cancel
```

退出码：`0` 全过；`1` 有用例失败；`2` 用法错误 / 没有 node 路径 / `--case` 无匹配。

## 用例（`SmokeRunner.cs`）

| 用例（`--case` 子串） | 发送 | 期望 |
|---|---|---|
| `success` | `kitx.example.greet@1` + `{name:"Dynesshely"}`，requestId `smoke-success` | `ok`，`message == "Hello, Dynesshely!"`，`invocationId` 形如 `call-NNNN`；ready 的 protocol=1 / instanceId / capabilities 已记录；完成后 `CancelAsync("smoke-success")` → `cancelled:false` 且不是错误 |
| `missing-name` | `kitx.example.greet@1` + `{}` | `ok:false`，error.code `invalid_argument`，retryable=false |
| `wrong-major` | `kitx.example.greet@2` + `{name:"Ada"}` | error.code `version_not_supported` |
| `unknown-capability` | `kitx.example.absent@1` | error.code `capability_unavailable` |
| `execution-failed` | `kitx.example.greet.fail@1` + `{name:"Ada"}` | error.code `execution_failed` |
| `concurrent-success` | 4 个并发的 greet（显式 requestId） | 4 个都成功且 message 各自对应（验证按 id 关联） |
| `cancel-inflight` | `kitx.example.greet.slow@1`（阻塞型，requestId `smoke-cancel-inflight`）→ 轮询重试 `CancelAsync(requestId)`（容忍映射/时序） | 直到 `cancelled:true`（带 requestId + invocationId）；原 InvokeAsync 返回 error.code `cancelled` |
| `cancel-immediate` | `greet.slow@1`（requestId `smoke-cancel-immediate`）后**不等待/不轮询**，直接 `CancelAsync(requestId)` | 第一次 cancel 即 `cancelled:true`（针对 m0-runtime §15.4 修复的竞态）；原 Invoke 返回 `cancelled` |
| `cancel-unknown-request` | `CancelAsync("smoke-no-such-request")` | `cancelled:false`，不是错误 |
| `disconnect-reconnect` | `DisconnectAsync` → `ConnectAsync` → 再 greet | 状态 Disconnected→Connected；`Hello, Again!` |
| `unreachable-path` | 指向不存在 exe 的新 client `ConnectAsync` | `NodeTransportException.ErrorCode == node.unreachable`，State=Faulted |

`--self-check` 三个（不需要 Node）：`self-check-stub`（UnavailableNodeClient 三个方法都抛 `node.transport_not_implemented`）、`self-check-request-shape`（ForGreet 的 capability/input/RequestId）、`self-check-error-codes`（10 个错误码常量）。

## 说明

- 本工程只编译 Node 边界类型；它与 `AccountPage` 用的是**同一份** `KitX Dashboard/Node/*.cs`。完整 Dashboard（Avalonia/旧 Core）的编译仍待后续解耦，本轮不动旧工程与旧引用。
- 以上命令已按 Lead 调度实测通过：build 0 warning / 0 error；`--self-check` 3/3；真实 kitx-node 11/11（重跑 11/11）。执行限流：`-m:4`、BelowNormal、单并发。