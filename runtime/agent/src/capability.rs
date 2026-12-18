//! 能力索引、工具调用与能力缺口（06 §3、01 §4、08 §7）。
//!
//! 索引键是**能力契约**而不是 Provider 实例；Agent 只通过 `CapabilityIndex` 看卡片与 schema，
//! 通过 `ToolInvoker` 发起调用。真正的能力检索/动态工具发现由 `runtime/capability-index` 实现，
//! 本 crate 只定义 Agent 侧需要的最小接口。

use kitx_kernel::{Binding, Budget, Effects, ErrorObject, Principal};
use kitx_standard::json::JsonValue;

use crate::error::{AgentError, AgentResult};
use crate::json::{digest, number_u64, strings, Obj};
use crate::model::{LocationEvidence, LocationEvidenceSource};

/// 能力契约引用：`id@major`。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CapabilityRef {
    pub id: String,
    pub major: u32,
}

impl CapabilityRef {
    pub fn new(id: impl Into<String>, major: u32) -> Self {
        Self {
            id: id.into(),
            major,
        }
    }

    pub fn target(&self) -> String {
        format!("{}@{}", self.id, self.major)
    }

    pub fn validate(&self) -> AgentResult<()> {
        if self.id.trim().is_empty() || self.id.chars().count() > 256 {
            return Err(AgentError::invalid_decision(
                "capability.id 必须非空且不超过 256 字符",
            ));
        }
        if self.major == 0 {
            return Err(AgentError::invalid_decision(
                "capability.major 必须是 >= 1 的主版本",
            ));
        }
        Ok(())
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("id", self.id.clone())
            .u64("major", self.major as u64)
            .build()
    }
}

impl std::fmt::Display for CapabilityRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}", self.id, self.major)
    }
}

/// 交给模型检索结果的「短卡片」（06 §3：id / 短描述 / tags / I-O 摘要 / effects / 权限 / 平台）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityCard {
    pub capability: CapabilityRef,
    pub summary: String,
    pub tags: Vec<String>,
    pub effects: Vec<String>,
    pub permissions: Vec<String>,
    pub available: bool,
    pub provider: Option<String>,
    pub node: Option<String>,
    pub requires_approval: bool,
}

impl CapabilityCard {
    pub fn new(capability: CapabilityRef, summary: impl Into<String>) -> Self {
        Self {
            capability,
            summary: summary.into(),
            tags: Vec::new(),
            effects: Vec::new(),
            permissions: Vec::new(),
            available: true,
            provider: None,
            node: None,
            requires_approval: false,
        }
    }

    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }

    pub fn with_effects(mut self, effects: Vec<String>) -> Self {
        self.effects = effects;
        self
    }

    pub fn with_permissions(mut self, permissions: Vec<String>) -> Self {
        self.permissions = permissions;
        self
    }

    pub fn with_availability(mut self, available: bool) -> Self {
        self.available = available;
        self
    }

    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = Some(provider.into());
        self
    }

    pub fn with_node(mut self, node: impl Into<String>) -> Self {
        self.node = Some(node.into());
        self
    }

    pub fn with_requires_approval(mut self, requires_approval: bool) -> Self {
        self.requires_approval = requires_approval;
        self
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .value("capability", self.capability.to_json())
            .str("summary", self.summary.clone())
            .value("tags", strings(&self.tags))
            .value("effects", strings(&self.effects))
            .value("permissions", strings(&self.permissions))
            .bool("available", self.available)
            .opt_str("provider", self.provider.clone())
            .opt_str("node", self.node.clone())
            .bool("requiresApproval", self.requires_approval)
            .build()
    }
}

/// 完整 schema（`get_capability_schema` 的结果；只在决定调用时加载）。
#[derive(Clone, Debug, PartialEq)]
pub struct CapabilitySchema {
    pub capability: CapabilityRef,
    pub effects: Effects,
    pub requires_approval: bool,
    pub cancellable: bool,
    /// 审批卡与审批键需要的实现事实（来自契约 + Provider manifest）。缺省为空/None/0。
    pub permissions: Vec<String>,
    pub node: Option<String>,
    pub provider: Option<String>,
    pub cost_units: u64,
    pub input_schema: JsonValue,
    pub output_schema: JsonValue,
}

impl CapabilitySchema {
    pub fn new(
        capability: CapabilityRef,
        effects: Effects,
        input_schema: JsonValue,
        output_schema: JsonValue,
    ) -> Self {
        Self {
            capability,
            effects,
            requires_approval: false,
            cancellable: true,
            permissions: Vec::new(),
            node: None,
            provider: None,
            cost_units: 0,
            input_schema,
            output_schema,
        }
    }

