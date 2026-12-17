//! KitX M2 · Provider Runtime（纯执行后端，**不依赖 `kitx-kernel`**）。
//!
//! 职责：
//! - 从 `standard/samples/contracts/` 载入/校验契约（[`ContractCatalog`]）；
//! - 校验并注册 `kitx.provider-manifest/1`（[`ProviderManifest`]、[`ProviderRuntime::register`]）；
//! - 通过 [`Provider`] trait 调用原生 in-process handler，做入参/出参 KTM 校验、协作取消、
//!   panic → `internal` 隔离与 spec/07 形状的 [`ProviderError`] 映射；
//! - 暴露 [`CatalogEntry`] 供 Kernel 适配层构造 `ProviderDescriptor`。
//!
//! 不负责：Invocation 状态机/结果信封/路由/Grant/幂等/期限（归 Kernel 与 Node）。
//! 组合根通过 `kitx-provider-kernel-adapter`（`runtime/provider/kernel-adapter`）把本运行时
//! 接入 `kitx_kernel::Provider`；本 crate 本身只依赖 `kitx-standard`。
//!
//! 最小用法：
//! ```ignore
//! let mut cycles = 0; // 伪代码：
//! let runtime = kitx_provider_runtime::ProviderRuntime::new(&kitx_standard::contract::Standard::from_env())?;
//! kitx_builtin_providers::register_builtins(&runtime)?;
//! let outcome = runtime.execute("kitx.system.info", 1, &input, &kitx_provider_runtime::CallControl::new());
//! ```

#![forbid(unsafe_code)]

mod control;
mod error;
mod manifest;
mod runtime;
mod store;
mod util;

pub use control::{CallControl, CancelSignal, FnCancelSignal};
pub use error::ProviderError;
pub use manifest::{
    current_arch, current_os, ManifestFlags, ManifestProvide, PermissionRequirement,
    ProviderManifest,
};
pub use runtime::{
    CatalogEntry, Provider, ProviderCall, ProviderOutcome, ProviderRuntime, RegisteredProvider,
};
pub use store::{ContractCatalog, ContractDocument};

/// 本 crate（Provider Runtime）的版本；与契约主版本、Provider 版本无关。
pub const PROVIDER_RUNTIME_VERSION: &str = "0.1.0-m2";
