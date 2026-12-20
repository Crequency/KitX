# KitX Console（新桌面 Console，启动阶段）

> 2026-12-21 · 基于 relaunch 后 Node 地基的桌面 Console 起步。
> 旧 Dashboard 仍在 `clients/desktop/` 原样保留；新代码不再引用它的 Core/Workflow/Standard 旧工程。

## 当前内容（启动 slice + Console 本地 API 页面）

| 目录 | 作用 |
|---|---|
| `KitX.Console.Node/` | 纯 BCL（net10.0）的本地 Node IPC 适配层：`NodeIpcClient`、协议 1 DTO、`NodeIpcOptions`、`NodeIpcException` |
| `KitX.Console.Smoke/` | 无头（headless）vertical slice：连接 Node → ready/ping → capabilities → invoke `kitx.system.info@1` → 错误 / permission 拒绝 |
| `KitX.Console.App/` | Avalonia 应用（11.3.22）：启动页（连接/ready/capabilities/invoke）+ 授权·审批（grants + 撤销二次确认）/ 运行历史（invocations）/ 审计（audit）页面。`--probe` 为同一会话逻辑的无头模式 |

Avalonia 应用工程（`KitX.Console.App`）已建立为最小启动页（见下）；设计评估与后续页面依赖见
`.meta/crequency/kitx/relaunch/records/2026-12-21-console-startup-design.md`。

## 本地 IPC：协议 1（stdio NDJSON）

权威定义：`runtime/node/PROTOCOL.md`、`standard/spec/06-invocation.md`、`standard/spec/07-error-model.md`。

- 启动：`kitx-node --stdio ...`（或 `kitx node --stdio ...`）作为 Console 的子进程；stdout 只放协议帧，stderr 日志 / `[kitx-record]`；UTF-8 无 BOM；帧上限 4 MiB。
- 每个请求都必须带 `"protocol":1`：`{"protocol":1,"id":"console-1","method":"invoke","params":{...}}`。
- ready 第一帧：`{"protocol":1,"event":"ready","standardVersion":"...","nodeVersion":"...","instanceId":"node-...","capabilities":6,"principal":{...},"grants":1,"isolatedTestIdentity":true}`。
- `invoke` 成功/失败都是**扁平**结果信封：`{protocol,id,invocationId,status:"succeeded"|"failed"|"cancelled"|"timed_out"|"unknown",output?,error?,binding,traceId,replayed,timing?}`；
  `capabilities` / `ping` / `status` 用 `{protocol,id,result}` 控制回包；`cancel` 是扁平 `{protocol,id,invocationId?,cancelled,reason}`。
- 错误对象：`{code,layer,retryable,message,details?}`（`invalid_argument`、`permission.denied`、`capability_unavailable`…）。

## 身份 / Grant（M2 现状，重要）

- 不带 `--identity`：默认主体 `local_user u-local`，`grants:0` → 任何调用都被 `permission.denied` 拒绝（即使契约 `permissions: []`，因为授权器默认拒绝一切）。
- `--identity console-ui`（仅 dev/test）：隔离测试身份 `u-kitx-test-console-ui` + 1 个 wildcard 测试 Grant，`isolatedTestIdentity:true`；**不是生产身份**。
- `grants.list` / `grants.revoke` / `audit.list` / `invocations.list` 自 HEAD 1ddd3a1a 起可用（protocol 1 additive，见下）。**没有 grants.create / 签发接口**，也没有审批 resolve 的实现；生产身份/Grant 配置路径仍未解决。

## Console 本地 API：grants / audit / invocations（protocol 1 additive）

权威：`runtime/node/PROTOCOL.md` §3.6、`runtime/node/src/console_api.rs`。均为 **ControlResult**（`{protocol,id,result}`）+ ErrorFrame；不是能力调用，不产生 invocationId。

