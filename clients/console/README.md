# KitX Console（新桌面 Console，启动阶段）

> 2026-12-21 · 基于 relaunch 后 Node 地基的桌面 Console 起步。
> 旧 Dashboard 仍在 `clients/desktop/` 原样保留；新代码不再引用它的 Core/Workflow/Standard 旧工程。

## 当前内容（启动 slice + Console 本地 API 页面）

| 目录 | 作用 |
|---|---|
| `KitX.Console.Node/` | 纯 BCL（net10.0）的本地 Node IPC 适配层：`NodeIpcClient`、协议 1 DTO、`NodeIpcOptions`、`NodeIpcException` |
| `KitX.Console.Smoke/` | 无头（headless）vertical slice：连接 Node → ready/ping → capabilities → invoke `kitx.system.info@1` → 错误 / permission 拒绝 |
| `KitX.Console.App/` | Avalonia 应用（11.3.22）：启动页（连接/ready/capabilities/invoke）+ 授权（grants）/ 审批（approvals）/ Agent 运行（run.*）/ 运行历史（invocations）/ 审计（audit）页面。`--probe` 为同一会话逻辑的无头模式 |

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
- `grants.list` / `grants.revoke` / `audit.list` / `invocations.list` 自 HEAD 1ddd3a1a 起可用；`approvals.list` / `approvals.resolve` / `run.start` / `run.status` / `run.cancel` 自 HEAD 30ff19a3 起可用（protocol 1 additive，见下与 §3.7）。**没有 grants.create / 签发接口**；生产身份/Grant 配置路径仍未解决。

## Console 本地 API：grants / audit / invocations / approvals / run（protocol 1 additive）

权威：`runtime/node/PROTOCOL.md` §3.6–§3.7（§3.7 为 approvals / Agent run）。均为 **ControlResult**（`{protocol,id,result}`）+ ErrorFrame；不是能力调用，不产生 invocationId。

| NodeIpcClient 方法 | Result / 备注 |
|---|---|
| `GetGrantsAsync(ct)` | `NodeGrantsResult`：`grants[]`（grantId, issuer, subject, capabilities, resources[{kind,pattern,spec}], constraints{expiresAt,maxCalls,maxConcurrency,maxBytes,costUnits,requireApproval,timeWindow}, delegable, delegationChain, revokedAt, usage{callsUsed,bytesUsed,costUnitsUsed,activeCalls}, remaining{calls,bytes,concurrency,costUnits}）, total, nowUnixMs。无分页。 |
| `RevokeGrantAsync(grantId, ct)` | `NodeGrantRevokeResult(grantId, revoked, alreadyRevoked, revokedAt)`。唯一 mutating 方法；未知 grant → `invalid_argument` + `details.reason=grant_not_found`；重复撤销幂等（alreadyRevoked=true，revokedAt 保持首次）。 |
| `GetAuditAsync(limit=50, offset=0, ct)` | `NodeAuditListResult`：records[]（atMs, principal{kind,id,onBehalfOf[]}, capability, major, grantId, capabilityPattern, matchedResources, requestedResources, decision, errorCode, reason, missing, approvalId, inputDigest, binding, traceId, runId, nodeId）, total, limit, offset, hasMore, newestFirst。 |
| `GetInvocationsAsync(query, ct)` | `NodeInvocationListQuery(Limit=50, Offset=0, Status?, Capability?, Major?, TraceId?, AgentRunId?)`；`NodeInvocationsListResult`（available, source, retention, maxRetained, invocations[], total, limit, offset, hasMore）。摘要字段：invocationId, requestId, capability, major, status, traceId, principal(JsonElement), startedAtUnixMs, timing(JsonElement?), replayed, parentInvocationId?, errorCode?, agentRunId?（可选；只有 agent 内部 tool call observer 记录的条目带该字段；普通 invoke 无此字段 → null）。Console 的 GetInvocationsAsync 在 AgentRunId 非空时发送 `agentRunId` query 字段；m2-ipc-cli 工作树已在 PROTOCOL/Node 接入同名 agentRunId 过滤（AND，未由本 agent build/cargo；Console 侧按最终同名契约对齐，FakeNode fixture 已验）。 |


