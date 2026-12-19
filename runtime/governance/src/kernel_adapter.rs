//! 可选 Kernel 适配器（feature = "kernel-adapter"）。
//!
//! 把 `kitx_kernel::Authorizer` 的两种路径映射到 `kitx_governance::Authorizer`：
//! - 执行路径：`authorize` 占额度并返回**授权租约**；Kernel 在调用终态调用 `complete`，
//!   由租约的完成回调释放 `maxConcurrency`（不再“Allowed 后立即 complete”）。
//! - 幂等重放路径：`authorize_replay` 走 governance 的 `preview`（只读判定，bytes/cost=0，
//!   不重复计费/占额度），但撤销、过期、能力/资源/时间窗限制仍然生效。
//!
//! 已知 M2 限制（记录中列明）：
//! - `permission.resource = None`（scope-only）仍不产生资源要求（缺 scope→ResourceKind 规范表，
//!   留 M3/standard）；当前 M2 内建契约均无此类 permission。
//! - 字节/费用占用取调用预算 `budget.maxBytes` / `budget.costUnits`（仅 `cost=metered` 计费），
//!   不是实际传输量；M2 没有传输字节的实测点。

use std::sync::Arc;

use kitx_kernel::{
    AuthorizationLease, ContractEntry, ErrorCode as KernelErrorCode, InvocationRequest, JsonValue,
    KernelError, ParentAuthorization, Principal as KernelPrincipal,
    PrincipalKind as KernelPrincipalKind,
};

use crate::{
    ApprovalChallenge, ApprovalContextFilter, Authorization, AuthorizationDecision,
    AuthorizeRequest, Authorizer as GovernanceAuthorizerApi, Effects as GovEffects, ParentScope,
    PreviewDecision, PrincipalKind as GovPrincipalKind, ResourcePattern, TimeContext,
};

/// 可直接安装到 Kernel 的授权器。
pub struct GovernanceAuthorizer {
    authorizer: Arc<GovernanceAuthorizerApi>,
    local_time: Option<TimeContext>,
    approval: Option<Arc<dyn GovernanceApproval>>,
    /// M4 审批上下文：由宿主组合根设置，写入 ApprovalChallenge.context。
    run_id: Option<String>,
    node_id: Option<String>,
}

/// 宿主显式注入的 Kernel 审批 handler（P1-R4-C / R5-A）。
///
/// 没有 handler 时，`ApprovalRequired` 仍按原 M2 行为消费挑战并拒绝（fail-closed）。
/// handler 只返回「这次治理挑战是否批准」；真正的 resolve/占额度仍由 governance 完成。
pub trait GovernanceApproval: Send + Sync {
    fn approve(&self, challenge: &ApprovalChallenge) -> bool;
}

/// 按能力 `name@major` allow-list 批准的显式 handler（CLI testOnly scenario 桥的最小实现）。
pub struct CapabilityAllowlistApproval {
    allowed: Vec<String>,
}

impl CapabilityAllowlistApproval {
    pub fn new(allowed: impl IntoIterator<Item = String>) -> Self {
        Self {
            allowed: allowed.into_iter().collect(),
        }
    }
}

impl GovernanceApproval for CapabilityAllowlistApproval {
    fn approve(&self, challenge: &ApprovalChallenge) -> bool {
        let key = format!("{}@{}", challenge.capability, challenge.major);
        self.allowed.iter().any(|allowed| allowed == &key)
    }
}

impl GovernanceAuthorizer {
    pub fn new(authorizer: Arc<GovernanceAuthorizerApi>) -> Self {
        Self {
            authorizer,
            local_time: None,
            approval: None,
            run_id: None,
            node_id: None,
        }
    }

    /// 仅由显式宿主 opt-in（如 CLI scenario approval）安装；默认不安装 → 仍拒绝。
    pub fn with_approval(mut self, approval: Arc<dyn GovernanceApproval>) -> Self {
        self.approval = Some(approval);
        self
    }

