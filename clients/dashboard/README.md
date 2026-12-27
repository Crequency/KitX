# KitX Dashboard（新桌面产品层 · 第二片：可用工具工作台）

> 2026-12-28 · **新 Dashboard** 是 KitX 的**用户产品层**：首页、设备、工具箱、设置。
> 它不是 Console 换皮，也不引用旧 clients/desktop 的 KitX.Core / Workflow / Standard。
> 旧 Dashboard 只作为视觉语言参考（#3873D9 主色、8px 卡片圆角、左侧导航心智、KitX 图标）。
> 第二片把首片的只读概览推进为**可用的工具工作台**，并加固连接/异步状态层。

## 与 Console 的分工

| | KitX Console（clients/console） | KitX Dashboard（clients/dashboard） |
|---|---|---|
| 定位 | 核心治理控制台：grants / approvals / workflow / audit 等深度控制面 | 用户产品层：日常设备与工具工作台 |
| 当前界面 | 启动实验室 + Console 本地 API 全量页面 | 首页真实概览、设备、工具箱（详情/通用调用）、设置 |
| Node 连接 | 直接 stdio protocol 1，高级同意/审批/工作流 | 同样 stdio protocol 1；复用 KitX.Console.Node 的 NodeIpcClient（ProjectReference，不复制协议代码） |
| 版本 | Avalonia 12.2.2 / net10.0 | Avalonia 12.2.2 / net10.0 / NativeAOT |

只从旧 Dashboard 复制了两个视觉图标（Assets/KitX-Icon-*.png）；没有任何旧 Core、Workflow、
Standard、Avalonia 11、FluentAvalonia、Material.Icons 或 Material.Avalonia 依赖。

## 项目结构

| 路径 | 作用 |
|---|---|
| KitX.Dashboard.App/ | Avalonia 12.2.2 桌面应用（net10.0，NativeAOT）；左侧导航 AppShell + 四页；MainWindow 只负责 UI 渲染/事件 |
| KitX.Dashboard.Core/ | BCL-only：IDashboardNodeSession、DashboardSession（Node I/O）、DashboardController（状态机/并发/取消/代际 fencing）、DashboardStateSnapshot |
| KitX.Dashboard.Core.Tests/ | 无头、无外部包的状态机/并发测试：12 场景 100 checks（FakeDashboardSession + Task gate） |
| KitX.Dashboard.Smoke/ | 真正 Node 的 headless selftest；原 18/16 checks 不变，新增独立 --controller-smoke 模式 |
| KitX.Console.Node.SerializationSmoke/ | Console.Node 的 source-gen wire-shape smoke（30 checks） |

依赖方向：App -> Core -> ..\..\console\KitX.Console.Node（另在 App / Smoke 直接
ProjectReference Node 以使用 DTO）。没有复制 NodeIpcClient；不引用旧 Dashboard 工程。

## 当前能力（首片 + 第二片）

### 首片已有：AppShell 与真实只读概览

- 左侧导航 **首页 / 设备 / 工具箱 / 设置**；浅色画布、#3873D9 主色、8px 卡片圆角、
  Inter 字体（中文系统 fallback）+ 旧 KitX 图标。
- 首页：真实 Node 状态、instanceId、principal、能力数、Grant 数；最近活动来自
  invocations.list / audit 摘要；“查看本机信息”显示真实结果/错误。
- 设备：真实 ready 信息（instanceId、Node/standard version、protocol、principal、
  account/deviceId、identity、能力/grant）；**占位 COMING NEXT**：设备配对、发现、同步。
- 设置：Node 路径 + 连接/断开/刷新；默认身份与安全边界。

### 第二片新增：状态层加固

- **Core 状态机**：DashboardController + DashboardStateSnapshot + IDashboardNodeSession。
  MainWindow 不再自己保存连接生命周期/异步状态；只把 snapshot 渲染成控件并调用控制器。
- **单一操作 busy**：Refresh / Invoke 同时只允许一个；busy 时第二次调用被拒绝并显示
  “有操作正在进行”。Connect / Disconnect 是生命周期操作，可抢占并取消旧操作。
- **generation + CancellationToken**：每次 Connect/Disconnect/掉线都会递增 generation 并
  cancel 当前 scope；旧连接/旧请求的晚到结果经过 generation + session identity 双重检查，
  不能覆盖新连接、不会清掉新连接的 busy/message。
- **关闭/断开取消**：窗口 Closed → DashboardController.DisposeAsync → disconnect + cancel；
  断开时取消 in-flight connect / refresh / invoke 并 dispose 旧 session。