| `GetApprovalsAsync(query, ct)` | `NodeApprovalsListQuery(Status?=null, RunId?=null, Source?=null, IncludeResolved?=null, Limit=50, Offset=0)` → `NodeApprovalsListResult(Approvals, Total, Pending, NowUnixMs, HasMore, Retention{Terminal,MaxPending})`。`NodeApprovalView`：approvalId, requestId, source, kind, status, runId, traceId, nodeId?, capability?, provider?, summary, reason, permissions[], effects?, requiresApproval, createdAtMs, expiresAtMs, resolvedAtMs?, resolution?, cardDigest, authorizationScope?。authorizationScope（仅 pending eligible Agent tool 卡；不参与 cardDigest 的只读 server-derived hint）字段：eligible, reason?, subject(principal), capabilities[], resources[{kind,pattern,spec}], maxCalls, expiresAtMs。**DTO 不建模 action / input，更无 input 原文**（未知字段忽略）。 |
| `ResolveApprovalAsync(approvalId, decision, reason?, expectedCardDigest?, ct)` | 一次性 approve / deny（decision 只允许 "approve" 或 "deny"）→ `NodeApprovalResolution(approvalId, status, decision?, scope, resolvedAtMs, resolvedBy, reason?, alreadyResolved)`。错误是 ErrorFrame（`approval.not_found` / `approval.not_pending` / `approval.expired` / `approval.already_resolved` / `approval.stale` / `approval.ambiguous_request_id` / `approval.limit_exceeded` / `approval.invalid`；layer=permission，details.status / details.reason）。 |
| `AuthorizeRunAsync(runId, approvalId, expectedCardDigest, ct)` | `run.authorize`：严格只发送这三个非空字符串字段（不接受 capabilities/resources/subject/issuer/expiry/principal 等覆盖）→ `NodeRunAuthorizeResult(runId, approvalId, grantId, reused, issuer, subject, capabilities, resources, constraints{maxCalls,expiresAtMs,requireApproval})`。只对 pending eligible Agent 普通工具卡；**不是 approvals.resolve**，仍需随后 approvals.resolve approve。同 pending 卡重复 → 原 grantId + reused=true；digest 不匹配 → approval.stale（不签发）；已 terminal → approval.not_pending；错误还有 run.not_found、run.authorize.run_not_running、invalid_argument(details.reason=run.authorize_not_eligible|contract_missing|resource_invalid)。scope 永远由 Node 从 card+契约重新派生，不信任 authorizationScope。 |
| `StartAgentRunAsync(NodeAgentRunStartRequest, ct)` | 请求只有 goal、script（JsonElement array）、goalId?、traceId?；**kind 固定 "agent"**，不发送 principal / policy / grant 覆盖 → `NodeAgentRunStartResult(runId, traceId, status)`。 |
| `GetRunStatusAsync(runId, ct)` | `NodeAgentRunStatus(runId, traceId, status, startedAtMs, endedAtMs?, exitCode?, error?, pendingApprovals, cancelRequested)`；未知 runId → `run.not_found`。 |
| `CancelAgentRunAsync(runId, ct)` | `NodeAgentRunCancelResult(runId, cancelled, cancelRequested, pendingApprovalsCancelled, status, note)`；只取消该 run 的 pending approval 并置 cancelRequested，不强制中断在途模型 / 工具。 |
- Node 侧限制：limit 1..=200、offset >= 0；status/capability/traceId 需非空字符串；非法参数/越界由 Node 回 `protocol.error`（客户端抛 `NodeIpcException`）。
- 语义 / 边界：grants 与 audit 来自 governance Authorizer；未注入 governance 时 Node 回 `lifecycle.unsupported_operation`（**不伪造空列表**）。audit 是摘要，不含 input/output 原文（inputDigest 仅摘要）。invocations 是 Node **内存**最近 200 条、新→旧、重启清空，不持久化。stdio 控制面没有调用方认证（同用户本机可信边界）。**grants.revoke 会写审计**：da8de74a 起，首次成功（NewlyRevoked）写一条 operator audit —— decision=revoked、capability=grants.revoke（major=0）、grantId=被撤销 Grant、reason=operator_revoked、actor=local_user/local-stdio（仅标签，不是强认证）；这是审计事件、不是 authorize 判定；重复撤销（alreadyRevoked=true）不再写，audit.list 里 revoked 仍只有一条。invocations.principal 取自 invoke.principal，仅显示用、不是独立强认证。**UI 不能签发 Grant。**
- approvals.list：默认 pending；status ∈ pending|all|approved|denied|expired|cancelled，status=all 等同 includeResolved=true；limit 1..=200、offset>=0；total/pending 是过滤后总数；retention=terminal 256 / maxPending 64。卡片来自 ApprovalRegistry 的脱敏投影（只有 inputDigest / 摘要 / 权限 / effects / baseline 等白名单字段），**绝无 action.input 原文**。审批记录不是 governance audit 的 allow/deny 判定。
- approvals.resolve：返回只落定审批状态（scope=once，resolvedBy 是固定 "local-stdio" 标签，不是强认证），不代表工具 / run 已执行完成。同 decision 重复 resolve → 成功但 alreadyResolved=true；不同 decision → `approval.already_resolved` + details.status；expectedCardDigest 不匹配 → `approval.stale`；过期 → `approval.expired`；已不在 pending → `approval.not_pending`。
- run.start 只接受 kind=agent（其它 kind → lifecycle.unsupported_operation）；goal 非空 ≤4096，script 非空数组 ≤128 条且每条有非空 kind。缺真实 ProviderRuntime manifests → agent.provider_runtime_missing；缺 governance → agent.governance_missing（fail closed，不造假 run）。run.status 只返回摘要（无 input/output 原文）：running|completed|failed|blocked|cancelled + exitCode/error/pendingApprovals/cancelRequested。run.cancel 只取消该 run 的 pending approval 并置 cancelRequested（不保证 in-flight 模型 / 工具被打断）。Node 未注入 Agent run host → lifecycle.unsupported_operation。
- 默认 u-local（无 identity）并不代表 run.start 一定失败：finish-only script 不发工具调用，实测也 completed / exitCode=0；需要 governance 的动作则可能被拒 → run failed。UI 纯显示实际 status / error，不伪造成功。审批 / 运行同属 stdio 控制面（同 OS 用户可信边界，无 caller auth）。

