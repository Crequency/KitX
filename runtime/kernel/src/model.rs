//! Kernel 的 Invocation 模型：请求、结果、绑定、标识、预算、主体与对账快照。
//! 线格式（wire）的别名归一在 Node；这里是已归一化的内部请求。

use kitx_standard::json::JsonValue;

use crate::error::{ErrorCode, ErrorObject, KernelError};
use crate::state::InvocationStatus;
use crate::util::{number_u64, Obj};

/// 协议版本（spec/06 §3）。与构建版本/契约主版本无关。
pub const PROTOCOL_VERSION: u32 = 1;

/// 幂等/账本记录默认保留 24h；最小 10min（spec/06 §5）。
pub const DEFAULT_IDEMPOTENCY_RETENTION_MS: u64 = 24 * 60 * 60 * 1000;
pub const MIN_IDEMPOTENCY_RETENTION_MS: u64 = 10 * 60 * 1000;

/// 绑定前失败也必须有 `binding`（M1 result schema 要求）。这是约定的 unbound 占位。
pub const UNBOUND_PROVIDER_ID: &str = "kitx.host.unbound";
pub const ZERO_DIGEST: &str = concat!(
    "sha256:", "00000000", "00000000", "00000000", "00000000", "00000000", "00000000", "00000000",
    "00000000"
);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrincipalKind {
    Account,
    Device,
    LocalUser,
    ProviderInstance,
    WorkflowInstance,
    AgentSession,
}

impl PrincipalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PrincipalKind::Account => "account",
            PrincipalKind::Device => "device",
            PrincipalKind::LocalUser => "local_user",
            PrincipalKind::ProviderInstance => "provider_instance",
            PrincipalKind::WorkflowInstance => "workflow_instance",
            PrincipalKind::AgentSession => "agent_session",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "account" => PrincipalKind::Account,
            "device" => PrincipalKind::Device,
            "local_user" => PrincipalKind::LocalUser,
            "provider_instance" => PrincipalKind::ProviderInstance,
            "workflow_instance" => PrincipalKind::WorkflowInstance,
            "agent_session" => PrincipalKind::AgentSession,
            _ => return None,
        })
    }
}

/// spec/09 §1 的 Principal（含代理链）。Node 必须在调用前解析出连接身份。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Principal {
    pub kind: PrincipalKind,
    pub id: String,
    pub account_id: Option<String>,
    pub device_id: Option<String>,
    pub on_behalf_of: Option<Box<Principal>>,
}

impl Principal {
    pub fn new(kind: PrincipalKind, id: impl Into<String>) -> Self {
        Self {
            kind,
            id: id.into(),
            account_id: None,
            device_id: None,
            on_behalf_of: None,
        }
    }

    pub fn local_user(id: impl Into<String>) -> Self {
        Self::new(PrincipalKind::LocalUser, id)
    }
    pub fn provider_instance(id: impl Into<String>) -> Self {
        Self::new(PrincipalKind::ProviderInstance, id)
    }
    pub fn agent_session(id: impl Into<String>) -> Self {
        Self::new(PrincipalKind::AgentSession, id)
    }
    pub fn device(id: impl Into<String>) -> Self {
        Self::new(PrincipalKind::Device, id)
    }
    pub fn account(id: impl Into<String>) -> Self {
        Self::new(PrincipalKind::Account, id)
    }

    pub fn with_account_id(mut self, account_id: impl Into<String>) -> Self {
        self.account_id = Some(account_id.into());
        self
    }

    pub fn with_device_id(mut self, device_id: impl Into<String>) -> Self {
        self.device_id = Some(device_id.into());
        self
    }

    pub fn with_on_behalf_of(mut self, principal: Principal) -> Self {
        self.on_behalf_of = Some(Box::new(principal));
        self
    }

    pub fn to_json(&self) -> JsonValue {
        let mut obj = Obj::new()
            .str("kind", self.kind.as_str())
            .str("id", self.id.clone());
        if let Some(v) = &self.account_id {
            obj = obj.str("accountId", v.clone());
        }
        if let Some(v) = &self.device_id {
            obj = obj.str("deviceId", v.clone());
        }
        if let Some(v) = &self.on_behalf_of {
            obj = obj.value("onBehalfOf", v.to_json());
        }
        obj.build()
    }

