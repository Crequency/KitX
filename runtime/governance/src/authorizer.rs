//! spec/09 §5 的七步授权判定（可执行子集）、§5.1 子调用衰减、§6 撤销与审批挑战。
//!
//! 设计：
//! - 判定与用量计数在同一把 GrantStore 写锁内完成（并发安全）；所有时间由调用方传入
//!   now_ms（Unix epoch 毫秒），便于确定性测试。
//! - M2 最小实现要求**同一个 Grant** 覆盖全部能力与资源要求；多 Grant 并集留待 M3。
//! - §5 第 7 步“撤销新鲜度”：本进程内 GrantStore 是权威状态而非缓存，因此新鲜度恒成立；
//!   跨设备缓存复核留待 M3。effects 仍被记录与用于审计。
//! - 时区：缺省使用请求内的本地偏移 TimeContext（缺省 UTC）；支持 UTC、固定偏移写法与
//!   一组无夏令时的常见 IANA 名。其余 IANA 名要求 TimeContext 声明同名并给出偏移，否则
//!   失败关闭（拒绝），不猜测夏令时。

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use crate::audit::{AuditDecision, AuditRecord};
use crate::error::{ErrorCode, GovernanceError};
use crate::grant::{
    expired_denial, Constraints, Grant, GrantStore, RevokeOutcome, StoreInner, TimeWindow,
};
use crate::pattern::{
    capability_pattern_matches, validate_capability_name, validate_resource_pattern,
    ResourcePattern,
};
use crate::principal::{Principal, PrincipalKey};

/// 审批挑战的默认有效期（5 分钟，M2 内存态）。
pub const APPROVAL_TTL_MS: i64 = 300_000;

/// 契约 semantics.effects（spec/04）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Effects {
    Pure,
    Reads,
    Writes,
    External,
    Destructive,
}

impl Effects {
    pub fn as_str(self) -> &'static str {
        match self {
            Effects::Pure => "pure",
            Effects::Reads => "reads",
            Effects::Writes => "writes",
            Effects::External => "external",
            Effects::Destructive => "destructive",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "pure" => Some(Effects::Pure),
            "reads" => Some(Effects::Reads),
            "writes" => Some(Effects::Writes),
            "external" => Some(Effects::External),
            "destructive" => Some(Effects::Destructive),
            _ => None,
        }
    }

    /// 高风险：涉及外部副作用或破坏性操作（§5 第 7 步的在线复核对象）。
    pub fn is_high_risk(self) -> bool {
        matches!(self, Effects::External | Effects::Destructive)
    }
}

/// 宿主本地时间上下文：为缺省时区/未知 IANA 名提供偏移（分钟，东为正）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeContext {
    pub utc_offset_minutes: i32,
    pub time_zone: Option<String>,
}

/// 父调用剩余范围（§5.1）。子调用必须被它覆盖，否则 permission.scope_exceeded。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentScope {
    /// 父调用可用的能力模式（授权侧语法）。
    pub allowed_capabilities: Vec<String>,
    pub major: u32,
    /// 父调用剩余可用资源模式。
    pub resources: Vec<ResourcePattern>,
    /// 父授权到期时刻（epoch ms）。
    pub expires_at: Option<i64>,
    /// 剩余子调用额度；默认 0（与 spec/06 §7.2 budget 缺省一致）。
    pub remaining_calls: u64,
    pub remaining_bytes: u64,
    pub remaining_cost_units: u64,
}

impl ParentScope {
    pub fn new(
        allowed_capabilities: Vec<String>,
        major: u32,
        resources: Vec<ResourcePattern>,
    ) -> Self {
        Self {
            allowed_capabilities,
            major,
            resources,
            expires_at: None,
            remaining_calls: 0,
            remaining_bytes: 0,
            remaining_cost_units: 0,
        }
    }

    pub fn with_expires_at(mut self, expires_at: i64) -> Self {
        self.expires_at = Some(expires_at);
        self
    }

    pub fn with_remaining_calls(mut self, remaining_calls: u64) -> Self {
        self.remaining_calls = remaining_calls;
        self
    }

    pub fn with_remaining_bytes(mut self, remaining_bytes: u64) -> Self {
        self.remaining_bytes = remaining_bytes;
        self
    }

    pub fn with_remaining_cost_units(mut self, remaining_cost_units: u64) -> Self {
        self.remaining_cost_units = remaining_cost_units;
        self
    }
}

/// 授权请求。资源是契约声明的“资源模式要求”（如 path:~/Documents/**）。
#[derive(Clone, Debug)]
pub struct AuthorizeRequest {
    pub principal: Principal,
    pub capability: String,
    pub major: u32,
    pub resources: Vec<ResourcePattern>,
    pub effects: Effects,
    /// 契约 approval=required。
    pub contract_requires_approval: bool,
    pub parent: Option<ParentScope>,
    /// 本次调用预计消耗的资源传输字节（计入 Grant.maxBytes 与父剩余预算）。
    pub bytes: u64,
    /// 本次调用预计消耗的计费单位（计入 Grant.costUnits 与父剩余预算）。
    pub cost_units: u64,
    /// 宿主本地时区上下文（只影响 timeWindow 判定）。
    pub local_time: Option<TimeContext>,
    /// 输入摘要（如 "sha256:..."）；审计记录，不落输入原文。
    pub input_digest: Option<String>,
    /// 实际执行方/绑定标识（审计用，可选）。
    pub binding: Option<String>,
    // ---- 审批/审计上下文（M4 R7-P2-1）：可选，旧构造不设置时全部为 None ----
    /// 跨段追踪 id（来自 InvocationRequest.trace_id）。
    pub trace_id: Option<String>,
    /// 一次工作流/Agent 运行的 id（由宿主/组合根提供，Kernel 请求本身没有该字段）。
    pub run_id: Option<String>,
    /// 执行节点 id（由宿主/组合根提供）。
    pub node_id: Option<String>,
    /// Kernel 请求关联 id（InvocationRequest.request_id）。
    pub request_id: Option<String>,
    /// 宿主预分配的 invocationId（InvocationRequest.invocation_id，可为 None）。
    pub invocation_id: Option<String>,
}

impl AuthorizeRequest {
    pub fn new(principal: Principal, capability: impl Into<String>, major: u32) -> Self {
        Self {
            principal,
            capability: capability.into(),
            major,
            resources: Vec::new(),
            effects: Effects::Pure,
            contract_requires_approval: false,
            parent: None,
            bytes: 0,
            cost_units: 0,
            local_time: None,
            input_digest: None,
            binding: None,
            trace_id: None,
            run_id: None,
            node_id: None,
            request_id: None,
            invocation_id: None,
        }
    }

