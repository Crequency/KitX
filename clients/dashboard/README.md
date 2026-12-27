# KitX Dashboard（新桌面产品层 · 首片）

> 2026-12-28 · **新 Dashboard** 从这一片重新开始。它是 KitX 的**用户产品层**：
> 首页、设备、工具箱、设置；不是 Console 换皮，也不引用旧 clients/desktop 的
> KitX.Core / Workflow / Standard 或旧工程。旧 Dashboard 只作为视觉语言参考
> （#3873D9 主色、8px 卡片圆角、左侧导航心智、KitX 图标）。

## 与 Console 的分工

| | KitX Console（clients/console） | KitX Dashboard（clients/dashboard） |
|---|---|---|
| 定位 | 核心治理控制台：grants / approvals / workflow / audit 等深度控制面 | 用户产品层：日常设备与工具工作台 |
| 当前界面 | 启动实验室 + Console 本地 API 全量页面 | 首页真实概览、设备、工具箱、设置 |
| Node 连接 | 直接 stdio protocol 1，高级同意/审批/工作流 | 同样 stdio protocol 1；复用 KitX.Console.Node 的 NodeIpcClient（ProjectReference，不复制协议代码） |
| 版本 | Avalonia 12.2.2 / net10.0 | Avalonia 12.2.2 / net10.0 / NativeAOT 配置 |

只从旧 Dashboard 复制了两个视觉图标（Assets/KitX-Icon-*.png）；没有任何旧 Core、Workflow、
Standard、Avalonia 11、FluentAvalonia、Material.Icons 或 Material.Avalonia 依赖。

## 项目结构

| 路径 | 作用 |
|---|---|
| KitX.Dashboard.App/ | Avalonia 12.2.2 桌面应用（net10.0，NativeAOT-ready），左侧导航 AppShell + 四个页面 |
| KitX.Dashboard.Core/ | BCL-only 的 DashboardSession：复用 KitX.Console.Node，读取 capabilities / grants / invocations / audit，触发 kitx.system.info@1 |
| KitX.Dashboard.Smoke/ | 无窗口 selftest：真实 Node 的 ready/能力/grants/permission.denied/活动断言 |
| KitX.Console.Node.SerializationSmoke/ | Console.Node 的最小 source-gen wire-shape smoke（30 checks）：请求 payload 的字段顺序/大小写/可选省略/null 语义 exact match |

依赖方向：App -> Core -> ..\..\console\KitX.Console.Node（另在 App / Smoke 直接
ProjectReference Node 以使用 DTO）。**没有复制 NodeIpcClient；本轮只把共享 KitX.Console.Node 的 JSON 序列化迁到 source-gen，未改 Console App UI / 旧 Dashboard 功能。**

## 这一片做了什么

- **AppShell**：左侧导航：**首页 / 设备 / 工具箱 / 设置**。浅色产品画布、#3873D9 主色、
  8px 卡片圆角、Inter 字体（Avalonia.Fonts.Inter；中文走系统 fallback）+ 旧 KitX 图标。
- **首页**：真实 Node 状态、instanceId、principal、能力数、Grant 数；最近活动来自
  invocations.list（含真实 status/errorCode/时间），显示 audit 条数；“查看本机信息”调用
  kitx.system.info@1 并在卡片里显示真实结果/错误。
- **设备**：真实 ready 信息：instanceId、Node / standard version、protocol、principal kind、
  accountId / deviceId、identity、能力/grant 计数。**占位（明确标记 COMING NEXT）**：设备配对、
  局域网发现、跨设备同步。
- **工具箱**：真实 capabilities.list 能力目录（title capability@major、summary、provider、
  permission 数、approval/unavailable 状态）与本地搜索过滤。**未做**：安装、执行、插件管理。
- **设置**：Node 路径输入 + 连接/断开/刷新；当前身份与安全默认说明；关于首片边界。
- **默认身份**：u-local，grants=0。此时能力目录可读；点“查看本机信息”会得到 Node 的真实
  status=failed / error.code=permission.denied / error.layer=permission，失败也会进入
  invocations / audit 摘要。