## Avalonia 启动页：KitX.Console.App

最小可运行 Avalonia 应用：启动页 + 授权 / 审批 / Agent 运行 / 运行历史 / 审计页（设备仍在侧栏标「待 Node API」，只占位）。

- 绑定现有 `KitX.Console.Node` 的 `NodeIpcClient`（protocol 1 stdio）；没有引用旧 Dashboard 工程，也没有 ReactiveUI/FluentAvalonia 依赖（用 Avalonia 自带 FluentTheme + code-behind，参考旧 Dashboard 的配色/圆角/侧栏心智：启动、设备、授权/审批、运行历史）。
- 界面：Node 路径输入框 + 连接/断开/刷新；顶部与状态卡显示连接状态（未连接/连接中/已连接·ready/连接失败）、ready 字段（nodeVersion、standardVersion、instanceId、principal、grants、isolatedTestIdentity）与 ping 结果；右侧 capabilities 列表（id/summary/effects/approval/permissions/可用徽标/unavailableReason）；左侧「查看本机信息」按钮调用 `kitx.system.info@1`（includeProcess=true），成功显示 output JSON + invocationId/traceId/binding，失败显示 error.code/layer/message/details。
- **新页面**（侧栏按钮切换；未连接时显示「尚未连接 Node」）：
  - **授权**：`grants.list` 列表（grantId + 生效中/已撤销徽标 + subject/issuer/capabilities/resources/constraints/usage/remaining/delegable/revokedAt）。选中一条生效中的 Grant → 点「撤销所选的 Grant…」→ 展开橙色二次确认面板 → **只有再点「确认撤销（不可恢复）」才调用 `grants.revoke`**（取消/改选会清掉 pending）；成功后刷新列表并显示 revokedAt/alreadyRevoked，失败显示 error code/message/details。不能签发 Grant。
  - **审批**：`approvals.list`（默认 pending；勾选「包含已处理（all）」切到 status=all）列表显示 approvalId/runId/traceId/kind/capability/summary/effects/permissions/createdAt/expiresAt/status/cardDigest/requiresApproval/provider/reason/resolvedBy/resolution（含 alreadyResolved）——全部来自上面的脱敏 DTO，**不含也不展示任何 input 原文**。选中 pending 卡后：主按钮 **「授权本次运行并批准…」**（仅当 authorizationScope.eligible=true 才启用）→ 二次确认面板显示 authorizationScope（server-derived hint：subject、capabilities、resources、maxCalls、expiresAt；注明仅是提示、不参与 cardDigest、不能覆盖签发 scope）、expectedCardDigest 和顺序（1) run.authorize(runId, approvalId, expectedCardDigest) → 2) approvals.resolve approve 同 digest）→ 只有点「确认（一次性）」才依次调用；授权失败不调 approve 并显示结构化 error（code/layer/details.reason）。另保留「仅批准（不授权）…」高级负例（只 approvals.resolve approve；无匹配 grant 时 governance 仍 permission.denied）和 Deny…（仅 approvals.resolve deny）。取消 / 改选 / 刷新会清 pending。成功显示 authorization result grantId/reused/issuer/subject/constraints + approval approved/status/decision/scope/resolvedBy/alreadyResolved + 当前 run.status，并刷新 approvals / run；失败针对 approval.* 与 run.authorize.* 给中文解释。
    - 分页/过滤：每页 limit=50；上一页/下一页按 offset±50，显示「显示 a–b / 共 total 条 · offset · limit · hasMore」。runId / source 两个过滤输入框 + 「应用筛选 / 清空筛选」；复选框 all/pending 切换会把 offset 复位到 0；applied filter snapshot 由 Apply/Clear 更新（timer 不会偷用尚未 Apply 的输入）。
    - 自动刷新（最终策略）：审批页 connected 且已加载 approvals 时，**始终**每 2s 由 UI 线程 DispatcherTimer 调 approvals.list（当前 applied filter，limit/offset），不再仅 pending>0 → 新 pending 会自动出现；有选中卡/二次确认中时 tick 跳过（timer 保持 enabled），离开页面、断开、后台刷新失败（error 文本）时停止；无弹窗，手动按钮保留。重新进入页面 / 手动刷新 / Apply / Clear / toggle / resolve 成功或失败后的刷新都会重新评估并 re-arm；OnClosing 一开始就 Stop（dispose 前再 Stop），_closing=true 时 IsAutoRefreshWanted=false。
  - **Agent 运行**：goal 输入 + script JSON 文本框（默认内置 finish-only 示例，可改；本地先检查 JSON 数组）。「启动 Agent run（kind=agent）」→ `run.start` → 显示 runId / traceId（内存保留最近一次 start）；「刷新状态」→ `run.status` 显示 state / exitCode / pendingApprovals / cancelRequested / endedAt / error；「取消 run」→ `run.cancel` 显示 cancelled / cancelRequested / pendingApprovalsCancelled / status / note。只显示状态摘要与错误，不回显 input/output 原文；不提供 principal / policy / grant 覆盖。失败（agent.script_invalid / agent.governance_missing / agent.provider_runtime_missing / lifecycle.unsupported_operation）显示结构化 error code。
    - 自动刷新：run 未到终态（非 completed/failed/cancelled/blocked）且停留在 Agent 运行页时，DispatcherTimer 每 2s 调 run.status；离开页面、断开、终态或刷新失败（error 文本）即停止；run.start 成功后的 finally（_agentBusy=false → Render + 显式 UpdateAutoRefreshTimer）立即 re-arm；run.cancel / status refresh 得到 terminal 时停；失败不弹窗、手动按钮保留。
  - **运行历史**：`invocations.list` 列表：status 徽标 + capability@major + principal + startedAt + traceId + invocationId + requestId + duration + replayed + errorCode；若条目带 agentRunId，标题下方显示 `agent: run-…` 徽标且 Details 有 agentRunId 行（普通 invocation 无此字段照常显示）；有 status / capability / traceId / agentRunId 四个可选过滤框与「应用筛选 / 清空筛选」（query 发送非空 agentRunId）；上一页/下一页（limit 50 / offset）；显示 total、hasMore、source、retention、maxRetained。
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
  | `--probe` | 不弹窗；用同一个 `ConsoleStartupSession` 连接 → ping/capabilities → invoke system.info，并验证 grants.list/audit.list/invocations.list；带 `--dev-test-identity` 时还会撤销该临时 Node 的隔离 test grant（其内存态随进程丢弃）并验证/断言 permission.revoked；probe 同时真正断言 revoke 返回值（首次 revoked=true/alreadyRevoked=false、重复 alreadyRevoked=true）、AuditRow.DecisionText 含「Grant 已撤销」+ revoked、重复 revoke 后 revoked 审计仍只有 1 条；任何断言失败 exit 1；另含真实 Node 的 approvals.list 与 finish-only run.start→run.status→run.cancel 断言。输出明确「[probe] invoke outcome=succeeded|denied · identity=…」；**exit0 只代表全部探测检查跑完，不等于 invoke 成功**。可选 --probe-expect denied|succeeded 严格断言（不匹配 exit1） |
  | `--probe-expect denied|succeeded` | 仅可配 `--probe`：显式断言 system.info 的 outcome（default u-local → denied；--dev-test-identity console-ui → succeeded）；不匹配 exit1。退出码 2 表示参数错误。 |
  | `--probe-approval` | **需要 KITX_CONSOLE_SMOKE=1**；真实 Node 默认 u-local（grants:0）headless 验收：run.start script `search_capabilities → call_tool kitx.system.info@1 → finish` → run.status pendingApprovals=1 → approvals.list pending 得到真实卡（kind=read_only_tool, status=pending, capability=kitx.system.info@1, reason 自主性策略：Ask, effects=pure, permissions=0, requiresApproval=false, cardDigest；DTO 序列化无 input 字段）→ 500ms 不决策仍 pending/running → approvals.resolve deny（带 digest）→ denied/once/local-stdio/alreadyResolved=false → run terminal completed/exitCode0/pending0 → approvals.list(all) denied + resolution → audit.total=0 & invocations.total=0（**工具未执行**；exit0 仅来自 script 的 finish）。**不自动 approve、不造 Grant**；任何断言失败 exit1 |
  | `--probe-approval-approve` | **需要 KITX_CONSOLE_SMOKE=1 + `--dev-test-identity <label>`**（不能与 --probe/--probe-approval 同用）。真实 Node dev-test isolated identity（console-ui → principal local_user/u-kitx-test-console-ui, grants:1 wildcard grant-test-console-ui）headless：先看到真实 pending（run.status pendingApprovals=1；卡同 --probe-approval，DTO 无 input）→ approvals.resolve approve+expectedCardDigest → approved/once/local-stdio/alreadyResolved=false → 轮询 run.status terminal → 打印 audit 记录（decision/errorCode/grantId/missing/principal+onBehalfOf）、invocations、grants usage before/after。**当前实测 blocker**：approve 后 agent_session principal（onBehalfOf local_user）仍 governance permission.denied：run completed exitCode=8，audit=1 条 deny(errorCode=permission.denied, missing=kitx.system.info@1, grantId=null)，invocations=0，wildcard grant usage callsUsed 0→0 → 输出 outcome=governance_denied（exit0 表示已确认该结果，不是成功）；若出现 Allow audit + invocations≥1 则输出 outcome=success；其他 unexpected exit1。不会创建 Grant。 |
  | `--probe-approval-authorize` | **需要 KITX_CONSOLE_SMOKE=1**，仅默认 u-local（不得带 --dev-test-identity），不能与 --probe / --probe-approval / --probe-approval-approve 同用。真实 Node headless 成功流：run.start search→call_tool kitx.system.info@1 {includeProcess:true}→finish → pending card authorizationScope eligible/capabilities=[kitx.system.info@1]/resources=[]/maxCalls=1 → 错误 digest run.authorize → approval.stale 且 grants.total 仍 0、卡仍 pending → 正确 digest run.authorize → grantId（reused=false，issuer=local_user/u-local，subject=agent_session/run-… onBehalfOf local_user/u-local，constraints maxCalls=1/expiresAtMs=card.expiresAtMs/requireApproval=true）→ 重复 run.authorize → reused=true 同 grantId → grants.list total=1 且无 wildcard、subject=agent_session、delegable=false、callsUsed=0、revokedAt=null → approvals.resolve approve → run completed exitCode=0 pendingApprovals=0 → audit 恰好 1 条 decision=allow（另有 waiting_for_approval 记录是正常过程）且 grantId 匹配 → usage.callsUsed=1 且 revokedAt 非空 → PASS。**真成功路径证据；exit0 对所有断言通过** |
  | `--auto-close-ms <ms>` | 短 UI smoke：窗口到点自动关闭（会走 session Dispose / graceful shutdown） |
  | `--auto-invoke` | 短 UI smoke：连接成功后自动调用一次 `kitx.system.info@1` |
