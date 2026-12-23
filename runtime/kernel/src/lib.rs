//! KitX Kernel（M2 单机内核）：Invocation 状态机、统一错误模型、能力目录与路由。
//!
//! - 复用 `kitx_standard`（M1 标准 Rust 参考实现）的 JSON、契约校验、KTM 校验、KCJ 摘要与错误码表。
//! - 公开接口约定见仓库外 relaunch 记录 `m2-kernel-core.md` §1（不随仓库分发）。
//! - 只做单机内存实现：线程/定时器/传输/持久化/审批 broker 归 Node 或 M3+。

#![forbid(unsafe_code)]

mod authorizer;
mod contract;
mod control;
mod error;
mod id;
mod kernel;
mod model;
mod provider;
mod state;
mod time;
mod util;

pub use authorizer::{
    AllowAllAuthorizer, AuthorizationLease, Authorizer, DenyAllAuthorizer, DenyUnlessNoPermissions,
    ParentAuthorization,
};
pub use contract::{
    Approval, Cancellation, CatalogueEntry, Concurrency, ContractCatalog, ContractEntry,
    ContractSemantics, ContractStatus, Cost, Effects, Idempotency, PermissionRequirement, Restore,
};
pub use control::{CallControl, ControlWait};
pub use error::{ErrorCode, ErrorLayer, ErrorObject, KernelError};
pub use id::{is_valid_invocation_id, InvocationId};
pub use kernel::{Kernel, ReconciledOutcome, DEFAULT_NODE_ID};
pub use model::{
    status_for_error_code, Binding, BindingPolicy, BindingRequest, Budget, CancelReason,
    CancelResult, InvocationRequest, InvocationResult, InvocationSnapshot, Principal,
    PrincipalKind, Timing, DEFAULT_IDEMPOTENCY_RETENTION_MS, MIN_IDEMPOTENCY_RETENTION_MS,
    PROTOCOL_VERSION, UNBOUND_PROVIDER_ID, ZERO_DIGEST,
};
pub use provider::{CapabilityClaim, Provider, ProviderCall, ProviderDescriptor};
pub use state::{InvocationStateMachine, InvocationStatus};

/// M1 标准参考实现（`kitx_standard::json::JsonValue` 等）。
pub use kitx_standard;
pub use kitx_standard::json::JsonValue;

/// 本 Kernel 实施的标准版本。
pub const STANDARD_VERSION: &str = kitx_standard::STANDARD_VERSION;