- **显式 dev-test**：仅当你主动传入 --dev-test-identity <label> 才给 Node 加
  --identity <label>（隔离测试身份 + wildcard test Grant）；界面顶部有橙色
  **DEV / TEST** 警示条。**默认绝不启用，不是生产身份。**
- **未做（首片边界）**：设备配对/同步、工具箱安装与执行、账号云同步、自动更新。
  高级治理（审批、workflow、grant 签发等）仍留在 Console。

## 构建 / 运行

要求 .NET SDK 10（net10.0）和本机 kitx-node(.exe)（例如主仓库的
target/debug/kitx-node.exe）。命令在仓库根执行：

```powershell
# 构建 App / Smoke（限流；实际验证值 0 warnings / 0 errors）
dotnet build clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -m:4 -nodeReuse:false
dotnet build clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj -m:4 -nodeReuse:false

# 启动 Dashboard：--node 优先，其次 KITX_NODE_PATH，也可以在“设置”里填
dotnet run --project clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -- --node target/debug/kitx-node.exe

# Headless selftest（真实 Node；默认 u-local）
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe
# 可选显式 dev-test 验证：--dev-test-identity dashboard-smoke
```

若 12.2.2 没有在本机 global cache，restore 时临时加正规 source 即可（不改
仓库 nuget.config / 全局配置）：

```powershell
dotnet restore clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj --source https://api.nuget.org/v3/index.json -m:4 -nodeReuse:false
```

### 命令行

| 参数 | 说明 |
|---|---|
| --node <path> | Node 可执行路径；否则读 KITX_NODE_PATH；否则在设置页填 |
| --dev-test-identity <label> | **仅 DEV/TEST** 的显式 opt-in；默认不传 → u-local |
| --auto-close-ms <ms> | 仅本地 UI 验证：N ms 后关闭窗口（范围 1..600000） |
| --auto-invoke-info | 仅本地 UI 验证：自动连接后调用一次 kitx.system.info@1 |
| --version / --help | 版本 / 用法 |

## NativeAOT（Avalonia 12.2.2 / .NET 10）

App csproj 配置：

- PublishAot=true、IsAotCompatible=true
- AvaloniaUseCompiledBindingsByDefault=true；MainWindow 也设 x:CompileBindings="True"，
  所有 DataTemplate 都带 x:DataType。