    pub fn with_resources(mut self, resources: Vec<ResourcePattern>) -> Self {
        self.resources = resources;
        self
    }

    pub fn with_effects(mut self, effects: Effects) -> Self {
        self.effects = effects;
        self
    }

    pub fn with_contract_requires_approval(mut self, required: bool) -> Self {
        self.contract_requires_approval = required;
        self
    }

    pub fn with_parent(mut self, parent: ParentScope) -> Self {
        self.parent = Some(parent);
        self
    }

    pub fn with_bytes(mut self, bytes: u64) -> Self {
        self.bytes = bytes;
        self
    }

    pub fn with_cost_units(mut self, cost_units: u64) -> Self {
        self.cost_units = cost_units;
        self
    }

    pub fn with_local_time(mut self, context: TimeContext) -> Self {
        self.local_time = Some(context);
        self
    }

    pub fn with_input_digest(mut self, digest: impl Into<String>) -> Self {
        self.input_digest = Some(digest.into());
        self
    }

    pub fn with_binding(mut self, binding: impl Into<String>) -> Self {
        self.binding = Some(binding.into());
        self
    }

    pub fn with_trace_id(mut self, trace_id: impl Into<String>) -> Self {
        self.trace_id = Some(trace_id.into());
        self
    }

    pub fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = Some(run_id.into());
        self
    }

    pub fn with_node_id(mut self, node_id: impl Into<String>) -> Self {
        self.node_id = Some(node_id.into());
        self
    }

    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }

    pub fn with_invocation_id(mut self, invocation_id: impl Into<String>) -> Self {
        self.invocation_id = Some(invocation_id.into());
        self
    }
}

/// 允许凭证：内含占用的额度槽位；调用结束（成功/失败/未执行）必须 complete。
#[derive(Clone, Debug)]
pub struct Authorization {
    reservation_id: u64,
    grant_id: String,
    principal: Principal,
    capability: String,
    major: u32,
    matched_capability_pattern: String,
    matched_resources: Vec<ResourcePattern>,
    expires_at: Option<i64>,
    effects: Effects,
    approved: bool,
    reserved_bytes: u64,
    reserved_cost_units: u64,
}

impl Authorization {
    pub fn reservation_id(&self) -> u64 {
        self.reservation_id
    }

    pub fn grant_id(&self) -> &str {
        &self.grant_id
    }

    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    pub fn capability(&self) -> &str {
        &self.capability
    }

    pub fn major(&self) -> u32 {
        self.major
    }

    pub fn target(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }

    pub fn matched_capability_pattern(&self) -> &str {
        &self.matched_capability_pattern
    }

    /// 对每个请求要求，命中的 Grant 资源模式（顺序与请求一致）。
    pub fn matched_resources(&self) -> &[ResourcePattern] {
        &self.matched_resources
    }

    pub fn expires_at(&self) -> Option<i64> {
        self.expires_at
    }

    pub fn effects(&self) -> Effects {
        self.effects
    }

    pub fn approved(&self) -> bool {
        self.approved
    }

    pub fn reserved_bytes(&self) -> u64 {
        self.reserved_bytes
    }

    pub fn reserved_cost_units(&self) -> u64 {
        self.reserved_cost_units
    }
}

/// 审批挑战的最小上下文（M4 R7-P2-1）：让 CLI/宿主能把卡片绑定到具体运行、节点与主体，
/// 而不是只按 capability 类自动批准。字段全部来自 AuthorizeRequest，缺省为 None / 缺省值。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalContext {
    pub trace_id: Option<String>,
    pub run_id: Option<String>,
    pub node_id: Option<String>,
    pub request_id: Option<String>,
    pub invocation_id: Option<String>,
    /// 本次授权请求的主体（含 onBehalfOf 链；卡片展示/过滤用）。
    pub principal: Principal,
    pub effects: Effects,
    pub input_digest: Option<String>,
    pub binding: Option<String>,
}

impl ApprovalContext {
    fn from_request(request: &AuthorizeRequest) -> Self {
        Self {
            trace_id: request.trace_id.clone(),
            run_id: request.run_id.clone(),
            node_id: request.node_id.clone(),
            request_id: request.request_id.clone(),
            invocation_id: request.invocation_id.clone(),
            principal: request.principal.clone(),
            effects: request.effects,
            input_digest: request.input_digest.clone(),
            binding: request.binding.clone(),
        }
    }

    pub fn trace_id(&self) -> Option<&str> {
        self.trace_id.as_deref()
    }

    pub fn run_id(&self) -> Option<&str> {
        self.run_id.as_deref()
    }

    pub fn node_id(&self) -> Option<&str> {
        self.node_id.as_deref()
    }

    pub fn principal_id(&self) -> &str {
        &self.principal.id
    }

    pub fn belongs_to(&self, filter: &ApprovalContextFilter) -> bool {
        filter.matches(self)
    }
}

/// 审批上下文过滤器：只比较显式设置的字段（None = 不限制该字段）。
/// 供宿主的 governance approval handler / 决议 API 校验“这张卡是否属于本次运行/节点/主体”。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApprovalContextFilter {
    pub run_id: Option<String>,
    pub trace_id: Option<String>,
    pub node_id: Option<String>,
    pub principal_id: Option<String>,
    pub request_id: Option<String>,
}

impl ApprovalContextFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = Some(run_id.into());
        self
    }

    pub fn with_trace_id(mut self, trace_id: impl Into<String>) -> Self {
        self.trace_id = Some(trace_id.into());
        self
    }

    pub fn with_node_id(mut self, node_id: impl Into<String>) -> Self {
        self.node_id = Some(node_id.into());
        self
    }

    pub fn with_principal_id(mut self, principal_id: impl Into<String>) -> Self {
        self.principal_id = Some(principal_id.into());
        self
    }

    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }

    pub fn is_empty(&self) -> bool {
        self.run_id.is_none()
            && self.trace_id.is_none()
            && self.node_id.is_none()
            && self.principal_id.is_none()
            && self.request_id.is_none()
    }

    fn optional_matches(expected: &Option<String>, actual: &Option<String>) -> bool {
        match expected {
            None => true,
            Some(expected) => actual.as_deref() == Some(expected.as_str()),
        }
    }

    /// 显式设置的字段必须逐项相等；未设置的字段不限制。
    pub fn matches(&self, context: &ApprovalContext) -> bool {
        Self::optional_matches(&self.run_id, &context.run_id)
            && Self::optional_matches(&self.trace_id, &context.trace_id)
            && Self::optional_matches(&self.node_id, &context.node_id)
            && Self::optional_matches(&self.principal_id, &Some(context.principal.id.clone()))
            && Self::optional_matches(&self.request_id, &context.request_id)
    }
}