    fn lease_for(&self, authorization: Authorization, major: u32) -> AuthorizationLease {
        // 子调用可继承的范围：本次匹配到的能力模式/资源/到期时刻；余量由 Kernel 按预算覆写。
        let child_scope = ParentAuthorization::new(
            vec![authorization.matched_capability_pattern().to_string()],
            major,
            authorization
                .matched_resources()
                .iter()
                .map(|resource| resource.as_spec())
                .collect(),
        )
        .with_expires_at_unix_ms(authorization.expires_at().map(|value| value.max(0) as u64));
        let authority = Arc::clone(&self.authorizer);
        AuthorizationLease::new()
            .with_parent(child_scope)
            .on_complete(move || {
                // 调用终态释放并发槽；用量计数已在 authorize 时累计。
                let _ = authority.complete(&authorization);
            })
    }

    /// 为无 timeZone 的 timeWindow 提供宿主本地时区上下文（偏移分钟，东为正）。
    pub fn with_local_time(mut self, local_time: TimeContext) -> Self {
        self.local_time = Some(local_time);
        self
    }

    /// 设置一次运行/节点的审批上下文；写入后续 ApprovalChallenge.context.run_id / node_id。
    pub fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = Some(run_id.into());
        self
    }

    pub fn with_node_id(mut self, node_id: impl Into<String>) -> Self {
        self.node_id = Some(node_id.into());
        self
    }

    /// 同时设置 run_id 与 node_id 的便捷方法。
    pub fn with_approval_context(
        mut self,
        run_id: impl Into<String>,
        node_id: impl Into<String>,
    ) -> Self {
        self.run_id = Some(run_id.into());
        self.node_id = Some(node_id.into());
        self
    }

    pub fn run_id(&self) -> Option<&str> {
        self.run_id.as_deref()
    }

    pub fn node_id(&self) -> Option<&str> {
        self.node_id.as_deref()
    }

    /// 宿主配置了 run/node 时，只允许上下文一致的挑战进入 handler / 决议。
    fn challenge_matches_configured_context(&self, challenge: &ApprovalChallenge) -> bool {
        let run_ok = self
            .run_id
            .as_deref()
            .map(|expected| challenge.run_id() == Some(expected))
            .unwrap_or(true);
        let node_ok = self
            .node_id
            .as_deref()
            .map(|expected| challenge.node_id() == Some(expected))
            .unwrap_or(true);
        run_ok && node_ok
    }

    /// 以挑战自身上下文 + 宿主配置的 run/node 组成决议过滤器：即使 Handler 返回 true，
    /// 也只会在 approval_id 仍属于同一 run/node/principal/request/trace 时被消费。
    fn filter_for_challenge(&self, challenge: &ApprovalChallenge) -> ApprovalContextFilter {
        let mut filter = ApprovalContextFilter::new();
        filter.run_id = self.run_id.clone();
        filter.node_id = self.node_id.clone();
        filter.principal_id = Some(challenge.principal_id().to_string());
        filter.trace_id = challenge.trace_id().map(str::to_string);
        filter.request_id = challenge.request_id().map(str::to_string);
        filter
    }

    pub fn authorizer(&self) -> &Arc<GovernanceAuthorizerApi> {
        &self.authorizer
    }
}

/// 逐字段把 Kernel Principal 转成 governance Principal（含 onBehalfOf 链）。
pub fn principal_from_kernel(principal: &KernelPrincipal) -> crate::Principal {
    let kind = match principal.kind {
        KernelPrincipalKind::Account => GovPrincipalKind::Account,
        KernelPrincipalKind::Device => GovPrincipalKind::Device,
        KernelPrincipalKind::LocalUser => GovPrincipalKind::LocalUser,
        KernelPrincipalKind::ProviderInstance => GovPrincipalKind::ProviderInstance,
        KernelPrincipalKind::WorkflowInstance => GovPrincipalKind::WorkflowInstance,
        KernelPrincipalKind::AgentSession => GovPrincipalKind::AgentSession,
    };
    let mut converted = crate::Principal::new(kind, principal.id.clone());
    converted.account_id = principal.account_id.clone();
    converted.device_id = principal.device_id.clone();
    converted.on_behalf_of = principal
        .on_behalf_of
        .as_ref()
        .map(|parent| Box::new(principal_from_kernel(parent)));
    converted
}

pub fn effects_from_kernel(effects: kitx_kernel::Effects) -> GovEffects {
    match effects {
        kitx_kernel::Effects::Pure => GovEffects::Pure,
        kitx_kernel::Effects::Reads => GovEffects::Reads,
        kitx_kernel::Effects::Writes => GovEffects::Writes,
        kitx_kernel::Effects::External => GovEffects::External,
        kitx_kernel::Effects::Destructive => GovEffects::Destructive,
    }
}