- **Node 掉线感知**：DashboardSession 转发 NodeIpcClient.StateChanged（Faulted）；控制器立即
  取消 scope、清除 busy、给出可见的断开 message，并 fence 正在进行的 refresh/invoke。
  没有额外轮询定时器；若事件未到达，下一次操作的 transport.* 失败/StateChanged 也会进入
  同一 disconnected 状态（限制如实记录）。
- **错误分类**：Node 的失败 InvokeResult（例如 permission.denied）是业务结果，不是掉线，
  仍保存 LastInvoke；transport.* 失败才标记 Node 掉线。

### 第二片新增：工具箱真正可执行

- 从 capabilities 列表**选中**能力 → 右侧详情：summary、effects、approval、provider/contract、
  permissions（scope/resource）、flags（available/testOnly/deprecated/experimental/unavailableReason）。
- **通用 JSON input 编辑器**（不是每能力写死表单）：简单 JSON object；本地 JsonDocument 校验
  object 根；错误显示在输入下方，校验失败不发起 invoke。
  对 kitx.system.info@1 预填 `{ "includeProcess": false }` 示例，其它能力默认 `{}`。
- 调用走真实 Node：controller.InvokeAsync(capability, major, input) → NodeIpcClient；
  结果面板显示 status、invocationId、traceId、binding、output 或结构化的
  error.code / error.layer / error.message / retryable / details。
- 每次调用后（成功或失败）立即刷新 invocations / audit 概览；首页最近活动同步更新。
- **不自动签发 Grant、不绕过审批**：u-local grants=0 时真实显示 permission.denied；
  capability 的 available=false 或 approval=required 在本地 gate **不会发送 invoke**
  （approval=required 提示去 Console 处理审批/授权）。approval=optional 仍交由 Node 治理。
- **仍未做（边界）**：设备配对/发现/同步、插件安装/卸载、控件/工具组装、账号云同步、
  自动更新、审批/授权流本身。高级治理（审批、workflow、grant 签发等）仍在 Console。

## 状态机/并发模型（可单测）

- `DashboardController.ConnectAsync` 创建新 generation / scope；此前 session 的
  CancellationToken 被 cancel 并 dispose；旧 generation 的 await 回来的结果全部 fenced。
- `RefreshAsync` / `InvokeAsync` 需要 idle；否则返回 false 并置 OperationMessage。
  Invocation 进入时保存 capability/major；完成后（无论业务 succeeded/failed）刷新 overview。
- `DisconnectAsync` / `DisposeAsync` 始终允许：++generation → cancel → detach → dispose；
  可取消 in-flight connect/refresh/invoke。
- `StateChanged(Faulted)`：若当前 session 掉线 → invalidate generation、cancel scope、
  清 busy、ConnectionMessage 记录掉线；迟到结果不再发布。
- 所有 snapshot getter 使用同一 lock 读取 generation/session/status；
  Changed 事件可能在 worker thread 发出，Avalonia 端用 Dispatcher.UIThread post 渲染。
- 测试见 `KitX.Dashboard.Core.Tests`：12 场景、100 checks，覆盖 busy 单飞、断开取消、
  新连接 fence 旧 refresh/旧 connect、Faulted 掉线、approval/unavailable gate、
  invoke 真实记录与 overview refresh、connect failure 清理。

## 构建 / 运行 / 测试

要求 .NET SDK 10、本机 kitx-node(.exe)（例如主仓库 target/debug/kitx-node.exe）。

```powershell
# 限流构建（实际验证值：0 warnings / 0 errors，全部 TreatWarningsAsErrors）
dotnet build clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -c Release -r win-x64 -m:4 -nodeReuse:false -p:TreatWarningsAsErrors=true
dotnet build clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj -c Release -m:4 -nodeReuse:false -p:TreatWarningsAsErrors=true
dotnet build clients/dashboard/KitX.Dashboard.Core.Tests/KitX.Dashboard.Core.Tests.csproj -c Release -m:4 -nodeReuse:false -p:TreatWarningsAsErrors=true

# 无头状态机测试（Fake session / TaskCompletionSource；不需要 Node）
dotnet run --project clients/dashboard/KitX.Dashboard.Core.Tests/KitX.Dashboard.Core.Tests.csproj --no-build -c Release

# 原有 Smoke（真实 Node；18/0 u-local，16/0 dev-test，CI 断言保持不变）
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --dev-test-identity dashboard-smoke

# 新增：DashboardController + 真实 Node 的通用 invoke/gate/refresh smoke（独立 mode）
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --controller-smoke
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --dev-test-identity dashboard-smoke --controller-smoke

# 启动 Dashboard（--node 优先，其次 KITX_NODE_PATH，也可在设置页填）
dotnet run --project clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -- --node target/debug/kitx-node.exe
```

