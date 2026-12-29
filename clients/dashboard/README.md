# KitX Dashboard（新桌面产品层 · 第五片：设备页接入只读 discovery.list，并完成 P2 hardening）

> 2026-12-29 · **新 Dashboard** 是 KitX 的**用户产品层**：首页、设备、工具箱、设置。
> 它不是 Console 换皮，也不引用旧 clients/desktop 的 KitX.Core / Workflow / Standard。
> 旧 Dashboard 只作为视觉语言参考（#3873D9 主色、8px 卡片圆角、左侧导航心智、KitX 图标）。
> 第二片把首片的只读概览推进为**可用的工具工作台**，并加固连接/异步状态层。
> P2 收尾补上 invocation attempt 清理、协议 cancel 请求、真实 Node 断线/重连 e2e 与生命周期清理。
> 第三片把 MainWindow 的状态派生/文案/筛选/选中/命令状态抽成 BCL-only 的 Presenter/ViewModel。
> 第四片把设备页接上已合入的只读 `devices.list`：真实账户设备清单、本机徽标与可用性/空/错误状态，并以 `--account-state <file>` 显式透传 Account state。
> 第五片把只读 `discovery.list` 接入设备页：按 nodeId 合并账户已确认设备与发现对端（discovered 只是未验证线索，不是在线/已配对），并把 `--listen` / `--discover` 等 Node 既有 flags 最小透传给 Dashboard 启动的 Node（默认关闭）。
> P2 hardening（转向 VFS 前收口）补上有效 fresh 随时间降级、合并计数区分/全局 nodeId 排序、CLI parser 自动化、原值透传、快照异常边界、token argv 警示，以及 dev-test discovery smoke CI 与 UDP 端口重试。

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
| KitX.Dashboard.Core/ | BCL-only：IDashboardNodeSession、DashboardSession（Node I/O）、DashboardController（状态机/并发/取消/代际 fencing）、DashboardStateSnapshot、DashboardDiscoveryOptions、DashboardCli（CLI parser/usage，为无头测试从 App 移入） |
| KitX.Dashboard.Presentation/ | BCL-only：DashboardViewModel（INotifyPropertyChanged；派生文案/状态/筛选/选中/校验/命令可用性）、DashboardPresentation 纯格式化与行模型（hex 颜色） |
| KitX.Dashboard.Core.Tests/ | 无头、无外部包的状态机/并发/CLI 测试：28 场景 336 checks（FakeDashboardSession + Task gate；含 devices.list / discovery.list 状态、原子性与 fencing、快照异常边界、discovery 选项原值透传、DashboardCli parser） |
| KitX.Dashboard.Presentation.Tests/ | 无头呈现层测试：状态/文案、busy、命令可用性、过滤、选中/输入校验、result attempt、controller 集成、设备合并清单/四态/发现三态、全局排序与本地经过时间 fresh 降级（768 checks） |
| KitX.Dashboard.Smoke/ | 真正 Node 的 headless selftest；原 18/16 checks 不变，独立模式 --controller-smoke / --fault-smoke / --cancel-smoke / --devices-smoke（30 checks，合成 account state）/ --discovery-smoke（42 checks，两个真实 Node loopback UDP，端口探针失败有界重试） |
| KitX.Console.Node.SerializationSmoke/ | Console.Node 的 source-gen wire-shape smoke（53 checks） |

依赖方向：App -> Core -> ..\..\console\KitX.Console.Node（另在 App / Smoke 直接
ProjectReference Node 以使用 DTO）。没有复制 NodeIpcClient；不引用旧 Dashboard 工程。

## 当前能力（首片 + 第二片；第五片见设备页 discovery 小节）

### 首片已有：AppShell 与真实只读概览

- 左侧导航 **首页 / 设备 / 工具箱 / 设置**；浅色画布、#3873D9 主色、8px 卡片圆角、
  Inter 字体（中文系统 fallback）+ 旧 KitX 图标。
- 首页：真实 Node 状态、instanceId、principal、能力数、Grant 数；最近活动来自
  invocations.list / audit 摘要；“查看本机信息”显示真实结果/错误。
- 设备：真实 ready 信息（instanceId、Node/standard version、protocol、principal、
  account/deviceId、identity、能力/grant）；第四片起下方显示只读 `devices.list` 的已确认账户设备
  （见下）；第五片起还只读显示 `discovery.list` 的发现对端并按 nodeId 合并（仍无在线状态）；**占位 COMING NEXT**：设备配对、改名、吊销、跨设备同步。
- 设置：Node 路径 + 连接/断开/刷新；默认身份与安全边界。

### 第二片新增：状态层加固

- **Core 状态机**：DashboardController + DashboardStateSnapshot + IDashboardNodeSession。
  MainWindow 不再自己保存连接生命周期/异步状态；只把 snapshot 渲染成控件并调用控制器。
- **单一操作 busy**：Refresh / Invoke 同时只允许一个；busy 时第二次调用被拒绝并显示
  “有操作正在进行”。Connect / Disconnect 是生命周期操作，可抢占并取消旧操作。
- **generation + CancellationToken**：每次 Connect/Disconnect/掉线都会递增 generation 并
  cancel + dispose 当前 scope；旧连接/旧请求的晚到结果经过 generation + session identity
  双重检查，不能覆盖新连接、不会清掉新连接的 busy/message。
- **关闭/断开取消**：窗口 Closed → 退订 Changed → DashboardController.DisposeAsync → disconnect + cancel；
  断开或新 Connect 抢占时，若 invoke 在飞，先按 requestId 发送协议 cancel，再取消本地 scope
  并 dispose 旧 session。取消语义/边界见下。
- **Node 掉线感知**：DashboardSession 转发 NodeIpcClient.StateChanged（Faulted）；控制器立即
  释放并 dispose 已 Faulted 的 session（不再留到下一次操作）、取消并 dispose scope、清除
  busy 与旧 LastInvoke、给出可见的断开 message，并 fence 正在进行的 refresh/invoke。
  snapshot.State 保留 Faulted 供 UI 显示“Node 已掉线”；HasSession=false，可直接重新 Connect
  （新 generation、新 session）。没有额外轮询定时器；若事件未到达，下一次操作的
  transport.* 失败也会进入同一 disconnected 状态（限制如实记录）。