    pub fn with_requires_approval(mut self, requires_approval: bool) -> Self {
        self.requires_approval = requires_approval;
        self
    }

    pub fn with_permissions(mut self, permissions: Vec<String>) -> Self {
        self.permissions = permissions;
        self
    }

    pub fn with_node(mut self, node: impl Into<String>) -> Self {
        self.node = Some(node.into());
        self
    }

    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = Some(provider.into());
        self
    }

    pub fn with_cost_units(mut self, cost_units: u64) -> Self {
        self.cost_units = cost_units;
        self
    }

    pub fn with_cancellable(mut self, cancellable: bool) -> Self {
        self.cancellable = cancellable;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityQuery {
    pub text: String,
    pub limit: usize,
}

impl CapabilityQuery {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            limit: 8,
        }
    }

    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit.max(1);
        self
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("query", self.text.clone())
            .u64("limit", self.limit as u64)
            .build()
    }
}

pub trait CapabilityIndex {
    /// 按自然语言检索能力契约；返回空列表表示没有候选（不等于索引故障）。
    fn search(&mut self, query: &CapabilityQuery) -> AgentResult<Vec<CapabilityCard>>;

    /// 取完整 schema；`None` 表示索引中不存在该契约（能力缺口）。
    fn describe(&mut self, capability: &CapabilityRef) -> AgentResult<Option<CapabilitySchema>>;
}

/// 能力缺口：注册表没有就是缺口，不虚构能力（01 §4）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityGap {
    pub requirement: String,
    pub detail: String,
}

impl CapabilityGap {
    pub fn new(requirement: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            requirement: requirement.into(),
            detail: detail.into(),
        }
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("requirement", self.requirement.clone())
            .str("detail", self.detail.clone())
            .build()
    }
}

/// 一次工具调用请求；`input` 由模型按 schema 生成，Kernel 负责类型检查。
#[derive(Clone, Debug)]
pub struct ToolCall {
    pub capability: CapabilityRef,
    pub input: JsonValue,
    pub timeout_ms: Option<u64>,
    pub idempotency_key: Option<String>,
    pub budget: Budget,
}

impl ToolCall {
    pub fn new(capability: CapabilityRef, input: JsonValue) -> Self {
        Self {
            capability,
            input,
            timeout_ms: None,
            idempotency_key: None,
            budget: Budget::default(),
        }
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    pub fn with_idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }

    pub fn with_budget(mut self, budget: Budget) -> Self {
        self.budget = budget;
        self
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .value("capability", self.capability.to_json())
            .value("inputDigest", JsonValue::String(digest(&self.input)))
            .opt_value("timeoutMs", self.timeout_ms.map(number_u64))
            .opt_str("idempotencyKey", self.idempotency_key.clone())
            .build()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
    Unknown,
}

impl ToolStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ToolStatus::Succeeded => "succeeded",
            ToolStatus::Failed => "failed",
            ToolStatus::Cancelled => "cancelled",
            ToolStatus::TimedOut => "timed_out",
            ToolStatus::Unknown => "unknown",
        }
    }

    pub fn is_success(self) -> bool {
        matches!(self, ToolStatus::Succeeded)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolFailure {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    pub details: Option<JsonValue>,
}

impl ToolFailure {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: false,
            details: None,
        }
    }

    pub fn from_error_object(error: &ErrorObject) -> Self {
        Self {
            code: error.code.as_str().to_string(),
            message: error.message.clone(),
            retryable: error.retryable,
            details: error.details.clone(),
        }
    }

    /// 能力不可用/契约不匹配属于「能力缺口」，Agent 可以据此申请安装或换路。
    pub fn is_capability_gap(&self) -> bool {
        matches!(
            self.code.as_str(),
            "capability_unavailable" | "contract_mismatch" | "version_not_supported"
        )
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("code", self.code.clone())
            .str("message", self.message.clone())
            .bool("retryable", self.retryable)
            .opt_value("details", self.details.clone())
            .build()
    }
}

/// 实际绑定（记录谁在哪个节点执行，验收要核对「模型位置」与「实际绑定」）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolBinding {
    pub provider_id: String,
    pub provider_version: String,
    pub node: String,
    pub contract_digest: String,
}

impl ToolBinding {
    pub fn from_kernel(binding: &Binding) -> Self {
        Self {
            provider_id: binding.provider_id.clone(),
            provider_version: binding.provider_version.clone(),
            node: binding.node.clone(),
            contract_digest: binding.contract_digest.clone(),
        }
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("providerId", self.provider_id.clone())
            .str("providerVersion", self.provider_version.clone())
            .str("node", self.node.clone())
            .str("contractDigest", self.contract_digest.clone())
            .build()
    }