    /// 解析 wire 的 principal 对象（供 Node 归一后直接使用）。
    pub fn from_json(value: &JsonValue) -> Result<Self, KernelError> {
        if value.as_object().is_none() {
            return Err(KernelError::invalid(
                "type_mismatch",
                "principal must be an object",
            ));
        }
        let kind = value
            .lookup("kind")
            .and_then(|v| v.as_str())
            .and_then(PrincipalKind::parse)
            .ok_or_else(|| KernelError::invalid("type_mismatch", "invalid principal.kind"))?;
        let id = value
            .lookup("id")
            .and_then(|v| v.as_str())
            .filter(|id| !id.is_empty() && id.chars().count() <= 128)
            .ok_or_else(|| KernelError::invalid("missing", "principal.id is required"))?;
        let mut out = Self::new(kind, id);
        out.account_id = value
            .lookup("accountId")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        out.device_id = value
            .lookup("deviceId")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        if let Some(parent) = value.lookup("onBehalfOf") {
            out.on_behalf_of = Some(Box::new(Self::from_json(parent)?));
        }
        Ok(out)
    }
}

/// spec/06 §7.2 的调用预算（缺省最保守：不允许子调用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub max_calls: u64,
    pub max_depth: u32,
    pub max_bytes: u64,
    pub cost_units: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_calls: 0,
            max_depth: 1,
            max_bytes: 0,
            cost_units: 0,
        }
    }
}

impl Budget {
    pub fn new(max_calls: u64, max_depth: u32, max_bytes: u64, cost_units: u64) -> Self {
        Self {
            max_calls,
            max_depth,
            max_bytes,
            cost_units,
        }
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .value("maxCalls", number_u64(self.max_calls))
            .value("maxDepth", number_u64(self.max_depth as u64))
            .value("maxBytes", number_u64(self.max_bytes))
            .value("costUnits", number_u64(self.cost_units))
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, KernelError> {
        if value.as_object().is_none() {
            return Err(KernelError::invalid(
                "type_mismatch",
                "budget must be an object",
            ));
        }
        let mut budget = Self::default();
        // 逐字段解析（保持显式）。
        if let Some(v) = value.lookup("maxCalls") {
            budget.max_calls = parse_uint(v, "budget.maxCalls")?;
        }
        if let Some(v) = value.lookup("maxDepth") {
            let depth = parse_uint(v, "budget.maxDepth")?;
            if depth == 0 || depth > u32::MAX as u64 {
                return Err(
                    KernelError::invalid("out_of_range", "budget.maxDepth out of range")
                        .with_detail(
                            "parameter",
                            JsonValue::String("budget.maxDepth".to_string()),
                        ),
                );
            }
            budget.max_depth = depth as u32;
        }
        if let Some(v) = value.lookup("maxBytes") {
            budget.max_bytes = parse_uint(v, "budget.maxBytes")?;
        }
        if let Some(v) = value.lookup("costUnits") {
            budget.cost_units = parse_uint(v, "budget.costUnits")?;
        }
        Ok(budget)
    }
}

fn parse_uint(value: &JsonValue, parameter: &str) -> Result<u64, KernelError> {
    match value.as_integer() {
        Some(n) if n >= 0 && n <= u64::MAX as i128 => Ok(n as u64),
        Some(_) => Err(KernelError::invalid(
            "out_of_range",
            format!("{} is out of range", parameter),
        )
        .with_detail("parameter", JsonValue::String(parameter.to_string()))),
        None => Err(KernelError::invalid(
            "type_mismatch",
            format!("{} must be an integer", parameter),
        )
        .with_detail("parameter", JsonValue::String(parameter.to_string()))),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingPolicy {
    Pinned,
    Compatible,
    Dynamic,
}

impl Default for BindingPolicy {
    fn default() -> Self {
        BindingPolicy::Compatible
    }
}

impl BindingPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            BindingPolicy::Pinned => "pinned",
            BindingPolicy::Compatible => "compatible",
            BindingPolicy::Dynamic => "dynamic",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pinned" => Some(BindingPolicy::Pinned),
            "compatible" => Some(BindingPolicy::Compatible),
            "dynamic" => Some(BindingPolicy::Dynamic),
            _ => None,
        }
    }
}