- **Invocation attempt**：仅被接受并发送的 invoke 递增 attempt 并分配
  `dashboard-invoke-<n>` requestId；gate / busy（无 invoke 在飞）/ 未连接拒绝时清空旧的
  LastInvoke / LastInvokeCapability / LastInvokeAttempt；结果只在 generation + session + attempt
  全部匹配时写成 LastInvoke。卡面标题为“最近一次调用结果（上次尝试）”，进行中显示
  “正在调用 …”，被拒尝试不会显示旧成功卡或重复打印旧结果。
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

### 第三片新增：呈现层 ViewModel（不改变 controller 语义）

- `MainWindow.axaml` 使用 Avalonia 12 compiled bindings + `x:DataType="vm:DashboardViewModel"`，`DataContext` 在 code-behind 中绑定；颜色经 `HexBrushConverter` 把 ViewModel 的 hex 字符串转成 `IBrush`，无反射绑定。
- `DashboardViewModel`（`KitX.Dashboard.Presentation`，BCL-only，无 Avalonia 依赖）从 `DashboardStateSnapshot` 派生全部文案、状态点/徽标颜色、DEV/TEST banner、首页/设备/设置/工具箱数据、`CanRefresh`/`CanConnect`/`CanDisconnect`/`CanInvokeSelected` 等命令可用性、activity 行、capability 过滤与选中、默认 JSON prefill、JSON object 校验，以及“最近一次调用结果（上次尝试）”按选中 capability + attempt fence 显示的条件。
- 窗口 code-behind 只保留：构造 controller/ViewModel、`DataContext`、`Opened`/`Closed` 生命周期、`Changed` → `Dispatcher.UIThread` → `Apply(snapshot)`、导航/按钮点击转发、ListBox selection 同步（带抑制标记避免回灌）。
- ViewModel 的动作方法（Connect / Disconnect / Refresh / InvokeSystemInfo / InvokeSelected / ShowToolboxInfoAutomatically）只调用 `DashboardController` 并 `Apply(controller.GetSnapshot())`；未改 `DashboardController` 的 generation/session/attempt/cancel/fault 语义。
- 新增 `KitX.Dashboard.Presentation.Tests`（无头、无外部包）：**PASS checks=451 failures=0**，覆盖状态/文案、busy/命令可用性、过滤与选中保留、默认 JSON 与校验、result 选中 capability + attempt fence、分页标题、DEV/TEST banner 来源、纯格式化，以及与真实 controller + fake session 的集成。
- CI 既有 `KitX.Dashboard.Core.Tests` 在第三片时为 **197/0**，该片未改 `.github/workflows`；第四片接入设备列表后扩到 239/0 并同步更新 CI expected。

### 第四片新增：设备页接入只读 `devices.list`（不改 Console/Node 治理）

- **Core 数据形状**：新增 `DashboardDevicesSnapshot`（`Status: Available | Unavailable | Error`）：
  - `Available` = `available=true`，`Devices` 为空也仍是可用空快照（真无设备）；
  - `Unavailable` = `available=false`（如 `unavailableReason=account_state_not_configured`），是正常结果，不是错误；
  - `Error` = `devices.list` 调用/协议失败，带 `ErrorCode/ErrorMessage`，**绝不伪装成空列表**。
- **Session**：`IDashboardNodeSession` / `DashboardSession` 新增 `ListDevicesAsync(ct)` → `NodeIpcClient.ListDevicesAsync()`（复用 Console.Node DTO，未改 Console.Node / runtime）。`DashboardSession` 构造可选 `accountStatePath`，仅把它原样追加为 Node 的 `--account-state <file>`；不读 `KITX_ACCOUNT_STATE`、不改变默认参数。
- **Controller/Refresh**：`DashboardStateSnapshot.Devices` 由 controller 的 `_devices` 提供；Connect、Refresh、Invoke 后的 overview 刷新都会调用 `ListDevicesAsync` 并在 generation + session 校验通过后写入。非 transport 的设备错误记为 `Devices.Error`（连接保持）；transport 失败仍走既有 `MarkSessionLostLocked` / Faulted 语义。断开、重连、掉线清空设备快照；旧 refresh 的迟到设备结果被 generation fence 丢弃；overview 刷新失败时旧设备快照保持不变（不会半覆盖）。generation / session / attempt / cancel / fault 语义未变。
- **ViewModel/UI**：设备页在原有 ready 身份细节卡下方新增“账户设备”卡（沿用 8px 卡片 / #3873D9 视觉语言）：
  - 行：`displayName`（空白时用 `nodeId` 兜底）、`nodeId`、`nameRevision` / `preferenceRevision` / `renameConflictCount`；`renameConflictCount > 0` 显示“改名冲突 N”徽标；`selfNodeId == device.nodeId` 的行显示“本机”徽标；
  - 摘要显示 `revision` / `source` / `scope (issuerId/accountId)` / `selfNodeId` 与已确认设备台数；支持按 displayName/nodeId 筛选（刷新后保留，直至清空）；
  - 四态：`available` 非空列表、`available=true + devices=[]` 的“已加载但为空”（不是错误）、`unavailable` 的“Account state 未配置（不是错误）”+ 配置方式（`kitx node --stdio --account-state <file>` / `kitx-node --stdio --account-state <file>`）、`Error` 的“读取设备列表失败：code: message”（非空列表，不代表无设备）；连接前/未读取有独立提示，不展示旧数据；
  - 设置页显示当前 `--account-state` 选择；在线发现、配对、改名、吊销、同步仍为 **COMING NEXT** 占位；不伪造在线状态，不显示未返回的端点。
- **CLI**：`KitX.Dashboard.App --account-state <file>` 是可选项（按当前 `--node` / `--dev-test-identity` 风格）；只透传给 Node，默认不传、不读环境变量、不自动扫描文件。`MainWindow` 用该值构造 `DashboardSession`。
- **测试**：Core.Tests 新增 2 场景（239 checks）：available 多设备 / 本机字段、empty、unavailable、error、transport 失败、overview 失败不改旧设备、旧 refresh fence、disconnect/fault 清空；Presentation.Tests 新增 3 场景（565 checks）：设备行/回退/本机徽标/筛选、四态文案、VM+controller 集成（含 toolbox 不回归）。Smoke 新增 `--devices-smoke`（30 checks）：真实 Node 默认 unavailable、合成 account state → available 三设备 → VM 本机徽标/回退/筛选、空 state → available empty。
- **仍未做（边界）**：在线 discovery、pairing、rename/revoke、sync、偏好编辑；Node 只读取启动时加载的 confirmed snapshot，运行期改文件不会自动 reload。Dashboard 没有设备操作按钮（只读清单）。

