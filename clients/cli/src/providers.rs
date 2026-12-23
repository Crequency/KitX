//! 组合根里的 Provider Runtime ↔ Kernel 装配。
//!
//! kernel 适配由 m2-provider-runtime 的 `kitx-provider-kernel-adapter` 提供，
//! 本文件集中组合根的全部 Provider 调用点。

use std::sync::Arc;

use kitx_kernel::{Kernel, KernelError};
use kitx_provider_runtime::ProviderRuntime;
use kitx_standard::contract::Standard;
use kitx_standard::json::JsonValue;

/// 建立 ProviderRuntime、注册内建 `kitx.system.info@1`，并把它们注册进 Kernel。
///
/// 前置：`kernel.load_standard_contracts(&standard)` 已执行。
/// 返回的 runtime 句柄用于后续安装 Provider 的热注册。
pub fn register_builtins(
    kernel: &Kernel,
    standard: &Standard,
) -> Result<Arc<ProviderRuntime>, KernelError> {
    kitx_provider_kernel_adapter::register_builtins(kernel, standard)
}

/// 绑定并注册一个**已安装** Provider 的 manifest（`kitx.provider-manifest/1` 文档）。
///
/// 一步函数内部：`kitx_builtin_providers::bind_installed_provider(manifest)`
/// （只识别宿主已编译的 runtime.kind=rust-native / entry=hello_kitx_provider /
/// provider.id=kitx.example.hello-kitx）→ `runtime.register(provider)` → 注册进 Kernel。
pub fn register_installed_manifest(
    kernel: &Kernel,
    runtime: &Arc<ProviderRuntime>,
    manifest: &JsonValue,
) -> Result<bool, KernelError> {
    kitx_provider_kernel_adapter::register_installed_provider(kernel, runtime, manifest.clone())?;
    Ok(true)
}
