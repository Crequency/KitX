# runtime/provider/kernel-adapter · Provider Runtime ↔ Kernel 薄适配（M2）

> package `kitx-provider-kernel-adapter` / lib `kitx_provider_kernel_adapter`；依赖 `kitx-kernel`、`kitx-provider-runtime`、`kitx-builtin-providers`、`kitx-standard`。
> 由 m2-provider-runtime 落码；组合根（`clients/cli`）用它而不重复写适配。

## 对外

```rust
use kitx_provider_kernel_adapter as adapter;
let standard = kitx_standard::contract::Standard::from_env();
let kernel = kitx_kernel::Kernel::new("node-local");
kernel.load_standard_contracts(&standard)?;
let runtime = adapter::register_builtins(&kernel, &standard)?; // Arc<ProviderRuntime>，已注册 kitx.builtin.system（system.info@1）
// KXP 安装后（manifest 来自 installDir.join(manifestPath)）：
let manifest: kitx_standard::json::JsonValue = /* parse_json(...) */;
let descriptor = adapter::register_installed_provider(&kernel, &runtime, manifest)?; // kitx.example.hello-kitx 0.2.0-m2
```

- `register_builtins` 只注册 `kitx.system.info@1`；`kitx.example.hello-kitx` 示例不预注册，等安装后绑定。
- `register_installed_provider`：`kitx_builtin_providers::bind_installed_provider(manifest)` → `runtime.register(provider)`（manifest 第二次校验/摘要比对）→ 作为 `kitx_kernel::Provider` 注册。
- `KernelProviderAdapter` 每个 Provider 一个：descriptor 由 `RegisteredProvider` 映射；invoke 只投递到该 provider_id，取消通过借用 `CallControl` 的 `CancelSignal` 适配。
- `to_kernel_error`：`ErrorCode::parse(ProviderError.code)` → `KernelError::new` + details；未知码归 `internal`。
- 前置：Kernel 必须先 `load_standard_contracts(standard)`（或其 catalog 已包含被注册契约）。若 Kernel 的 Authorizer 默认拒绝无权限契约，请按 governance/ipc 的方式授权；system.info 的 `permissions=[]`。

详见 `runtime/provider/README.md` 与记录 `records/m2-provider-runtime.md`。
