# runtime/provider · Provider Runtime（M2 Kernel）

> 责任人：`m2-provider-runtime`。状态：**已落码，未编译/未测试**（本轮按约束不运行 cargo）。
> 记录：仓库外 relaunch 记录 `m2-provider-runtime.md`（不随仓库分发）。

本目录有两个 crate：

| 路径 | package / lib | 依赖 | 说明 |
| --- | --- | --- | --- |
| `runtime/provider` | `kitx-provider-runtime` / `kitx_provider_runtime` | `kitx-standard` | 纯执行后端：契约目录、manifest 校验注册、原生 handler 执行、取消与错误映射 |
| `runtime/provider/kernel-adapter` | `kitx-provider-kernel-adapter` / `kitx_provider_kernel_adapter` | 上者 + `kitx-kernel` + `kitx-builtin-providers` | 组合根薄适配：把 `ProviderRuntime` 变成 `kitx_kernel::Provider` 并注册 |

依赖方向（无环）：

```text
examples/cli → kitx-provider-kernel-adapter → kitx-kernel
                                       ├────→ kitx-builtin-providers → kitx-provider-runtime → kitx-standard
                                       └────→ kitx-provider-runtime
```

`kitx-provider-runtime` **不依赖** `kitx-kernel`；Kernel 也不依赖它。

## 1. 职责边界

| 做 | 不做（归 Kernel / Node / Governance） |
| --- | --- |
| 从 `standard/samples/contracts/*.contract.json` 校验并载入契约 | Invocation 状态机、结果信封、幂等表、审计记录 |
| 校验 `kitx.provider-manifest/1`（复用 `kitx-standard`）并注册 | 路由/绑定策略选择、Grant 授权 |
| 原生 in-process handler 的执行：入参/出参 KTM 校验、取消预检、协作取消检查、panic 隔离 | 期限计时器、线程池、关闭、IPC |
| 把 handler 结果映射成 `ProviderOutcome` / spec/07 形状的 `ProviderError` | 审批 broker、资源租约/存储 |
| 生成 `CatalogEntry` 元数据供适配器映射 `ProviderDescriptor` | 动态加载 `.dll/.so/.wasm`（M2 不支持） |

## 2. `kitx-provider-runtime` 公共接口

```rust
pub struct ProviderRuntime;                 // 内部 RwLock：注册可热更新
impl ProviderRuntime {
    pub fn new(standard: &Standard) -> Result<Self, ProviderError>;
    pub fn from_env() -> Result<Self, ProviderError>;
    pub fn standard(&self) -> &Standard;
    pub fn contracts(&self) -> &ContractCatalog;
    pub fn contract(&self, capability: &str, major: u32) -> Option<Arc<ContractDocument>>;
    pub fn register(&self, provider: Arc<dyn Provider>) -> Result<Vec<CatalogEntry>, ProviderError>;
    pub fn unregister(&self, provider_id: &str) -> bool;
    pub fn catalog(&self) -> Vec<CatalogEntry>;          // 按 (capability, major) 排序的快照
    pub fn providers(&self) -> Vec<Arc<RegisteredProvider>>;
    pub fn provider(&self, provider_id: &str) -> Option<Arc<RegisteredProvider>>;
    pub fn execute(&self, capability: &str, major: u32, input: &JsonValue, control: &dyn CancelSignal) -> ProviderOutcome;
    pub fn execute_by_provider(&self, provider_id: &str, capability: &str, major: u32, input: &JsonValue, control: &dyn CancelSignal) -> ProviderOutcome;
}

pub trait Provider: Send + Sync {
    fn manifest(&self) -> JsonValue;   // 完整 kitx.provider-manifest/1 文档（未校验，register 时校验）
    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, ProviderError>;
}

pub struct ProviderCall<'a> {
    pub capability: &'a str, pub major: u32, pub input: &'a JsonValue,
    pub contract: &'a JsonValue, pub control: &'a dyn CancelSignal,
}
impl ProviderCall<'_> {
    pub fn is_cancelled(&self) -> bool;
    pub fn check_cancelled(&self) -> Result<(), ProviderError>;
}

pub enum ProviderOutcome { Succeeded { output: JsonValue }, Failed { error: ProviderError }, Cancelled { error: ProviderError } }
pub trait CancelSignal: Send + Sync { fn is_cancel_requested(&self) -> bool; }
pub struct CallControl;          // 独立可持有的取消标志：new/cancel/request_cancel/is_cancel_requested/is_cancelled；impl CancelSignal
pub struct FnCancelSignal<F>;    // 闭包适配（例如借用 Kernel CallControl）
```