### 第五片新增：设备页接入只读 `discovery.list`，按 nodeId 与账户设备合并

- **Core 数据形状**：新增 `DashboardDiscoverySnapshot`（Status: Available | Unavailable | Error）：
  - `Available` = `available=true`；`Peers=[]` 仍是可用空发现表（已启用但尚未发现）；
  - `Unavailable` = `available=false`（正常 `unavailableReason=discovery_not_enabled`），不是错误，不阻塞 devices.list；
  - `Error` = `discovery.list` 调用/协议失败，带 `ErrorCode/ErrorMessage`，绝不伪装成空或未启用。
- **Session/Controller**：`IDashboardNodeSession` / `DashboardSession` 新增 `ListDiscoveryAsync(ct)` → `NodeIpcClient.ListDiscoveryAsync()`（复用 Console.Node DTO，未改 Console.Node/runtime）。Connect、Refresh、Invoke 后 overview 刷新都会读取；non-transport error → Discovery.Error，transport failure 仍 Faulted；generation/session fence、断开/重连/掉线清空、overview 失败不覆盖旧快照。devices 与 discovery 独立归一化、互不覆盖。
- **Session 构造**：新增可选 `DashboardDiscoveryOptions`（`--listen`、`--discover`、`--discover-bind`、`--discover-peer`（可重复）、`--discover-group`、`--discover-interval-ms`、`--discover-ttl-ms`、`--identity-file`、`--revocations-url`、`--revocations-token`、`--tls-ca`、`--tls-webpki-roots`），仅在显式给出时按 Node 现有 flag 拼为 `--stdio` 后的 argv；默认 null/false（不加任何 discovery flag，Node 行为不变）。
- **ViewModel/UI**：
  - 设备清单改为合并视图：account devices（devices.list）与 discovery peers 按 `nodeId` 精确合并，行不重复；account 行保留 displayName / 本机徽标 / nameRevision / preferenceRevision / renameConflictCount / 改名冲突；无 account 的 peer 以 nodeId 展示（非本机、非账户设备）；
  - peer 行显示 endpoints、trust（`discovered` → 「已发现（未验证）」，不写成已验证）、fresh、dialable、lastAnnouncedUnixMs（标注为最近发现 / 公告 sender 时间戳，非在线/已配对；不显示 lastSource / signature / certificate / 本地 bind）；`IsDialableCandidate = fresh && dialable`（stale + dialable=true 仍不是候选）；
  - 新增「在线发现（只读快照）」卡：Available 有 peer 时并入上方清单（不另列重复行）、Available 空显示「尚未发现」(available=true, peers=[])、Unavailable 显示「在线发现未启用（不是错误）」与 `--listen <addr> --discover` 配置提示、Error 显示读取失败；账户设备四态与空态保持；
  - 身份不一致（devices selfNodeId ≠ discovery selfNodeId）显示提示，本机徽标仍只来自 devices.list；筛选同时覆盖 displayName/nodeId/端点/trust 等合并文本；
  - Discovery Unavailable 不阻塞账户设备列表；旧 snapshot/未加载/断开有独立 hint，不展示旧数据。
- **CLI**：`KitX.Dashboard.App` 新增上述与 Node 同名的可选 flags，默认全部不传；`--discover` 缺 `--listen` 时在解析阶段按 Node 既有前置报错；`MainWindow` 把 `DashboardCli.BuildDiscoveryOptions()` 传给 `DashboardSession`。真实 LAN 身份仍按 Node 既有要求（`--identity-file` + `--revocations-url`，非 loopback 必须 identity）；Dashboard 不自动读取、不自动启用 discovery。
- **测试**：Core.Tests 新增 3 场景（第五片当时 292 checks；P2 hardening 后当前 28 场景 336 checks）；Presentation.Tests 新增 3 场景（当时 736 checks；当前 21 场景 768 checks）；新增 `--discovery-smoke`（当时 41 checks；P2 hardening 后当前 42 checks）：真实 Node 默认 `discovery_not_enabled` → 两个真实 `kitx-node` 经 DashboardSession 透传 `--listen 127.0.0.1:0 --discover --discover-bind/--discover-peer` 互相发现 → discovery.list available、trust discovered、fresh&&dialable、端点/sender 时间、ViewModel peer-only 行、Refresh 重读、disconnect 清空。
- **仍未做（边界）**：pairing / trust 升级（verified/shared 写入）/ revoke / rename / sync；Dashboard 不显示分享/连接按钮；无 Node 自动轮询（Refresh 获取新快照）；P2 hardening 仅用本地 500ms 轻量 UI timer 按快照 nowUnixMs + 本地经过时间降级有效 fresh（不做 RPC、不占 busy）。

### P2 hardening（第六步，2026-12-30）：Dashboard / Discovery 遗留事项收口

1. **fresh 不再永久为 true（本地经过时间降级，无 I/O UI tick）**
   - `DashboardViewModel` 构造可注入单调时钟（默认 `Environment.TickCount64`）；`Apply` 首次见到可用的 discovery snapshot 时记录本地锚点时刻；同一 snapshot 重放不重置锚点，refresh 得到新的 discovery snapshot 才开新窗口。
   - `DashboardPresentation.IsEffectivelyFresh(peer, discoveryNowUnixMs, elapsedMs)`：仅当 Node 读取时 `fresh=true` 且 `elapsedMs < peer.ExpiresAtUnixMs - snapshot.NowUnixMs` 才为有效 fresh（严格边界：到达 expiresAtUnixMs 即过期）。`BuildDevices(devices, discovery, elapsedMs)` 据此生成 `DeviceItem.IsEffectivelyFresh` 与 `IsDialableCandidate = effectiveFresh && peer.Dialable`。过期后 `DiscoveryFreshText` 显示「fresh=false · 快照后已过期（本地经过时间已超过 expiresAtUnixMs）」，候选为否，仍保留为 stale 线索行，不升级 trust。
   - `MainWindow` 打开窗口时启动 500ms `DispatcherTimer` 调用 `_viewModel.Tick()`，关闭时停止/退订；`Tick()` 纯本地、不调用 controller/不发 RPC、不改 busy/operationMessage，只在有效 fresh 发生变化时重建行并 `PropertyChanged`。ViewModel summary 改为「快照于 nowUnixMs …」，`DiscoveryNoteText` 明说 fresh 以快照 nowUnixMs 计 + 本地经过时间降级。
   - 测试：Presentation.Tests 新场景（fake monotonic clock）：5999ms 前仍候选且 Tick 不通知；6000ms 边界降级、通知 UI、非候选、文案/徽标；同 snapshot 重放不复位；新 refresh snapshot 重置窗口；helper 边界断言。Core/Node 未改。
