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

## 测试（本轮未运行）

```powershell
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
cargo test -j 4 -p kitx-governance -- --test-threads=4
cargo test -j 4 -p kitx-governance --features kernel-adapter -- --test-threads=4
cargo check -j 4 -p kitx-governance --features kernel-adapter
```

限制与未决见仓库外 relaunch 记录 `m2-governance-resource.md`（不随仓库分发）。