`ProviderError { code: String, message: String, details: Option<JsonValue> }`（getter：`code()`, `layer()`, `retryable()`, `message()`, `details()`）：

- Provider handler 可用构造函数：`invalid_argument`、`execution_failed`、`cancelled`、`internal`（另有 `unsupported_operation` 宿主用）。
  `layer` / `retryable` 每次回查 `kitx_standard::error::lookup_code`，不另存一份错误码表。
- 宿主/运行时还使用：`capability_unavailable`、`version_not_supported`、`contract_mismatch`；`from_kitx(&KitxError)` 保留 code 与 `details.reason`。
- `to_error_object()` 产出 `{code, layer, retryable, message, details?}`（spec/07 形状）；适配器再用 `ErrorCode::parse(code)` 映射成 `KernelError`。
- message 会被规范为单行、≤512 字；空串回退到 code 的稳定短语。

`CatalogEntry` 字段（`to_json()` 给出 camelCase 展示形）：`capability`, `major`, `minor`(契约 minor), `contract_digest`, `summary`, `status`, `provider_id`, `provider_version`, `manifest_digest`（KCJ(manifest) 的 sha256）, `runtime_kind`, `flags`（`test_only`/`deprecated`/`experimental`/`replaced_by`）, `permissions`（契约 permissions，`scope`/`resource?`/`reason?`）, `contract: Arc<ContractDocument>`。

`ContractCatalog::load_standard_dir(root)` 只读 `<root>/samples/contracts/*.contract.json`，按文件名排序加载，用 `kitx_standard::contract::validate_contract_document` 校验（摘要自洽、KTM、errors、examples）；文件名与 `capability@major` 必须一致；同 cap@major 重复摘要一致幂等、不同摘要拒绝。`ContractDocument` 提供 `document()`、`digest()`、`capability()`、`major()`、`minor()`、`status()`、`summary()`、`permissions()`、`validate_request()`、`validate_response()`。

## 3. 注册规则（`ProviderRuntime::register`）

1. `provider.manifest()` 交给 `ProviderManifest::parse`：复用 `kitx_standard::manifest::validate_manifest(doc, &standard)`（校验 schema/必填/枚举、`provides[].contractDigest` 与本地契约逐字一致），再计算 manifest 摘要 `sha256(KCJ(doc))`。
2. 拒绝：当前平台不在 manifest `platform.os/arch`（`lifecycle.unsupported_operation`）；`runtime.kind != "rust-native"`（`lifecycle.unsupported_operation`，M2 只接受宿主编译期绑定的原生实现）。
3. 同一 `provider.id` 只允许一份：仅同 version 同 manifest 摘要的重注册（替换 handler，幂等）；版本或摘要不同 → `invalid_argument` + `details.reason="provider_conflict"`。
4. 任一 `capability@major` 已被其它 Provider 占用 → `invalid_argument` + `reason="binding_conflict"`，整份拒绝（原子：不部分注册）。
5. 逐条确认契约已载入且 digest 与 manifest 一致（兜底）后写目录并重排序。
6. `unregister(provider_id)` 移除该 id 的全部目录条目。

## 4. 执行语义（`execute` / `execute_by_provider`）

1. 找实现：无能力 → `Failed(capability_unavailable)`；有该 capability 但无该 major → `Failed(version_not_supported)` + `reason="major_not_supported"`；`execute_by_provider` 找不到 → `Failed(capability_unavailable)`。
2. 取消预检：`control.is_cancel_requested()` → `Cancelled(cancelled)`，不调用 handler。
3. 输入按契约 `request` 做完整 KTM 校验（`kitx_standard::types::validate_value`）→ 失败 `Failed(invalid_argument)`（保留 reason）。
4. 调用 handler：`catch_unwind` 包住；panic → `Failed(internal)`（不透传 panic payload）；`Err(cancelled)` → `Cancelled`；其它 `Err` → `Failed`。
5. 输出按契约 `response` 校验；不合法 → `Failed(internal)`（实现违约，不得把坏输出当成功）。
6. 取消是请求：输入校验后才进入 handler；handler 在检查点用 `call.check_cancelled()?` 确认。已产出权威结果则照常返回 `Succeeded`（完成优先）。Kernel 负责 `cancelled`/`timed_out` 的最终状态映射与竞态。
7. 期限、幂等、父子预算、审批、并发排队**不在本运行时**；由 Kernel/Node 在调用它之前/之后处理。

## 5. Kernel 适配（`kitx-provider-kernel-adapter`）