2. **合并计数与排序**
   - `DevicesCountText` 不再把 discovery 原始 peers 数叫作「已发现对端」：可用 discovery 时显示「设备页 M 行（纯发现 P 行） · 账户已确认 A 台/账户未配置/… · discovery 表 N 条（原始条目，含已匹配/过期/阻止）」；M 为合并+去重后的真实行数，P 为未匹配账户的纯发现行数，N 只是原始表条目数。无 discovery 时的「共 N 台已确认设备」保持不变。
   - `BuildDevices` 先对 account devices 与 peers 按 nodeId 去重（first wins；空 nodeId 的 peer 跳过），再 account + peer-only 一起按 `nodeId` ordinal 全局排序，再依序分配行号 `01…`。`DeviceItem` 新增 `IsEffectivelyFresh`。
   - 测试：原合并/trust/device 行测试按新顺序改写并加全局排序、纯发现计数断言。
3. **CLI parser 自动化**
   - `DashboardCli`（含 `Parse`、`UsageText`、`BuildDiscoveryOptions`、`ResolveNodePath`）从 App 移到 BCL-only `KitX.Dashboard.Core`（namespace `KitX.Dashboard.Core`，App 仅 using 引用）；App 行为/参数拼写不变。
   - Core.Tests 新增：默认全关/空 options；`--discover` 缺 `--listen` 或空白 `--listen` 报错；interval/ttl 0/负/非数字/缺值报错；`--discover-peer` 缺值报错与可重复保序；显式 flags + BuildNodeArguments 完整 argv；`--discover` 与 `--listen` 顺序无关；缺值不吞后续 `--flag`；help 含 token argv 警告。
4. **Options / path 原值透传与空白校验**
   - `DashboardDiscoveryOptions.BuildNodeArguments` 对非空白值不再 `Trim()`，逐项原样作为 argv item；`IsEmpty`/`AddValue` 用 `IsNullOrWhiteSpace`/跳过空白（空白-only 字段算空）。`DashboardSession` 不再 Trim `NodePath` / `DevTestIdentity` / `AccountStatePath`；`ResolveNodePath`、`DashboardController.ConnectAsync`（只以 IsNullOrWhiteSpace 校验）、ViewModel `_accountStatePath` 同样仅验证空白并保留原值。
   - `DashboardSession` 新增 `internal NodeArguments` 测试钩子（实际传给 Node 的 argv 尾部，core tests friend）。
   - 测试：Core.Tests 扩展 DiscoveryOptionsAsync（raw 地址/token/路径保留首尾空白，空白-only 值视为空）；新场景验证 controller 传入原始 path/dev label、空白-only path 仍报原错误不创建 session；DashboardSession 原值属性/`NodeArguments` 序列/默认仍仅 `--stdio`/空白 label/account path 归一 null；Presentation.Tests 验证带空白 account-state 原样显示、空白-only 视为未指定。
5. **ReadDevices / ReadDiscovery 异常边界**
   - 两者 `internal static`（被 friend tests 直接断言）且分类明确：取消 token 的 `OperationCanceledException` 重抛；transport.* `NodeIpcException` 重抛（既有 Faulted 语义）；其他 `NodeIpcException` → 对应快照 Error(code, message)；任何其他意外 Exception → 对应快照 Error(`unexpected_error`, `Type: message`)，连接保持、同次 refresh 的另一个好快照照常发布。Core.Tests 新场景覆盖 devices/discovery 各自意外异常（含 status/OperationMessage/connection/错误字段/另一快照保持）与两读取的取消传播。
6. **--revocations-token argv 警示**
   - 不改 Node CLI 语义/flag。Dashboard `--help` 的 `--revocations-token` 条目下方加入多行 WARNING：token 会出现在本 Dashboard 进程与本机子 Node 进程命令行（同机进程查看器/崩溃转储可见），敏感环境不要用，优先不传（公开端点通常不需要）或在 Node 侧配置而非经由 Dashboard 透传；README flag 表同步警示。未新增 env/file token 通道（Node 暂无）。
7. **CI 覆盖与 smoke 端口竞态**
   - `.github/workflows/dashboard-windows.yml` 新增 `Dashboard Discovery Smoke — explicit --dev-test-identity dashboard-discovery` 步骤（日志 `26-discovery-smoke-dev-test.log`，硬断言 `[dashboard-discovery-smoke] PASS checks=42 failures=0 mode=dev-test`）；u-local 步骤仍硬断言 `checks=42 ... mode=u-local`（原 41→42：新增“两 Node 在有界重试内绑定新探测端口对”检查）。Core expected 336、Presentation expected 768 同步。
   - `KitX.Dashboard.Smoke --discovery-smoke`：FreshUdpPort 仍是 bind0→释放→Node 绑定探针；但双进程启动改为最多 6 次尝试、每次新端口对；某次 Node 未绑定/连接失败（exit70 等）则销毁两个候选 controller、等待 100ms、重试；成功才继续原 12s 互相发现轮询。不再依赖单一固定端口对。Tear-down 用 best-effort QuietDispose。
8. **验证（2026-12-30）**：见下方新验证记录；Core.Tests 336/0（28 场景）、Presentation.Tests 768/0、旧 smoke/controller/fault/cancel/devices 计数不变、discovery smoke u-local/dev-test 42/0、App Release/win-x64 AOT 0 warnings。

