//! KitX M2 · Provider Runtime → Kernel 的薄适配层（组合根组件）。
//!
//! 依赖方向：本 crate → `kitx-kernel` + `kitx-provider-runtime` + `kitx-builtin-providers`；
//! `kitx-provider-runtime` 自身仍然不依赖 Kernel（避免环）。
//!
//! 职责：
//! - 将 `ProviderRuntime::providers()` 的 manifest 视图映射成 `kitx_kernel::ProviderDescriptor`：
//!   `id`, `version`, `package_digest = provider.distribution.packageDigest`, `test_only = flags.testOnly`,
//!   `capabilities = [{capability, major, contractDigest}]`；
//! - 为每个 Provider 生成一个 `kitx_kernel::Provider` 适配器，invoke 时只投递到该 Provider：
//!   `Kernel CallControl → CancelSignal` 的直接借用适配（无线程、无轮询）；
//!   `ProviderOutcome → Ok(JsonValue) / Err(KernelError)`（保留 code/details，code 由 Kernel 的码表解析）。

#![forbid(unsafe_code)]

use std::sync::Arc;

use kitx_kernel::{
    CallControl as KernelCallControl, CapabilityClaim, ErrorCode, JsonValue, Kernel, KernelError,
    Provider as KernelProvider, ProviderCall as KernelProviderCall, ProviderDescriptor,
};
use kitx_provider_runtime::{CancelSignal, ProviderOutcome, RegisteredProvider};

pub use kitx_provider_runtime::{CallControl, ProviderError, ProviderRuntime};

/// 由本 crate 提供给组合根的便捷重导出：标准目录类型。
pub use kitx_standard::contract::Standard;

/// 把一个 `ProviderRuntime` 中某个 Provider 的目录条目映射成 Kernel 需要的自述。
pub fn descriptor_of(registered: &RegisteredProvider) -> ProviderDescriptor {
    let manifest = registered.manifest();
    ProviderDescriptor {
        id: manifest.id().to_string(),
        version: manifest.version().to_string(),
        package_digest: manifest.package_digest().map(str::to_string),
        capabilities: registered
            .entries()
            .iter()
            .map(|entry| CapabilityClaim {
                capability: entry.capability.clone(),
                major: entry.major,
                contract_digest: entry.contract_digest.clone(),
            })
            .collect(),
        test_only: manifest.test_only(),
    }
}

/// 把 Provider Runtime 的结构化错误映射为 Kernel 错误（保留 code 与 details）。
pub fn to_kernel_error(error: &ProviderError) -> KernelError {
    let code = ErrorCode::parse(error.code()).unwrap_or(ErrorCode::INTERNAL);
    let mut converted = KernelError::new(code, error.message().to_string());
    if let Some(details) = error.details() {
        converted = converted.with_details(details.clone());
    }
    converted
}

/// 借用 Kernel `CallControl` 取消标志的零成本 `CancelSignal` 适配（不克隆状态、不需要线程）。
struct KernelCancel<'a>(&'a KernelCallControl);

impl CancelSignal for KernelCancel<'_> {
    fn is_cancel_requested(&self) -> bool {
        self.0.is_cancel_requested()
    }
}

/// 单个 Provider 的 Kernel 适配器：descriptor 来自 runtime 的 manifest 视图；
/// invoke 固定投递到 `provider_id`，不会路由到别的实现。
pub struct KernelProviderAdapter {
    runtime: Arc<ProviderRuntime>,
    provider_id: String,
    descriptor: ProviderDescriptor,
}

impl KernelProviderAdapter {
    pub fn new(runtime: Arc<ProviderRuntime>, provider_id: &str) -> Result<Self, ProviderError> {
        let registered = runtime.provider(provider_id).ok_or_else(|| {
            ProviderError::capability_unavailable(format!(
                "provider {} is not registered in the runtime",
                provider_id
            ))
        })?;
        Ok(Self {
            descriptor: descriptor_of(registered.as_ref()),
            runtime,
            provider_id: provider_id.to_string(),
        })
    }