    /// 执行端给出的工具绑定证据（node / provider / contract digest；无 model / locality）。
    pub fn location_evidence(&self) -> LocationEvidence {
        LocationEvidence {
            source: LocationEvidenceSource::Execution,
            gateway: None,
            node: Some(self.node.clone()),
            provider: Some(self.provider_id.clone()),
            model: None,
            locality: None,
            binding_source: None,
            binding_digest: Some(self.contract_digest.clone()),
            call_id: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ToolOutcome {
    pub invocation_id: String,
    pub status: ToolStatus,
    pub output: Option<JsonValue>,
    pub failure: Option<ToolFailure>,
    pub binding: Option<ToolBinding>,
    /// 执行端给出的位置 / 绑定证据（Kernel 调用回执）；None → 未验证。
    pub evidence: Option<LocationEvidence>,
    pub duration_ms: u64,
}

impl ToolOutcome {
    pub fn succeeded(
        invocation_id: impl Into<String>,
        output: JsonValue,
        binding: Option<ToolBinding>,
        duration_ms: u64,
    ) -> Self {
        Self {
            invocation_id: invocation_id.into(),
            status: ToolStatus::Succeeded,
            output: Some(output),
            failure: None,
            binding,
            evidence: None,
            duration_ms,
        }
    }

    pub fn failed(
        invocation_id: impl Into<String>,
        status: ToolStatus,
        failure: ToolFailure,
        duration_ms: u64,
    ) -> Self {
        Self {
            invocation_id: invocation_id.into(),
            status,
            output: None,
            failure: Some(failure),
            binding: None,
            evidence: None,
            duration_ms,
        }
    }

    /// 附上执行端给出的位置 / 绑定证据（由 Kernel 回执填写，不是自报）。
    pub fn with_evidence(mut self, evidence: LocationEvidence) -> Self {
        self.evidence = Some(evidence);
        self
    }

    pub fn is_success(&self) -> bool {
        self.status.is_success()
    }

    /// 观察摘要：成功给能力输出规模，失败给错误码；不把输出全量塞进对话上下文。
    pub fn summary(&self) -> String {
        match (&self.status, &self.failure) {
            (ToolStatus::Succeeded, _) => match &self.output {
                Some(output) => format!("调用成功（输出摘要 {}）", digest(output)),
                None => "调用成功（无输出）".to_string(),
            },
            (status, Some(failure)) => format!(
                "调用{}：{} - {}",
                status.as_str(),
                failure.code,
                failure.message
            ),
            (status, None) => format!("调用{}", status.as_str()),
        }
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("invocationId", self.invocation_id.clone())
            .str("status", self.status.as_str())
            .opt_value("output", self.output.clone())
            .opt_value("failure", self.failure.as_ref().map(ToolFailure::to_json))
            .opt_value("binding", self.binding.as_ref().map(ToolBinding::to_json))
            .opt_value(
                "evidence",
                self.evidence.as_ref().map(LocationEvidence::to_json),
            )
            .u64("durationMs", self.duration_ms)
            .build()
    }
}

pub trait ToolInvoker {
    fn invoke(&mut self, call: &ToolCall) -> AgentResult<ToolOutcome>;
}

/// 安装缺失 Provider 的请求：Agent 只提出，执行由宿主（Package Manager）完成。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallRequest {
    pub provider_id: String,
    pub version: Option<String>,
    pub package_digest: Option<String>,
    pub reason: String,
}

impl InstallRequest {
    pub fn new(provider_id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            version: None,
            package_digest: None,
            reason: reason.into(),
        }
    }

    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = Some(version.into());
        self
    }

    pub fn with_package_digest(mut self, digest: impl Into<String>) -> Self {
        self.package_digest = Some(digest.into());
        self
    }

    pub fn validate(&self) -> AgentResult<()> {
        if self.provider_id.trim().is_empty() || self.provider_id.chars().count() > 256 {
            return Err(AgentError::invalid_decision(
                "install.providerId 必须非空且不超过 256 字符",
            ));
        }
        if self.reason.trim().is_empty() {
            return Err(AgentError::invalid_decision("install.reason 不能为空"));
        }
        Ok(())
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("providerId", self.provider_id.clone())
            .opt_str("version", self.version.clone())
            .opt_str("packageDigest", self.package_digest.clone())
            .str("reason", self.reason.clone())
            .build()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallOutcome {
    pub installed: bool,
    pub provider_id: Option<String>,
    pub detail: String,
}

impl InstallOutcome {
    pub fn installed(provider_id: impl Into<String>) -> Self {
        Self {
            installed: true,
            provider_id: Some(provider_id.into()),
            detail: "安装完成".to_string(),
        }
    }

    pub fn not_installed(detail: impl Into<String>) -> Self {
        Self {
            installed: false,
            provider_id: None,
            detail: detail.into(),
        }
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .bool("installed", self.installed)
            .opt_str("providerId", self.provider_id.clone())
            .str("detail", self.detail.clone())
            .build()
    }
}

/// 申请新 Grant 的请求。
///
/// **没有 issuer 字段**：Agent 只能申请，不能签发；真正的 Grant 由宿主以用户/账户为主体签发
/// （06 §4「ModelDecides 不等于自动发权限，AI 不能给自己发 Grant」）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantRequest {
    /// 被授权主体（通常是当前 Agent 会话）。
    pub subject: Principal,
    /// 能力模式（如 `kitx.image.styleTransfer@1`）。
    pub capabilities: Vec<String>,
    /// 资源模式（如 `kitx-fs://phone/photos/**`）。
    pub resources: Vec<String>,
    pub reason: String,
}

impl GrantRequest {
    pub fn new(subject: Principal, capabilities: Vec<String>, reason: impl Into<String>) -> Self {
        Self {
            subject,
            capabilities,
            resources: Vec::new(),
            reason: reason.into(),
        }
    }

