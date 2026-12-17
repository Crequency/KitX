//! 授权钩子：判定 + 授权租约（完成回调）。
//!
//! 默认策略是**拒绝一切调用**（`DenyAllAuthorizer`）：嵌入方必须显式安装
//! `GovernanceAuthorizer`（CLI 组合根已安装）或明确选择测试用 `AllowAllAuthorizer`。
//!
//! 授权分两条路径：
//! - 执行路径 `authorize`：占用额度并返回 `AuthorizationLease`；Kernel 在调用终态
//!   （成功/失败/取消/超时/unknown）调用 `complete`，由租约内的完成回调释放并发槽。
//! - 幂等重放路径 `authorize_replay`：只读判定（不占额度、不重复计费），撤销/拒绝仍生效。

use crate::contract::ContractEntry;
use crate::error::{ErrorCode, KernelError};
use crate::model::InvocationRequest;
use crate::util::{string_array, Obj};

/// 父调用授权范围快照（spec/06 §9、spec/09 §5.1 的衰减输入）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParentAuthorization {
    /// 父调用可用的能力模式（授权侧语法，如 `kitx.image.*`）。
    pub allowed_capabilities: Vec<String>,
    pub major: u32,
    /// 父调用剩余可用的资源模式字符串（`kind:pattern`，如 `media:image/*`）。
    pub resources: Vec<String>,
    /// 父授权到期时刻（Unix 毫秒）。
    pub expires_at_unix_ms: Option<u64>,
    pub remaining_calls: u64,
    pub remaining_bytes: u64,
    pub remaining_cost_units: u64,
}

impl ParentAuthorization {
    pub fn new(allowed_capabilities: Vec<String>, major: u32, resources: Vec<String>) -> Self {
        Self {
            allowed_capabilities,
            major,
            resources,
            expires_at_unix_ms: None,
            remaining_calls: 0,
            remaining_bytes: 0,
            remaining_cost_units: 0,
        }
    }

    pub fn with_expires_at_unix_ms(mut self, expires_at_unix_ms: Option<u64>) -> Self {
        self.expires_at_unix_ms = expires_at_unix_ms;
        self
    }

    pub fn with_remaining(mut self, calls: u64, bytes: u64, cost_units: u64) -> Self {
        self.remaining_calls = calls;
        self.remaining_bytes = bytes;
        self.remaining_cost_units = cost_units;
        self
    }
}

/// 授权租约：Kernel 在调用终态调用 `Authorizer::complete`。
///
/// 完成回调只执行一次；`Drop` 也会执行（Kernel 在 panic/提前返回时不会泄漏并发槽）。
pub struct AuthorizationLease {
    parent: Option<ParentAuthorization>,
    on_complete: Option<Box<dyn FnOnce() + Send>>,
}

impl Default for AuthorizationLease {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthorizationLease {
    pub fn new() -> Self {
        Self {
            parent: None,
            on_complete: None,
        }
    }

    pub fn with_parent(mut self, parent: ParentAuthorization) -> Self {
        self.parent = Some(parent);
        self
    }

    /// 完成动作（释放并发槽/未用量）。需 `Send`，因为调用线程可能不同于创建线程。
    pub fn on_complete<F: FnOnce() + Send + 'static>(mut self, action: F) -> Self {
        self.on_complete = Some(Box::new(action));
        self
    }

    pub fn parent(&self) -> Option<&ParentAuthorization> {
        self.parent.as_ref()
    }

    /// 立即执行完成动作（幂等；后续 `complete`/`Drop` 不再执行）。
    pub fn finish(&mut self) {
        if let Some(action) = self.on_complete.take() {
            action();
        }
    }
}

impl Drop for AuthorizationLease {
    fn drop(&mut self) {
        self.finish();
    }
}

impl std::fmt::Debug for AuthorizationLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorizationLease")
            .field("parent", &self.parent)
            .field("has_completion", &self.on_complete.is_some())
            .finish()
    }
}