/// 契约 permissions 的 resource 字符串 → governance 资源模式要求。
/// `None`（scope-only）在 M2 跳过（见模块注释）；`Some` 的解析失败必须显式报错，不能静默丢弃。
pub fn permission_resources(contract: &ContractEntry) -> Result<Vec<ResourcePattern>, KernelError> {
    let mut resources = Vec::new();
    for permission in &contract.permissions {
        if let Some(resource) = &permission.resource {
            match ResourcePattern::parse(resource) {
                Ok(pattern) => resources.push(pattern),
                Err(error) => {
                    return Err(KernelError::new(
                        KernelErrorCode::INVALID_ARGUMENT,
                        format!(
                            "contract {} has an invalid permission resource pattern: {}",
                            contract.key(),
                            error.message()
                        ),
                    ))
                }
            }
        }
    }
    if contract
        .permissions
        .iter()
        .any(|permission| permission.resource.is_none())
    {
        // M2 明确缺口：不发明 scope→resource 映射；不让它静默“无条件通过”也不阻塞调用，
        // 但会在记录/README 中列为未强制项（M3 补 scope 词表后接线）。
    }
    Ok(resources)
}

/// Kernel 的父授权范围 → governance `ParentScope`（含资源模式解析）。
pub fn parent_scope_from_kernel(parent: &ParentAuthorization) -> Result<ParentScope, KernelError> {
    let mut resources = Vec::with_capacity(parent.resources.len());
    for spec in &parent.resources {
        let pattern = ResourcePattern::parse(spec).map_err(|error| {
            KernelError::new(
                KernelErrorCode::INVALID_ARGUMENT,
                format!(
                    "invalid parent resource pattern {spec}: {}",
                    error.message()
                ),
            )
        })?;
        resources.push(pattern);
    }
    let mut scope = ParentScope::new(parent.allowed_capabilities.clone(), parent.major, resources)
        .with_remaining_calls(parent.remaining_calls)
        .with_remaining_bytes(parent.remaining_bytes)
        .with_remaining_cost_units(parent.remaining_cost_units);
    if let Some(expires_at) = parent.expires_at_unix_ms {
        scope = scope.with_expires_at(expires_at.min(i64::MAX as u64) as i64);
    }
    Ok(scope)
}

/// 构造与适配器内部一致的 AuthorizeRequest（便于测试/审计）。
pub fn authorize_request_from_kernel(
    request: &InvocationRequest,
    contract: &ContractEntry,
    local_time: Option<TimeContext>,
    parent: Option<&ParentAuthorization>,
    bytes: u64,
    cost_units: u64,
) -> Result<AuthorizeRequest, KernelError> {
    authorize_request_from_kernel_with_context(
        request, contract, local_time, parent, bytes, cost_units, None, None,
    )
}

/// 同 authorize_request_from_kernel，但把宿主提供的 run_id/node_id 以及请求自带的
/// trace_id / request_id / invocation_id 写入 AuthorizeRequest 的审批上下文
/// （ApprovalChallenge.context；旧的两参数调用保持不变，未设置的字段为 None）。
#[allow(clippy::too_many_arguments)]
pub fn authorize_request_from_kernel_with_context(
    request: &InvocationRequest,
    contract: &ContractEntry,
    local_time: Option<TimeContext>,
    parent: Option<&ParentAuthorization>,
    bytes: u64,
    cost_units: u64,
    run_id: Option<&str>,
    node_id: Option<&str>,
) -> Result<AuthorizeRequest, KernelError> {
    let resources = permission_resources(contract)?;
    let mut out = AuthorizeRequest::new(
        principal_from_kernel(&request.principal),
        contract.capability.clone(),
        contract.major,
    )
    .with_resources(resources)
    .with_effects(effects_from_kernel(contract.semantics.effects))
    .with_contract_requires_approval(contract.requires_approval())
    .with_bytes(bytes)
    .with_cost_units(cost_units);
    if let Some(context) = local_time {
        out = out.with_local_time(context);
    }
    if let Some(parent) = parent {
        out = out.with_parent(parent_scope_from_kernel(parent)?);
    }
    if let Some(trace_id) = &request.trace_id {
        out = out.with_trace_id(trace_id.clone());
    }
    if let Some(run_id) = run_id {
        out = out.with_run_id(run_id.to_string());
    }
    if let Some(node_id) = node_id {
        out = out.with_node_id(node_id.to_string());
    }
    out = out.with_request_id(request.request_id.clone());
    if let Some(invocation_id) = &request.invocation_id {
        out = out.with_invocation_id(invocation_id.clone());
    }
    Ok(out)
}

