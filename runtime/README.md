# Runtime · KitX Node（M2）

Rust 工作区中的运行时分层：`kernel` → `node` → `clients/cli`。
接口约定/验收记录保存在仓库外的 relaunch 记录 `m2-kernel-core.md`（不随仓库分发）。

```text
runtime/
  kernel/     kitx-kernel：契约目录、Invocation 状态机、统一错误模型、路由/取消/幂等/预算
  governance/ kitx-governance：Principal/Grant、授权判定、ResourceRef（M2 并行模块）
  provider/   kitx-provider-runtime：manifest + 原生 handler → kitx_kernel::Provider（M2 并行模块）
  providers/  kitx-builtin-providers：kitx.system.info@1 等内建 Provider（M2 并行模块）
  packages/   kitx-packages：最小 KXP v2 安装（M2 并行模块）
  node/       kitx-node：无头 Node、生命周期、并发、本地 IPC（M2 重写）
  ffi/        移动 C ABI 设计草案（未实现，不是 Cargo 成员）
clients/cli/
  kitx        CLI：参数解析、展示、退出码
  kitx-node   桌面宿主用的 stdio NDJSON 进程
```

## kernel（kitx-kernel）

- 只依赖 `kitx-standard`（`sdk/rust`，M1 参考实现）：JSON/KTM 校验、契约校验、KCJ 摘要、错误码表都复用它。
- `Kernel::load_standard_contracts(&Standard)` 注册 `standard/samples/contracts/*.contract.json`；
  `Kernel::register_contract(JsonValue)` 可注册额外契约（如 `kitx.system.info@1`）。
- `Kernel::register_provider(Arc<dyn Provider>)`：校验每个 `capability@major` 的 `contractDigest` 与
  catalog 逐字一致；同一 `capability@major` 只允许一个 active Provider。
- `Kernel::catalogue()` 返回每个契约的 `CatalogueEntry`（摘要、语义、可用性、provider binding）。
- `Kernel::invoke(InvocationRequest, &CallControl) -> InvocationResult`（同步；内部可变、线程安全）。
  结果带 `to_wire_json()`（M1 结果信封，`protocol=1`）。
- `Kernel::cancel(invocationId) -> CancelResult`、`Kernel::status(invocationId)`、
  `Kernel::status_by_idempotency(&Principal, capability, major, key)`、`Kernel::reconcile(...)`。
- 取消/期限/幂等/父子预算为内存最小实现；默认保留窗口 24h（可配，最小 10min）。
- 默认授权策略 `DenyAllAuthorizer`：未安装 Authorizer 时**一切调用** `permission.denied`（即使 `permissions=[]`）。
  生产路径安装 governance 适配器（`GovernanceAuthorizer`）；`AllowAllAuthorizer` 只用于测试/明确无权限路径，
  `DenyUnlessNoPermissions` 仅作显式遗留策略保留。`Kernel::set_authorizer(Arc<dyn Authorizer>)` 接入。
- Authorizer 契约：`authorize(...) -> AuthorizationLease`（占额度；Kernel 在调用终态调用 `complete` 释放并发槽）；
  幂等重放路径先过只读 `authorize_replay`（不重复计费，撤销/拒绝仍生效）；governance 对应
  `preview_replay` 忽略用量配额与审批要求，仍查撤销/过期/能力/资源/时间窗/父范围；父子衰减经
  `ParentAuthorization` 传为 governance `ParentScope`，**子调用期限取 min(子请求期限, 父剩余期限)**。
- 绑定前失败仍返回 `binding` 占位（`providerId = kitx.host.unbound`，未知契约摘要为全零 `sha256:000…0`）。
- M2 边界：审批（waiting_for_approval 闭环）、持久化/跨重启幂等、备用绑定与资源租约由 Node / governance / M3+ 承接；
  Kernel 不拥有线程、定时器与传输。`permission.resource=None`（scope-only）仍不产生资源要求（缺 scope→kind 规范表）。

## 构建 / 测试（重任务，必须限流）

根 `.cargo/config.toml` 已设 `build.jobs = 4`、`RUST_TEST_THREADS = 4`；仍建议显式限流并降优先级：

```powershell
# BelowNormal；同一时刻只跑一个
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
cargo check -j 4 -p kitx-kernel
cargo test -j 4 -p kitx-kernel -- --test-threads=4
cargo build --workspace --locked -j 4
cargo test --workspace --locked -j 4 -- --test-threads=4
```

## 最小调用

```powershell
target\debug\kitx.exe invoke kitx.example.greet@1 --name Dynesshely
target\debug\kitx.exe invoke kitx.example.greet@1 --name Dynesshely --json
```

接线由 `clients/cli` 组合根完成：CLI/Node 负责 wire 归一、身份解析、requestId→invocationId 映射、
超时定时器（`CallControl::expire`）与把 governance 授权器适配为 `kitx_kernel::Authorizer`。

## 证伪边界

- `runtime/kernel` 不识别示例或具体 Provider；Provider 经 `kitx_kernel::Provider` 接入。
- M2 本轮（轻量实现阶段）未编译、未运行测试；上方命令由后续排期/CI 执行。
- 移动 FFI 仍是草案；跨设备、资源传输、持久化幂等表不在 M2 Kernel 内。