| `--auto-pages` | 短 UI smoke：连接后按导航 handler 依次打开 grants → approvals → agentrun → audit → invocations → 返回启动页并打印各列表 total；审批页会额外等一次 2s timer tick（等 tick 计数最多 4s；有 populated 数据时再做 next page/filter/clear smoke） |
  | `--auto-agent` | 短 UI smoke：打开 Agent 运行页 → 调真实 OnAgentStartClick handler（默认 goal + finish-only script）→ run.start 成功后 re-arm → 2s timer 轮询 run.status 到 terminal → stop。需 fake host `agentrun-polls`（run.status 前两次 running、第三次 completed/exit0）；配合 `--auto-close-ms 12000` |
  | `--auto-approval` | **需要 KITX_CONSOLE_SMOKE=1**；真实 Node 默认 u-local 的 **window** 验收：Agent 运行页用现有 OnAgentStartClick handler 启动同一 search→call_tool system.info→finish script → 等 run.status pendingApprovals=1 → 切审批页等 approvals.list 加载真实 card → 选中 ApprovalRow → 调 BeginApprovalConfirmation("deny") 开橙色确认面板（不自动 resolve）→ 调 OnConfirmApprovalClick（真实 approvals.resolve 带 expectedCardDigest）→ denied/local-stdio → run terminal completed exit0 pending0 → audit.total=0 & invocations.total=0 → 回 startup 停 always-poll。配合 `--auto-close-ms 12000`；**硬断言**：pendingApprovals=1、card 无 input、选中 ApprovalRow、confirmPanel 可见/pendingDecision=deny/digestMatches/rowStillPending=pending、resolution denied/deny/!alreadyResolved、terminal 且 pendingApprovals=0、audit.total=0 与 invocations.total=0；任一不符 Program.SmokeExitCode=1 → 窗口关闭后进程 **exit1**。配合 `--auto-close-ms 12000` |
  | `--auto-approval-authorize` | **需要 KITX_CONSOLE_SMOKE=1**；真实 Node 默认 u-local 的 window 成功流：Agent 运行页真实 OnAgentStartClick 启动 script → pending=1 → approvals page 拿到 pending card + authorizationScope → 选中真实 ApprovalRow → BeginApprovalConfirmation("authorize_approve") 打开二次确认（面板含 scope / run.authorize 顺序 / expectedCardDigest）→ 断言打开确认前 grants.total=0（无自动授权）→ OnConfirmApprovalClick 调真实 run.authorize(runId, approvalId, expectedCardDigest) 再 approvals.resolve approve → 断言 grantId/reused=false/issuer/constraints、approval approved、run completed exitCode=0 pending=0、audit Allow 恰好 1 条 grantId 匹配、callsUsed=1、revokedAt 非空、feedback 显示 grantId/issuer/constraints；任一失败 Program.SmokeExitCode=1 → exit1。配合 `--auto-close-ms 12000` |
  | `--help` | 用法 |

  注：`--auto-close-ms` / `--auto-invoke` / `--auto-pages` / `--auto-agent` / `--auto-approval` / `--auto-approval-authorize` 是 **仅测试 / 冒烟用 flags**，并受 **KITX_CONSOLE_SMOKE=1 gate** 保护：未设该环境变量（或值不是 `1`）时 AppCli.Parse 直接报错，进程 **exit 2**（不创建窗口、不连接 Node）。只有显式 `$env:KITX_CONSOLE_SMOKE = '1'` 才接受。`--probe` / `--probe-expect` 是 headless 自动检查，不在此 UI gate 内（它们不自动操作 UI）；但 `--probe-approval` / `--probe-approval-approve` / `--probe-approval-authorize` / `--auto-approval` / `--auto-approval-authorize` 会 start run / resolve 审批，因此需要 KITX_CONSOLE_SMOKE=1（approve 版还需 --dev-test-identity；authorize 版要求默认 u-local）。

  示例（仓库根；先构建）：

  ```powershell
  $app = 'clients/console/KitX.Console.App/bin/Debug/net10.0/KitX.Console.App.exe'
  # 默认身份（无 --identity）：grant0 → invoke 会显示 permission.denied
  & $app --node 'target/debug/kitx-node.exe'
  # 仅 dev/test：显式测试身份（UI 有 DEV/TEST 横幅）
  & $app --node 'target/debug/kitx-node.exe' --dev-test-identity console-ui
  # 无头流程（同一套 ConsoleStartupSession）；exit0 仅代表检查跑完，看 invoke outcome
  & $app --probe --node 'target/debug/kitx-node.exe'
  # 严格断言 outcome（default → denied；dev-test → succeeded）
  & $app --probe --node 'target/debug/kitx-node.exe' --probe-expect denied
  & $app --probe --node 'target/debug/kitx-node.exe' --dev-test-identity console-ui --probe-expect succeeded
  # 短 UI smoke（--auto-* 必须 gate）：自动 invoke，3.5s 自动关闭
  $env:KITX_CONSOLE_SMOKE = '1'
  & $app --node 'target/debug/kitx-node.exe' --dev-test-identity console-ui --auto-invoke --auto-close-ms 3500
  # 不设 KITX_CONSOLE_SMOKE 的 --auto-* 会被拒绝：exit 2
  Remove-Item Env:KITX_CONSOLE_SMOKE
  & $app --node 'target/debug/kitx-node.exe' --auto-close-ms 100   # exit 2
  ```

  源码：`KitX.Console.App/` = csproj、Program.cs、App.axaml(.cs)、MainWindow.axaml(.cs)、ConsoleStartupSession.cs、AppCli.cs、CapabilityRow.cs、ConsoleRows.cs（GrantRow/InvocationRow/AuditRow/ApprovalRow）、ProbeRunner.cs。

