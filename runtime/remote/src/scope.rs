//! 远程授权范围（衰减）与 governance 类型对接。
//!
//! 远程调用不会新增一套 Grant：目标 Node 的 Kernel 仍用它的 governance Authorizer 对
//! `InvocationRequest.principal` 做判定（该 principal 由认证会话的 VerifiedPeer 构造）。
//! 这里额外提供：
//! 1. `RemoteScope`：随调用信封携带的「父范围上界」（capability patterns / resources /
//!    expiry / remaining calls、bytes、cost），可转换为 governance `ParentScope`；
//!    `check_subset` 校验子范围 ⊆ 父范围（不能提权）。
//! 2. `preview_delegation`：目标 Node 在真正 invoke 前用同一 governance Authorizer 的
//!    只读 `preview`（含 parent scope 校验）做衰减门槛检查；真正的额度占用仍由 Kernel 的
//!    GovernanceAuthorizer 在 `authorize` 时发生（只计一次）。
//!
//! 已知边界（M3 最小实现，记录在 README）：
//! - `RemoteScope.remaining_*` 是单次调用的上界，不是跨调用余额账本；gas 计账由发送方
//!   在构造下一次调用时收窄，目标端不会持久化/扣减该票。
//! - 父范围在 preview 时检查；Kernel 真正 authorize 时仍会再次校验目标端自己的 Grant。

use kitx_governance::kernel_adapter::{effects_from_kernel, permission_resources};
use kitx_governance::{
    capability_pattern_matches, validate_capability_pattern, AuthorizeRequest, Authorizer, Effects,
    ParentScope, PreviewDecision, ResourcePattern,
};
use kitx_kernel::{ContractEntry, ErrorCode as KernelErrorCode};
use kitx_standard::json::JsonValue;

use crate::envelope::RemoteBudget;
use crate::error::RemoteError;
use crate::session::VerifiedPeer;
use crate::util::{req_u64, string_list};

/// 随远程调用信封传递的“父范围上界”，字段与 governance `ParentScope` 对齐。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteScope {
    /// 发起方本地 Grant 的 id（仅供审计；目标端不据此认定授权）。
    pub grant_id: Option<String>,
    /// governance 授权侧能力模式（允许通配，缺省 @ 等价 @*）。
    pub allowed_capabilities: Vec<String>,
    pub major: u32,
    /// "kind:pattern" 文本（如 `device:camera`、`resource:issuer/acct`）。
    pub resources: Vec<String>,
    pub expires_at_unix_ms: Option<u64>,
    pub remaining_calls: u64,
    pub remaining_bytes: u64,
    pub remaining_cost_units: u64,
}

impl RemoteScope {
    pub fn new(
        allowed_capabilities: Vec<String>,
        major: u32,
        resources: Vec<String>,
        expires_at_unix_ms: Option<u64>,
        remaining_calls: u64,
        remaining_bytes: u64,
        remaining_cost_units: u64,
    ) -> Result<Self, RemoteError> {
        let scope = Self {
            grant_id: None,
            allowed_capabilities,
            major,
            resources,
            expires_at_unix_ms,
            remaining_calls,
            remaining_bytes,
            remaining_cost_units,
        };
        scope.validate()?;
        Ok(scope)
    }

    pub fn with_grant_id(mut self, grant_id: impl Into<String>) -> Self {
        self.grant_id = Some(grant_id.into());
        self
    }

    pub fn validate(&self) -> Result<(), RemoteError> {
        if self.major == 0 {
            return Err(RemoteError::invalid(
                "out_of_range",
                "RemoteScope.major must be >= 1",
            ));
        }
        for pattern in &self.allowed_capabilities {
            validate_capability_pattern(pattern).map_err(RemoteError::from)?;
        }
        for resource in &self.resources {
            ResourcePattern::parse(resource).map_err(RemoteError::from)?;
        }
        Ok(())
    }

    /// 本范围是否覆盖一个具体 capability@major（只比能力与 major；到期由调用方按 now 判断）。
    pub fn covers(&self, capability: &str, major: u32) -> bool {
        self.major == major
            && self
                .allowed_capabilities
                .iter()
                .any(|pattern| capability_pattern_matches(pattern, capability, major))
    }

    pub fn to_parent_scope(&self) -> Result<ParentScope, RemoteError> {
        self.validate()?;
        let mut resources = Vec::with_capacity(self.resources.len());
        for spec in &self.resources {
            resources.push(ResourcePattern::parse(spec).map_err(RemoteError::from)?);
        }
        let mut scope = ParentScope::new(self.allowed_capabilities.clone(), self.major, resources)
            .with_remaining_calls(self.remaining_calls)
            .with_remaining_bytes(self.remaining_bytes)
            .with_remaining_cost_units(self.remaining_cost_units);
        if let Some(expires_at) = self.expires_at_unix_ms {
            if expires_at > i64::MAX as u64 {
                return Err(RemoteError::invalid(
                    "out_of_range",
                    "expiresAtUnixMs is too large",
                ));
            }
            scope = scope.with_expires_at(expires_at as i64);
        }
        Ok(scope)
    }