/// 请求里的绑定策略/约束（spec/06 §3、spec/10 §5）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BindingRequest {
    pub policy: BindingPolicy,
    pub provider_id: Option<String>,
    pub provider_version: Option<String>,
    pub contract_digest: Option<String>,
}

impl BindingRequest {
    pub fn compatible() -> Self {
        Self::default()
    }

    pub fn pinned(
        provider_id: impl Into<String>,
        provider_version: Option<String>,
        contract_digest: Option<String>,
    ) -> Self {
        Self {
            policy: BindingPolicy::Pinned,
            provider_id: Some(provider_id.into()),
            provider_version,
            contract_digest,
        }
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, KernelError> {
        if value.as_object().is_none() {
            return Err(KernelError::invalid(
                "type_mismatch",
                "binding must be an object",
            ));
        }
        let policy = match value.lookup("policy") {
            Some(v) => v
                .as_str()
                .and_then(BindingPolicy::parse)
                .ok_or_else(|| KernelError::invalid("type_mismatch", "invalid binding.policy"))?,
            None => BindingPolicy::Compatible,
        };
        let optional_string = |key: &str| -> Result<Option<String>, KernelError> {
            match value.lookup(key) {
                None => Ok(None),
                Some(v) => v.as_str().map(|s| Some(s.to_string())).ok_or_else(|| {
                    KernelError::invalid(
                        "type_mismatch",
                        format!("binding.{} must be a string", key),
                    )
                }),
            }
        };
        Ok(Self {
            policy,
            provider_id: optional_string("providerId")?,
            provider_version: optional_string("providerVersion")?,
            contract_digest: optional_string("contractDigest")?,
        })
    }
}

/// 实际绑定（结果信封 `binding`，spec/06 §4）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub capability: String,
    pub major: u32,
    pub contract_digest: String,
    pub provider_id: String,
    pub provider_version: String,
    pub node: String,
    pub package_digest: Option<String>,
}

impl Binding {
    /// 绑定前失败用的占位绑定：providerId=`kitx.host.unbound`；契约未知时摘要用全零。
    pub fn unbound(
        capability: &str,
        major: u32,
        contract_digest: Option<&str>,
        node: &str,
    ) -> Self {
        Self {
            capability: capability.to_string(),
            major,
            contract_digest: contract_digest.unwrap_or(ZERO_DIGEST).to_string(),
            provider_id: UNBOUND_PROVIDER_ID.to_string(),
            provider_version: env!("CARGO_PKG_VERSION").to_string(),
            node: node.to_string(),
            package_digest: None,
        }
    }

    pub fn is_bound(&self) -> bool {
        self.provider_id != UNBOUND_PROVIDER_ID
    }

    pub fn to_json(&self) -> JsonValue {
        let mut obj = Obj::new()
            .str("capability", self.capability.clone())
            .u64("major", self.major as u64)
            .str("contractDigest", self.contract_digest.clone())
            .str("providerId", self.provider_id.clone())
            .str("providerVersion", self.provider_version.clone())
            .str("node", self.node.clone());
        if let Some(package) = &self.package_digest {
            obj = obj.str("packageDigest", package.clone());
        }
        obj.build()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timing {
    pub started_at: String,
    pub ended_at: String,
    pub duration_ms: u64,
}

impl Timing {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("startedAt", self.started_at.clone())
            .str("endedAt", self.ended_at.clone())
            .u64("durationMs", self.duration_ms)
            .build()
    }
}

/// Node 归一后的调用请求（字段对应 spec/06 §3 的 `params`）。
#[derive(Clone, Debug)]
pub struct InvocationRequest {
    /// 调用方生成的请求关联串；只在单连接唯一，原样带回结果信封的 `id`。
    pub request_id: String,
    /// 建议由 Node 预分配（`InvocationId::generate()`）；None 时 Kernel 生成。
    pub invocation_id: Option<String>,
    pub capability: String,
    pub major: u32,
    pub input: JsonValue,
    /// 必填：wire 缺省的连接身份由 Node 解析后填入。
    pub principal: Principal,
    pub timeout_ms: Option<u64>,
    /// wire 的绝对 `deadline`（RFC3339）由 Node 解析成 Unix 毫秒。
    pub deadline_unix_ms: Option<u64>,
    pub budget: Budget,
    pub binding: BindingRequest,
    pub idempotency_key: Option<String>,
    pub expected_contract_digest: Option<String>,
    pub trace_id: Option<String>,
    pub parent_invocation_id: Option<String>,
}

impl InvocationRequest {
    pub fn new(
        request_id: impl Into<String>,
        capability: impl Into<String>,
        major: u32,
        input: JsonValue,
        principal: Principal,
    ) -> Self {
        Self {
            request_id: request_id.into(),
            invocation_id: None,
            capability: capability.into(),
            major,
            input,
            principal,
            timeout_ms: None,
            deadline_unix_ms: None,
            budget: Budget::default(),
            binding: BindingRequest::default(),
            idempotency_key: None,
            expected_contract_digest: None,
            trace_id: None,
            parent_invocation_id: None,
        }
    }