## 构建与运行（轻量；由 Lead 调度）

```powershell
# 从仓库根执行；只需 .NET SDK（net10.0），无 NuGet 包引用。
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
dotnet build 'clients/console/KitX.Console.Smoke/KitX.Console.Smoke.csproj' -m:4 -nodeReuse:false
dotnet build 'clients/console/KitX.Console.App/KitX.Console.App.csproj' -m:4 -nodeReuse:false

# 需要先有 target/debug/kitx-node.exe（Rust workspace 已构建）
dotnet run --project 'clients/console/KitX.Console.Smoke/KitX.Console.Smoke.csproj' --no-build -- --node 'target/debug/kitx-node.exe'
```

冒烟会跑五段（当前 26 例全过（新增 invocations agentRunId fake 用例），退出码 0）：

1. 带 `--identity console-ui` 的成功链路（ready/ping/capabilities/system.info/status/invalid_argument/unknown capability/cancel-unknown）；
2. 默认无 Grant 的 `permission.denied` 拒绝链路（并验证 grants.list 返回空列表、invocations/audit 记录 failed/deny）；
3. Console 本地 API（dev-test 隔离身份的一次性 Node）：grants.list 看到 grant-test-console-ui；audit/invocations 初始为空；invoke 后 invocations 摘要/filters/offset 分页 + audit 的 allow 记录；grants.revoke → revokedAt → 幂等重复 → 后续 invoke 得 permission.revoked；未知 grant → invalid_argument/grant_not_found。
4. approvals / Agent run（fake `approvals-run` 场景，stateful wire peer）：approvals.list pending DTO parse（含脱敏断言：序列化后的卡片不含 input 字段、未知字段被忽略）；status filter（approved 空 / all 含 pending）；approvals.resolve：wrong digest→approval.stale、approve→approved/scope=once/resolvedBy=local-stdio、同 decision 重复→alreadyResolved=true、不同 decision→approval.already_resolved(details.status=approved)、未知 id→approval.not_found、resolved 列表含 resolution；run.start→running→run.status→run.cancel→cancelled status + cancelRequested，run.not_found 与 agent.script_invalid。
6. populated approvals UI smoke（test-only，可选）：把 App 的 --node 指向 KitX.Console.Smoke.exe，设 KITX_CONSOLE_FAKE_NODE=approvals-many + KITX_CONSOLE_SMOKE=1，运行 `--auto-pages --auto-close-ms 12000`。Smoke 的 Program 在 `--stdio` + 该 env 时进入 FakeNode.Run(scenario)。approvals-many 返回 120 条 pending（支持 limit/offset/runId/source 过滤）；App auto-pages 会在审批页等到至少一次 2s timer tick（最多等 4s），再跑下一页（offset 50→apr-many-051）、runId 过滤（40 条）、source 过滤（60 条）与清空恢复 120 条，并输出 `approvals populated smoke` 日志。
7. `--auto-agent` + fake `agentrun-polls`（test-only）：`KITX_CONSOLE_FAKE_NODE=agentrun-polls KITX_CONSOLE_SMOKE=1`，`--node <Smoke.exe> --auto-agent --auto-close-ms 12000`。日志会出现 auto-agent start → run.start running → auto-refresh timer ON page=agentrun → auto-agent started status=running timer=ON ticks=0 → auto-refresh agentrun status=running → (2s later) status=completed → timer OFF → auto-agent final status=completed exitCode=0 ticks=2 timer=OFF。
8. close-during-tick race（test-only）：`KITX_CONSOLE_FAKE_NODE=approvals-slow`，`--auto-pages --auto-close-ms 3000`。第一次 approvals.list 立即（timer ON），第二次（timer tick 的 await）fake 睡 3s；auto-close 在 tick await 中触发 OnClosing（wasEnabled=true Stop）；响应回来后的 tick 见 closing → 打 `auto-refresh tick: window closing/closed; skip Render`，不 Render、不 re-arm，进程 exit0。
9. 真实 Node 默认 u-local pending acceptance（test-only；KITX_CONSOLE_SMOKE=1）：`--probe-approval --node <kitx-node.exe>`（headless，ConsoleStartupSession）和 `--auto-approval --node <kitx-node.exe> --auto-close-ms 12000`（真实窗口，走现有 approval UI 选卡→Deny 二次确认 handler）。默认 grants:0 也能在 run.start search→call_tool kitx.system.info@1→finish 后看见真实 pending 卡（run.status pendingApprovals=1；card kind=read_only_tool, reason 自主性策略：Ask, effects=pure, permissions=0, requiresApproval=false）；不自动 approve；500ms 后仍 pending/running；approvals.resolve deny → status=denied/decision=deny/scope=once/resolvedBy=local-stdio/alreadyResolved=false；run terminal completed exitCode=0 pending=0；audit.total=0+invocations.total=0 证明 system.info 未执行（exit0 只是 finish，不是工具成功）。
10. 真实 Node + dev-test identity approve blocker（test-only；KITX_CONSOLE_SMOKE=1）：`--probe-approval-approve --node <kitx-node.exe> --dev-test-identity console-ui`。ready principal=local_user/u-kitx-test-console-ui grants=1 isolatedTestIdentity=True；run.start same script 仍出现真实 pending（pendingApprovals=1；card apr-0001）；不决策等500ms仍 pending/running；approvals.resolve approve+digest → status approved/decision approve/scope once/resolvedBy local-stdio/alreadyResolved false；随后 run terminal completed exitCode=8 pending0；audit.total=1 条 decision=deny errorCode=permission.denied missing=kitx.system.info@1 grantId=null principal=agent_session/run-… onBehalfOf=[local_user:u-kitx-test-console-ui]；invocations.total=0；grants before/after callsUsed 0→0。原因：dev-test isolated grant-test-console-ui 的 subject 是 local_user，而 agent call 的治理主体是 agent_session:run-… onBehalfOf local_user，所以 approve 只解除审批，并没有匹配的 agent_session grant → governance permission.denied。日志 outcome=governance_denied（exit0=确认该 blocker，不是成功；若哪天 Allow+invocation 出现则 outcome=success）。
11. 真实 Node run.authorize 成功路径（test-only；KITX_CONSOLE_SMOKE=1）：`--probe-approval-authorize --node <kitx-node.exe>`（headless）；`--auto-approval-authorize --node <kitx-node.exe> --auto-close-ms 12000`（真实窗口，现有 handler + 二次确认）。默认 u-local grants:0；pending card 的 authorizationScope：eligible=true、subject=agent_session/run-… onBehalfOf local_user/u-local、capabilities=[kitx.system.info@1]、resources=[]、maxCalls=1、expiresAtMs=card.expiresAtMs。wrong digest → approval.stale（grants.total 仍 0，卡仍 pending）；run.authorize 严格三字段 → grantId、reused=false、issuer=local_user/u-local、narrow constraints maxCalls=1/requireApproval=true；同卡重复 → reused=true 同 grantId；grants.list total=1（no wildcard、delegable=false、callsUsed=0、revokedAt=null）；approvals.resolve approve → run completed exitCode=0 pending=0；audit 恰好 1 条 Allow 且 grantId 匹配（另有 waiting_for_approval 正常记录）；usage.callsUsed=1、revokedAt 非空。HEAD 434f0242 起 Node 把这条 agent 调用记录进共享 invocations ring：total=1 且条目 agentRunId=runId；probe 现在断言该条 succeeded/agentRunId。round20 当时观察到的 invocations.total=0 是旧 Node 行为，§25 是历史记录。
12. Run history agentRunId（HEAD 434f0242）：Smoke FakeNode approvals-run 加 invocations.list fixture（3 条：agent 条目 inv-fake-agent-0001 agentRunId=run-fake-0001、普通成功 inv-fake-normal-0002 无 agentRunId、普通失败 inv-fake-failed-0003 无 agentRunId）+ 新增 case “invocations.list (fake): agentRunId parsed, ordinary invocation nil, agentRunId filter ANDed”。断言 AgentRunId 解析及 optional null，agentRunId filter 返回仅 agent 条，未知 agentRunId 0，agentRunId AND status/capability 与旧 status/capability/traceId filter 仍正确。真实 Node（HEAD 434f0242）--probe-approval-authorize 日志也显示 invocations.total=1、invocation agentRunId=run-…、status=succeeded。
5. 脚本化 fake-node 的 pending 回归：重复 in-flight id 被拒且完成后同名 RequestId 可复用、响应乱序仍按 id 关联、shutdown ack 先于在途结果仍能交付、入站 >4 MiB 帧被拒（`KitX.Console.Smoke --fake-node duplicate|out-of-order|shutdown-race|oversized`，只用于测试，不是 Node 实现）。

pending 表在收到响应帧（DispatchLine）时立即移除；SendRequestAsync 的 finally 再做一次按引用比对的移除，成功/失败/取消都不会留下条目。
入站 stdout 由适配器按字节读行并限制 4 MiB（不含换行；CRLF 容忍）：超限记 `protocol.frame_too_large`、中止连接并 Fail pending，永不无界缓存。

## 不在本轮范围

- 不修改旧 `clients/desktop/` 工程与旧引用；旧 M0 的 `KitX.Dashboard.Node` / `KitX.Dashboard.Node.Smoke` 面向 M0 协议，已被本目录的 protocol 1 适配层取代（保留历史，不删除）。
- 不碰 M3 核心代码。