    pub fn from_parent_scope(scope: &ParentScope) -> Result<Self, RemoteError> {
        let expires_at_unix_ms = scope
            .expires_at
            .map(|expires| if expires < 0 { 0 } else { expires as u64 });
        let result = Self {
            grant_id: None,
            allowed_capabilities: scope.allowed_capabilities.clone(),
            major: scope.major,
            resources: scope.resources.iter().map(|item| item.as_spec()).collect(),
            expires_at_unix_ms,
            remaining_calls: scope.remaining_calls,
            remaining_bytes: scope.remaining_bytes,
            remaining_cost_units: scope.remaining_cost_units,
        };
        result.validate()?;
        Ok(result)
    }

    /// 校验 child ⊆ self；通过则返回 child 的副本。任何放宽都返回 `permission.scope_exceeded`。
    pub fn attenuate(&self, child: &Self) -> Result<Self, RemoteError> {
        self.check_subset(child)?;
        Ok(child.clone())
    }

    pub fn check_subset(&self, child: &Self) -> Result<(), RemoteError> {
        self.validate()?;
        child.validate()?;
        if child.major != self.major {
            return Err(RemoteError::scope_exceeded(
                "scope_major_mismatch",
                "child scope must use the same major as its parent scope",
            ));
        }
        for child_pattern in &child.allowed_capabilities {
            let covered = self
                .allowed_capabilities
                .iter()
                .any(|parent_pattern| capability_pattern_covers(parent_pattern, child_pattern));
            if !covered {
                return Err(RemoteError::scope_exceeded(
                    "scope_capability_widening",
                    format!(
                        "child capability pattern {child_pattern} is not covered by the parent scope"
                    ),
                )
                .with_detail(
                    "missing",
                    JsonValue::Array(vec![JsonValue::String(child_pattern.clone())]),
                ));
            }
        }
        let mut parent_resources = Vec::with_capacity(self.resources.len());
        for spec in &self.resources {
            parent_resources.push(ResourcePattern::parse(spec).map_err(RemoteError::from)?);
        }
        for child_spec in &child.resources {
            let required = ResourcePattern::parse(child_spec).map_err(RemoteError::from)?;
            let covered = parent_resources
                .iter()
                .any(|parent| parent.covers(&required, cfg!(target_os = "windows")));
            if !covered {
                return Err(RemoteError::scope_exceeded(
                    "scope_resource_widening",
                    format!("child resource {child_spec} is not covered by the parent scope"),
                )
                .with_detail(
                    "missing",
                    JsonValue::Array(vec![JsonValue::String(child_spec.clone())]),
                ));
            }
        }
        match (self.expires_at_unix_ms, child.expires_at_unix_ms) {
            (Some(parent_expires), Some(child_expires)) if child_expires <= parent_expires => {}
            (Some(_), _) => {
                return Err(RemoteError::scope_exceeded(
                    "scope_expiry_widening",
                    "child scope must expire no later than its parent scope",
                ));
            }
            (None, _) => {}
        }
        if child.remaining_calls > self.remaining_calls {
            return Err(RemoteError::scope_exceeded(
                "scope_calls_widening",
                "child scope grants more remaining calls than its parent scope",
            ));
        }
        if child.remaining_bytes > self.remaining_bytes {
            return Err(RemoteError::scope_exceeded(
                "scope_bytes_widening",
                "child scope grants more remaining bytes than its parent scope",
            ));
        }
        if child.remaining_cost_units > self.remaining_cost_units {
            return Err(RemoteError::scope_exceeded(
                "scope_cost_widening",
                "child scope grants more remaining cost units than its parent scope",
            ));
        }
        Ok(())
    }

