//! KitX M2 Governance & Resource（crate 名 kitx-governance）。
//!
//! 范围：
//! - Principal / Grant 判定：spec/09 §5 的七步算法（可执行子集）、§5.1 子调用衰减、
//!   §6 撤销与不复活、§4 约束（expiresAt / maxCalls / maxConcurrency / maxBytes /
//!   costUnits / timeWindow / requireApproval）以及审批挑战的最小闭环；
//! - ResourceRef 最小资源管理：spec/08 的发布/查找/读取检查/租约/续租/释放/Pin/撤销/
//!   过期检查/GC 与 SHA-256 摘要校验；
//! - 审计：每次判定一条 AuditRecord（无输入原文）；
//! - 隔离测试身份 IsolatedIdentity。
//!
//! 不依赖第三方 crate；不编译/不运行由 M2 后续 CI 排期负责。
//! 时间统一为 Unix epoch 毫秒（i64，UTC）；wire 的 RFC3339 换算由适配层负责。

#![forbid(unsafe_code)]

pub mod audit;
pub mod authorizer;
pub mod error;
pub mod grant;
pub mod identity;
#[cfg(feature = "kernel-adapter")]
pub mod kernel_adapter;
pub mod pattern;
pub mod principal;
pub mod resource;
pub mod sha256;

pub use audit::{AuditDecision, AuditRecord};
pub use authorizer::{
    ApprovalChallenge, ApprovalContext, ApprovalContextFilter, Authorization,
    AuthorizationDecision, AuthorizeRequest, Authorizer, Effects, ParentScope, PreviewDecision,
    TimeContext, APPROVAL_TTL_MS,
};
pub use error::{ErrorCode, ErrorDetails, GovernanceError, Limit, LimitValue};
pub use grant::{Constraints, Grant, GrantStore, RevokeOutcome, TimeWindow, UsageSnapshot};
pub use identity::{IsolatedIdentity, TEST_IDENTITY_ENV, TEST_IDENTITY_PREFIX};
pub use pattern::{
    capability_pattern_matches, normalize_path, path_glob_matches, path_pattern_covers,
    validate_capability_name, validate_capability_pattern, ResourceKind, ResourcePattern,
};
pub use principal::{Principal, PrincipalKey, PrincipalKind};
pub use resource::{
    Lease, LeasePolicy, LeaseRequest, ResourceAccess, ResourceKey, ResourceOwner, ResourceRecord,
    ResourceRef, ResourceStore, StorageHint, StorageKind,
};

/// 本 crate 对应的 M2 模块版本。
pub const GOVERNANCE_VERSION: &str = "0.1.0-m2";

/// 当前 Unix 时间（毫秒）。仅作为便捷包装；所有 API 都接受显式 now_ms，便于测试。
pub fn now_unix_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}