    pub fn with_invocation_id(mut self, invocation_id: impl Into<String>) -> Self {
        self.invocation_id = Some(invocation_id.into());
        self
    }
    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }
    pub fn with_deadline_unix_ms(mut self, deadline_unix_ms: u64) -> Self {
        self.deadline_unix_ms = Some(deadline_unix_ms);
        self
    }
    pub fn with_budget(mut self, budget: Budget) -> Self {
        self.budget = budget;
        self
    }
    pub fn with_binding(mut self, binding: BindingRequest) -> Self {
        self.binding = binding;
        self
    }
    pub fn with_idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }
    pub fn with_expected_contract_digest(mut self, digest: impl Into<String>) -> Self {
        self.expected_contract_digest = Some(digest.into());
        self
    }
    pub fn with_trace_id(mut self, trace_id: impl Into<String>) -> Self {
        self.trace_id = Some(trace_id.into());
        self
    }
    pub fn with_parent_invocation_id(mut self, parent: impl Into<String>) -> Self {
        self.parent_invocation_id = Some(parent.into());
        self
    }

    pub fn target(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }
}

/// Kernel 返回的调用结果（对应 spec/06 §4 的结果信封）。
#[derive(Clone, Debug)]
pub struct InvocationResult {
    pub invocation_id: String,
    pub request_id: String,
    pub status: InvocationStatus,
    pub output: Option<JsonValue>,
    pub error: Option<ErrorObject>,
    pub binding: Binding,
    pub trace_id: String,
    pub parent_invocation_id: Option<String>,
    pub replayed: bool,
    pub timing: Timing,
}

impl InvocationResult {
    pub fn is_success(&self) -> bool {
        matches!(self.status, InvocationStatus::Succeeded)
    }

    pub fn exit_code(&self) -> i32 {
        match &self.error {
            Some(error) => error.code.exit_code(),
            None => 0,
        }
    }

    /// 可直接作为 invoke 结果帧（Node 不需要再拼装）。
    pub fn to_wire_json(&self) -> JsonValue {
        let mut obj = Obj::new()
            .u64("protocol", PROTOCOL_VERSION as u64)
            .str("id", self.request_id.clone())
            .str("invocationId", self.invocation_id.clone())
            .str("status", self.status.as_str());
        if let Some(output) = &self.output {
            obj = obj.value("output", output.clone());
        }
        if let Some(error) = &self.error {
            obj = obj.value("error", error.to_json());
        }
        obj = obj
            .value("binding", self.binding.to_json())
            .str("traceId", self.trace_id.clone());
        if let Some(parent) = &self.parent_invocation_id {
            obj = obj.str("parentInvocationId", parent.clone());
        }
        obj.bool("replayed", self.replayed)
            .value("timing", self.timing.to_json())
            .build()
    }
}

/// 对账/状态查询用的不可变快照（不暴露 control 等内部字段）。
#[derive(Clone, Debug)]
pub struct InvocationSnapshot {
    pub invocation_id: String,
    pub request_id: Option<String>,
    pub capability: String,
    pub major: u32,
    pub status: InvocationStatus,
    pub output: Option<JsonValue>,
    pub error: Option<ErrorObject>,
    pub binding: Option<Binding>,
    pub trace_id: Option<String>,
    pub parent_invocation_id: Option<String>,
    pub replayed: bool,
    pub timing: Option<Timing>,
}