    pub fn to_json(&self) -> JsonValue {
        let mut pairs = vec![
            (
                "allowedCapabilities",
                JsonValue::Array(
                    self.allowed_capabilities
                        .iter()
                        .map(|item| JsonValue::String(item.clone()))
                        .collect(),
                ),
            ),
            ("major", crate::util::u64_json(self.major as u64)),
            (
                "resources",
                JsonValue::Array(
                    self.resources
                        .iter()
                        .map(|item| JsonValue::String(item.clone()))
                        .collect(),
                ),
            ),
            (
                "remainingCalls",
                crate::util::u64_json(self.remaining_calls),
            ),
            (
                "remainingBytes",
                crate::util::u64_json(self.remaining_bytes),
            ),
            (
                "remainingCostUnits",
                crate::util::u64_json(self.remaining_cost_units),
            ),
        ];
        if let Some(grant_id) = &self.grant_id {
            pairs.push(("grantId", JsonValue::String(grant_id.clone())));
        }
        if let Some(expires) = self.expires_at_unix_ms {
            pairs.push(("expiresAtUnixMs", crate::util::u64_json(expires)));
        }
        crate::util::obj(pairs)
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, RemoteError> {
        let expires = match value.lookup("expiresAtUnixMs") {
            None | Some(JsonValue::Null) => None,
            Some(_) => Some(req_u64(value, "expiresAtUnixMs")?),
        };
        let scope = Self {
            grant_id: match value.lookup("grantId") {
                None | Some(JsonValue::Null) => None,
                Some(item) => Some(
                    item.as_str()
                        .ok_or_else(|| RemoteError::invalid_argument("grantId must be a string"))?
                        .to_string(),
                ),
            },
            allowed_capabilities: string_list(value, "allowedCapabilities")?,
            major: req_u64(value, "major")? as u32,
            resources: string_list(value, "resources")?,
            expires_at_unix_ms: expires,
            remaining_calls: req_u64(value, "remainingCalls")?,
            remaining_bytes: req_u64(value, "remainingBytes")?,
            remaining_cost_units: req_u64(value, "remainingCostUnits")?,
        };
        scope.validate()?;
        Ok(scope)
    }
}

fn split_capability_pattern(pattern: &str) -> (&str, &str) {
    match pattern.rsplit_once('@') {
        Some((name, major)) => (name, major),
        None => (pattern, "*"),
    }
}

fn name_pattern_covers(parent: &str, child: &str) -> bool {
    if parent == "*" {
        return true;
    }
    let parent_segments: Vec<&str> = parent.split('.').collect();
    let child_segments: Vec<&str> = child.split('.').collect();
    parent_segments.len() == child_segments.len()
        && parent_segments.iter().zip(child_segments.iter()).all(
            |(parent_segment, child_segment)| {
                *parent_segment == "*" || (*child_segment != "*" && parent_segment == child_segment)
            },
        )
}

/// 授权侧能力模式覆盖：parent 匹配的每个 capability@major 都被覆盖到。
pub fn capability_pattern_covers(parent: &str, child: &str) -> bool {
    if validate_capability_pattern(parent).is_err() || validate_capability_pattern(child).is_err() {
        return false;
    }
    let (parent_name, parent_major) = split_capability_pattern(parent);
    let (child_name, child_major) = split_capability_pattern(child);
    let major_ok = parent_major == "*" || parent_major == child_major;
    major_ok && name_pattern_covers(parent_name, child_name)
}

/// 目标 Node 在 invoke 前对“衰减父范围”做只读预检（不占额度；真正授权在 Kernel）。
pub fn preview_delegation(
    governance: &Authorizer,
    contract: &ContractEntry,
    peer: &VerifiedPeer,
    delegation: &RemoteScope,
    budget: &RemoteBudget,
    now_ms: i64,
) -> Result<(), RemoteError> {
    let resources = permission_resources(contract).map_err(RemoteError::from)?;
    let request = AuthorizeRequest::new(
        peer.governance_principal(),
        contract.capability.clone(),
        contract.major,
    )
    .with_resources(resources)
    .with_effects(effects_from_kernel(contract.semantics.effects))
    .with_contract_requires_approval(contract.requires_approval())
    .with_parent(delegation.to_parent_scope()?)
    .with_bytes(budget.max_bytes)
    .with_cost_units(budget.cost_units)
    .with_binding(format!("remote:{}:{}", peer.session_id, peer.node_id));
    match governance.preview(&request, now_ms) {
        Ok(PreviewDecision::Allowed) => Ok(()),
        Ok(PreviewDecision::ApprovalRequired) => Err(RemoteError::new(
            KernelErrorCode::PERMISSION_APPROVAL_DENIED,
            "remote delegation requires approval, which the M3 remote broker does not provide",
        )),
        Err(error) => Err(RemoteError::from(error)),
    }
}

/// 供测试/文档使用：该 capability 的资源要求是否落在 Scope 的能力+资源范围内。
pub fn scope_covers_contract(
    scope: &RemoteScope,
    contract: &ContractEntry,
) -> Result<bool, RemoteError> {
    if !scope.covers(&contract.capability, contract.major) {
        return Ok(false);
    }
    let resources = permission_resources(contract).map_err(RemoteError::from)?;
    let mut owned = Vec::new();
    for spec in &scope.resources {
        owned.push(ResourcePattern::parse(spec).map_err(RemoteError::from)?);
    }
    Ok(resources.iter().all(|required| {
        owned
            .iter()
            .any(|parent| parent.covers(required, cfg!(target_os = "windows")))
    }))
}