### 命令行（App）

| 参数 | 说明 |
|---|---|
| --node <path> | Node 可执行路径；否则读 KITX_NODE_PATH；否则在设置页填 |
| --dev-test-identity <label> | **仅 DEV/TEST** 的显式 opt-in；默认不传 → u-local（顶部 DEV/TEST 警示） |
| --auto-close-ms <ms> | 仅本地 UI 验证：N ms 后关闭窗口（1..600000） |
| --auto-invoke-info | 仅本地 UI 验证：自动连接后走 home 的“查看本机信息”路径 invoke system.info 一次 |
| --auto-toolbox-info | 仅本地 UI 验证：在真实 Toolbox 列表选中 system.info → 预填 JSON → 走通用 Invoke handler |
| --version / --help | 版本 / 用法 |

## NativeAOT（Avalonia 12.2.2 / .NET 10）

App csproj：PublishAot=true、IsAotCompatible=true、AvaloniaUseCompiledBindingsByDefault=true；
MainWindow x:CompileBindings=True，所有 DataTemplate 有 x:DataType；资源 AvaloniaResource 打包。
共享 Console.Node 的 JSON 已 source-generated（NodeIpcJsonContext + 17 wire types，19 个调用点
均 JsonTypeInfo）；App 无 JsonSerializerIsReflectionEnabledByDefault / 无 NoWarn IL2026;IL3050。

```powershell
dotnet restore clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -r win-x64 --source https://api.nuget.org/v3/index.json -m:4 -nodeReuse:false
dotnet publish clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -c Release -r win-x64 --no-restore -m:4 -nodeReuse:false -p:TreatWarningsAsErrors=true
# exit 0；warning lines = 0
```

**实际验证（2026-12-28，win-x64，BelowNormal）**

- 发布路径：clients/dashboard/KitX.Dashboard.App/bin/Release/net10.0/win-x64/publish/。
- **KitX.Dashboard.App.exe：21,766,656 bytes**。
- 非 PDB 运行时文件：**40,605,736 bytes**；publish 目录：**221,497,860 bytes**
  （5 个 .pdb 共 180,892,124 bytes）。
- native exe --version → exit 0（KitX Dashboard 0.1.0-preview (Avalonia 12.2.2, net10.0)）。
- native exe --node <kitx-node> --auto-toolbox-info --auto-close-ms 12000 → exit 0，12.7s：
  selected=kitx.system.info@1，prefill example，invoke status=failed error=permission.denied（u-local）。
- native exe --dev-test-identity dashboard-aot --auto-toolbox-info → exit 0，12.9s：
  isolated=true grants=1，invoke succeeded。
- Debug 构建的真实窗口路径（auto-invoke-info u-local 13.1s；auto-toolbox-info u-local 13.3s；
  dev-test toolbox 13.1s）均 exit 0。

**AOT / JSON 状态**：Console.Node source-gen 已完成并清零原 14 条 IL2026/IL3050；最终
NativeAOT publish（含 TreatWarningsAsErrors）0 warnings / 0 errors；
无反射 fallback。SerializationSmoke exact-shape 30 checks PASS。

## 无头 Smoke / 测试

- 原有 Smoke（不变）：u-local **PASS checks=18 failures=0**；dev-test **PASS checks=16 failures=0**。
- 新 --controller-smoke（真实 Node + DashboardController）：
  u-local **PASS checks=17 failures=0**；dev-test **PASS checks=16 failures=0**。
  覆盖 controller connect、catalogue、unavailable gate（不触达 Node）、通用 invoke、
  LastInvoke、invocations/audit 刷新、单人 refresh、disconnect。
- Core.Tests：**PASS checks=100 failures=0**（12 场景，见上）。
- 窗口自动验证（--auto-*）不使用键鼠模拟；--auto-toolbox-info 走与按钮相同的
  SelectedItem/TextChanged/TryParse JSON/InvokeSelectedToolboxAsync 代码路径。

## 验证记录（2026-12-28）

- App（Release win-x64）/ Smoke（Release）/ Core.Tests（Release）build：exit 0，
  **0 warnings / 0 errors**（-p:TreatWarningsAsErrors=true）。
- Core.Tests：100/0；原 Smoke：u-local 18/0、dev-test 16/0；controller smoke：17/0、16/0。
- 真实 Debug 窗口 auto 路径：exit 0；u-local permission.denied；dev-test succeeded。
- NativeAOT publish：exit 0，0 warnings；native exe 自动 toolbox 调用通过（见上）。
- 本轮未改 Console App UI / 旧 Dashboard / CI workflow / Dependabot；主 worktree 未动。