| NodeIpcClient 方法 | Result / 备注 |
|---|---|
| `GetGrantsAsync(ct)` | `NodeGrantsResult`：`grants[]`（grantId, issuer, subject, capabilities, resources[{kind,pattern,spec}], constraints{expiresAt,maxCalls,maxConcurrency,maxBytes,costUnits,requireApproval,timeWindow}, delegable, delegationChain, revokedAt, usage{callsUsed,bytesUsed,costUnitsUsed,activeCalls}, remaining{calls,bytes,concurrency,costUnits}）, total, nowUnixMs。无分页。 |
| `RevokeGrantAsync(grantId, ct)` | `NodeGrantRevokeResult(grantId, revoked, alreadyRevoked, revokedAt)`。唯一 mutating 方法；未知 grant → `invalid_argument` + `details.reason=grant_not_found`；重复撤销幂等（alreadyRevoked=true，revokedAt 保持首次）。 |
| `GetAuditAsync(limit=50, offset=0, ct)` | `NodeAuditListResult`：records[]（atMs, principal{kind,id,onBehalfOf[]}, capability, major, grantId, capabilityPattern, matchedResources, requestedResources, decision, errorCode, reason, missing, approvalId, inputDigest, binding, traceId, runId, nodeId）, total, limit, offset, hasMore, newestFirst。 |
| `GetInvocationsAsync(query, ct)` | `NodeInvocationListQuery(Limit=50, Offset=0, Status?, Capability?, Major?, TraceId?)`；`NodeInvocationsListResult`（available, source, retention, maxRetained, invocations[], total, limit, offset, hasMore）。摘要字段：invocationId, requestId, capability, major, status, traceId, principal(JsonElement), startedAtUnixMs, timing(JsonElement?), replayed, parentInvocationId?, errorCode?。 |

- Node 侧限制：limit 1..=200、offset >= 0；status/capability/traceId 需非空字符串；非法参数/越界由 Node 回 `protocol.error`（客户端抛 `NodeIpcException`）。
- 语义 / 边界：grants 与 audit 来自 governance Authorizer；未注入 governance 时 Node 回 `lifecycle.unsupported_operation`（**不伪造空列表**）。audit 是摘要，不含 input/output 原文（inputDigest 仅摘要）。invocations 是 Node **内存**最近 200 条、新→旧、重启清空，不持久化。stdio 控制面没有调用方认证（同用户本机可信边界）。**grants.revoke 会写审计**：da8de74a 起，首次成功（NewlyRevoked）写一条 operator audit —— decision=revoked、capability=grants.revoke（major=0）、grantId=被撤销 Grant、reason=operator_revoked、actor=local_user/local-stdio（仅标签，不是强认证）；这是审计事件、不是 authorize 判定；重复撤销（alreadyRevoked=true）不再写，audit.list 里 revoked 仍只有一条。invocations.principal 取自 invoke.principal，仅显示用、不是独立强认证。**UI 不能签发 Grant。**

## Avalonia 启动页：KitX.Console.App

最小可运行 Avalonia 应用：启动页 + 授权·审批 / 运行历史 / 审计三页（设备仍在侧栏标「待 Node API」，只占位）。

