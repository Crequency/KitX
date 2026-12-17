# KitX.Dashboard.Node · 桌面到 Rust Node 的调用边界（M0）

桌面 Console 只通过 `INodeClient` 访问 Rust Node。`KitX.Core` / `KitX.WorkflowV6` / `KitX.Standard` 的类型不得出现在这个目录。

| 文件 | 内容 |
|---|---|
| `NodeClientContracts.cs` | `INodeClient`（State/StateChanged/ConnectAsync/InvokeAsync/CancelAsync/DisconnectAsync）、`NodeConnectionState`、状态变更参数 |
| `NodeApiModels.cs` | `NodeInvocationRequest`（可选 `RequestId`）、`NodeInvocationResult`、`NodeCancelResult`、`NodeApiError`、协议错误码（对齐 m0-runtime 2026-12-17 两次回执） |
| `StdioNodeClient.cs` | M0 stdio NDJSON 客户端：启动 `kitx-node` 子进程、等 ready、按 id 关联并发请求、按 requestId 取消、stderr 诊断尾、退出/重连 |
| `UnavailableNodeClient.cs` | 未设置 `KITX_NODE_PATH` 时的显式桩：报告 `node.transport_not_implemented`，不伪造成功 |
| `NodeClientOptions.cs` | `KITX_NODE_PATH` → `ExecutablePath`；可选 `Arguments` / `WorkingDirectory`（M0 不需要启动参数） |

## 协议（m0-runtime 回执，见 records/m0-runtime.md §6）

- 启动：`KITX_NODE_PATH` 指向 `target/debug/kitx-node(.exe)`；`UseShellExecute=false`、重定向 stdin/stdout/stderr、`CreateNoWindow`、UTF-8 无 BOM；无必需参数。
- stdout 每行一个 JSON 对象；日志/调用记录全部 stderr；未知字段忽略。
- ready：`{"event":"ready","protocol":1,"nodeVersion":"0.1.0-m0","instanceId":"kitx-node-<pid>","capabilities":3}`
- invoke（本客户端用兼容别名形状）：`{"id":"desk-1","method":"invoke","params":{"capability":"kitx.example.greet@1","input":{"name":"Dynesshey"}}}` → `{"id":"desk-1","invocationId":"call-0001","ok":true,"result":{"message":"Hello, Dynesshely!"}}`；契约错误走 `ok:false` + `error{code,message,retryable}`。Node 也接受规范形状 `{"capability":"kitx.example.greet","major":1,"params":{...}}`；两种形状不能混用（混用 → `protocol_error`）。
- cancel（按桌面 requestId，可在 outcome 之前调用）：`{"id":"desk-cancel-1","method":"cancel","params":{"requestId":"desk-1"}}` → `{"id":"desk-cancel-1","ok":true,"result":{"cancelled":true,"requestId":"desk-1","invocationId":"call-0001"}}`；找不到在途请求时 `cancelled:false`（不是错误）。Node 不再需要 started 帧。`NodeInvocationRequest.RequestId` 由调用方指定（或客户端自动生成 `desk-auto-<n>` 并用 `INodeClient.CancelAsync(requestId)` 取消）。
- 错误：7 契约 code = `invalid_argument` / `capability_unavailable` / `version_not_supported` / `execution_failed` / `cancelled` / `timed_out` / `internal`；协议层 `protocol_error` / `node_not_ready`；桌面本地 `node.unreachable` / `node.timeout`。
- 协议错误帧使用固定合成 id：`{"id":"protocol-error","ok":false,"error":{"code":"protocol_error",...}}`。桌面把它（以及任何未知 id）只记为 `LastProtocolDiagnostic`，**不再**因为未知 id 让所有 pending 失败。
- stdin EOF → Node 取消在途、shutdown(2s)、退出 0。桌面 `DisconnectAsync` 关 stdin，最多等 3s，否则只杀这个子进程（`Kill(entireProcessTree: true)`）。

## 首个验证页

`Views/Pages/AccountPage.axaml` + `ViewModels/Pages/AccountPageViewModel.cs`（替换原 `Developing` 占位）。
页面只依赖 `INodeClient`；VM 直接继承 `ReactiveObject`，不经过仍引用旧 Core.Contract 的 `ViewModelBase`。
它按 `kitx.example.greet@1` 发起一次调用，并分别显示成功 message、Node 结构化错误、传输不可用/超时。

## 接线

- `App.axaml.cs` 的 `InitializeServiceProvider` 注册 `INodeClient` 工厂：设了 `KITX_NODE_PATH` → `StdioNodeClient`；没设 → `UnavailableNodeClient("未设置环境变量 KITX_NODE_PATH…") `。
- `AppFramework.EnsureExit` 在 `Log.CloseAndFlush()` 前 `await INodeClient.DisconnectAsync().WaitAsync(4s)`。
- 本轮未编译、未运行；接入后首次 build/test 见工作区 `.meta/crequency/kitx/relaunch/records/m0-desktop.md`。

## 验证入口（M0 隔离最小工程）

`../KitX.Dashboard.Node.Smoke/` 是独立 `net10.0` console，用 `Compile Include` 链接本目录 5 个 `.cs`，不引用完整 Dashboard / 旧 Core / 旧 Workflow / 旧 Standard / 任何 NuGet 包。`dotnet build` 即最小 compile path；`--self-check` 跑纯边界自检；`--node <kitx-node>` 跑 10 个真实协议冒烟（成功/缺参/@2/未知能力/执行失败/并发/取消/未知取消/重连/不可达）。详见该目录 README 与 records/m0-desktop.md §11。

## 当前状态 / 缺口

- 取消已按 m0-runtime 第二轮回执实现：`CancelAsync(requestId)`（按 requestId）；`invocationId` 形式的 cancel 未在 C# 暴露（M0 用 requestId 已足够）。
- 页面目前只用「Connect → Invoke」，未加取消按钮；`CancelAsync` 已可从其他线程调用（`StdioNodeClient` 的写锁与 pending 表加锁）。
- 仍未编译 / 未运行；协议实测待 Lead 调度。