## 状态机/并发模型（可单测）

- `DashboardController.ConnectAsync` 创建新 generation / scope；此前 session 的
  CancellationTokenSource 被 cancel + dispose；旧 generation 的晚到结果全部 fenced；
  Connect 失败也会 dispose 自己的 scope（不遗留 CTS）。
- `RefreshAsync` / `InvokeAsync` 需要 idle；否则返回 false 并置 OperationMessage。
  Invocation 进入时保存 capability/major，生成 attempt 与 requestId；完成后（无论业务
  succeeded/failed）刷新 overview。gate / 未连接 / busy（非 invoke 在飞）拒绝先清空旧
  LastInvoke 等字段；busy 由另一个 invoke 造成时不清正在进行的 attempt；结果写入前再校验
  generation + session + attempt + requestId。
- `DisconnectAsync` / `DisposeAsync` 始终允许：++generation → cancel+dispose scope →
  （有 in-flight invoke 时）发协议 cancel → detach → dispose session。取消请求有独立
  750ms 超时且失败不影响后续 dispose；可取消 in-flight connect/refresh/invoke。
- `StateChanged(Faulted)`：只处理当前 session；连接中出错交给 ConnectAsync 收尾；空闲/操作中
  则 invalidate generation、cancel+dispose scope、清 busy、释放并立即 dispose 该 session、
  清旧 LastInvoke、ConnectionMessage 记录掉线、snapshot.State=Faulted；迟到结果不再发布。
- 所有 snapshot getter 使用同一 lock 读取 generation/session/status；State 由 controller 保存，
  Faulted session 释放后仍能显示“Node 已掉线”；Connect/Disconnect 重置状态。
  Changed 事件可能在 worker thread 发出，Avalonia 端用 Dispatcher.UIThread post 渲染；
  窗口 Closed 先 `_controller.Changed -= OnControllerChanged` 再 DisposeAsync。
- 测试见 `KitX.Dashboard.Core.Tests`：28 场景、336 checks（P2 hardening 后；含 CLI parser、原值透传与快照异常边界），覆盖 busy 单飞、prior-result→gate/
  busy 清理、busy 拒绝保留 in-flight attempt、断开/新 Connect 发送 cancel（先 cancel 后
  dispose；cancel 抛错不阻断）、断开取消、新连接 fence 旧 refresh/旧 connect、Faulted 释放
  session + 重连、approval/unavailable gate、invoke 真实记录与 overview refresh、connect
  failure 清理、CTS 创建/释放计数。

### 取消语义（P2 边界）

- `NodeIpcClient.CancelAsync(requestId)` 是 Console.Node 既有协议 `cancel` 调用；本片没有改
  Console/Node 生产 API，也没有伪造 in-flight cancel。每次被接受的 invoke 由 controller 分配
  `dashboard-invoke-<n>` 作为 requestId，传给 `NodeIpcClient.InvokeAsync`。
- 在 Disconnect / 新 Connect 抢占（旧 invoke 还在等结果）时，controller 在 dispose 旧 session
  之前用独立 750ms 超时调用 `IDashboardNodeSession.CancelInvokeAsync` →
  `NodeIpcClient.CancelAsync` 发协议 cancel；同时 cancel 本地 scope（Task.WaitAsync 立即
  取消等待）并 dispose 旧 session（关停旧 Node 进程）。
- 这是 cooperative、best-effort 的取消请求：Node 可能回答 `already_completed` 或 `not_found`
  （本片 `--cancel-smoke` 在真实 Node 上验证过），不会假装已取消成功；已开始或已完成的
  副作用不会回滚，旧结果也只会被 generation fence 丢弃而不会展示。若未来需要强副作用保证，
  仍需协议级幂等键/对账或可取消 Provider 支持。
- 现有 dashboard 可见能力都是毫秒级完成，无法稳定构造“在途 cancel 成功”的真实 e2e；
  controller 侧 cancel 的时机/顺序/失败容忍由 Core.Tests 的 Fake session 断言，
  `--cancel-smoke` 验证真实 Node 的 cancel 帧往返与诚实 reason。

## 构建 / 运行 / 测试

要求 .NET SDK 10、本机 kitx-node(.exe)（例如主仓库 target/debug/kitx-node.exe）。

```powershell
# 限流构建（实际验证值：0 warnings / 0 errors，全部 TreatWarningsAsErrors）
dotnet build clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -c Release -r win-x64 -m:4 -nodeReuse:false -p:TreatWarningsAsErrors=true
dotnet build clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj -c Release -m:4 -nodeReuse:false -p:TreatWarningsAsErrors=true
dotnet build clients/dashboard/KitX.Dashboard.Core.Tests/KitX.Dashboard.Core.Tests.csproj -c Release -m:4 -nodeReuse:false -p:TreatWarningsAsErrors=true

# 无头状态机测试（Fake session / TaskCompletionSource；不需要 Node）
dotnet run --project clients/dashboard/KitX.Dashboard.Core.Tests/KitX.Dashboard.Core.Tests.csproj --no-build -c Release

# 无头呈现层测试（ViewModel + 纯格式化 + controller 集成；不需要 Node / Avalonia 运行时）
dotnet run --project clients/dashboard/KitX.Dashboard.Presentation.Tests/KitX.Dashboard.Presentation.Tests.csproj --no-build -c Release

# 原有 Smoke（真实 Node；18/0 u-local，16/0 dev-test，CI 断言保持不变）
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --dev-test-identity dashboard-smoke

# 新增：DashboardController + 真实 Node 的通用 invoke/gate/refresh smoke（独立 mode）
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --controller-smoke
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --dev-test-identity dashboard-smoke --controller-smoke

# 新增：真实 Node 断线/重连 e2e（kill 自己启动的 kitx-node 子进程；32/0 u-local，32/0 dev-test）
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --fault-smoke
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --dev-test-identity dashboard-p2-fault --fault-smoke

# 新增：真实 Node cancel 帧往返（completed invoke 不会被报 cancelled；7/0 u-local，7/0 dev-test）
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --cancel-smoke
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --dev-test-identity dashboard-p2-cancel --cancel-smoke

# 新增：真实 Node + 合成 account state 的 devices.list 冒烟（30/0 u-local，30/0 dev-test）
# 合成 state 只写到 %TEMP% 并在结束时删除；不读用户文件/不写仓库
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --devices-smoke
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --dev-test-identity dashboard-devices --devices-smoke

# 新增：两个真实 kitx-node 进程 + loopback UDP 的 discovery.list 冒烟（42/0 u-local，42/0 dev-test；UDP 端口探针失败有界重试）
# 通过 DashboardSession 透传 --listen 127.0.0.1:0 --discover --discover-bind/--discover-peer；UDP 端口运行时选空闲端口
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --discovery-smoke
dotnet run --project clients/dashboard/KitX.Dashboard.Smoke/KitX.Dashboard.Smoke.csproj --no-build -- --node target/debug/kitx-node.exe --dev-test-identity dashboard-discovery --discovery-smoke

# 启动 Dashboard（--node 优先，其次 KITX_NODE_PATH，也可在设置页填）
# 可选 --account-state <file> 原样透传给 Node；不传时 Node 不加载 Account state（devices.list 返回 unavailable）
dotnet run --project clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -- --node target/debug/kitx-node.exe
dotnet run --project clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -- --node target/debug/kitx-node.exe --account-state <file>

# 可选 discovery：默认关闭；以下 flags 与 Node 同名并原样透传（真实 LAN 身份还需 --identity-file + --revocations-url）
dotnet run --project clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -- --node target/debug/kitx-node.exe --listen 127.0.0.1:0 --discover --discover-bind 127.0.0.1:0 --discover-peer 127.0.0.1:24041 --discover-interval-ms 500 --discover-ttl-ms 5000
```