- 绑定现有 `KitX.Console.Node` 的 `NodeIpcClient`（protocol 1 stdio）；没有引用旧 Dashboard 工程，也没有 ReactiveUI/FluentAvalonia 依赖（用 Avalonia 自带 FluentTheme + code-behind，参考旧 Dashboard 的配色/圆角/侧栏心智：启动、设备、授权/审批、运行历史）。
- 界面：Node 路径输入框 + 连接/断开/刷新；顶部与状态卡显示连接状态（未连接/连接中/已连接·ready/连接失败）、ready 字段（nodeVersion、standardVersion、instanceId、principal、grants、isolatedTestIdentity）与 ping 结果；右侧 capabilities 列表（id/summary/effects/approval/permissions/可用徽标/unavailableReason）；左侧「查看本机信息」按钮调用 `kitx.system.info@1`（includeProcess=true），成功显示 output JSON + invocationId/traceId/binding，失败显示 error.code/layer/message/details。
- **新页面**（侧栏按钮切换；未连接时显示「尚未连接 Node」）：
  - **授权 · 审批**：`grants.list` 列表（grantId + 生效中/已撤销徽标 + subject/issuer/capabilities/resources/constraints/usage/remaining/delegable/revokedAt）。选中一条生效中的 Grant → 点「撤销所选的 Grant…」→ 展开橙色二次确认面板 → **只有再点「确认撤销（不可恢复）」才调用 `grants.revoke`**（取消/改选会清掉 pending）；成功后刷新列表并显示 revokedAt/alreadyRevoked，失败显示 error code/message/details。不能签发 Grant。
  - **运行历史**：`invocations.list` 列表：status 徽标 + capability@major + principal + startedAt + traceId + invocationId + requestId + duration + replayed + errorCode；有 status / capability / traceId 三个可选过滤框与「应用筛选 / 清空筛选」；上一页/下一页（limit 50 / offset）；显示 total、hasMore、source、retention、maxRetained。
  - **审计**：`audit.list`（limit 200, offset 0, newestFirst）列表：decision 徽标（**allow 绿 / deny 红 / revoked 紫 + 「Grant 已撤销 · revoked」**，revoked 不与 allow 混淆）+ at + principal/onBehalfOf + capability@major + grantId + capabilityPattern + errorCode/reason + matched/requested resources + missing + approvalId + inputDigest + binding + traceId/runId/nodeId；明确标注「只有摘要，无 input/output 原文」。
  - 默认 u-local 无 grant 时：grants 列表正常显示 total=0 的空列表；若已触发过一次被拒绝的 invoke，audit/invocations 各自出现 deny / failed(permission.denied) 的记录——不需要 dev-test 身份。
- **默认身份**：子进程用 `NodeIpcOptions.ForKitxNode`（无 `--identity`）→ `local_user/u-local`、grants=0；invoke 会得到 `permission.denied`，页面以中文说明这是 Node 的安全默认，不当作 UI 崩溃。**只有显式 `--dev-test-identity <label>` 才会给子进程加 `--identity <label>`**（隔离测试身份 + wildcard 测试 Grant，isolatedTestIdentity=true），此时页面顶部有常驻橙色的 **DEV/TEST** 横幅，明确「仅用于开发验证，不是生产身份」。若 ready.isolatedTestIdentity=true 也会显示横幅。
- **Node 路径**：`--node <path>`（相对路径按当前目录解析）优先；否则读 `KITX_NODE_PATH`；都没有时启动后状态「未连接」，可在输入框填路径再点连接。没有硬编码机器绝对路径。
- 包版本：`Avalonia` / `Avalonia.Desktop` / `Avalonia.Themes.Fluent` / `Avalonia.Fonts.Inter` 都是 **11.3.22**，取自本机 global NuGet cache（旧 Dashboard 的 11.3.13 / FluentAvalonia 2.5.1 / ReactiveUI.Avalonia 11.3.8 **不在**缓存里）。没有改 `nuget.config`，没有加新 source；restore 后没有新包目录写入（未新增缓存包）。
- 命令行（全部在 `AppCli`）：

  | 参数 | 作用 |
  |---|---|
  | `--node <path>` | 指定 kitx-node(.exe) 路径（相对当前目录） |
  | `--dev-test-identity <label>` | **仅 dev/test**：给子进程加 `--identity <label>`；UI 显示 DEV/TEST 横幅 |
  | `--probe` | 不弹窗；用同一个 `ConsoleStartupSession` 连接 → ping/capabilities → invoke system.info，并验证 grants.list/audit.list/invocations.list；带 `--dev-test-identity` 时还会撤销该临时 Node 的隔离 test grant（其内存态随进程丢弃）并验证/断言 permission.revoked；probe 同时真正断言 revoke 返回值（首次 revoked=true/alreadyRevoked=false、重复 alreadyRevoked=true）、AuditRow.DecisionText 含「Grant 已撤销」+ revoked、重复 revoke 后 revoked 审计仍只有 1 条；任何断言失败 exit 1 |
  | `--auto-close-ms <ms>` | 短 UI smoke：窗口到点自动关闭（会走 session Dispose / graceful shutdown） |
  | `--auto-invoke` | 短 UI smoke：连接成功后自动调用一次 `kitx.system.info@1` |