/// GovernanceError → KernelError（code 用同一字符串解析，details 原样转为 JsonValue）。
pub fn to_kernel_error(error: &crate::GovernanceError) -> KernelError {
    let code = KernelErrorCode::parse(error.code_str()).unwrap_or(KernelErrorCode::INTERNAL);
    let mut converted = KernelError::new(code, error.message().to_string());
    if let Ok(value) = kitx_kernel::kitx_standard::json::parse_json(&error.to_json_string()) {
        if let Some(details) = value.lookup("details") {
            converted = converted.with_details(details.clone());
        }
    }
    converted
}

impl kitx_kernel::Authorizer for GovernanceAuthorizer {
    fn authorize_replay(
        &self,
        request: &InvocationRequest,
        contract: &ContractEntry,
        parent: Option<&ParentAuthorization>,
    ) -> Result<(), KernelError> {
        // 只读：bytes/cost 置 0，避免重放再次占用/计费；preview_replay 忽略已用量配额
        // （maxCalls/maxConcurrency/maxBytes/costUnits）与审批要求，但仍校验撤销、过期、
        // 主体禁用、能力/资源、时间窗与父范围。
        let authorize_request = authorize_request_from_kernel_with_context(
            request,
            contract,
            self.local_time.clone(),
            parent,
            0,
            0,
            self.run_id.as_deref(),
            self.node_id.as_deref(),
        )?;
        match self
            .authorizer
            .preview_replay(&authorize_request, crate::now_unix_ms())
        {
            Ok(PreviewDecision::Allowed) => Ok(()),
            Ok(PreviewDecision::ApprovalRequired) => Err(KernelError::new(
                KernelErrorCode::PERMISSION_APPROVAL_DENIED,
                "the replayed invocation requires a fresh approval",
            )),
            Err(error) => Err(to_kernel_error(&error)),
        }
    }

    fn authorize(
        &self,
        request: &InvocationRequest,
        contract: &ContractEntry,
        parent: Option<&ParentAuthorization>,
        bytes: u64,
        cost_units: u64,
    ) -> Result<AuthorizationLease, KernelError> {
        let authorize_request = authorize_request_from_kernel_with_context(
            request,
            contract,
            self.local_time.clone(),
            parent,
            bytes,
            cost_units,
            self.run_id.as_deref(),
            self.node_id.as_deref(),
        )?;
        match self
            .authorizer
            .authorize(&authorize_request, crate::now_unix_ms())
        {
            Ok(AuthorizationDecision::Allowed(authorization)) => {
                Ok(self.lease_for(authorization, request.major))
            }
            Ok(AuthorizationDecision::ApprovalRequired(challenge)) => {
                // 只有宿主显式注入 handler 且 handler 明确批准，才 resolve(true) 并走 Allowed 路径。
                // 否则仍消费挑战并拒绝（fail-closed），不留下悬挂 pending。
                if let Some(handler) = &self.approval {
                    if self.challenge_matches_configured_context(&challenge)
                        && handler.approve(&challenge)
                    {
                        let filter = self.filter_for_challenge(&challenge);
                        match self.authorizer.resolve_approval_for(
                            &challenge.approval_id,
                            true,
                            crate::now_unix_ms(),
                            &filter,
                        ) {
                            Ok(AuthorizationDecision::Allowed(authorization)) => {
                                return Ok(self.lease_for(authorization, request.major));
                            }
                            Ok(AuthorizationDecision::ApprovalRequired(_)) => {}
                            Err(error) => return Err(to_kernel_error(&error)),
                        }
                    }
                }
                let _ = self.authorizer.resolve_approval(
                    &challenge.approval_id,
                    false,
                    crate::now_unix_ms(),
                );
                Err(KernelError::new(
                    KernelErrorCode::PERMISSION_APPROVAL_DENIED,
                    "approval is required and no approval broker is available in M2",
                )
                .with_detail("approvalId", JsonValue::String(challenge.approval_id)))
            }
            Err(error) => Err(to_kernel_error(&error)),
        }
    }
}