### 命令行（App）

| 参数 | 说明 |
|---|---|
| --node <path> | Node 可执行路径；否则读 KITX_NODE_PATH；否则在设置页填 |
| --dev-test-identity <label> | **仅 DEV/TEST** 的显式 opt-in；默认不传 → u-local（顶部 DEV/TEST 警示） |
| --account-state <file> | 可选：作为 `--account-state <file>` 原样透传给 Node，使 `devices.list` 读取已确认的 AccountReplica 快照；默认不传、不读 `KITX_ACCOUNT_STATE`、不自动扫描文件。Node 在 `--account-state` 不可读/JSON 非法时启动前 `invalid_argument` 退出 |
| --listen <addr> | 可选：原样透传 Node `--listen <addr>`（discovery 的前置；不传则完全不启动 listener） |
| --discover | 可选：原样透传 Node `--discover`；缺 `--listen` 时 Dashboard 解析阶段报错（同 Node 既有前置）；默认关闭 |
| --discover-bind <addr> / --discover-peer <addr>（可重复）/ --discover-group <ip:port> / --discover-interval-ms <ms> / --discover-ttl-ms <ms> | 可选：原样透传 Node 既有 discovery flags；不传则由 Node 使用自身默认（interval 1000、ttl 7000 等） |
| --identity-file <file> / --revocations-url <url> / --revocations-token <token> / --tls-ca <pem> / --tls-webpki-roots | 可选：原样透传 Node 既有 listener/身份 flags；Node 要求 `--identity-file` 与 `--revocations-url` 同用，非 loopback `--listen` 必须有 `--identity-file`。**安全警示：`--revocations-token` 会出现在 Dashboard 父进程与子 Node 进程的命令行中（同机进程查看器/诊断/崩溃转储可见）；敏感环境勿用，优先不传该参数（公开 revocations 端点通常不需 token）或直接在 Node 侧配置，不要经 Dashboard 命令行传递。** |
| --auto-close-ms <ms> | 仅本地 UI 验证：N ms 后关闭窗口（1..600000） |
| --auto-invoke-info | 仅本地 UI 验证：自动连接后走 home 的“查看本机信息”路径 invoke system.info 一次 |
| --auto-toolbox-info | 仅本地 UI 验证：在真实 Toolbox 列表选中 system.info → 预填 JSON → 走通用 Invoke handler |
| --version / --help | 版本 / 用法 |

## NativeAOT（Avalonia 12.2.2 / .NET 10）

App csproj：PublishAot=true、IsAotCompatible=true、AvaloniaUseCompiledBindingsByDefault=true；
MainWindow x:CompileBindings=True，所有 DataTemplate 有 x:DataType；资源 AvaloniaResource 打包。
共享 Console.Node 的 JSON 已 source-generated（NodeIpcJsonContext + 20 wire types，19 个调用点
均 JsonTypeInfo）；App 无 JsonSerializerIsReflectionEnabledByDefault / 无 NoWarn IL2026;IL3050。

```powershell
dotnet restore clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -r win-x64 --source https://api.nuget.org/v3/index.json -m:4 -nodeReuse:false
dotnet publish clients/dashboard/KitX.Dashboard.App/KitX.Dashboard.App.csproj -c Release -r win-x64 --no-restore -m:4 -nodeReuse:false -p:TreatWarningsAsErrors=true
# exit 0；warning lines = 0
```

**实际验证（2026-12-28，win-x64，BelowNormal；P2 收尾后重新 publish）**

- 发布路径：clients/dashboard/KitX.Dashboard.App/bin/Release/net10.0/win-x64/publish/。
 - **KitX.Dashboard.App.exe：21,783,552 bytes**。
 - 非 PDB 运行时文件：**40,622,632 bytes**；publish 目录：**221,589,792 bytes**
   （5 个 .pdb 共 180,967,160 bytes）。
 - native exe --version → exit 0（KitX Dashboard 0.1.0-preview (Avalonia 12.2.2, net10.0)）。
- native exe --node <kitx-node> --auto-toolbox-info --auto-close-ms 12000 → exit 0，12.7s：
  selected=kitx.system.info@1，prefill example，invoke status=failed error=permission.denied（u-local）。
- native exe --dev-test-identity dashboard-aot --auto-toolbox-info → exit 0，12.9s：
  isolated=true grants=1，invoke succeeded。
- Debug 构建的真实窗口路径（auto-invoke-info u-local 13.1s；auto-toolbox-info u-local 13.3s；
  dev-test toolbox 13.1s）均 exit 0。

**AOT / JSON 状态**：Console.Node source-gen 已完成并清零原 14 条 IL2026/IL3050；最终
NativeAOT publish（含 TreatWarningsAsErrors）0 warnings / 0 errors；
无反射 fallback。SerializationSmoke exact-shape 53 checks PASS。