/// requireApproval=true 或契约 approval=required 时返回（不是错误，spec/09 §5 第 6 步）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalChallenge {
    pub approval_id: String,
    pub capability: String,
    pub major: u32,
    pub grant_id: String,
    /// 需要批准的权限/资源范围（capability@major 与 kind:pattern）。
    pub scopes: Vec<String>,
    pub expires_at: i64,
    /// M4 审批上下文：traceId / runId / nodeId / requestId / invocationId / principal / effects /
    /// inputDigest / binding。旧消费方只读原有字段，完全向后兼容。
    pub context: ApprovalContext,
}

impl ApprovalChallenge {
    pub fn trace_id(&self) -> Option<&str> {
        self.context.trace_id()
    }

    pub fn run_id(&self) -> Option<&str> {
        self.context.run_id()
    }

    pub fn node_id(&self) -> Option<&str> {
        self.context.node_id()
    }

    pub fn request_id(&self) -> Option<&str> {
        self.context.request_id.as_deref()
    }

    pub fn invocation_id(&self) -> Option<&str> {
        self.context.invocation_id.as_deref()
    }

    pub fn principal(&self) -> &Principal {
        &self.context.principal
    }

    pub fn principal_id(&self) -> &str {
        self.context.principal_id()
    }

    pub fn effects(&self) -> Effects {
        self.context.effects
    }

    pub fn input_digest(&self) -> Option<&str> {
        self.context.input_digest.as_deref()
    }

    pub fn binding(&self) -> Option<&str> {
        self.context.binding.as_deref()
    }

    /// 这张审批卡是否属于过滤器指定的运行/节点/主体范围。
    pub fn belongs_to(&self, filter: &ApprovalContextFilter) -> bool {
        filter.matches(&self.context)
    }
}

#[derive(Clone, Debug)]
pub enum AuthorizationDecision {
    Allowed(Authorization),
    ApprovalRequired(ApprovalChallenge),
}

impl AuthorizationDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, AuthorizationDecision::Allowed(_))
    }

    pub fn authorization(&self) -> Option<&Authorization> {
        match self {
            AuthorizationDecision::Allowed(authorization) => Some(authorization),
            AuthorizationDecision::ApprovalRequired(_) => None,
        }
    }
}

struct PendingApproval {
    request: AuthorizeRequest,
    grant_id: String,
    expires_at: i64,
}

/// 由 pending / 请求重建审批挑战（不改状态）。用于发起时与按 approval_id 查询时保持一致。
fn challenge_for(
    approval_id: &str,
    request: &AuthorizeRequest,
    grant_id: &str,
    expires_at: i64,
) -> ApprovalChallenge {
    let mut scopes = vec![format!("{}@{}", request.capability, request.major)];
    scopes.extend(request.resources.iter().map(|resource| resource.as_spec()));
    ApprovalChallenge {
        approval_id: approval_id.to_string(),
        capability: request.capability.clone(),
        major: request.major,
        grant_id: grant_id.to_string(),
        scopes,
        expires_at,
        context: ApprovalContext::from_request(request),
    }
}

struct Selection {
    grant_id: String,
    cap_pattern: String,
    matched_resources: Vec<ResourcePattern>,
    requires_approval: bool,
    expires_at: Option<i64>,
}

enum Evaluation {
    Allowed(Authorization),
    NeedsApproval(Selection),
}

/// 授权器：共享一个 GrantStore；持有禁用名单、审批挑战与审计环形缓冲。
pub struct Authorizer {
    store: Arc<GrantStore>,
    disabled: RwLock<HashSet<PrincipalKey>>,
    pending: RwLock<BTreeMap<String, PendingApproval>>,
    audit: RwLock<VecDeque<AuditRecord>>,
    next_reservation: AtomicU64,
    next_approval: AtomicU64,
    audit_capacity: usize,
    path_case_insensitive: bool,
}

impl Authorizer {
    /// 默认按编译目标 OS 的路径语义（Windows 不区分大小写，其它区分），审计容量 1024。
    pub fn new(store: Arc<GrantStore>) -> Self {
        Self {
            store,
            disabled: RwLock::new(HashSet::new()),
            pending: RwLock::new(BTreeMap::new()),
            audit: RwLock::new(VecDeque::new()),
            next_reservation: AtomicU64::new(0),
            next_approval: AtomicU64::new(0),
            audit_capacity: 1024,
            path_case_insensitive: cfg!(windows),
        }
    }

    pub fn with_path_case_insensitive(mut self, value: bool) -> Self {
        self.path_case_insensitive = value;
        self
    }

    pub fn with_audit_capacity(mut self, capacity: usize) -> Self {
        self.audit_capacity = capacity.max(1);
        self
    }

    pub fn store(&self) -> &Arc<GrantStore> {
        &self.store
    }

    pub fn path_case_insensitive(&self) -> bool {
        self.path_case_insensitive
    }

    // ---- 主体禁用（§5 第 1 步） ----

    pub fn disable_principal(&self, principal: &Principal) -> bool {
        self.disabled
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(principal.key())
    }