- 共享 KitX.Console.Node 的 JSON 是 source-generated：NodeIpcJsonContext + 17 个 wire payload 类型；全部 19 个 JsonSerializer 调用点走 JsonTypeInfo 重载，JsonElement / JSON string 字段保持原 NDJSON 形状；App csproj 无 JsonSerializerIsReflectionEnabledByDefault / 无 NoWarn IL2026;IL3050。
- 没有运行时 XAML 加载/反射 ViewModel 定位；资源以 AvaloniaResource 打包。
- 按 [Avalonia NativeAOT 官方指南](https://docs.avaloniaui.net/docs/deployment/native-aot) 和
  [Avalonia 12 breaking changes](https://docs.avaloniaui.net/docs/avalonia12-breaking-changes)
  配置与迁移。

**实际验证（2026-12-28，win-x64，BelowNormal）**

```powershell
dotnet restore clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -r win-x64 --source https://api.nuget.org/v3/index.json -m:4 -nodeReuse:false
dotnet publish clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -c Release -r win-x64 --no-restore -m:4 -nodeReuse:false
# exit 0；最终 publish warnings 0 / errors 0
```

- NativeAOT 发布成功，输出位于
  clients/dashboard/KitX.Dashboard.App/bin/Release/net10.0/win-x64/publish/。
- KitX.Dashboard.App.exe：**21,684,224 bytes**（约 20.7 MiB，native PE）。
- 运行所需非 PDB 文件合计 **40,523,304 bytes**（约 38.6 MiB：exe + libSkiaSharp.dll +
  av_libglesv2.dll + libHarfBuzzSharp.dll）。
- 整个 publish 目录 **221,197,628 bytes**（约 211.0 MiB；其中 5 个 .pdb 调试符号共 180,674,324 bytes）。
- 实际运行 native exe 验证：
  - KitX.Dashboard.App.exe --version → exit 0（KitX Dashboard 0.1.0-preview (Avalonia 12.2.2, net10.0)）；
  - KitX.Dashboard.App.exe --node <kitx-node> --auto-invoke-info --auto-close-ms 12000
    → exit 0，12.7s；日志：connected ... capabilities=6 grants=0 isolated=false；
    system.info status=failed error=permission.denied（u-local 真实拒绝）。
- 开发构建也实际跑过同样自动连接 + --auto-invoke-info（exit 0，13.2s）。
- 显式 dev-test opt-in 的 native exe 也验证过：--dev-test-identity dashboard-aot → exit 0，12.8s；isolated=true、grants=1，system.info succeeded（这是仅开发验证身份，不是默认）。

**AOT / JSON 状态（2026-12-28，source-gen 已完成）**：KitX.Console.Node 已迁移到
System.Text.Json source generation（NodeIpcJsonContext + NodeIpcRequestFrameWire + 各请求 params wire 类型；
全部原 Dictionary 反射调用改为 JsonTypeInfo 重载，JsonElement/JSON string 字段保持原 NDJSON 形状）。
Dashboard App csproj 已移除 JsonSerializerIsReflectionEnabledByDefault=true 与 NoWarn IL2026;IL3050；
最终 NativeAOT publish（含 -p:TreatWarningsAsErrors=true）exit 0 / **0 warnings**，此前 14 条来自
Console.Node 的 IL2026/IL3050 真正清零，不再依赖任何反射 fallback。SerializationSmoke exact-shape
30 checks PASS；真实 native exe 的 u-local（permission.denied）与 dev-test opt-in（succeeded）均再次通过。

## Headless Smoke

- 默认 u-local：PASS checks=18 failures=0 mode=u-local。
  - 断言 connected + ready、protocol=1、instanceId/principal、capabilityCount>=1；
  - capabilities 包含 available kitx.system.info@1；grants.list total=0、isolated=false；
  - invoke 得 failed / permission.denied / layer=permission；
  - invocations 和 audit 各记录 1 条，audit decision=deny。
- 显式 --dev-test-identity dashboard-smoke：PASS checks=16 failures=0 mode=dev-test。
  - isolated=true、grants.total=1、invoke succeeded、audit decision=allow。

## 验证记录（2026-12-28）

- source-gen 后：Console App / Smoke build 与 Dashboard App（Release win-x64）/ Smoke build 均 exit 0、**0 warnings / 0 errors**（-p:TreatWarningsAsErrors=true）。
- Console.Node.SerializationSmoke：PASS checks=30 failures=0（所有 wire payload exact shape）。
- Console Smoke：[smoke] passed=30 failed=0；7 个 Console probes（default/dev、workflow plan/plan-approval/wrong-digest/approval/cancel）全 exit 0。
- Dashboard Smoke u-local：18 checks PASS；dev-test：16 checks PASS。
- 真实 Debug 窗口（--auto-invoke-info + --auto-close-ms 12000）：exit 0，13.2s（本轮之前测得）；
  连接真实 Node capabilities=6 grants=0 isolated=false → 真实 permission.denied。
- NativeAOT 发布（TreatWarningsAsErrors）：exit 0，0 warnings；native exe --version exit 0；
  native exe auto connect/invoke exit 0（12.7s）；dev-test native exit 0（12.8s，succeeded）。
- 本轮未改 CI workflow / Dependabot；未动 main worktree / Console App UI / 旧 Dashboard 功能（共享 Console.Node 仅 sourcegen JSON 迁移）。