## 无头 Smoke / 测试

- 原有 Smoke（不变）：u-local **PASS checks=18 failures=0**；dev-test **PASS checks=16 failures=0**。
- 新 --controller-smoke（真实 Node + DashboardController）：
  u-local **PASS checks=17 failures=0**；dev-test **PASS checks=16 failures=0**。
  覆盖 controller connect、catalogue、unavailable gate（不触达 Node）、通用 invoke、
  LastInvoke、invocations/audit 刷新、单人 refresh、disconnect。
- 新 --fault-smoke（真实 Node 进程 kill → Faulted → 重连）：
  u-local **PASS checks=32 failures=0**；dev-test **PASS checks=32 failures=0**。
  覆盖 child 进程定位/路径/启动时间核验、kill 后 StateChanged(Faulted) → 断开快照 +
  ConnectionMessage、旧 LastInvoke/能力快照清除、faulted session 立即释放、late invoke 被拒、
  新 generation 重连并 spawn 新 child、重连后 invoke（u-local denied / dev-test succeeded）、
  disconnect 收尾。
- 新 --cancel-smoke（真实 Node）：u-local **PASS checks=7 failures=0**；dev-test **PASS checks=7 failures=0**。
  验证 completed invoke 的 cancel 回答 `cancelled=false reason=already_completed`，
  unknown requestId 回答 `not_found`（不伪造 in-flight cancel 成功）。
- 新 --devices-smoke（真实 Node + 合成 AccountReplica JSON，写到 %TEMP% 后删除）：
  u-local **PASS checks=30 failures=0**；dev-test **PASS checks=30 failures=0**。
  验证默认启动（无 --account-state）→ available=false / account_state_not_configured（正常结果，不是错误）；
  显式 account-state → available=true、3 台设备、scope/selfNodeId/revision/nameRevision/preferenceRevision/renameConflictCount
  与 ViewModel 的“本机”徽标、displayName→nodeId 兜底、筛选；空 state → available=true + devices=[] 的 empty 状态。
- Core.Tests：**PASS checks=239 failures=0**（22 场景，见上）。
- 窗口自动验证（--auto-*）不使用键鼠模拟；--auto-toolbox-info 走与按钮相同的
  SelectedItem/TextChanged/TryParse JSON/InvokeSelectedToolboxAsync 代码路径。

## 验证记录（2026-12-28）

- P2 收尾（dashboard-p2 worktree，base afa08fe0）：build App Release win-x64 / Smoke（Release）/
  Core.Tests（Release）exit 0，**0 warnings / 0 errors**（-p:TreatWarningsAsErrors=true）。
- Core.Tests：197/0（20 场景）；原 Smoke：u-local 18/0、dev-test 16/0；controller smoke：
  u-local 17/0、dev-test 16/0（计数与第二片一致）；fault-smoke 32/0（两种身份）；
  cancel-smoke 7/0（两种身份）。
- NativeAOT publish：exit 0，0 warnings / 0 errors；native exe --version exit 0。
- 之前第二片的真实 Debug 窗口 auto 路径记录：exit 0；u-local permission.denied；
  dev-test succeeded（P2 未改该路径）。
- P2 未改 Console/Node 生产 API、.github/workflows、.cheese；主 worktree 未动。
- 日志：records/m0-desktop-dashboard-p2-*.log。
## 验证记录（2026-12-29 · 第三片）

- App Release win-x64 build：exit 0，**0 warnings / 0 errors**（`-p:TreatWarningsAsErrors=true`）。
- Presentation.Tests：**PASS checks=451 failures=0**（无头；含 view model + controller + fake session 集成）。
- Core.Tests：**PASS checks=197 failures=0**（未改）；原 Smoke：u-local **18/0**、dev-test **16/0**；controller-smoke：u-local **17/0**、dev-test **16/0**；fault-smoke：**32/32**（两种身份）；cancel-smoke：**7/7**（两种身份）。
- NativeAOT publish：exit 0，**0 warnings / 0 errors**；native exe `--version` exit 0。
- Native 自动窗口路径（无键鼠模拟）：`--auto-invoke-info` u-local exit 0（permission.denied）；`--auto-toolbox-info` dev-test exit 0（succeeded）；`--auto-toolbox-info` u-local exit 0（permission.denied）；三者日志均确认 selected=kitx.system.info@1 与 JSON prefill。
- 未改 DashboardController 语义、`.github/workflows`、Console/Node 生产 API、`.cheese`；主 worktree 未动；验证日志仅保存在 `.meta` 私有目录（未入库）。

## 验证记录（2026-12-29 · 第四片：设备页 devices.list）

- worktree `dashboard-devices-ui`（base `dev=main` `2cecd703`，branch `feat/dashboard-devices-list-ui`），未动主 worktree。
- App Release win-x64 build：exit 0，**0 warnings / 0 errors**；Smoke / Core.Tests / Presentation.Tests Release build 均 exit 0（`-p:TreatWarningsAsErrors=true`）。
- Core.Tests：**PASS checks=239 failures=0**（22 场景）；Presentation.Tests：**PASS checks=565 failures=0**。
- 原 Smoke：u-local **18/0**、dev-test **16/0**；controller-smoke：u-local **17/0**、dev-test **16/0**；fault-smoke：**32/32**（两种身份）；cancel-smoke：**7/7**（两种身份）——计数未变。
- 新 `--devices-smoke`（真实 kitx-node + `%TEMP%` 合成 account state）：u-local **PASS checks=30 failures=0**；dev-test **PASS checks=30 failures=0**。默认无 `--account-state` → `available:false / account_state_not_configured`（不是错误）；显式透传合成 state → `available:true`（revision 12、selfNodeId `node-dashboard-self`、3 台设备、nameRevision/preferenceRevision/renameConflictCount），ViewModel 本机徽标 / displayName→nodeId 兜底 / 筛选；空 state → `available:true, devices=[]`。
- NativeAOT publish：exit 0，**0 warnings / 0 errors**；`publish/KitX.Dashboard.App.exe --version` exit 0；`--help` 含 `--account-state`。
- Native 自动关闭窗口路径（`--auto-close-ms 6000`，无键鼠模拟）：`--account-state <合成 state>` → exit 0，日志 `devices=3`；不传 `--account-state` → exit 0，日志 `devices=unavailable(account_state_not_configured)`。这验证了 CLI → MainWindow → DashboardSession → Node → 快照 的真实透传。
- 未对真实桌面窗口做人工视觉走查（不截图/不模拟键鼠）；AXAML compiled bindings 在 App 构建中通过；设备页文案/行/四态由无头测试 + 真实 Node 冒烟覆盖。
- 未改 Console.Node/runtime、`.cheese`、Console.App；未动主 worktree。日志仅保存在 `.meta/crequency/kitx/records/dashboard-devices/`（私有，不入库）。