    pub fn with_resources(mut self, resources: Vec<String>) -> Self {
        self.resources = resources;
        self
    }

    pub fn validate(&self) -> AgentResult<()> {
        if self.subject.id.trim().is_empty() {
            return Err(AgentError::invalid_decision("grant.subject.id 不能为空"));
        }
        if self.capabilities.is_empty() {
            return Err(AgentError::invalid_decision(
                "grant.capabilities 不能为空（申请授权必须写明能力范围）",
            ));
        }
        for pattern in &self.capabilities {
            if pattern.trim().is_empty() || pattern.chars().count() > 256 {
                return Err(AgentError::invalid_decision(
                    "grant.capabilities 每项必须非空且不超过 256 字符",
                ));
            }
        }
        if self.reason.trim().is_empty() {
            return Err(AgentError::invalid_decision("grant.reason 不能为空"));
        }
        Ok(())
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .value("subject", self.subject.to_json())
            .value("capabilities", strings(&self.capabilities))
            .value("resources", strings(&self.resources))
            .str("reason", self.reason.clone())
            .build()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantOutcome {
    pub grant_id: String,
    pub expires_at_ms: Option<u64>,
}

impl GrantOutcome {
    pub fn new(grant_id: impl Into<String>) -> Self {
        Self {
            grant_id: grant_id.into(),
            expires_at_ms: None,
        }
    }

    pub fn with_expires_at_ms(mut self, expires_at_ms: u64) -> Self {
        self.expires_at_ms = Some(expires_at_ms);
        self
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("grantId", self.grant_id.clone())
            .opt_value("expiresAtMs", self.expires_at_ms.map(number_u64))
            .build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_kernel::{ErrorCode, KernelError};

    #[test]
    fn capability_targets_include_the_major() {
        let capability = CapabilityRef::new("kitx.image.styleTransfer", 1);
        assert_eq!(capability.target(), "kitx.image.styleTransfer@1");
        capability.validate().expect("valid");
        assert!(CapabilityRef::new("x", 0).validate().is_err());
    }

    #[test]
    fn tool_outcomes_validate_and_summarize() {
        let outcome = ToolOutcome::succeeded(
            "inv-1",
            JsonValue::Object(vec![("image".to_string(), JsonValue::string("blob"))]),
            None,
            12,
        );
        assert!(outcome.is_success());
        assert!(outcome.summary().contains("调用成功"));
        assert_eq!(
            outcome.to_json().lookup("status").and_then(|v| v.as_str()),
            Some("succeeded")
        );
    }

    #[test]
    fn capability_gap_failures_are_recognised() {
        let error = KernelError::capability_unavailable("no provider");
        let failure = ToolFailure::from_error_object(&error.to_error_object());
        assert_eq!(failure.code, ErrorCode::CAPABILITY_UNAVAILABLE.as_str());
        assert!(failure.is_capability_gap());
    }

    #[test]
    fn grant_requests_carry_no_issuer() {
        let principal = Principal::agent_session("as-1");
        let request = GrantRequest::new(
            principal,
            vec!["kitx.gallery.latestImage@1".to_string()],
            "读取手机最新照片",
        )
        .with_resources(vec!["kitx-fs://phone/photos/**".to_string()]);
        request.validate().expect("valid grant request");
        let json = request.to_json();
        assert!(json.lookup("issuer").is_none());
        assert!(json.lookup("subject").is_some());
    }

    #[test]
    fn install_requests_require_a_reason() {
        let request = InstallRequest::new("example.watercolor", "缺失水彩风格能力");
        request.validate().expect("valid install request");
        assert!(InstallRequest::new("example.watercolor", "")
            .validate()
            .is_err());
    }
}