```rust
pub fn register_builtins(kernel: &Kernel, standard: &Standard) -> Result<Arc<ProviderRuntime>, KernelError>;
pub fn register_runtime(kernel: &Kernel, runtime: &Arc<ProviderRuntime>) -> Result<Vec<ProviderDescriptor>, KernelError>;
pub fn register_provider(kernel: &Kernel, runtime: &Arc<ProviderRuntime>, provider_id: &str) -> Result<ProviderDescriptor, KernelError>;
pub fn register_installed_provider(kernel: &Kernel, runtime: &Arc<ProviderRuntime>, manifest: JsonValue) -> Result<ProviderDescriptor, KernelError>;
pub fn descriptor_of(registered: &RegisteredProvider) -> ProviderDescriptor;
pub fn to_kernel_error(error: &ProviderError) -> KernelError;
pub struct KernelProviderAdapter; // impl kitx_kernel::Provider; new(runtime, provider_id)
```

- 组合根启动：`let standard = Standard::from_env(); kernel.load_standard_contracts(&standard)?; let runtime = kitx_provider_kernel_adapter::register_builtins(&kernel, &standard)?;`（本 crate 只注册内建 `kitx.system.info@1`；示例 greet 不预注册）。
- 安装示例后：见 `clients/cli/src/providers.rs`；内核调用 `register_installed_provider(&kernel, &runtime, manifest_json)`。manifest_json 来自安装回执 `installDir.join(providers[].manifestPath)` 的 `provider-manifest.json`，用 `kitx_standard::json::parse_json` 解析。
- `descriptor_of`：`id = provider.id`，`version = provider.version`，`package_digest = distribution.packageDigest`（in_repo/builtin 为 None），`capabilities = [{capability, major, contractDigest}]`，`test_only = flags.testOnly`。
- `KernelProviderAdapter::invoke`：只投递到该 adapter 的 `provider_id`；`KernelCancel(&CallControl)` 直接实现 `CancelSignal`（借用查询，不克隆、不起线程）；`ProviderOutcome` → `Ok(output)` 或 `Err(KernelError)`（`ErrorCode::parse`，保留 details）。
- 前置：Kernel 已经 `load_standard_contracts(&standard)`；否则 `register_provider` 会因找不到契约报 `capability_unavailable`。
- 适配层错误：`register_builtins`/`register_provider` 把 `ProviderError` 映射成 `KernelError`（`ErrorCode::parse` 失败归 `internal`）。

## 6. 后续系统能力插槽（占位，不伪造可用）

`Provider` trait + manifest 提供的就是最小插槽：新系统能力 = 在 `standard/samples/contracts/` 落正式契约 → 在 `runtime/providers` 实现 `Provider` + 写 manifest → 在 `register_builtins` 注册。当前**未实现、未注册、不可调用**的规划见 `runtime/providers/README.md §4`。

## 7. 已知限制 / 未验证

- **未编译、未运行测试**（本轮禁编译）。仅做过只读 `rustfmt --edition 2021` 语法解析（exit 0）和 Node 独立摘要复算；类型/借用错误仍可能在首次 `cargo check` 暴露。
- M2 只执行 in-process `rust-native`；没有动态库/WASM/Python 适配器。
- 仅按 manifest 的 `platform.os/arch` 做平台过滤；**不强制执行** `trust.level` 隔离（示例声明 `trusted`/`isolated` 是 manifest 元数据，`isolated` 的进程隔离不在 M2 Provider Runtime 落地范围内）。
- `ProviderManifest::parse` 依赖磁盘上的 `Standard` 契约目录（`validate_manifest` 的设计）；不在标准目录里的临时契约无法通过注册校验（Kernel 的 `register_contract` 可单独注册，但本运行时目录需另行扩展）。
- `register` 把 `provider_id` 当作唯一槽位（同 id 不同版本不支持共存）；`capability@major` 只允许一个 active Provider（与 Kernel 的 M2 规则一致，不实现 standby）。
- 没有超时/deadline 计时（由 Node/Kernel 通过 `CallControl`/期限处理）；`CancelSignal` 只有布尔查询，无 wait/通知原语。
- 没有 test-only 长时/失败能力：取消仅在调用前/检查点验证；M2 验收的权限拒绝/取消/错误主要由 Kernel/Node/Governance 覆盖。
- `hello-kitx` 绑定目前是唯一硬编码的 compiled entry；未知 runtime/entry → `lifecycle.unsupported_operation`。
- `ProviderRuntime::new` 读取标准契约目录的 IO 错误与校验错误 message 不含绝对路径；标准校验器透传消息由 `kitx-standard` 产生。