## 验证记录（2026-12-29 · 第五片：设备页 discovery.list）

- worktree `dashboard-discovery-ui`（base `dev=main` `1772b1ca`，branch `feat/dashboard-discovery-ui`），未动主 worktree。
- App Release win-x64 build：exit 0，**0 warnings / 0 errors**；Smoke / Core.Tests / Presentation.Tests Release build 均 exit 0（`-p:TreatWarningsAsErrors=true`）。
- Core.Tests：**PASS checks=292 failures=0**（25 场景）；Presentation.Tests：**PASS checks=736 failures=0**。
- 原 Smoke 全部计数不变：u-local 18/0、dev-test 16/0；controller 17/0 与 16/0；fault 32/32；cancel 7/7；devices 30/30（u-local 与 dev-test）。
- 新 `--discovery-smoke`（两个真实 `kitx-node` + loopback UDP，DashboardSession 显式透传 `--listen 127.0.0.1:0 --discover --discover-bind/--discover-peer`）：u-local **PASS checks=41 failures=0**；dev-test **PASS checks=41 failures=0**。覆盖默认 `discovery_not_enabled`（非错误）→ 两进程互相发现（trust discovered、fresh&&dialable、endpoint=127.0.0.1 listener、account/certificate null、lastAnnounced sender 时间）→ ViewModel peer-only 合并行、非本机、dialable 候选、trust 文案 → RefreshAsync 重读 → disconnect 清空。
- NativeAOT publish：exit 0，**0 warnings / 0 errors**；`publish/KitX.Dashboard.App.exe --version` exit 0，`--help` 含 `--listen` / `--discover` / `--identity-file` / `--revocations-url`；`--discover` 缺 `--listen` 时输出解析错误。
- Native 自动关闭窗口路径（`--auto-close-ms 5000`，无键鼠模拟）：默认 → exit 0，日志 `discovery=unavailable(discovery_not_enabled)`；`--listen 127.0.0.1:0 --discover --discover-interval-ms 200` → exit 0，日志 `discovery=peers=0`（CLI → MainWindow → DashboardSession → Node → discovery.list 真实透传）。
- 未改 Node/CLI 生产语义（`runtime/**` / `clients/cli/**` 0 diff）、Console.App、`.cheese`；未动主 worktree 源码（git status clean）。日志/记录仅在 `.meta`（私有，不入库）。

## 验证记录（2026-12-30 · P2 hardening：Discovery / Dashboard 遗留收口）

- worktree `D:\Projects\.meta\crequency\kitx\worktrees\pre-vfs-hardening`（branch `fix/dashboard-discovery-hardening`，base `dev=main` `17e352fd`）；未改主 worktree 跟踪文件（主 worktree git status 保持 clean）。
- 本地工具链说明：本机无 CI `engineering/ci/m1-dotnet/global.json` 指定的 10.0.100 final SDK（只有 10.0.100-rc.1 与 11.0.101），故本地以 `11.0.101` 在 worktree 根构建；CI 仍用 10.0.x。
- 本地真实 Node：base 上既有 `target/debug/kitx-node.exe`（06:07）不含 `discovery.list`，已在 base 的主 target 缓存上增量 `cargo build -p kitx-cli --bin kitx-node --locked -j 4`（8.14s，exit 0）生成支持 `discovery.list` 的二进制用于 smoke；仅更新 ignored build artifact，未改源码。
- App Release win-x64 build exit 0：**0 warnings / 0 errors**（`-p:TreatWarningsAsErrors=true`）；NativeAOT publish exit 0（0 warnings / 0 errors）；Smoke / Core.Tests / Presentation.Tests Release build exit 0、0 warnings。
- Core.Tests：**PASS checks=336 failures=0**（28 场景；新增快照异常边界/取消传播、CLI parser、原值透传 3 场景，原 discovery options 扩展）。
- Presentation.Tests：**PASS checks=768 failures=0**（21 场景；新增 elapsed fresh 降级场景，原合并/排序/计数/文案按新语义改写）。
- 旧 smoke 计数不变：u-local **18/0**、dev-test **16/0**；controller **17/0** 与 **16/0**；fault **32/32**；cancel **7/7**；devices **30/30**（u-local 与 dev-test 全部 exit 0）。
- `--discovery-smoke`（真实双 Node loopback UDP，最多 6 次新端口对重试；本次首轮即成功）：u-local **PASS checks=42 failures=0 mode=u-local**；dev-test **PASS checks=42 failures=0 mode=dev-test**（新增 1 check 为“两 Node 在有界重试内绑定新探测端口对”，其余 41 项语义不变）。
- Native AOT exe：`--version` exit 0 精确输出 `KitX Dashboard 0.1.0-preview (Avalonia 12.2.2, net10.0)`；`--help` exit 0 且包含 `--revocations-token` 进程命令行 WARNING；`--discover` 缺 `--listen` exit 2 且 stderr 为既有 `--discover requires --listen <addr>`。
- 未做真实桌面窗口视觉/键鼠走查（不截图、不模拟键鼠）；AXAML compiled bindings、500ms `DispatcherTimer` tick 路径经 App Release win-x64 build + NativeAOT publish 编译通过，fresh 降级逻辑经无头 fake clock 测试验证。
- 日志证据：`.meta\crequency\kitx\records\dashboard-hardening\`（`00-restore-app.log`、`01-build-app.log`、`02-publish-aot.log`、`04-core-tests.log`、`05-presentation-tests.log`、`06..15-*-smoke*.log`、`16/17-discovery-*.log`、`20-22-native-*` 等；私有，不入库）。