impl InvocationSnapshot {
    /// `status` 方法的响应体（`found=true`）。
    pub fn to_status_json(&self) -> JsonValue {
        let mut obj = Obj::new()
            .bool("found", true)
            .str("invocationId", self.invocation_id.clone())
            .str("status", self.status.as_str());
        if let Some(output) = &self.output {
            obj = obj.value("output", output.clone());
        }
        if let Some(error) = &self.error {
            obj = obj.value("error", error.to_json());
        }
        if let Some(binding) = &self.binding {
            obj = obj.value("binding", binding.to_json());
        }
        obj.build()
    }

    pub fn not_found_status_json() -> JsonValue {
        Obj::new().bool("found", false).build()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelReason {
    NotStarted,
    CancelledByProvider,
    NotCancellable,
    AlreadyCompleted,
    OutcomeUnknown,
    NotFound,
}

impl CancelReason {
    pub fn as_str(self) -> &'static str {
        match self {
            CancelReason::NotStarted => "not_started",
            CancelReason::CancelledByProvider => "cancelled_by_provider",
            CancelReason::NotCancellable => "not_cancellable",
            CancelReason::AlreadyCompleted => "already_completed",
            CancelReason::OutcomeUnknown => "outcome_unknown",
            CancelReason::NotFound => "not_found",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelResult {
    pub invocation_id: Option<String>,
    pub cancelled: bool,
    pub reason: CancelReason,
    /// 返回时的当前状态（用于排障；最终以结果帧为准）。
    pub status: Option<InvocationStatus>,
}

impl CancelResult {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .opt_str("invocationId", self.invocation_id.clone())
            .bool("cancelled", self.cancelled)
            .str("reason", self.reason.as_str())
            .build()
    }
}

/// 依据错误码决定终态（spec/07 §7 的 status↔error 一致性）。
pub fn status_for_error_code(code: ErrorCode) -> InvocationStatus {
    match code {
        ErrorCode::CANCELLED => InvocationStatus::Cancelled,
        ErrorCode::TIMED_OUT => InvocationStatus::TimedOut,
        ErrorCode::OUTCOME_UNKNOWN => InvocationStatus::Unknown,
        _ => InvocationStatus::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_standard::json::parse_json;

    #[test]
    fn zero_digest_has_the_required_shape() {
        assert_eq!(ZERO_DIGEST.len(), 71);
        assert!(ZERO_DIGEST.starts_with("sha256:"));
        assert!(ZERO_DIGEST[7..].bytes().all(|b| b == b'0'));
    }

    #[test]
    fn parses_principal_and_budget_from_wire_json() {
        let raw = parse_json(
            r#"{"kind":"agent_session","id":"as-1","onBehalfOf":{"kind":"local_user","id":"u-1"}}"#,
        )
        .unwrap();
        let principal = Principal::from_json(&raw).unwrap();
        assert_eq!(principal.kind, PrincipalKind::AgentSession);
        assert_eq!(principal.on_behalf_of.as_ref().unwrap().id, "u-1");
        assert_eq!(
            principal.to_json().lookup("kind").and_then(|v| v.as_str()),
            Some("agent_session")
        );

        let raw = parse_json(r#"{"maxCalls":4,"maxDepth":3}"#).unwrap();
        let budget = Budget::from_json(&raw).unwrap();
        assert_eq!(budget, Budget::new(4, 3, 0, 0));
        let bad = parse_json(r#"{"maxDepth":0}"#).unwrap();
        assert_eq!(
            Budget::from_json(&bad).unwrap_err().code,
            ErrorCode::INVALID_ARGUMENT
        );
    }

    #[test]
    fn unbound_binding_is_marked_with_the_host_provider_id() {
        let binding = Binding::unbound("kitx.example.greet", 1, None, "node-local");
        assert!(!binding.is_bound());
        assert_eq!(binding.contract_digest, ZERO_DIGEST);
        assert_eq!(binding.provider_id, UNBOUND_PROVIDER_ID);
        assert_eq!(
            binding
                .to_json()
                .lookup("providerId")
                .and_then(|v| v.as_str()),
            Some(UNBOUND_PROVIDER_ID)
        );
    }
}