| `--auto-pages` | 短 UI smoke：连接后按导航 handler 依次打开 grants → audit → invocations → 返回启动页并打印各列表 total |
  | `--help` | 用法 |

  注：`--probe`、`--auto-close-ms`、`--auto-invoke`、`--auto-pages` 是 **测试 / 冒烟用 flags**（仅自动化或开发验证；保留可用、未加 gate）。

  示例（仓库根；先构建）：

  ```powershell
  $app = 'clients/console/KitX.Console.App/bin/Debug/net10.0/KitX.Console.App.exe'
  # 默认身份（无 --identity）：grant0 → invoke 会显示 permission.denied
  & $app --node 'target/debug/kitx-node.exe'
  # 仅 dev/test：显式测试身份（UI 有 DEV/TEST 横幅）
  & $app --node 'target/debug/kitx-node.exe' --dev-test-identity console-ui
  # 无头流程（同一套 ConsoleStartupSession）
  & $app --probe --node 'target/debug/kitx-node.exe'
  # 短 UI smoke：自动 invoke，3.5s 自动关闭
  & $app --node 'target/debug/kitx-node.exe' --dev-test-identity console-ui --auto-invoke --auto-close-ms 3500
  ```

  源码：`KitX.Console.App/` = csproj、Program.cs、App.axaml(.cs)、MainWindow.axaml(.cs)、ConsoleStartupSession.cs、AppCli.cs、CapabilityRow.cs、ConsoleRows.cs（GrantRow/InvocationRow/AuditRow）、ProbeRunner.cs。

## 构建与运行（轻量；由 Lead 调度）

```powershell
# 从仓库根执行；只需 .NET SDK（net10.0），无 NuGet 包引用。
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
dotnet build 'clients/console/KitX.Console.Smoke/KitX.Console.Smoke.csproj' -m:4 -nodeReuse:false
dotnet build 'clients/console/KitX.Console.App/KitX.Console.App.csproj' -m:4 -nodeReuse:false

# 需要先有 target/debug/kitx-node.exe（Rust workspace 已构建）
dotnet run --project 'clients/console/KitX.Console.Smoke/KitX.Console.Smoke.csproj' --no-build -- --node 'target/debug/kitx-node.exe'
```

冒烟会跑四段（当前 21 例全过，退出码 0）：

1. 带 `--identity console-ui` 的成功链路（ready/ping/capabilities/system.info/status/invalid_argument/unknown capability/cancel-unknown）；
2. 默认无 Grant 的 `permission.denied` 拒绝链路（并验证 grants.list 返回空列表、invocations/audit 记录 failed/deny）；
3. Console 本地 API（dev-test 隔离身份的一次性 Node）：grants.list 看到 grant-test-console-ui；audit/invocations 初始为空；invoke 后 invocations 摘要/filters/offset 分页 + audit 的 allow 记录；grants.revoke → revokedAt → 幂等重复 → 后续 invoke 得 permission.revoked；未知 grant → invalid_argument/grant_not_found。
4. 脚本化 fake-node 的 pending 回归：重复 in-flight id 被拒且完成后同名 RequestId 可复用、响应乱序仍按 id 关联、shutdown ack 先于在途结果仍能交付、入站 >4 MiB 帧被拒（`KitX.Console.Smoke --fake-node duplicate|out-of-order|shutdown-race|oversized`，只用于测试，不是 Node 实现）。

pending 表在收到响应帧（DispatchLine）时立即移除；SendRequestAsync 的 finally 再做一次按引用比对的移除，成功/失败/取消都不会留下条目。
入站 stdout 由适配器按字节读行并限制 4 MiB（不含换行；CRLF 容忍）：超限记 `protocol.frame_too_large`、中止连接并 Fail pending，永不无界缓存。

## 不在本轮范围

- 不修改旧 `clients/desktop/` 工程与旧引用；旧 M0 的 `KitX.Dashboard.Node` / `KitX.Dashboard.Node.Smoke` 面向 M0 协议，已被本目录的 protocol 1 适配层取代（保留历史，不删除）。
- 不碰 M3 核心代码。