    pub fn enable_principal(&self, principal: &Principal) -> bool {
        self.disabled
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&principal.key())
    }

    pub fn is_principal_disabled(&self, principal: &Principal) -> bool {
        let disabled = self
            .disabled
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        principal
            .chain()
            .iter()
            .any(|item| disabled.contains(&item.key()))
    }

    // ---- 撤销（§6） ----

    pub fn revoke(&self, grant_id: &str, now_ms: i64) -> bool {
        self.store.revoke(grant_id, now_ms)
    }

    /// 原子撤销结果（见 GrantStore::revoke_with_outcome）；Node 用 NewlyRevoked 唯一写审计。
    pub fn revoke_with_outcome(&self, grant_id: &str, now_ms: i64) -> RevokeOutcome {
        self.store.revoke_with_outcome(grant_id, now_ms)
    }

    // ---- 授权（§5） ----

    /// 判定并（若允许）占用一次调用/并发/字节/费用额度。
    /// 返回 Allowed 后必须在调用结束（含失败/未执行）时调用 complete。
    pub fn authorize(
        &self,
        request: &AuthorizeRequest,
        now_ms: i64,
    ) -> Result<AuthorizationDecision, GovernanceError> {
        self.authorize_inner(request, now_ms, None)
    }

    /// 纯判定：不占用任何额度，也不返回 Allowed 凭证（只返回 allow 或 ApprovalRequired）。
    /// 适用于预检/UI 提示；真正执行前仍必须 authorize。
    pub fn preview(
        &self,
        request: &AuthorizeRequest,
        now_ms: i64,
    ) -> Result<PreviewDecision, GovernanceError> {
        validate_request(request)?;
        if let Some(parent) = &request.parent {
            validate_parent_scope(parent, request, now_ms, self.path_case_insensitive)?;
        }
        let result = self
            .store
            .with_write(|inner| self.evaluate_locked(inner, request, now_ms, false, true, false));
        match result {
            Ok(Evaluation::Allowed(_)) => Ok(PreviewDecision::Allowed),
            Ok(Evaluation::NeedsApproval(_)) => Ok(PreviewDecision::ApprovalRequired),
            Err(error) => Err(error),
        }
    }

    /// 只读重放判定（spec/06 §5.2）：跳过**用量配额**（maxCalls / maxConcurrency / maxBytes /
    /// costUnits）与审批要求（原调用已终态，重放不是新的执行；审批拒绝的结果本身仍可重放）；
    /// 仍校验主体禁用、Grant 撤销/过期、能力/资源、时间窗与父范围。
    /// 供 Kernel 的幂等重放路径使用；实现仍为只读（不占额度、不写用量）。
    pub fn preview_replay(
        &self,
        request: &AuthorizeRequest,
        now_ms: i64,
    ) -> Result<PreviewDecision, GovernanceError> {
        validate_request(request)?;
        if let Some(parent) = &request.parent {
            validate_parent_scope(parent, request, now_ms, self.path_case_insensitive)?;
        }
        // approved=true：重放不再索要新审批；ignore_usage=true：不检查已用量配额；
        // preview_only=true：不构造/占用额度。
        let result = self
            .store
            .with_write(|inner| self.evaluate_locked(inner, request, now_ms, true, true, true));
        match result {
            Ok(Evaluation::Allowed(_)) => Ok(PreviewDecision::Allowed),
            Ok(Evaluation::NeedsApproval(_)) => Ok(PreviewDecision::ApprovalRequired),
            Err(error) => Err(error),
        }
    }

    fn authorize_inner(
        &self,
        request: &AuthorizeRequest,
        now_ms: i64,
        approval_id: Option<&str>,
    ) -> Result<AuthorizationDecision, GovernanceError> {
        if let Err(error) = validate_request(request) {
            self.push_error_audit(request, now_ms, &error, None, None, approval_id);
            return Err(error);
        }
        if let Some(parent) = &request.parent {
            if let Err(error) =
                validate_parent_scope(parent, request, now_ms, self.path_case_insensitive)
            {
                self.push_error_audit(request, now_ms, &error, None, None, approval_id);
                return Err(error);
            }
        }

        let approved = approval_id.is_some();
        let evaluation = self.store.with_write(|inner| {
            self.evaluate_locked(inner, request, now_ms, approved, false, false)
        });

        match evaluation {
            Err(error) => {
                self.push_error_audit(request, now_ms, &error, None, None, approval_id);
                Err(error)
            }
            Ok(Evaluation::Allowed(authorization)) => {
                self.push_audit(
                    request,
                    now_ms,
                    AuditDecision::Allow,
                    Some(authorization.grant_id.clone()),
                    Some(authorization.matched_capability_pattern.clone()),
                    authorization.matched_resources.clone(),
                    None,
                    approval_id,
                );
                Ok(AuthorizationDecision::Allowed(authorization))
            }
            Ok(Evaluation::NeedsApproval(selection)) => {
                let approval_id = format!(
                    "ap-{:x}-{:04}",
                    now_ms,
                    self.next_approval.fetch_add(1, Ordering::Relaxed) + 1
                );
                let expires_at = now_ms.saturating_add(APPROVAL_TTL_MS);
                let challenge =
                    challenge_for(&approval_id, request, &selection.grant_id, expires_at);
                self.pending
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(
                        approval_id.clone(),
                        PendingApproval {
                            request: request.clone(),
                            grant_id: selection.grant_id.clone(),
                            expires_at,
                        },
                    );
                self.push_audit(
                    request,
                    now_ms,
                    AuditDecision::WaitingForApproval,
                    Some(selection.grant_id.clone()),
                    Some(selection.cap_pattern.clone()),
                    selection.matched_resources.clone(),
                    None,
                    Some(&approval_id),
                );
                Ok(AuthorizationDecision::ApprovalRequired(challenge))
            }
        }
    }

    /// 按 approval_id 查询尚未决议的审批挑战（不消费；已过期但未决议的也返回，调用方看 expires_at）。
    pub fn approval_challenge(&self, approval_id: &str) -> Option<ApprovalChallenge> {
        let pending = self
            .pending
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending
            .get(approval_id)
            .map(|item| challenge_for(approval_id, &item.request, &item.grant_id, item.expires_at))
    }

    /// 所有尚未过期的 pending 挑战（按 expires_at、approval_id 排序），供 CLI/Console 逐卡展示。
    pub fn pending_approval_challenges(&self, now_ms: i64) -> Vec<ApprovalChallenge> {
        let pending = self
            .pending
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut challenges: Vec<ApprovalChallenge> = pending
            .iter()
            .filter(|(_, item)| item.expires_at > now_ms)
            .map(|(approval_id, item)| {
                challenge_for(approval_id, &item.request, &item.grant_id, item.expires_at)
            })
            .collect();
        challenges.sort_by(|left, right| {
            left.expires_at
                .cmp(&right.expires_at)
                .then_with(|| left.approval_id.cmp(&right.approval_id))
        });
        challenges
    }

    /// Pending 的 approval_id（按 id 排序），不消费。
    pub fn pending_approval_ids(&self) -> Vec<String> {
        let pending = self
            .pending
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.keys().cloned().collect()
    }

    /// 审批闭环（向后兼容）：approved=true 时重新判定并占用额度；false → permission.approval_denied；
    /// 超时 → timed_out；未知/已用 challenge → invalid_argument。
    pub fn resolve_approval(
        &self,
        approval_id: &str,
        approved: bool,
        now_ms: i64,
    ) -> Result<AuthorizationDecision, GovernanceError> {
        self.resolve_approval_with_filter(approval_id, approved, now_ms, None)
    }

    /// 按 approval_id + 上下文过滤器决议（逐卡审批）：过滤器显式设置的 run_id/trace_id/node_id/
    /// principal_id/request_id 必须逐项相等，否则返回 permission.denied，且**不消费**该挑战。
    /// 决议成功/拒绝/超时的语义与 resolve_approval 完全相同。
    pub fn resolve_approval_for(
        &self,
        approval_id: &str,
        approved: bool,
        now_ms: i64,
        expected: &ApprovalContextFilter,
    ) -> Result<AuthorizationDecision, GovernanceError> {
        self.resolve_approval_with_filter(approval_id, approved, now_ms, Some(expected))
    }

    fn resolve_approval_with_filter(
        &self,
        approval_id: &str,
        approved: bool,
        now_ms: i64,
        expected: Option<&ApprovalContextFilter>,
    ) -> Result<AuthorizationDecision, GovernanceError> {
        let pending = {
            let mut pending_map = self
                .pending
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(filter) = expected {
                match pending_map.get(approval_id) {
                    Some(item) => {
                        let context = ApprovalContext::from_request(&item.request);
                        if !filter.matches(&context) {
                            return Err(GovernanceError::permission_denied(
                                "approval challenge does not belong to the expected context",
                            )
                            .with_parameter("approvalId"));
                        }
                    }
                    None => {
                        return Err(GovernanceError::invalid_argument(
                            "unknown or already resolved approval challenge",
                        )
                        .with_parameter("approvalId"));
                    }
                }
            }
            pending_map.remove(approval_id)
        };
        let Some(pending) = pending else {
            return Err(GovernanceError::invalid_argument(
                "unknown or already resolved approval challenge",
            )
            .with_parameter("approvalId"));
        };
        if now_ms >= pending.expires_at {
            let error = GovernanceError::new(ErrorCode::TimedOut, "approval challenge has expired")
                .with_parameter("approvalId");
            self.push_error_audit(
                &pending.request,
                now_ms,
                &error,
                Some(pending.grant_id),
                None,
                Some(approval_id),
            );
            return Err(error);
        }
        if !approved {
            let error =
                GovernanceError::new(ErrorCode::PermissionApprovalDenied, "approval was denied")
                    .with_grant_id(pending.grant_id);
            self.push_error_audit(
                &pending.request,
                now_ms,
                &error,
                None,
                None,
                Some(approval_id),
            );
            return Err(error);
        }
        self.authorize_inner(&pending.request, now_ms, Some(approval_id))
    }

    pub fn pending_approvals(&self) -> usize {
        self.pending
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// 释放并发槽位。成功或失败路径都可重复调用；未找到返回 false。
    pub fn complete(&self, authorization: &Authorization) -> bool {
        let removed =
            self.store.with_write(
                |inner| match inner.records.get_mut(&authorization.grant_id) {
                    Some(record) => record
                        .active
                        .remove(&authorization.reservation_id)
                        .is_some(),
                    None => false,
                },
            );
        removed
    }

    /// 按 Grant 的令牌数批量清理已过期的并发槽位（M2 可选维护操作；不会使在途调用失效）。
    pub fn purge_stale_reservations(&self, older_than_ms: i64) -> usize {
        self.store.with_write(|inner| {
            let mut removed = 0usize;
            for record in inner.records.values_mut() {
                let before = record.active.len();
                record
                    .active
                    .retain(|_, reservation| reservation.reserved_at_ms >= older_than_ms);
                removed += before - record.active.len();
            }
            removed
        })
    }

    // ---- 审计 ----

    pub fn audit_records(&self) -> Vec<AuditRecord> {
        self.audit
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn audit_len(&self) -> usize {
        self.audit
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// 操作者撤销 Grant 的最小审计入口（不是 authorize 结果，不改变任何授权/用量状态）。
    ///
    /// 调用方应仅在 GrantStore::revoke 实际成功（grant 原先未撤销）后调用。写入同一条
    /// Authorizer::audit_records 环形缓冲，返回刚写入的记录。
    /// 约定字段：decision=Revoked；capability="grants.revoke"（操作名，major=0，不是可调用能力）；
    /// capability_pattern=被撤销 grant 的 capabilities 逗号拼接；matched_resources=该 grant 的
    /// resources（kind:pattern）；grant_id=被撤销 grantId；reason="operator_revoked"；
    /// binding="local-stdio"；principal 来自 actor（Node 传 local_user/local-stdio；stdio 无强认证）。
    pub fn record_revocation(&self, actor: &Principal, grant: &Grant, now_ms: i64) -> AuditRecord {
        let record = AuditRecord {
            at_ms: now_ms,
            principal_kind: actor.kind.as_str(),
            principal_id: actor.id.clone(),
            on_behalf_of: actor
                .chain()
                .iter()
                .skip(1)
                .map(|item| format!("{}:{}", item.kind.as_str(), item.id))
                .collect(),
            capability: "grants.revoke".to_string(),
            major: 0,
            grant_id: Some(grant.grant_id.clone()),
            capability_pattern: if grant.capabilities.is_empty() {
                None
            } else {
                Some(grant.capabilities.join(","))
            },
            matched_resources: grant.resources.iter().map(|item| item.as_spec()).collect(),
            requested_resources: Vec::new(),
            decision: AuditDecision::Revoked,
            error_code: None,
            reason: Some("operator_revoked"),
            missing: Vec::new(),
            approval_id: None,
            input_digest: None,
            binding: Some("local-stdio".to_string()),
            trace_id: None,
            run_id: None,
            node_id: None,
        };
        {
            let mut audit = self
                .audit
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if audit.len() >= self.audit_capacity {
                audit.pop_front();
            }
            audit.push_back(record.clone());
        }
        record
    }

    fn push_audit(
        &self,
        request: &AuthorizeRequest,
        now_ms: i64,
        decision: AuditDecision,
        grant_id: Option<String>,
        capability_pattern: Option<String>,
        matched_resources: Vec<ResourcePattern>,
        error: Option<&GovernanceError>,
        approval_id: Option<&str>,
    ) {
        let record = AuditRecord {
            at_ms: now_ms,
            principal_kind: request.principal.kind.as_str(),
            principal_id: request.principal.id.clone(),
            on_behalf_of: request
                .principal
                .chain()
                .iter()
                .skip(1)
                .map(|item| format!("{}:{}", item.kind.as_str(), item.id))
                .collect(),
            capability: request.capability.clone(),
            major: request.major,
            grant_id: error
                .and_then(|value| value.details().grant_id.clone())
                .or(grant_id),
            capability_pattern,
            matched_resources: matched_resources
                .iter()
                .map(|item| item.as_spec())
                .collect(),
            requested_resources: request
                .resources
                .iter()
                .map(|item| item.as_spec())
                .collect(),
            decision,
            error_code: error.map(|value| value.code().as_str()),
            reason: error.and_then(|value| value.details().reason),
            missing: error
                .map(|value| value.details().missing.clone())
                .unwrap_or_default(),
            approval_id: approval_id.map(|value| value.to_string()),
            input_digest: request.input_digest.clone(),
            binding: request.binding.clone(),
            trace_id: request.trace_id.clone(),
            run_id: request.run_id.clone(),
            node_id: request.node_id.clone(),
        };
        let mut audit = self
            .audit
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if audit.len() >= self.audit_capacity {
            audit.pop_front();
        }
        audit.push_back(record);
    }

    fn push_error_audit(
        &self,
        request: &AuthorizeRequest,
        now_ms: i64,
        error: &GovernanceError,
        grant_id: Option<String>,
        capability_pattern: Option<String>,
        approval_id: Option<&str>,
    ) {
        self.push_audit(
            request,
            now_ms,
            AuditDecision::Deny,
            grant_id,
            capability_pattern,
            Vec::new(),
            Some(error),
            approval_id,
        );
    }

    // ---- 核心判定（调用方持有 store 写锁） ----

    fn evaluate_locked(
        &self,
        inner: &mut StoreInner,
        request: &AuthorizeRequest,
        now_ms: i64,
        approved: bool,
        preview_only: bool,
        ignore_usage: bool,
    ) -> Result<Evaluation, GovernanceError> {
        // 第 1 步：主体链上任一被禁用。
        {
            let disabled = self
                .disabled
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for item in request.principal.chain() {
                if disabled.contains(&item.key()) {
                    return Err(GovernanceError::permission_denied("principal is disabled")
                        .with_reason("principal_disabled"));
                }
            }
        }

        let marker = format!("{}@{}", request.capability, request.major);
        let path_ci = self.path_case_insensitive;
        let mut best: Option<(u8, GovernanceError)> = None;
        let mut revoked_candidate: Option<GovernanceError> = None;
        let mut winner: Option<Selection> = None;

        let grant_ids: Vec<String> = inner.records.keys().cloned().collect();
        for grant_id in &grant_ids {
            let Some(record) = inner.records.get(grant_id) else {
                continue;
            };
            let grant = &record.grant;
            // 第 2 步：subject 匹配（不含 onBehalfOf）。
            if !grant.subject.subject_eq(&request.principal) {
                continue;
            }
            let cap_pattern = grant
                .capabilities
                .iter()
                .find(|pattern| {
                    capability_pattern_matches(pattern, &request.capability, request.major)
                })
                .cloned();

            // 转授权链：任一跳不存在或已撤销 → 整链失效。
            let mut broken_hop: Option<String> = None;
            for hop in &grant.delegation_chain {
                match inner.records.get(hop) {
                    Some(parent_record) if parent_record.grant.revoked_at.is_none() => {}
                    _ => {
                        broken_hop = Some(hop.clone());
                        break;
                    }
                }
            }
            if let Some(hop) = &broken_hop {
                if cap_pattern.is_some() && revoked_candidate.is_none() {
                    revoked_candidate = Some(
                        GovernanceError::permission_revoked(
                            "a grant in the delegation chain has been revoked",
                        )
                        .with_grant_id(grant.grant_id.clone())
                        .with_chain_grant_id(hop.clone()),
                    );
                }
                continue;
            }
            if grant.revoked_at.is_some() {
                if cap_pattern.is_some() && revoked_candidate.is_none() {
                    revoked_candidate = Some(
                        GovernanceError::permission_revoked("grant has been revoked")
                            .with_grant_id(grant.grant_id.clone()),
                    );
                }
                continue;
            }

            // 第 3 步：能力匹配。
            let Some(cap_pattern) = cap_pattern else {
                consider(
                    &mut best,
                    1,
                    GovernanceError::permission_denied(format!(
                        "no grant matches capability {}",
                        marker
                    ))
                    .with_missing(vec![marker.clone()])
                    .with_grant_id(grant.grant_id.clone()),
                );
                continue;
            };

            let default_constraints = Constraints::default();
            let constraints = grant.constraints.as_ref().unwrap_or(&default_constraints);

            // 第 2/5 步：expiresAt 已过 → 按配额类拒绝并指明 limit。
            if let Some(expires_at) = constraints.expires_at {
                if expires_at <= now_ms {
                    consider(&mut best, 3, expired_denial(grant, now_ms));
                    continue;
                }
            }

            // 第 4 步：资源匹配（同一 Grant 必须覆盖每个要求）。
            let mut matched_resources: Vec<ResourcePattern> = Vec::new();
            let mut missing: Vec<String> = Vec::new();
            for requirement in &request.resources {
                match grant
                    .resources
                    .iter()
                    .find(|resource| resource.covers(requirement, path_ci))
                {
                    Some(resource) => matched_resources.push(resource.clone()),
                    None => missing.push(requirement.as_spec()),
                }
            }
            if !missing.is_empty() {
                consider(
                    &mut best,
                    4,
                    GovernanceError::permission_denied(
                        "grant does not cover all required resources",
                    )
                    .with_missing(missing)
                    .with_grant_id(grant.grant_id.clone()),
                );
                continue;
            }

            // 第 5 步：约束。
            if let Some(window) = &constraints.time_window {
                match time_window_contains(window, request.local_time.as_ref(), now_ms) {
                    Ok(true) => {}
                    Ok(false) => {
                        consider(
                            &mut best,
                            5,
                            GovernanceError::permission_denied(
                                "current time is outside the grant timeWindow",
                            )
                            .with_reason("outside_time_window")
                            .with_limit_text(
                                "timeWindow",
                                format!(
                                    "{}-{}{}",
                                    window.from,
                                    window.to,
                                    window
                                        .time_zone
                                        .as_ref()
                                        .map(|zone| format!(" {zone}"))
                                        .unwrap_or_default()
                                ),
                            )
                            .with_grant_id(grant.grant_id.clone()),
                        );
                        continue;
                    }
                    Err(error) => {
                        consider(&mut best, 5, error.with_grant_id(grant.grant_id.clone()));
                        continue;
                    }
                }
            }
            if !ignore_usage {
                if let Some(max_calls) = constraints.max_calls {
                    if record.calls_used >= max_calls {
                        consider(
                            &mut best,
                            6,
                            quota_denied(
                                grant.grant_id.as_str(),
                                "maxCalls",
                                max_calls,
                                "grant call quota is exhausted",
                            ),
                        );
                        continue;
                    }
                }
                if let Some(max_concurrency) = constraints.max_concurrency {
                    if record.active.len() >= max_concurrency as usize {
                        consider(
                            &mut best,
                            6,
                            quota_denied(
                                grant.grant_id.as_str(),
                                "maxConcurrency",
                                max_concurrency as u64,
                                "grant concurrency limit reached",
                            ),
                        );
                        continue;
                    }
                }
                if let Some(max_bytes) = constraints.max_bytes {
                    if record.bytes_used.saturating_add(request.bytes) > max_bytes {
                        consider(
                            &mut best,
                            6,
                            quota_denied(
                                grant.grant_id.as_str(),
                                "maxBytes",
                                max_bytes,
                                "grant byte quota exceeded",
                            ),
                        );
                        continue;
                    }
                }
                if record.cost_units_used.saturating_add(request.cost_units)
                    > constraints.cost_units
                {
                    consider(
                        &mut best,
                        6,
                        quota_denied(
                            grant.grant_id.as_str(),
                            "costUnits",
                            constraints.cost_units,
                            "grant cost quota exceeded",
                        ),
                    );
                    continue;
                }
            } // if !ignore_usage

            // 第 6 步：审批判定（不在这里报错；返回挑战）。
            let requires_approval =
                constraints.require_approval || request.contract_requires_approval;
            let expires_at = constraints.expires_at;
            winner = Some(Selection {
                grant_id: grant.grant_id.clone(),
                cap_pattern,
                matched_resources,
                requires_approval,
                expires_at,
            });
            break;
        }

        if let Some(selection) = winner {
            if selection.requires_approval && !approved {
                return Ok(Evaluation::NeedsApproval(selection));
            }
            if preview_only {
                // preview 不需要真的构造占位 Authorization；返回一个不可用占位会误导，
                // 因此 preview 路径在 evaluate_locked 外把 Allowed 映射为 PreviewDecision::Allowed。
                return Ok(Evaluation::Allowed(Authorization {
                    reservation_id: 0,
                    grant_id: selection.grant_id,
                    principal: request.principal.clone(),
                    capability: request.capability.clone(),
                    major: request.major,
                    matched_capability_pattern: selection.cap_pattern,
                    matched_resources: selection.matched_resources,
                    expires_at: selection.expires_at,
                    effects: request.effects,
                    approved,
                    reserved_bytes: 0,
                    reserved_cost_units: 0,
                }));
            }

            let reservation_id = self.next_reservation.fetch_add(1, Ordering::Relaxed) + 1;
            let Some(record) = inner.records.get_mut(&selection.grant_id) else {
                return Err(GovernanceError::internal(
                    "selected grant disappeared while the store lock was held",
                ));
            };
            record.calls_used = record.calls_used.saturating_add(1);
            record.bytes_used = record.bytes_used.saturating_add(request.bytes);
            record.cost_units_used = record.cost_units_used.saturating_add(request.cost_units);
            record.active.insert(
                reservation_id,
                crate::grant::ActiveReservation {
                    reserved_at_ms: now_ms,
                    bytes: request.bytes,
                    cost_units: request.cost_units,
                },
            );
            return Ok(Evaluation::Allowed(Authorization {
                reservation_id,
                grant_id: selection.grant_id,
                principal: request.principal.clone(),
                capability: request.capability.clone(),
                major: request.major,
                matched_capability_pattern: selection.cap_pattern,
                matched_resources: selection.matched_resources,
                expires_at: selection.expires_at,
                effects: request.effects,
                approved,
                reserved_bytes: request.bytes,
                reserved_cost_units: request.cost_units,
            }));
        }

        if let Some((rank, error)) = best {
            if rank >= 2 {
                return Err(error);
            }
            if let Some(revoked) = revoked_candidate {
                return Err(revoked);
            }
            return Err(error);
        }
        if let Some(revoked) = revoked_candidate {
            return Err(revoked);
        }
        Err(
            GovernanceError::permission_denied(format!("no grant matches capability {}", marker))
                .with_missing(vec![marker]),
        )
    }
}

/// preview 的判定结果（不占额度）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewDecision {
    Allowed,
    ApprovalRequired,
}

fn consider(best: &mut Option<(u8, GovernanceError)>, rank: u8, error: GovernanceError) {
    if best
        .as_ref()
        .map(|(existing, _)| rank > *existing)
        .unwrap_or(true)
    {
        *best = Some((rank, error));
    }
}

fn quota_denied(grant_id: &str, name: &'static str, value: u64, message: &str) -> GovernanceError {
    GovernanceError::permission_denied(message)
        .with_reason("quota_exceeded")
        .with_limit_number(name, value)
        .with_grant_id(grant_id.to_string())
}

fn validate_request(request: &AuthorizeRequest) -> Result<(), GovernanceError> {
    request.principal.validate()?;
    validate_capability_name(&request.capability)?;
    if request.major == 0 {
        return Err(
            GovernanceError::invalid_argument("major must be a positive integer")
                .with_reason("out_of_range")
                .with_parameter("major"),
        );
    }
    for resource in &request.resources {
        validate_resource_pattern(resource.kind, &resource.pattern)?;
    }
    if let Some(context) = &request.local_time {
        if context.utc_offset_minutes < -840 || context.utc_offset_minutes > 840 {
            return Err(GovernanceError::invalid_argument(
                "localTime.utcOffsetMinutes must be in -840..=840",
            )
            .with_reason("out_of_range")
            .with_parameter("localTime.utcOffsetMinutes"));
        }
    }
    if let Some(digest) = &request.input_digest {
        if digest.chars().count() > 256 {
            return Err(GovernanceError::invalid_argument(
                "inputDigest must be at most 256 characters",
            )
            .with_reason("limit_exceeded")
            .with_parameter("inputDigest"));
        }
    }
    Ok(())
}

fn validate_parent_scope(
    parent: &ParentScope,
    request: &AuthorizeRequest,
    now_ms: i64,
    path_case_insensitive: bool,
) -> Result<(), GovernanceError> {
    let capability_covered = parent.major == request.major
        && parent
            .allowed_capabilities
            .iter()
            .any(|pattern| capability_pattern_matches(pattern, &request.capability, request.major));
    if !capability_covered {
        return Err(GovernanceError::scope_exceeded(format!(
            "child capability {}@{} exceeds the parent scope",
            request.capability, request.major
        ))
        .with_missing(vec![format!("{}@{}", request.capability, request.major)]));
    }
    if let Some(expires_at) = parent.expires_at {
        if expires_at <= now_ms {
            return Err(
                GovernanceError::scope_exceeded("parent authorization has expired")
                    .with_limit_text("expiresAt", expires_at.to_string()),
            );
        }
    }
    let missing: Vec<String> = request
        .resources
        .iter()
        .filter(|required| {
            !parent
                .resources
                .iter()
                .any(|allowed| allowed.covers(required, path_case_insensitive))
        })
        .map(|required| required.as_spec())
        .collect();
    if !missing.is_empty() {
        return Err(GovernanceError::scope_exceeded(
            "child request exceeds the parent resource scope",
        )
        .with_missing(missing));
    }
    if parent.remaining_calls == 0 {
        return Err(
            GovernanceError::scope_exceeded("parent call budget is exhausted")
                .with_limit_number("maxCalls", 0),
        );
    }
    if request.bytes > parent.remaining_bytes {
        return Err(GovernanceError::scope_exceeded(
            "child request exceeds the parent byte budget",
        )
        .with_limit_number("maxBytes", parent.remaining_bytes));
    }
    if request.cost_units > parent.remaining_cost_units {
        return Err(GovernanceError::scope_exceeded(
            "child request exceeds the parent cost budget",
        )
        .with_limit_number("costUnits", parent.remaining_cost_units));
    }
    Ok(())
}

// ---- 时间窗 ----

fn parse_hh_mm(value: &str) -> Option<(i64, i64)> {
    let (hour, minute) = value.split_once(':')?;
    let hour: i64 = hour.parse().ok()?;
    let minute: i64 = minute.parse().ok()?;
    if (0..=23).contains(&hour) && (0..=59).contains(&minute) {
        Some((hour, minute))
    } else {
        None
    }
}

/// 本 crate 直接认识的固定偏移 IANA 名（不含夏令时）。
fn fixed_timezone_offset(name: &str) -> Option<i32> {
    match name {
        "UTC" | "Etc/UTC" | "GMT" | "Etc/GMT" | "Z" => Some(0),
        "Asia/Hong_Kong" | "Asia/Shanghai" | "Asia/Taipei" | "Asia/Singapore" | "Asia/Macau" => {
            Some(480)
        }
        "Asia/Tokyo" | "Asia/Seoul" => Some(540),
        "Asia/Kolkata" | "Asia/Calcutta" => Some(330),
        "Asia/Dubai" => Some(240),
        "Europe/Moscow" => Some(180),
        _ => None,
    }
}

/// 解析 UTC+08:00 / UTC-5 / +05:30 这类固定偏移写法（分钟）。
fn parse_fixed_offset_zone(name: &str) -> Option<i32> {
    let trimmed = name.trim();
    let rest = trimmed
        .strip_prefix("UTC")
        .or_else(|| trimmed.strip_prefix("GMT"))
        .unwrap_or(trimmed);
    let (sign, digits) = if let Some(rest) = rest.strip_prefix('+') {
        (1i32, rest)
    } else if let Some(rest) = rest.strip_prefix('-') {
        (-1i32, rest)
    } else {
        return None;
    };
    if sign == 1 && digits.is_empty() {
        return None;
    }
    let (hours_text, minutes_text) = match digits.split_once(':') {
        Some((hours, minutes)) => (hours, minutes),
        None => match digits.len() {
            1 | 2 => (digits, "0"),
            4 => (&digits[0..2], &digits[2..4]),
            _ => return None,
        },
    };
    if hours_text.is_empty() || minutes_text.is_empty() {
        return None;
    }
    let hours: i32 = hours_text.parse().ok()?;
    let minutes: i32 = minutes_text.parse().ok()?;
    if hours > 14 || minutes > 59 {
        return None;
    }
    Some(sign * (hours * 60 + minutes))
}

fn resolve_offset(
    window: &TimeWindow,
    context: Option<&TimeContext>,
) -> Result<i32, GovernanceError> {
    match &window.time_zone {
        None => Ok(context.map(|value| value.utc_offset_minutes).unwrap_or(0)),
        Some(zone) => {
            if let Some(offset) = fixed_timezone_offset(zone) {
                return Ok(offset);
            }
            if let Some(offset) = parse_fixed_offset_zone(zone) {
                return Ok(offset);
            }
            if let Some(context) = context {
                if context
                    .time_zone
                    .as_deref()
                    .map(|name| name.eq_ignore_ascii_case(zone))
                    .unwrap_or(false)
                {
                    return Ok(context.utc_offset_minutes);
                }
            }
            Err(GovernanceError::permission_denied(
                "grant timeWindow timeZone cannot be resolved on this host; denied",
            )
            .with_reason("outside_time_window"))
        }
    }
}

fn time_window_contains(
    window: &TimeWindow,
    context: Option<&TimeContext>,
    now_ms: i64,
) -> Result<bool, GovernanceError> {
    let offset_minutes = resolve_offset(window, context)?;
    let (from_hour, from_minute) = parse_hh_mm(&window.from)
        .ok_or_else(|| GovernanceError::internal("grant timeWindow.from is malformed"))?;
    let (to_hour, to_minute) = parse_hh_mm(&window.to)
        .ok_or_else(|| GovernanceError::internal("grant timeWindow.to is malformed"))?;
    let from = from_hour * 60 + from_minute;
    let to = to_hour * 60 + to_minute;
    let local_minute_of_day = (now_ms.div_euclid(60_000) + offset_minutes as i64).rem_euclid(1440);
    // 起点含、终点不含；from == to 视为全天。
    if from == to {
        return Ok(true);
    }
    Ok(if from < to {
        local_minute_of_day >= from && local_minute_of_day < to
    } else {
        local_minute_of_day >= from || local_minute_of_day < to
    })
}