    pub fn provider_id(&self) -> &str {
        &self.provider_id
    }

    pub fn runtime(&self) -> &Arc<ProviderRuntime> {
        &self.runtime
    }
}

impl KernelProvider for KernelProviderAdapter {
    fn descriptor(&self) -> ProviderDescriptor {
        self.descriptor.clone()
    }

    fn invoke(&self, call: KernelProviderCall<'_>) -> Result<JsonValue, KernelError> {
        let request = call.request;
        let cancel = KernelCancel(call.control);
        let outcome = self.runtime.execute_by_provider(
            &self.provider_id,
            request.capability.as_str(),
            request.major,
            &request.input,
            &cancel,
        );
        match outcome {
            ProviderOutcome::Succeeded { output } => Ok(output),
            ProviderOutcome::Failed { error } | ProviderOutcome::Cancelled { error } => {
                Err(to_kernel_error(&error))
            }
        }
    }
}

/// 把 runtime 中当前全部 Provider 注册进 Kernel（首次组合用）；返回 Kernel 认定的 descriptor。
/// 同 `provider.id` 的再次注册由 Kernel 替换旧实现；与其它 Provider 的 `capability@major` 冲突则报错。
pub fn register_runtime(
    kernel: &Kernel,
    runtime: &Arc<ProviderRuntime>,
) -> Result<Vec<ProviderDescriptor>, KernelError> {
    let mut descriptors = Vec::new();
    for registered in runtime.providers() {
        let adapter = KernelProviderAdapter::new(Arc::clone(runtime), registered.provider_id())
            .map_err(|error| to_kernel_error(&error))?;
        descriptors.push(kernel.register_provider(Arc::new(adapter))?);
    }
    Ok(descriptors)
}

/// 只把某个 `provider_id` 注册进 Kernel（KXP 安装后热注册单个 Provider 用）。
pub fn register_provider(
    kernel: &Kernel,
    runtime: &Arc<ProviderRuntime>,
    provider_id: &str,
) -> Result<ProviderDescriptor, KernelError> {
    let adapter = KernelProviderAdapter::new(Arc::clone(runtime), provider_id)
        .map_err(|error| to_kernel_error(&error))?;
    kernel.register_provider(Arc::new(adapter))
}

/// 一步启动内建：新建 runtime、注册内建 system.info、注册进 Kernel，并返回 runtime 供后续安装绑定。
///
/// 前置：`kernel.load_standard_contracts(standard)` 已经执行（Kernel 自己的 ContractCatalog 要能解析契约）。
pub fn register_builtins(
    kernel: &Kernel,
    standard: &Standard,
) -> Result<Arc<ProviderRuntime>, KernelError> {
    let runtime = ProviderRuntime::new(standard).map_err(|error| to_kernel_error(&error))?;
    kitx_builtin_providers::register_builtins(&runtime).map_err(|error| to_kernel_error(&error))?;
    let runtime = Arc::new(runtime);
    register_runtime(kernel, &runtime)?;
    Ok(runtime)
}

/// KXP 安装后的一步注册：绑定已安装 manifest 到宿主编译期实现 → runtime.register 校验 manifest/契约摘要
/// → 作为 kernel::Provider 注册。`manifest` 为安装回执 `installDir.join(manifestPath)` 解析出的
/// `kitx.provider-manifest/1` 文档。
pub fn register_installed_provider(
    kernel: &Kernel,
    runtime: &Arc<ProviderRuntime>,
    manifest: JsonValue,
) -> Result<ProviderDescriptor, KernelError> {
    let provider = kitx_builtin_providers::bind_installed_provider(manifest)
        .map_err(|error| to_kernel_error(&error))?;
    let entries = runtime
        .register(provider)
        .map_err(|error| to_kernel_error(&error))?;
    let provider_id = entries
        .first()
        .map(|entry| entry.provider_id.clone())
        .ok_or_else(|| {
            KernelError::new(
                ErrorCode::INVALID_ARGUMENT,
                "installed provider manifest does not declare any capability",
            )
        })?;
    register_provider(kernel, runtime, &provider_id)
}
