# kitx-governance（M2｜权限与资源管理）

`runtime/governance` 是 KitX M2 的治理 crate：Principal/Grant 判定、审计、ResourceRef 生命周期与隔离测试身份。
只依赖 std（可选 feature `kernel-adapter` 引入 `kitx-kernel`）；不访问网络、不读写用户文件。

## 模块

| 文件 | 内容 |
| --- | --- |
| `src/principal.rs` | `Principal` / `PrincipalKind` / `PrincipalKey`，onBehalfOf 链与校验 |
| `src/pattern.rs` | 能力模式、资源模式（path/display/media/device/resource/network）的校验与覆盖算法 |
| `src/grant.rs` | `Grant` / `Constraints` / `TimeWindow` / `GrantStore`（撤销墓碑、用量计数器） |
| `src/authorizer.rs` | `Authorizer`：spec/09 §5 七步判定、子调用衰减、审批挑战、审计环 |
| `src/audit.rs` | `AuditRecord` / `AuditDecision`（无输入原文） |
| `src/resource.rs` | `ResourceRef` / `ResourceStore`：发布、查找、读取检查、租约、续租、释放、Pin、撤销、GC、摘要校验 |
| `src/identity.rs` | `IsolatedIdentity`（`u-kitx-test-<label>`）与 `KITX_TEST_IDENTITY` |
| `src/error.rs` | `GovernanceError` / `ErrorCode` / `ErrorDetails`（code/layer/retryable/exit_code/details） |
| `src/sha256.rs` | 零依赖 SHA-256（摘要校验） |
| `src/kernel_adapter.rs` | feature `kernel-adapter`：`GovernanceAuthorizer` 实现 `kitx_kernel::Authorizer` |

## 最小用法

```rust
use std::sync::Arc;
use kitx_governance::*;

let identity = IsolatedIdentity::new("m2-smoke");        // local_user / u-kitx-test-m2-smoke
let store = Arc::new(GrantStore::new());
store.insert(Grant::new(
    "grant-test-smoke",
    identity.principal().clone(),
    identity.principal().clone(),
    vec!["*".to_string()],
    vec![],                                               // 无资源要求
))?;
let authorizer = Authorizer::new(store.clone());
let request = AuthorizeRequest::new(identity.principal().clone(), "kitx.system.info", 1);
match authorizer.authorize(&request, now_unix_ms())? {
    AuthorizationDecision::Allowed(auth) => {
        // ... 执行调用 ...
        authorizer.complete(&auth);                       // 必须释放并发槽
    }
    AuthorizationDecision::ApprovalRequired(challenge) => { /* 见 record 的审批说明 */ }
}
```

资源示例：

```rust
let store = ResourceStore::new();
store.publish(resource_ref, now_ms)?;
store.read_check(&resource_ref, now_ms)?;
let lease = store.lease(
    LeaseRequest::new(resource_ref.clone(), 600_000, "wf-1"),
    ResourceAccess::Owner(&resource_ref.owner),
    now_ms,
)?;
store.verify_bytes(&resource_ref, &bytes)?;
```

## Kernel 适配器（可选）

```rust
use kitx_governance::kernel_adapter::GovernanceAuthorizer;
kernel.set_authorizer(Arc::new(
    GovernanceAuthorizer::new(governance_authorizer.clone())
        // 可选：.with_local_time(TimeContext { utc_offset_minutes: 480, time_zone: Some("Asia/Hong_Kong".into()) })
));
```

M2 的 Kernel `Authorizer` 以 `AuthorizationLease` 返回授权：执行路径 `authorize` 占额度，Kernel 在调用终态
（成功/失败/取消/超时/unknown）调用 `complete`，适配器经租约完成回调释放 `maxConcurrency` 并发槽；
`bytes`/`cost_units` 取调用预算 `budget.maxBytes`/`budget.costUnits`（仅 `cost=metered` 计费）传给 Grant 配额。
幂等重放路径 `authorize_replay` 走 governance `preview_replay`（只读，bytes/cost=0，忽略 maxCalls/maxConcurrency/maxBytes/costUnits 等已用量配额与审批要求；撤销/过期/主体禁用/能力/资源/时间窗仍生效）。
子调用范围由 Kernel 的 `ParentAuthorization` 转为 governance `ParentScope`（能力模式/资源/到期/余量），越界得
`permission.scope_exceeded`。**已知缺口**：`permission.resource = None`（scope-only）在 M2 仍不产生资源要求
（缺 scope→ResourceKind 规范表，M3 补）；`bytes` 为调用预算请求量而非实测传输量。

## 审批上下文与逐 approval_id 决议（M4 R7-P2-1）

`AuthorizeRequest` 新增可选上下文 `trace_id` / `run_id` / `node_id` / `request_id` / `invocation_id`
（`with_trace_id` / `with_run_id` / `with_node_id` / `with_request_id` / `with_invocation_id`；旧构造保持全 `None`）。
审批挑战 `ApprovalChallenge.context: ApprovalContext` 暴露同一上下文与 `principal` / `effects` /
`input_digest` / `binding`，并提供 `challenge.run_id()` / `trace_id()` / `node_id()` / `request_id()` /
`invocation_id()` / `principal_id()` / `principal()` / `effects()` / `input_digest()` / `binding()` 便捷读取。
`AuditRecord` 同时记录 `trace_id` / `run_id` / `node_id`。

```rust
// 按 approval_id 读取尚未决议的挑战（不消费）；列出所有未过期挑战（按 expires_at/approval_id 排序）
let card = authorizer.approval_challenge(&challenge.approval_id);
let pending = authorizer.pending_approval_challenges(now_ms);
let ids = authorizer.pending_approval_ids();

// 逐卡 / 逐 run 决议：过滤器显式设置的字段必须逐项相等，否则 permission.denied 且不消费挑战
let expected = ApprovalContextFilter::new()
    .with_run_id("run-1")
    .with_node_id("node-local")
    .with_principal_id("as-1");
if challenge.belongs_to(&expected) {
    authorizer.resolve_approval_for(&challenge.approval_id, true, now_ms, &expected)?;
}
// 旧 API resolve_approval(id, approved, now_ms) 语义不变（不做上下文过滤）。
```

`kernel_adapter::GovernanceAuthorizer` 可链式设置 `.with_run_id(..)` / `.with_node_id(..)` /
`.with_approval_context(run_id, node_id)`；适配器将 `InvocationRequest.trace_id` / `request_id` /
`invocation_id` 与上述 run/node 写入 `AuthorizeRequest`，因此宿主注入的 `GovernanceApproval::approve(&challenge)`
可读取 `challenge.run_id()` / `node_id()` / `principal_id()` / `approval_id` / `effects()` / `input_digest()`
来逐卡判断，而不是只按 `capability@major` 自动批准。需要按上下文安全决议时用
`Authorizer::resolve_approval_for(approval_id, approved, now_ms, &filter)`。适配器在配置了 run/node 时只让上下文一致的挑战进入 handler，
并用 `resolve_approval_for`（run/node + 挑战的 principal/trace/request）消费批准，防止跨 run 批准。

## 测试（本轮未运行）

```powershell
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
cargo test -j 4 -p kitx-governance -- --test-threads=4
cargo test -j 4 -p kitx-governance --features kernel-adapter -- --test-threads=4
cargo check -j 4 -p kitx-governance --features kernel-adapter
```

限制与未决见仓库外 relaunch 记录 `m2-governance-resource.md`（不随仓库分发）。