/// 授权器。Kernel 在 Provider 执行前调用；实现必须线程安全。
pub trait Authorizer: Send + Sync {
    /// 幂等重放路径的只读判定：不得占用额度/并发槽；Err 即拒绝重放。
    fn authorize_replay(
        &self,
        request: &InvocationRequest,
        contract: &ContractEntry,
        parent: Option<&ParentAuthorization>,
    ) -> Result<(), KernelError>;

    /// 执行路径：判定并占用额度。`bytes`/`cost_units` 是本次调用预计占用量（M2 取请求预算）。
    fn authorize(
        &self,
        request: &InvocationRequest,
        contract: &ContractEntry,
        parent: Option<&ParentAuthorization>,
        bytes: u64,
        cost_units: u64,
    ) -> Result<AuthorizationLease, KernelError>;

    /// 完成租约（释放并发槽；幂等）。默认执行租约内部回调。
    fn complete(&self, mut lease: AuthorizationLease) {
        lease.finish();
    }
}

/// 默认授权策略：没有安装任何授权器时拒绝一切调用（不因 `permissions=[]` 而放行）。
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllAuthorizer;

impl Authorizer for DenyAllAuthorizer {
    fn authorize_replay(
        &self,
        _request: &InvocationRequest,
        contract: &ContractEntry,
        _parent: Option<&ParentAuthorization>,
    ) -> Result<(), KernelError> {
        Err(no_authorizer_error(contract))
    }

    fn authorize(
        &self,
        _request: &InvocationRequest,
        contract: &ContractEntry,
        _parent: Option<&ParentAuthorization>,
        _bytes: u64,
        _cost_units: u64,
    ) -> Result<AuthorizationLease, KernelError> {
        Err(no_authorizer_error(contract))
    }
}

fn no_authorizer_error(contract: &ContractEntry) -> KernelError {
    KernelError::new(
        ErrorCode::PERMISSION_DENIED,
        format!(
            "no authorizer is installed on this node; refusing {}@{}",
            contract.capability, contract.major
        ),
    )
    .with_details(
        Obj::new()
            .value("missing", string_array(&contract.permission_scopes()))
            .build(),
    )
}

/// 遗留策略：无 permissions 的契约放行、有 permissions 的拒绝。
/// 不再作为 Kernel 默认；仅为需要该语义的嵌入方/测试保留。
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyUnlessNoPermissions;

impl Authorizer for DenyUnlessNoPermissions {
    fn authorize_replay(
        &self,
        request: &InvocationRequest,
        contract: &ContractEntry,
        _parent: Option<&ParentAuthorization>,
    ) -> Result<(), KernelError> {
        self.authorize(request, contract, _parent, 0, 0)
            .map(|lease| drop(lease))
    }

    fn authorize(
        &self,
        _request: &InvocationRequest,
        contract: &ContractEntry,
        _parent: Option<&ParentAuthorization>,
        _bytes: u64,
        _cost_units: u64,
    ) -> Result<AuthorizationLease, KernelError> {
        if contract.permissions.is_empty() {
            return Ok(AuthorizationLease::new());
        }
        let missing = string_array(&contract.permission_scopes());
        Err(KernelError::new(
            ErrorCode::PERMISSION_DENIED,
            format!(
                "no authorizer is installed for {}@{} which requires permissions",
                contract.capability, contract.major
            ),
        )
        .with_details(Obj::new().value("missing", missing).build()))
    }
}

/// 显式放行所有调用。只应用于测试或明确无权限的路径；生产路径应安装 governance 适配器。
#[derive(Clone, Copy, Debug, Default)]
pub struct AllowAllAuthorizer;

impl Authorizer for AllowAllAuthorizer {
    fn authorize_replay(
        &self,
        _request: &InvocationRequest,
        _contract: &ContractEntry,
        _parent: Option<&ParentAuthorization>,
    ) -> Result<(), KernelError> {
        Ok(())
    }

    fn authorize(
        &self,
        _request: &InvocationRequest,
        _contract: &ContractEntry,
        _parent: Option<&ParentAuthorization>,
        _bytes: u64,
        _cost_units: u64,
    ) -> Result<AuthorizationLease, KernelError> {
        Ok(AuthorizationLease::new())
    }
}
