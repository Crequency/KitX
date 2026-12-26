//! Console/stdio 的 Agent run producer（Phase 2）：在 worker 线程跑 `run_agent`，
//! 审批点通过 `ApprovalRegistry` 阻塞等待 Console resolve，stdio 主循环保持响应。
//!
//! 边界：
//! - 不接受调用方指定 principal/policy/grant/文件路径；runId 服务端生成；
//! - 缺真实 Provider manifests / governance 时 fail closed（`agent.provider_runtime_missing`/
//!   `agent.governance_missing`），不构造假 run；
//! - 不把 Agent `ActionRequest.input` 放上 wire（`ApprovalView::from_agent_card` 脱敏）；
//! - `run.cancel` 本轮只保证取消该 run 的 pending approval，并置 cancelRequested；
//!   `run_agent` 没有外部 cooperative cancel handle 时，不能承诺立即终止正在执行的模型/工具。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kitx_agent_runtime::{is_valid_trace_id, RunLimits};
use kitx_governance::kernel_adapter::{permission_resources, principal_from_kernel};
use kitx_governance::{
    Constraints, Grant, Principal as GovernancePrincipal, PrincipalKind, ResourcePattern,
    RevokeOutcome,
};
use kitx_kernel::{Kernel, Principal};
use kitx_model_gateway::observability::{DEFAULT_REDACTION_POLICY_ID, REDACTED, TRACE_SCHEMA_ID};
use kitx_standard::json::{to_json_string, JsonValue, Number};

use crate::agent::{run_agent, run_agent_with_gateway_model, AgentApprovalChoice, AgentRunOptions};
use crate::approval::RuntimeApprovalRecorder;
use crate::approvals::{
    ApprovalError, ApprovalRegistry, ApprovalStatus, ApprovalView, AuthorizationScopeHint,
    WaitDecision, DEFAULT_APPROVAL_TTL_MS,
};
use crate::console_api::{principal_to_json, resource_pattern_to_json};
use crate::ulid::ulid;

/// 单次 run 的脚本条数上限。
pub const MAX_AGENT_SCRIPT_STEPS: usize = 128;
/// goal 文本上限。
pub const MAX_AGENT_GOAL_CHARS: usize = 4096;
/// 保留的终态 run 数量（内存，不持久化）。
pub const MAX_RETAINED_RUNS: usize = 64;
/// 单 Agent run 保留的脱敏 trace 信封上限（超出截断并标 storage_truncated）。
pub const MAX_AGENT_TRACE_EVENTS: usize = 2_000;
/// 单 Agent run 留存脱敏 trace 的总字节上限（超出截断并标 storage_truncated）。
pub const MAX_AGENT_TRACE_BYTES: usize = 1024 * 1024;
/// run.trace 对 Agent run 的默认/最大每页条数（与 workflow run 分页口径一致）。
pub const DEFAULT_AGENT_TRACE_LIMIT: usize = 200;
pub const MAX_AGENT_TRACE_LIMIT: usize = 500;

/// 每 run 的 approval recorder 路由；由 assembly 的 GovernanceApproval dispatcher 实现。
pub trait RecorderRoute: Send + Sync {
    fn register(&self, run_id: &str, recorder: Arc<RuntimeApprovalRecorder>);
    fn unregister(&self, run_id: &str);
}

/// 没有 governance dispatcher 时的保守实现（不注册；审批通过后 governance 仍会拒绝）。
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopRecorderRoute;

impl RecorderRoute for NoopRecorderRoute {
    fn register(&self, _run_id: &str, _recorder: Arc<RuntimeApprovalRecorder>) {}
    fn unregister(&self, _run_id: &str) {}
}

/// 构造 AgentRunHost 所需的组合根快照。
#[derive(Clone)]
pub struct AgentRunHostConfig {
    pub kernel: Arc<Kernel>,
    /// 来自真实 ProviderRuntime 的 manifests；为空时 fail closed。
    pub provider_manifests: Vec<JsonValue>,
    /// Node 默认用户 principal（Agent 以 agent_session(runId).on_behalf_of(default) 运行）。
    pub default_principal: Principal,
    /// 与 Kernel/Governance 共享的 GrantStore；None 时 fail closed。
    pub grant_store: Option<Arc<kitx_governance::GrantStore>>,
    /// 用户/宿主 issuer（不是 request.subject 的 AgentSession）。
    pub grant_issuer: Option<kitx_governance::Principal>,
    pub registry: Arc<ApprovalRegistry>,
    pub recorder_route: Arc<dyn RecorderRoute>,
    pub limits: RunLimits,
    pub include_test_only: bool,
    /// 审批 TTL；默认 300s，实际 expiry 还会被 run deadline 截断。
    pub approval_ttl_ms: u64,
}

/// `run.start` 的服务端请求；不包含 principal/policy/grant。
#[derive(Clone)]
pub struct AgentRunStartRequest {
    pub goal: String,
    pub goal_id: Option<String>,
    pub trace_id: Option<String>,
    pub script: Vec<JsonValue>,
}

impl std::fmt::Debug for AgentRunStartRequest {
    /// 只打印元数据；script 里可能含工具输入，绝不能随 Debug 进日志。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgentRunStartRequest")
            .field("goal_chars", &self.goal.chars().count())
            .field("goal_id", &self.goal_id)
            .field("trace_id", &self.trace_id)
            .field("script_steps", &self.script.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRunStarted {
    pub run_id: String,
    pub trace_id: String,
    pub status: String,
}

impl AgentRunStarted {
    pub fn to_json(&self) -> JsonValue {
        object(vec![
            ("runId", text(&self.run_id)),
            ("traceId", text(&self.trace_id)),
            ("status", text(&self.status)),
        ])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRunStatus {
    pub run_id: String,
    pub trace_id: String,
    pub status: String,
    pub started_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub pending_approvals: usize,
    pub cancel_requested: bool,
}

impl AgentRunStatus {
    pub fn to_json(&self) -> JsonValue {
        object(vec![
            ("runId", text(&self.run_id)),
            ("traceId", text(&self.trace_id)),
            ("status", text(&self.status)),
            ("startedAtMs", number(self.started_at_ms)),
            (
                "endedAtMs",
                self.finished_at_ms.map(number).unwrap_or(JsonValue::Null),
            ),
            (
                "exitCode",
                self.exit_code
                    .map(|value| JsonValue::Number(Number::new(value.to_string())))
                    .unwrap_or(JsonValue::Null),
            ),
            ("error", opt_text(self.error.as_deref())),
            ("pendingApprovals", number(self.pending_approvals as u64)),
            ("cancelRequested", JsonValue::Bool(self.cancel_requested)),
        ])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRunCancel {
    pub run_id: String,
    pub cancelled: bool,
    pub cancel_requested: bool,
    pub pending_approvals_cancelled: usize,
    pub status: String,
    pub note: String,
}

impl AgentRunCancel {
    pub fn to_json(&self) -> JsonValue {
        object(vec![
            ("runId", text(&self.run_id)),
            ("cancelled", JsonValue::Bool(self.cancelled)),
            ("cancelRequested", JsonValue::Bool(self.cancel_requested)),
            (
                "pendingApprovalsCancelled",
                number(self.pending_approvals_cancelled as u64),
            ),
            ("status", text(&self.status)),
            ("note", text(&self.note)),
        ])
    }
}

/// `run.authorize` 请求；只允许这三个字段，scope 由 host 派生。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRunAuthorizeRequest {
    pub run_id: String,
    pub approval_id: String,
    pub expected_card_digest: String,
}

/// 一次显式 run 授权的可审计结果（不表示 Ask 已批准）。
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRunAuthorization {
    pub run_id: String,
    pub approval_id: String,
    pub grant_id: String,
    pub reused: bool,
    pub issuer: GovernancePrincipal,
    pub subject: GovernancePrincipal,
    pub capabilities: Vec<String>,
    pub resources: Vec<ResourcePattern>,
    pub max_calls: u64,
    pub expires_at_ms: u64,
    pub require_approval: bool,
}

impl AgentRunAuthorization {
    pub fn to_json(&self) -> JsonValue {
        object(vec![
            ("runId", text(&self.run_id)),
            ("approvalId", text(&self.approval_id)),
            ("grantId", text(&self.grant_id)),
            ("reused", JsonValue::Bool(self.reused)),
            ("issuer", principal_to_json(&self.issuer)),
            ("subject", principal_to_json(&self.subject)),
            ("capabilities", string_array(&self.capabilities)),
            (
                "resources",
                JsonValue::Array(
                    self.resources
                        .iter()
                        .map(resource_pattern_to_json)
                        .collect(),
                ),
            ),
            (
                "constraints",
                object(vec![
                    ("maxCalls", number(self.max_calls)),
                    ("expiresAtMs", number(self.expires_at_ms)),
                    ("requireApproval", JsonValue::Bool(self.require_approval)),
                ]),
            ),
        ])
    }
}

/// `run.authorize` 的结构化错误；`Approval` 保留 registry 的 approval.* 语义。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentRunAuthorizeError {
    Approval(ApprovalError),
    RunNotFound,
    RunNotRunning {
        status: String,
    },
    Invalid {
        reason: &'static str,
        message: String,
    },
    Governance {
        code: &'static str,
        message: String,
    },
}

impl AgentRunAuthorizeError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Approval(error) => error.code(),
            Self::RunNotFound => "run.not_found",
            Self::RunNotRunning { .. } => "run.authorize.run_not_running",
            Self::Invalid { .. } => "invalid_argument",
            Self::Governance { code, .. } => code,
        }
    }

    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Invalid { reason, .. } => Some(*reason),
            _ => None,
        }
    }

    pub fn approval_status(&self) -> Option<ApprovalStatus> {
        match self {
            Self::Approval(ApprovalError::NotPending { status })
            | Self::Approval(ApprovalError::AlreadyResolved { status }) => Some(*status),
            Self::Approval(ApprovalError::Expired) => Some(ApprovalStatus::Expired),
            _ => None,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Approval(error) => error.message(),
            Self::RunNotFound => "run 不存在或已清理".to_string(),
            Self::RunNotRunning { status } => {
                format!("run 已不是 running（{status}），不能再授权")
            }
            Self::Invalid { message, .. } | Self::Governance { message, .. } => message.clone(),
        }
    }
}

/// 独立于 governance allow/deny 的 grant 生命周期审计事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentGrantAuditEvent {
    pub event: &'static str,
    pub run_id: String,
    pub approval_id: Option<String>,
    pub grant_id: String,
    pub at_ms: u64,
    pub reason: Option<String>,
    pub capability: Option<String>,
    pub max_calls: Option<u64>,
    pub expires_at_ms: Option<u64>,
}

impl AgentGrantAuditEvent {
    pub fn to_json(&self) -> JsonValue {
        object(vec![
            ("event", text(self.event)),
            ("runId", text(&self.run_id)),
            ("approvalId", opt_text(self.approval_id.as_deref())),
            ("grantId", text(&self.grant_id)),
            ("atMs", number(self.at_ms)),
            ("reason", opt_text(self.reason.as_deref())),
            ("capability", opt_text(self.capability.as_deref())),
            (
                "maxCalls",
                self.max_calls.map(number).unwrap_or(JsonValue::Null),
            ),
            (
                "expiresAtMs",
                self.expires_at_ms.map(number).unwrap_or(JsonValue::Null),
            ),
        ])
    }
}

/// Agent 内部 kernel tool call 的只读摘要；不含 input/output 原文。
#[derive(Clone, Debug, PartialEq)]
pub struct AgentInvocationSummary {
    pub run_id: String,
    pub trace_id: String,
    pub invocation_id: String,
    pub request_id: String,
    pub capability: String,
    pub major: u32,
    pub principal: JsonValue,
    pub status: String,
    pub started_at_unix_ms: u64,
    pub duration_ms: u64,
    pub error_code: Option<String>,
    pub replayed: bool,
}

/// Node 宿主把 Agent tool call 写入同一 invocations ring 的 observer。
pub trait AgentInvocationObserver: Send + Sync {
    fn record(&self, summary: &AgentInvocationSummary);
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRunError {
    pub code: &'static str,
    pub message: String,
}

impl AgentRunError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

fn text(value: &str) -> JsonValue {
    JsonValue::String(value.to_string())
}

fn string_array(values: &[String]) -> JsonValue {
    JsonValue::Array(values.iter().map(|value| text(value)).collect())
}

fn number(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn opt_text(value: Option<&str>) -> JsonValue {
    match value {
        Some(value) => text(value),
        None => JsonValue::Null,
    }
}

fn object(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

fn now_ms() -> u64 {
    crate::ulid::now_unix_ms()
}

#[derive(Clone, Debug)]
struct RetainedAgentTrace {
    events: Vec<JsonValue>,
    total_events: usize,
    storage_truncated: bool,
    redaction: JsonValue,
}

struct RunEntry {
    trace_id: String,
    status: String,
    started_at_ms: u64,
    finished_at_ms: Option<u64>,
    exit_code: Option<i32>,
    error: Option<String>,
    cancel_requested: bool,
    /// 已脱敏的 Agent Trace 事件留存（由 agent_trace_envelopes_document 产物构造；绝不存 raw）。
    trace: Option<RetainedAgentTrace>,
    trace_error: Option<String>,
}

#[derive(Default)]
struct RunTable {
    runs: HashMap<String, RunEntry>,
    finished_order: VecDeque<String>,
}

#[derive(Clone, Debug)]
struct RunGrantBinding {
    grant_id: String,
    approval_id: String,
    expires_at_ms: i64,
    capability: Option<String>,
}

struct HostInner {
    config: AgentRunHostConfig,
    runs: Mutex<RunTable>,
    authorizations: Mutex<HashMap<String, Vec<RunGrantBinding>>>,
    grant_audit: Mutex<VecDeque<AgentGrantAuditEvent>>,
    invocation_observer: Mutex<Option<Arc<dyn AgentInvocationObserver>>>,
    /// 显式 opt-in 的真实 gateway 模型；None 时保持 scripted 默认。
    gateway_model: Mutex<Option<crate::agent::GatewayDecisionModelConfig>>,
    /// 串行化「检查 run running + 发 grant/记 binding」与「mark terminal + revoke」；不得等待 worker。
    lifecycle: Mutex<()>,
    /// 单 run trace 留存上限：(最大事件数, 最大总字节数)。
    trace_retention: Mutex<(usize, usize)>,
}

/// Agent run 管理器；clone 共享同一张 run 表与 registry。
#[derive(Clone)]
pub struct AgentRunHost {
    inner: Arc<HostInner>,
}

/// 只对 pending 的 Agent 普通工具卡派生可授权 scope；其他卡返回 run.authorize_not_eligible。
fn resolve_authorization_scope(
    kernel: &Kernel,
    view: &ApprovalView,
) -> Result<(String, Vec<ResourcePattern>), &'static str> {
    if view.source != "agent"
        || !matches!(view.kind.as_str(), "read_only_tool" | "side_effect_tool")
    {
        return Err("run.authorize_not_eligible");
    }
    let capability = view
        .capability
        .as_deref()
        .ok_or("run.authorize_not_eligible")?;
    let (id, major_text) = capability
        .rsplit_once('@')
        .ok_or("run.authorize_not_eligible")?;
    let major = major_text
        .parse::<u32>()
        .map_err(|_| "run.authorize_not_eligible")?;
    let contract = kernel.contract(id, major).ok_or("contract_missing")?;
    let resources = permission_resources(&contract).map_err(|_| "resource_invalid")?;
    Ok((format!("{id}@{major}"), resources))
}

fn observe_agent_invocations(
    observer: &dyn AgentInvocationObserver,
    run_id: &str,
    trace_id: &str,
    principal: &GovernancePrincipal,
    payload: &JsonValue,
) {
    let Some(items) = payload.lookup("trace").and_then(|trace| {
        trace
            .lookup("envelopes")
            .and_then(JsonValue::as_array)
            .or_else(|| trace.lookup("events").and_then(JsonValue::as_array))
    }) else {
        return;
    };
    let principal_json = principal_to_json(principal);
    for envelope in items {
        // 真实 report 是 {kind,atMs,payload:{...}} envelope；兼容旧的 events 视图则直接用 event。
        let event = envelope
            .lookup("payload")
            .filter(|value| value.as_object().is_some())
            .unwrap_or(envelope);
        let kind = envelope
            .lookup("kind")
            .and_then(JsonValue::as_str)
            .or_else(|| event.lookup("kind").and_then(JsonValue::as_str));
        if kind != Some("tool_call_finished") {
            continue;
        }
        let Some(invocation_id) = event.lookup("invocationId").and_then(JsonValue::as_str) else {
            continue;
        };
        if invocation_id.is_empty() {
            continue;
        }
        let target = event
            .lookup("capability")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let (capability, major) = target
            .rsplit_once('@')
            .map_or((target, 0u32), |(id, major)| {
                (id, major.parse::<u32>().unwrap_or(0))
            });
        let status = event
            .lookup("status")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
            .to_string();
        let duration_ms = event
            .lookup("durationMs")
            .and_then(JsonValue::as_integer)
            .and_then(|value| u64::try_from(value).ok())
            .unwrap_or(0);
        let finished_at_ms = envelope
            .lookup("atMs")
            .or_else(|| event.lookup("atMs"))
            .and_then(JsonValue::as_integer)
            .and_then(|value| u64::try_from(value).ok())
            .unwrap_or(0);
        let error_code = event
            .lookup("failure")
            .and_then(|failure| failure.lookup("code"))
            .and_then(JsonValue::as_str)
            .map(str::to_string);
        observer.record(&AgentInvocationSummary {
            run_id: run_id.to_string(),
            trace_id: trace_id.to_string(),
            invocation_id: invocation_id.to_string(),
            request_id: format!("agent-{invocation_id}"),
            capability: capability.to_string(),
            major,
            principal: principal_json.clone(),
            status,
            started_at_unix_ms: finished_at_ms.saturating_sub(duration_ms),
            duration_ms,
            error_code,
            replayed: false,
        });
    }
}
fn authorization_scope_hint(
    kernel: &Kernel,
    view: &ApprovalView,
    subject: &GovernancePrincipal,
) -> Option<AuthorizationScopeHint> {
    let (capability, resources) = resolve_authorization_scope(kernel, view).ok()?;
    Some(AuthorizationScopeHint {
        eligible: true,
        reason: None,
        subject: Some(principal_to_json(subject)),
        capabilities: vec![capability],
        resources: resources.iter().map(resource_pattern_to_json).collect(),
        max_calls: 1,
        expires_at_ms: view.expires_at_ms,
    })
}
impl HostInner {
    fn push_grant_audit(&self, event: AgentGrantAuditEvent) {
        if let Ok(mut log) = self.grant_audit.lock() {
            log.push_back(event);
            while log.len() > 256 {
                log.pop_front();
            }
        }
    }

    fn revoke_run_grants(&self, run_id: &str, reason: &str) -> usize {
        let bindings = self
            .authorizations
            .lock()
            .map(|mut map| map.remove(run_id).unwrap_or_default())
            .unwrap_or_default();
        let Some(store) = self.config.grant_store.as_ref() else {
            return 0;
        };
        let now = now_ms();
        let mut revoked = 0usize;
        for binding in bindings {
            if store.revoke_with_outcome(&binding.grant_id, now as i64)
                == RevokeOutcome::NewlyRevoked
            {
                revoked += 1;
                self.push_grant_audit(AgentGrantAuditEvent {
                    event: "grant.revoked",
                    run_id: run_id.to_string(),
                    approval_id: Some(binding.approval_id),
                    grant_id: binding.grant_id,
                    at_ms: now,
                    reason: Some(reason.to_string()),
                    capability: binding.capability,
                    max_calls: Some(1),
                    expires_at_ms: Some(binding.expires_at_ms as u64),
                });
            }
        }
        revoked
    }

    fn sweep_expired_grants(&self, now_ms: u64) -> usize {
        let Some(store) = self.config.grant_store.as_ref() else {
            return 0;
        };
        let mut expired: Vec<(String, RunGrantBinding)> = Vec::new();
        if let Ok(mut map) = self.authorizations.lock() {
            let run_ids: Vec<String> = map.keys().cloned().collect();
            for run_id in run_ids {
                let empty = if let Some(bindings) = map.get_mut(&run_id) {
                    let mut keep = Vec::new();
                    for binding in bindings.drain(..) {
                        if binding.expires_at_ms <= now_ms as i64 {
                            expired.push((run_id.clone(), binding));
                        } else {
                            keep.push(binding);
                        }
                    }
                    *bindings = keep;
                    bindings.is_empty()
                } else {
                    false
                };
                if empty {
                    map.remove(&run_id);
                }
            }
        }
        let mut revoked = 0usize;
        for (run_id, binding) in expired {
            if store.revoke_with_outcome(&binding.grant_id, now_ms as i64)
                == RevokeOutcome::NewlyRevoked
            {
                revoked += 1;
                self.push_grant_audit(AgentGrantAuditEvent {
                    event: "grant.revoked",
                    run_id,
                    approval_id: Some(binding.approval_id),
                    grant_id: binding.grant_id,
                    at_ms: now_ms,
                    reason: Some("grant_expired".to_string()),
                    capability: binding.capability,
                    max_calls: Some(1),
                    expires_at_ms: Some(binding.expires_at_ms as u64),
                });
            }
        }
        revoked
    }
}
impl AgentRunHost {
    pub fn new(config: AgentRunHostConfig) -> Self {
        Self {
            inner: Arc::new(HostInner {
                config,
                runs: Mutex::new(RunTable::default()),
                authorizations: Mutex::new(HashMap::new()),
                grant_audit: Mutex::new(VecDeque::new()),
                invocation_observer: Mutex::new(None),
                gateway_model: Mutex::new(None),
                lifecycle: Mutex::new(()),
                trace_retention: Mutex::new((MAX_AGENT_TRACE_EVENTS, MAX_AGENT_TRACE_BYTES)),
            }),
        }
    }

    /// 配置单 run 的 trace 留存上限（事件数, 总字节数）；仅影响此后完成的 run。
    pub fn set_trace_retention_limits(&self, max_events: usize, max_bytes: usize) {
        if let Ok(mut limits) = self.inner.trace_retention.lock() {
            *limits = (max_events.max(1), max_bytes.max(1));
        }
    }

    /// 立即返回 runId；worker 在独立线程推进。缺依赖时同步失败，不接受假 run。
    pub fn start(&self, request: AgentRunStartRequest) -> Result<AgentRunStarted, AgentRunError> {
        if self.inner.config.provider_manifests.is_empty() {
            return Err(AgentRunError::new(
                "agent.provider_runtime_missing",
                "没有真实 ProviderRuntime manifest；拒绝以空 manifests 起 Agent run",
            ));
        }
        if self.inner.config.grant_store.is_none() || self.inner.config.grant_issuer.is_none() {
            return Err(AgentRunError::new(
                "agent.governance_missing",
                "没有注入 governance GrantStore/issuer；拒绝起 Agent run",
            ));
        }
        let gateway_model = self
            .inner
            .gateway_model
            .lock()
            .map_err(|_| AgentRunError::new("internal", "gateway model lock poisoned"))?
            .clone();
        let goal = request.goal.trim().to_string();
        if goal.is_empty() {
            return Err(AgentRunError::new("agent.script_invalid", "goal 不能为空"));
        }
        if goal.chars().count() > MAX_AGENT_GOAL_CHARS {
            return Err(AgentRunError::new(
                "agent.script_invalid",
                format!("goal 超过 {MAX_AGENT_GOAL_CHARS} 字符"),
            ));
        }
        if let Some(_config) = &gateway_model {
            if !request.script.is_empty() {
                return Err(AgentRunError::new(
                    "agent.script_invalid",
                    "真实 gateway 模型模式不接受 script；必须显式 opt-in 并留空",
                ));
            }
        } else {
            if request.script.is_empty() {
                return Err(AgentRunError::new(
                    "agent.script_invalid",
                    "script 不能为空（Console 必须显式给出要执行的决定）",
                ));
            }
            if request.script.len() > MAX_AGENT_SCRIPT_STEPS {
                return Err(AgentRunError::new(
                    "agent.script_invalid",
                    format!("script 超过 {MAX_AGENT_SCRIPT_STEPS} 条"),
                ));
            }
            for (index, decision) in request.script.iter().enumerate() {
                let shape_ok = decision
                    .lookup("kind")
                    .and_then(JsonValue::as_str)
                    .map(|kind| !kind.is_empty())
                    .unwrap_or(false);
                if !shape_ok {
                    return Err(AgentRunError::new(
                        "agent.script_invalid",
                        format!("script[{index}] 缺少非空 kind"),
                    ));
                }
            }
        }
        let run_id = format!("run-{}", ulid());
        let trace_id = match request.trace_id.as_deref() {
            Some(trace_id) => {
                if trace_id.trim().is_empty() || trace_id.chars().count() > 128 {
                    return Err(AgentRunError::new(
                        "agent.script_invalid",
                        "traceId 必须非空且不超过 128 字符",
                    ));
                }
                if !is_valid_trace_id(trace_id) {
                    return Err(AgentRunError::new(
                        "agent.script_invalid",
                        "traceId 不符合 kitx trace id 规则",
                    ));
                }
                trace_id.to_string()
            }
            None => run_id.clone(),
        };
        let goal_id = request
            .goal_id
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| format!("goal-{run_id}"));
        let started_at_ms = now_ms();
        {
            let mut table = self
                .inner
                .runs
                .lock()
                .map_err(|_| AgentRunError::new("internal", "run table lock poisoned"))?;
            if table.runs.contains_key(&run_id) {
                return Err(AgentRunError::new("agent.run_duplicate", "runId 冲突"));
            }
            table.runs.insert(
                run_id.clone(),
                RunEntry {
                    trace_id: trace_id.clone(),
                    status: "running".to_string(),
                    started_at_ms,
                    finished_at_ms: None,
                    exit_code: None,
                    error: None,
                    cancel_requested: false,
                    trace: None,
                    trace_error: None,
                },
            );
            while table.runs.len() > MAX_RETAINED_RUNS {
                let Some(oldest) = table.finished_order.pop_front() else {
                    break;
                };
                table.runs.remove(&oldest);
            }
        }
        let inner = Arc::clone(&self.inner);
        let worker_run_id = run_id.clone();
        let worker_trace_id = trace_id.clone();
        let worker_goal = goal;
        let worker_goal_id = goal_id;
        let worker_script = request.script;
        let worker_gateway_model = gateway_model;
        if let Err(error) = thread::Builder::new()
            .name(format!("kitx-agent-run-{worker_run_id}"))
            .spawn(move || {
                run_worker(
                    inner,
                    worker_run_id,
                    worker_trace_id,
                    worker_goal,
                    worker_goal_id,
                    worker_script,
                    worker_gateway_model,
                );
            })
        {
            self.mark_failed(&run_id, format!("无法启动 run worker：{error}"));
            return Err(AgentRunError::new("internal", "无法启动 Agent run worker"));
        }
        Ok(AgentRunStarted {
            run_id,
            trace_id,
            status: "running".to_string(),
        })
    }

    pub fn status(&self, run_id: &str) -> Option<AgentRunStatus> {
        self.inner.sweep_expired_grants(now_ms());
        let pending_approvals = self.inner.config.registry.pending_count_for_run(run_id);
        let table = self.inner.runs.lock().ok()?;
        let entry = table.runs.get(run_id)?;
        Some(AgentRunStatus {
            run_id: run_id.to_string(),
            trace_id: entry.trace_id.clone(),
            status: entry.status.clone(),
            started_at_ms: entry.started_at_ms,
            finished_at_ms: entry.finished_at_ms,
            exit_code: entry.exit_code,
            error: entry.error.clone(),
            pending_approvals,
            cancel_requested: entry.cancel_requested,
        })
    }

    /// run.trace：返回该 Agent run 已脱敏的 `kitx.trace/v1` 事件页（支持与 workflow 一致的
    /// `afterSeq` / `limit` 分页）。run 不存在返回 None（由 Node 决定 run.not_found）。
    /// 返回载荷区分分页 `hasMore` 与存储截断 `truncated`（事件/字节上限）。
    pub fn trace(
        &self,
        run_id: &str,
        after_seq: Option<u64>,
        limit: Option<usize>,
    ) -> Option<JsonValue> {
        let table = self.inner.runs.lock().ok()?;
        let entry = table.runs.get(run_id)?;
        let Some(trace) = entry.trace.as_ref() else {
            let reason = if entry.status == "running" {
                "run_running".to_string()
            } else {
                entry
                    .trace_error
                    .clone()
                    .unwrap_or_else(|| "trace_unavailable".to_string())
            };
            return Some(JsonValue::Object(vec![
                ("runId".to_string(), text(run_id)),
                ("traceId".to_string(), text(&entry.trace_id)),
                ("available".to_string(), JsonValue::Bool(false)),
                ("reason".to_string(), text(&reason)),
                ("events".to_string(), JsonValue::Array(Vec::new())),
                ("total".to_string(), number(0)),
                ("returned".to_string(), number(0)),
                ("hasMore".to_string(), JsonValue::Bool(false)),
                ("truncated".to_string(), JsonValue::Bool(false)),
            ]));
        };
        let page = page_agent_trace(trace, after_seq, limit);
        let mut pairs: Vec<(&str, JsonValue)> = vec![
            ("runId", text(run_id)),
            ("traceId", text(&entry.trace_id)),
            ("available", JsonValue::Bool(true)),
            ("events", JsonValue::Array(page.events)),
            ("total", number(page.total as u64)),
            ("returned", number(page.returned as u64)),
            ("hasMore", JsonValue::Bool(page.has_more)),
            ("truncated", JsonValue::Bool(page.truncated)),
        ];
        if let Some(after) = after_seq {
            pairs.push(("afterSeq", number(after)));
        }
        pairs.push(("redaction", page.redaction));
        Some(JsonValue::Object(
            pairs
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        ))
    }

    /// 显式 opt-in 真实 gateway 模型；必须在 start 前调用。传 None 恢复默认 scripted。
    pub fn set_gateway_model(
        &self,
        config: Option<crate::agent::GatewayDecisionModelConfig>,
    ) -> Result<(), String> {
        if let Some(config) = &config {
            config.validate()?;
        }
        let mut slot = self
            .inner
            .gateway_model
            .lock()
            .map_err(|_| "gateway model lock poisoned".to_string())?;
        *slot = config;
        Ok(())
    }

    /// 安装 Node 的 invocations observer（由 host 组合根在 set_agent_run_host 时注入；Weak core 避免环）。
    pub fn set_invocation_observer(&self, observer: Arc<dyn AgentInvocationObserver>) {
        if let Ok(mut slot) = self.inner.invocation_observer.lock() {
            *slot = Some(observer);
        }
    }

    /// 显式授权当前 pending Agent 普通工具卡：签发 run 绑定、单次、窄范围 Grant。
    /// 不是批准；调用方仍需 approvals.resolve 解除 Ask。
    pub fn authorize(
        &self,
        request: &AgentRunAuthorizeRequest,
    ) -> Result<AgentRunAuthorization, AgentRunAuthorizeError> {
        let now = now_ms();
        self.inner.sweep_expired_grants(now);
        // 与 worker 的 terminal+revoke 同一把生命周期锁：authorize 返回前 worker 不能完成收尾；
        // authorize 释放后 worker 才能 terminal+revoke，或在 terminal 后 authorize 直接拒绝。
        let _lifecycle = self
            .inner
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        {
            let table = self
                .inner
                .runs
                .lock()
                .map_err(|_| AgentRunAuthorizeError::Governance {
                    code: "internal",
                    message: "run table lock poisoned".to_string(),
                })?;
            let Some(entry) = table.runs.get(&request.run_id) else {
                return Err(AgentRunAuthorizeError::RunNotFound);
            };
            if entry.status != "running" || entry.cancel_requested {
                return Err(AgentRunAuthorizeError::RunNotRunning {
                    status: entry.status.clone(),
                });
            }
        }
        let Some(store) = self.inner.config.grant_store.as_ref() else {
            return Err(AgentRunAuthorizeError::Governance {
                code: "agent.governance_missing",
                message: "没有注入 governance GrantStore".to_string(),
            });
        };
        let Some(issuer) = self.inner.config.grant_issuer.clone() else {
            return Err(AgentRunAuthorizeError::Governance {
                code: "agent.governance_missing",
                message: "没有注入 grant_issuer".to_string(),
            });
        };
        if !matches!(
            issuer.kind,
            PrincipalKind::LocalUser | PrincipalKind::Account
        ) {
            return Err(AgentRunAuthorizeError::Governance {
                code: "agent.authorization_failed",
                message: "grant_issuer 必须是 local_user 或 account".to_string(),
            });
        }
        let subject = GovernancePrincipal::agent_session(request.run_id.clone())
            .with_on_behalf_of(principal_from_kernel(&self.inner.config.default_principal));
        let view = self
            .inner
            .config
            .registry
            .pending_view_checked(&request.approval_id, now)
            .map_err(AgentRunAuthorizeError::Approval)?;
        if view.card_digest != request.expected_card_digest {
            return Err(AgentRunAuthorizeError::Approval(ApprovalError::Stale));
        }
        if view.run_id != request.run_id {
            return Err(AgentRunAuthorizeError::Invalid {
                reason: "run_id_mismatch",
                message: "approval card 不属于该 run".to_string(),
            });
        }
        let (capability, resources) = resolve_authorization_scope(&self.inner.config.kernel, &view)
            .map_err(|reason| AgentRunAuthorizeError::Invalid {
                reason,
                message: match reason {
                    "run.authorize_not_eligible" => "该卡不是可授权的 Agent 普通工具卡".to_string(),
                    "contract_missing" => "找不到该 capability 的契约".to_string(),
                    _ => "契约资源要求无效".to_string(),
                },
            })?;
        if view.expires_at_ms <= now {
            return Err(AgentRunAuthorizeError::Approval(ApprovalError::Expired));
        }
        let grant_id = format!("grant-console-{}", ulid());
        let expires_at_ms = view.expires_at_ms;
        let grant = Grant::new(
            grant_id.clone(),
            issuer.clone(),
            subject.clone(),
            vec![capability.clone()],
            resources.clone(),
        )
        .with_constraints(Constraints {
            expires_at: Some(expires_at_ms as i64),
            max_calls: Some(1),
            require_approval: true,
            ..Default::default()
        });
        let issue_grant = grant.clone();
        let issue_grant_id = grant_id.clone();
        let expected_capability = capability.clone();
        let issue_store = Arc::clone(store);
        let outcome = self
            .inner
            .config
            .registry
            .authorize_pending(
                &request.approval_id,
                &request.expected_card_digest,
                now,
                move |card| {
                    if card.capability.as_deref() != Some(expected_capability.as_str()) {
                        return Err(ApprovalError::Stale);
                    }
                    issue_store
                        .insert(issue_grant)
                        .map_err(|error| ApprovalError::Invalid {
                            message: format!("grant insert failed: {}", error.message()),
                        })?;
                    Ok(issue_grant_id)
                },
            )
            .map_err(AgentRunAuthorizeError::Approval)?;
        let outcome_approval_id = outcome.approval_id.clone();
        let outcome_reused = outcome.reused;
        let Some(final_grant) = store.get(&outcome.grant_id) else {
            return Err(AgentRunAuthorizeError::Governance {
                code: "agent.authorization_failed",
                message: "签发后无法从 GrantStore 读回 grant".to_string(),
            });
        };
        if final_grant.revoked_at.is_some() {
            return Err(AgentRunAuthorizeError::Governance {
                code: "agent.authorization_revoked",
                message: "该 run 的 grant 已撤销".to_string(),
            });
        }
        if !outcome_reused {
            let binding = RunGrantBinding {
                grant_id: final_grant.grant_id.clone(),
                approval_id: outcome_approval_id.clone(),
                expires_at_ms: final_grant
                    .constraints
                    .as_ref()
                    .and_then(|constraints| constraints.expires_at)
                    .unwrap_or(expires_at_ms as i64),
                capability: Some(capability.clone()),
            };
            let tracked = self.inner.authorizations.lock().map(|mut map| {
                map.entry(request.run_id.clone()).or_default().push(binding);
            });
            if tracked.is_err() {
                store.revoke(&final_grant.grant_id, now as i64);
                return Err(AgentRunAuthorizeError::Governance {
                    code: "internal",
                    message: "authorization table lock poisoned".to_string(),
                });
            }
            self.inner.push_grant_audit(AgentGrantAuditEvent {
                event: "grant.issued",
                run_id: request.run_id.clone(),
                approval_id: Some(outcome_approval_id.clone()),
                grant_id: final_grant.grant_id.clone(),
                at_ms: now,
                reason: None,
                capability: Some(capability.clone()),
                max_calls: Some(1),
                expires_at_ms: Some(expires_at_ms),
            });
        }
        let still_running = self
            .inner
            .runs
            .lock()
            .map(|table| {
                table
                    .runs
                    .get(&request.run_id)
                    .map(|entry| entry.status == "running" && !entry.cancel_requested)
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if !still_running {
            self.inner
                .revoke_run_grants(&request.run_id, "run_finished");
            return Err(AgentRunAuthorizeError::RunNotRunning {
                status: "not_running".to_string(),
            });
        }
        let constraints = final_grant.constraints.as_ref();
        Ok(AgentRunAuthorization {
            run_id: request.run_id.clone(),
            approval_id: outcome_approval_id,
            grant_id: final_grant.grant_id.clone(),
            reused: outcome_reused,
            issuer: final_grant.issuer.clone(),
            subject: final_grant.subject.clone(),
            capabilities: final_grant.capabilities.clone(),
            resources: final_grant.resources.clone(),
            max_calls: constraints.and_then(|value| value.max_calls).unwrap_or(1),
            expires_at_ms: constraints
                .and_then(|value| value.expires_at)
                .map(|value| value as u64)
                .unwrap_or(expires_at_ms),
            require_approval: constraints
                .map(|value| value.require_approval)
                .unwrap_or(true),
        })
    }

    /// 独立 grant 生命周期审计；调用时会顺带 revoke 已过期的 run grant。
    pub fn authorization_audit(&self) -> Vec<AgentGrantAuditEvent> {
        self.inner.sweep_expired_grants(now_ms());
        self.inner
            .grant_audit
            .lock()
            .map(|log| log.iter().cloned().collect())
            .unwrap_or_default()
    }
    /// Phase 2 的 cancel 只取消该 run 的 pending approval；正在执行的模型/工具不在本函数内
    /// 强制中断（`run_agent` 尚无外部 cooperative cancel handle）。
    pub fn cancel(&self, run_id: &str) -> Option<AgentRunCancel> {
        let _lifecycle = self.inner.lifecycle.lock().ok()?;
        let pending_before = self.inner.config.registry.pending_count_for_run(run_id);
        let status;
        {
            let mut table = self.inner.runs.lock().ok()?;
            let entry = table.runs.get_mut(run_id)?;
            entry.cancel_requested = true;
            status = entry.status.clone();
        }
        let cancelled = self
            .inner
            .config
            .registry
            .cancel_run(run_id, "run_cancelled", now_ms());
        self.inner.revoke_run_grants(run_id, "run_cancelled");
        Some(AgentRunCancel {
            run_id: run_id.to_string(),
            cancelled: status == "running",
            cancel_requested: true,
            pending_approvals_cancelled: cancelled,
            status,
            note: if pending_before > 0 {
                "cancel requested: pending approvals were denied; in-flight model/tool work is not forcibly interrupted"
                    .to_string()
            } else {
                "cancel requested: no pending approval; in-flight model/tool work is not forcibly interrupted"
                    .to_string()
            },
        })
    }

    fn mark_failed(&self, run_id: &str, error: String) {
        let _lifecycle = self
            .inner
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Ok(mut table) = self.inner.runs.lock() {
            if let Some(entry) = table.runs.get_mut(run_id) {
                entry.status = "failed".to_string();
                entry.error = Some(error);
                entry.finished_at_ms = Some(now_ms());
                table.finished_order.push_back(run_id.to_string());
            }
        }
        self.inner.revoke_run_grants(run_id, "run_failed");
    }
}

struct RecorderGuard {
    route: Arc<dyn RecorderRoute>,
    run_id: String,
    trace_id: String,
    registry: Arc<ApprovalRegistry>,
}

impl Drop for RecorderGuard {
    fn drop(&mut self) {
        self.registry
            .cancel_run(&self.run_id, "run_finished", now_ms());
        self.route.unregister(&self.run_id);
        if self.trace_id != self.run_id {
            self.route.unregister(&self.trace_id);
        }
    }
}

fn run_worker(
    inner: Arc<HostInner>,
    run_id: String,
    trace_id: String,
    goal: String,
    goal_id: String,
    script: Vec<JsonValue>,
    gateway_model: Option<crate::agent::GatewayDecisionModelConfig>,
) {
    let config = inner.config.clone();
    let hint_subject = GovernancePrincipal::agent_session(run_id.clone())
        .with_on_behalf_of(principal_from_kernel(&config.default_principal));
    let hint_available = config
        .grant_issuer
        .as_ref()
        .map(|issuer| {
            matches!(
                issuer.kind,
                PrincipalKind::LocalUser | PrincipalKind::Account
            )
        })
        .unwrap_or(false);
    let recorder = Arc::new(RuntimeApprovalRecorder::new());
    config
        .recorder_route
        .register(&run_id, Arc::clone(&recorder));
    // stdio Node 的 GovernanceAuthorizer 没有 per-run run_id；agent 的批准记录是按 traceId 记的。
    // 同时按 traceId 注册一份，GovernanceApproval dispatcher 在 run_id 缺失时可按 traceId 路由。
    if trace_id != run_id {
        config
            .recorder_route
            .register(&trace_id, Arc::clone(&recorder));
    }
    let _guard = RecorderGuard {
        route: Arc::clone(&config.recorder_route),
        run_id: run_id.clone(),
        trace_id: trace_id.clone(),
        registry: Arc::clone(&config.registry),
    };
    let started_at_ms = now_ms();
    let deadline_ms = started_at_ms.saturating_add(config.limits.max_wall_ms.max(1));
    let ttl = if config.approval_ttl_ms == 0 {
        DEFAULT_APPROVAL_TTL_MS
    } else {
        config.approval_ttl_ms
    };
    let agent_principal = Principal::agent_session(run_id.clone())
        .with_on_behalf_of(config.default_principal.clone());
    let grant_store = config.grant_store.clone();
    let grant_issuer = config.grant_issuer.clone();
    let kernel = Arc::clone(&config.kernel);
    let provider_manifests = config.provider_manifests.clone();
    let include_test_only = config.include_test_only;
    let limits = config.limits;
    let registry = Arc::clone(&config.registry);
    let approval_run_id = run_id.clone();
    let approval_trace_id = trace_id.clone();
    let mut decide = |card: &JsonValue| -> AgentApprovalChoice {
        let now = now_ms();
        let expires_at_ms = now
            .saturating_add(ttl)
            .min(deadline_ms)
            .max(now.saturating_add(1));
        let mut view = match ApprovalView::from_agent_card(
            card,
            &approval_run_id,
            &approval_trace_id,
            now,
            expires_at_ms,
        ) {
            Ok(view) => view,
            Err(_) => return AgentApprovalChoice::Deny,
        };
        if hint_available {
            if let Some(hint) = authorization_scope_hint(&config.kernel, &view, &hint_subject) {
                view = view.with_authorization_scope(hint);
            }
        }
        let approval_id = view.approval_id.clone();
        let wait = match registry.register(view, now) {
            Ok(wait) => wait,
            Err(_) => return AgentApprovalChoice::Deny,
        };
        loop {
            let now = now_ms();
            if now >= expires_at_ms && registry.expire(&approval_id, now) {
                return AgentApprovalChoice::Deny;
            }
            // resolve 可能刚赢得竞争；继续取一次消息，recv_timeout 会立即返回。
            match wait.recv_timeout(Duration::from_millis(200)) {
                Ok(WaitDecision::Approved) => return AgentApprovalChoice::ApproveOnce,
                Ok(WaitDecision::Denied { .. })
                | Ok(WaitDecision::Expired)
                | Ok(WaitDecision::Cancelled { .. }) => return AgentApprovalChoice::Deny,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return AgentApprovalChoice::Deny
                }
            }
        }
    };
    let options = AgentRunOptions {
        goal,
        goal_id,
        trace_id: trace_id.clone(),
        principal: agent_principal.clone(),
        script,
        include_test_only,
        policy: kitx_agent_runtime::AutonomyPolicy::default(),
        limits,
        approval_recorder: Some(Arc::clone(&recorder)),
        trace_out: None,
        provider_manifests,
        package_signatures: Vec::new(),
        package_revocations: Vec::new(),
        candidate_packages: Vec::new(),
        candidate_store: None,
        grant_store,
        grant_issuer,
    };
    let result = match gateway_model {
        Some(config) => run_agent_with_gateway_model(&kernel, options, &mut decide, config),
        None => run_agent(&kernel, options, &mut decide),
    };
    let now = now_ms();
    if let Ok(report) = &result {
        if let Some(observer) = inner
            .invocation_observer
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
        {
            let governance_principal = principal_from_kernel(&agent_principal);
            observe_agent_invocations(
                observer.as_ref(),
                &run_id,
                &trace_id,
                &governance_principal,
                &report.payload,
            );
        }
    }
    let (trace_max_events, trace_max_bytes) = {
        let guard = inner
            .trace_retention
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard
    };
    let (trace_view, trace_error) = match &result {
        Ok(report) => match build_agent_trace_view(
            &trace_id,
            &report.payload,
            trace_max_events,
            trace_max_bytes,
        ) {
            Ok(view) => (Some(view), None),
            Err(reason) => (None, Some(reason)),
        },
        Err(_) => (None, Some("trace_unavailable".to_string())),
    };
    let _finish = inner
        .lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    inner.revoke_run_grants(&run_id, "run_finished");
    if let Ok(mut table) = inner.runs.lock() {
        if let Some(entry) = table.runs.get_mut(&run_id) {
            entry.finished_at_ms = Some(now);
            entry.trace = trace_view;
            entry.trace_error = trace_error;
            match result {
                Ok(report) => {
                    entry.exit_code = Some(report.exit_code);
                    entry.status = report
                        .payload
                        .lookup("status")
                        .and_then(JsonValue::as_str)
                        .unwrap_or(if report.exit_code == 0 {
                            "completed"
                        } else {
                            "failed"
                        })
                        .to_string();
                }
                Err(error) => {
                    entry.status = "failed".to_string();
                    entry.error = Some(format!("{}: {}", error.code, error.message));
                }
            }
            table.finished_order.push_back(run_id.clone());
            while table.finished_order.len() > MAX_RETAINED_RUNS {
                table.finished_order.pop_front();
            }
        }
    }
}

struct AgentTracePage {
    events: Vec<JsonValue>,
    total: usize,
    returned: usize,
    truncated: bool,
    has_more: bool,
    redaction: JsonValue,
}

/// 只从 `agent_trace_envelopes_document` 生成的脱敏 trace 文档构造只读事件视图：
/// 每个事件保留 `kitx.trace/v1` envelope 字段并追加用于分页的 `seq`（1-based）。
/// 构造时对事件载荷内所有自由文本字符串执行值级密钥遮蔽；
/// 超过事件数或总字节上限时截断留存并记录 `storage_truncated`。
/// 文档缺失 / schema 不符 / envelope 非法一律返回 Err（不落 raw）。
fn build_agent_trace_view(
    trace_id: &str,
    payload: &JsonValue,
    max_events: usize,
    max_bytes: usize,
) -> Result<RetainedAgentTrace, String> {
    let trace_doc = payload
        .lookup("trace")
        .ok_or_else(|| "trace_unavailable".to_string())?;
    let schema = trace_doc
        .lookup("schema")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "trace_unavailable".to_string())?;
    if schema != TRACE_SCHEMA_ID {
        return Err("trace_unavailable".to_string());
    }
    let kind = trace_doc
        .lookup("kind")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "trace_unavailable".to_string())?;
    if kind != "agent.trace" {
        return Err("trace_unavailable".to_string());
    }
    let envelopes = trace_doc
        .lookup("envelopes")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "trace_unavailable".to_string())?;
    let _doc_trace_id = trace_doc
        .lookup("traceId")
        .and_then(JsonValue::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(trace_id);
    let total = envelopes.len();
    let event_limit = max_events.max(1);
    let byte_limit = max_bytes.max(1);
    let mut events: Vec<JsonValue> = Vec::new();
    let mut used_bytes = 0usize;
    let mut redaction_fields: Vec<JsonValue> = Vec::new();
    for (index, envelope) in envelopes.iter().enumerate() {
        if events.len() >= event_limit {
            break;
        }
        let schema = envelope
            .lookup("schema")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "trace_unavailable".to_string())?;
        if schema != TRACE_SCHEMA_ID {
            return Err("trace_unavailable".to_string());
        }
        let redaction = envelope
            .lookup("redaction")
            .ok_or_else(|| "trace_unavailable".to_string())?;
        let pairs = match envelope {
            JsonValue::Object(pairs) => pairs.clone(),
            _ => return Err("trace_unavailable".to_string()),
        };
        let mut event = JsonValue::Object(pairs);
        redact_trace_json_strings(&mut event);
        let JsonValue::Object(mut pairs) = event else {
            return Err("trace_unavailable".to_string());
        };
        pairs.push(("seq".to_string(), number((index + 1) as u64)));
        let event = JsonValue::Object(pairs);
        let event_bytes = to_json_string(&event).len();
        if used_bytes.saturating_add(event_bytes) > byte_limit {
            break;
        }
        used_bytes += event_bytes;
        events.push(event);
        // 元数据只在事件确实被预算接纳后才入库，超限丢弃的事件不得污染 redaction.fields。
        if let Some(fields) = redaction.lookup("fields").and_then(JsonValue::as_array) {
            for field in fields {
                if let Some(field) = field.as_str() {
                    redaction_fields.push(JsonValue::String(format!("/events/{index}{field}")));
                }
            }
        }
    }
    let stored_truncated = events.len() < total;
    let redaction = JsonValue::Object(vec![
        (
            "policy".to_string(),
            JsonValue::String(DEFAULT_REDACTION_POLICY_ID.to_string()),
        ),
        ("fields".to_string(), JsonValue::Array(redaction_fields)),
    ]);
    Ok(RetainedAgentTrace {
        events,
        total_events: total,
        storage_truncated: stored_truncated,
        redaction,
    })
}

/// 自由文本值级模式遮密（大小写不敏感）：
/// `Bearer <token>`、`sk-[A-Za-z0-9_-]+`、`password|token|secret\s*[:=]\s*\S+`、
/// `api[_-]?key\s*[:=]\s*\S+` 命中片段统一替换为 `[REDACTED]`。
fn redact_free_text(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < text.len() {
        if let Some(end) = match_secret_pattern(&lower, lower_bytes, index) {
            output.push_str(REDACTED);
            index = end;
        } else {
            let Some(character) = text[index..].chars().next() else {
                break;
            };
            output.push(character);
            index += character.len_utf8();
        }
    }
    output
}

fn match_secret_pattern(lower: &str, bytes: &[u8], index: usize) -> Option<usize> {
    let len = bytes.len();
    // Bearer <token>：要求词边界，后接至少一个空白与 token。
    if lower[index..].starts_with("bearer")
        && (index == 0 || !bytes[index - 1].is_ascii_alphanumeric())
    {
        let mut cursor = index + "bearer".len();
        let whitespace_start = cursor;
        while cursor < len && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor > whitespace_start && cursor < len {
            while cursor < len && !bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            return Some(cursor);
        }
    }
    // sk-[A-Za-z0-9_-]+（包含 sk-proj-...）。
    if lower[index..].starts_with("sk-") {
        let mut cursor = index + 3;
        let start = cursor;
        while cursor < len
            && (bytes[cursor].is_ascii_alphanumeric()
                || bytes[cursor] == b'_'
                || bytes[cursor] == b'-')
        {
            cursor += 1;
        }
        if cursor > start {
            return Some(cursor);
        }
    }
    // password / token / secret / authorization \s*[:=]\s*\S+
    for keyword in ["password", "secret", "token", "authorization"] {
        if lower[index..].starts_with(keyword) {
            if let Some(end) =
                match_value_assignment(lower.as_bytes(), bytes, index + keyword.len())
            {
                return Some(end);
            }
        }
    }
    // api[_-]?key \s*[:=]\s*\S+
    if lower[index..].starts_with("api") {
        let mut cursor = index + 3;
        if cursor < len && (bytes[cursor] == b'-' || bytes[cursor] == b'_') {
            cursor += 1;
        }
        if lower[cursor..].starts_with("key") {
            if let Some(end) = match_value_assignment(lower.as_bytes(), bytes, cursor + 3) {
                return Some(end);
            }
        }
    }
    None
}

fn match_value_assignment(lower_bytes: &[u8], bytes: &[u8], mut cursor: usize) -> Option<usize> {
    let len = bytes.len();
    while cursor < len && bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }
    if cursor >= len || (bytes[cursor] != b':' && bytes[cursor] != b'=') {
        return None;
    }
    cursor += 1;
    while cursor < len && bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }
    let value_start = cursor;
    if cursor < len && (bytes[cursor] == b'"' || bytes[cursor] == b'\'') {
        let quote = bytes[cursor];
        cursor += 1;
        while cursor < len {
            let byte = bytes[cursor];
            if byte == b'\\'
                && cursor + 1 < len
                && (bytes[cursor + 1] == quote || bytes[cursor + 1] == b'\\')
            {
                cursor += 2;
                continue;
            }
            if byte == quote {
                return Some(cursor + 1);
            }
            if byte == b'\n' || byte == b'\r' {
                return Some(cursor);
            }
            cursor += 1;
        }
        return Some(cursor);
    }
    while cursor < len && !bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }
    if cursor <= value_start {
        return None;
    }
    let first_value = &lower_bytes[value_start..cursor];
    if first_value == &b"bearer"[..]
        || first_value == &b"basic"[..]
        || first_value == &b"token"[..]
        || first_value == &b"digest"[..]
    {
        let mut credential = cursor;
        while credential < len && bytes[credential].is_ascii_whitespace() {
            credential += 1;
        }
        if credential > cursor && credential < len {
            while credential < len && !bytes[credential].is_ascii_whitespace() {
                credential += 1;
            }
            return Some(credential);
        }
    }
    Some(cursor)
}

/// 对事件 JSON 中所有字符串值执行自由文本密钥模式遮蔽（Bearer/sk-/password/token/secret/api_key）。
fn redact_trace_json_strings(value: &mut JsonValue) {
    match value {
        JsonValue::String(text) => {
            let redacted = redact_free_text(text);
            if redacted != *text {
                *text = redacted;
            }
        }
        JsonValue::Array(items) => {
            for item in items.iter_mut() {
                redact_trace_json_strings(item);
            }
        }
        JsonValue::Object(pairs) => {
            for (_, child) in pairs.iter_mut() {
                redact_trace_json_strings(child);
            }
        }
        _ => {}
    }
}

fn page_agent_trace(
    trace: &RetainedAgentTrace,
    after_seq: Option<u64>,
    limit: Option<usize>,
) -> AgentTracePage {
    let after = after_seq.unwrap_or(0);
    let limit = limit
        .unwrap_or(DEFAULT_AGENT_TRACE_LIMIT)
        .clamp(1, MAX_AGENT_TRACE_LIMIT);
    let mut page: Vec<JsonValue> = Vec::new();
    let mut has_more = false;
    for event in &trace.events {
        let included = event
            .lookup("seq")
            .and_then(JsonValue::as_integer)
            .map(|seq| seq > after as i128)
            .unwrap_or(true);
        if !included {
            continue;
        }
        if page.len() >= limit {
            has_more = true;
            break;
        }
        page.push(event.clone());
    }
    let returned = page.len();
    AgentTracePage {
        events: page,
        total: trace.total_events.max(trace.events.len()),
        returned,
        truncated: trace.storage_truncated,
        has_more,
        redaction: trace.redaction.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_and_goal_limits_fail_closed_before_start() {
        let config = AgentRunHostConfig {
            kernel: Arc::new(Kernel::new("node-test")),
            provider_manifests: vec![object(vec![("schema", text("test"))])],
            default_principal: Principal::local_user("u-test"),
            grant_store: None,
            grant_issuer: None,
            registry: ApprovalRegistry::new(),
            recorder_route: Arc::new(NoopRecorderRoute),
            limits: RunLimits::default(),
            include_test_only: true,
            approval_ttl_ms: DEFAULT_APPROVAL_TTL_MS,
        };
        let host = AgentRunHost::new(config);
        let missing_governance = host.start(AgentRunStartRequest {
            goal: "test".to_string(),
            goal_id: None,
            trace_id: None,
            script: vec![object(vec![("kind", text("finish"))])],
        });
        assert!(matches!(
            missing_governance,
            Err(AgentRunError {
                code: "agent.governance_missing",
                ..
            })
        ));
    }

    #[test]
    fn provider_runtime_missing_fails_closed() {
        let config = AgentRunHostConfig {
            kernel: Arc::new(Kernel::new("node-test")),
            provider_manifests: Vec::new(),
            default_principal: Principal::local_user("u-test"),
            grant_store: None,
            grant_issuer: None,
            registry: ApprovalRegistry::new(),
            recorder_route: Arc::new(NoopRecorderRoute),
            limits: RunLimits::default(),
            include_test_only: false,
            approval_ttl_ms: DEFAULT_APPROVAL_TTL_MS,
        };
        let host = AgentRunHost::new(config);
        let result = host.start(AgentRunStartRequest {
            goal: "test".to_string(),
            goal_id: None,
            trace_id: None,
            script: vec![object(vec![("kind", text("finish"))])],
        });
        assert!(matches!(
            result,
            Err(AgentRunError {
                code: "agent.provider_runtime_missing",
                ..
            })
        ));
    }

    #[test]
    fn empty_script_fails_closed_before_spawning_worker() {
        use kitx_governance::{GrantStore, Principal as GovernancePrincipal};
        let config = AgentRunHostConfig {
            kernel: Arc::new(Kernel::new("node-test")),
            provider_manifests: vec![object(vec![("schema", text("test"))])],
            default_principal: Principal::local_user("u-test"),
            grant_store: Some(Arc::new(GrantStore::new())),
            grant_issuer: Some(GovernancePrincipal::local_user("u-test")),
            registry: ApprovalRegistry::new(),
            recorder_route: Arc::new(NoopRecorderRoute),
            limits: RunLimits::default(),
            include_test_only: false,
            approval_ttl_ms: DEFAULT_APPROVAL_TTL_MS,
        };
        let host = AgentRunHost::new(config);
        let result = host.start(AgentRunStartRequest {
            goal: "test".to_string(),
            goal_id: None,
            trace_id: None,
            script: Vec::new(),
        });
        assert!(matches!(
            result,
            Err(AgentRunError {
                code: "agent.script_invalid",
                ..
            })
        ));
        assert!(host.status("missing-run").is_none());
        assert!(host.cancel("missing-run").is_none());
    }

    #[test]
    fn start_returns_a_server_run_id_immediately() {
        use kitx_governance::{GrantStore, Principal as GovernancePrincipal};
        let config = AgentRunHostConfig {
            kernel: Arc::new(Kernel::new("node-test")),
            provider_manifests: vec![object(vec![("schema", text("test"))])],
            default_principal: Principal::local_user("u-test"),
            grant_store: Some(Arc::new(GrantStore::new())),
            grant_issuer: Some(GovernancePrincipal::local_user("u-test")),
            registry: ApprovalRegistry::new(),
            recorder_route: Arc::new(NoopRecorderRoute),
            limits: RunLimits::default(),
            include_test_only: false,
            approval_ttl_ms: DEFAULT_APPROVAL_TTL_MS,
        };
        let host = AgentRunHost::new(config);
        let started = host
            .start(AgentRunStartRequest {
                goal: "finish".to_string(),
                goal_id: None,
                trace_id: None,
                script: vec![object(vec![
                    ("kind", text("finish")),
                    ("summary", text("done")),
                    ("result", object(Vec::new())),
                ])],
            })
            .expect("run.start must return before worker completion");
        assert!(started.run_id.starts_with("run-"));
        assert_eq!(started.status, "running");
        assert_eq!(started.trace_id, started.run_id);
        assert!(host.status(&started.run_id).is_some());
    }

    #[test]
    fn approval_resolved_by_registry_lets_agent_run_complete() {
        use kitx_governance::{GrantStore, Principal as GovernancePrincipal};
        use kitx_kernel::{
            CapabilityClaim, KernelError, Provider, ProviderCall, ProviderDescriptor,
        };
        use kitx_standard::contract::Standard;
        use kitx_standard::json::parse_json;
        use std::path::PathBuf;

        struct SystemInfoProvider {
            digest: String,
        }

        impl Provider for SystemInfoProvider {
            fn descriptor(&self) -> ProviderDescriptor {
                ProviderDescriptor::new(
                    "kitx.builtin.system",
                    "0.1.0-m2",
                    vec![CapabilityClaim::new(
                        "kitx.system.info",
                        1,
                        self.digest.clone(),
                    )],
                )
            }

            fn invoke(&self, _call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
                Ok(object(vec![("os", text("test"))]))
            }
        }

        let standard =
            Standard::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../standard"));
        let kernel = Arc::new(Kernel::new("node-agent-run-approval"));
        kernel
            .load_standard_contracts(&standard)
            .expect("standard contracts");
        let digest = kernel
            .contract("kitx.system.info", 1)
            .expect("system.info contract")
            .digest
            .clone();
        kernel
            .register_provider(Arc::new(SystemInfoProvider { digest }))
            .expect("register provider");
        kernel.allow_all_authorizer();
        let manifest = parse_json(include_str!(
            "../../providers/manifests/kitx.builtin.system.provider.json"
        ))
        .expect("builtin manifest");
        let registry = ApprovalRegistry::new();
        let host = AgentRunHost::new(AgentRunHostConfig {
            kernel,
            provider_manifests: vec![manifest],
            default_principal: Principal::local_user("u-test"),
            grant_store: Some(Arc::new(GrantStore::new())),
            grant_issuer: Some(GovernancePrincipal::local_user("u-test")),
            registry: Arc::clone(&registry),
            recorder_route: Arc::new(NoopRecorderRoute),
            limits: RunLimits::default(),
            include_test_only: false,
            approval_ttl_ms: DEFAULT_APPROVAL_TTL_MS,
        });
        let started = host
            .start(AgentRunStartRequest {
                goal: "读取系统信息".to_string(),
                goal_id: None,
                trace_id: None,
                script: vec![
                    object(vec![
                        ("kind", text("call_tool")),
                        ("capability", text("kitx.system.info")),
                        ("major", number(1)),
                        ("input", JsonValue::Null),
                    ]),
                    object(vec![
                        ("kind", text("finish")),
                        ("summary", text("done")),
                        ("result", JsonValue::Null),
                    ]),
                ],
            })
            .expect("start");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let view = loop {
            let page = registry.list(&crate::approvals::ApprovalListQuery::new(), now_ms());
            if let Some(view) = page.approvals.first().cloned() {
                break view;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "agent run did not reach approval"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        registry
            .resolve(
                &view.approval_id,
                crate::approvals::ApprovalDecision::Approve,
                None,
                Some(&view.card_digest),
                now_ms(),
            )
            .expect("resolve approval");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let status = host.status(&started.run_id).expect("run status");
            if status.status != "running" {
                assert_eq!(status.status, "completed", "run status: {:?}", status);
                // NoopRecorderRoute 不注册审批 dispatcher：审批通过后 governance 仍会拒绝，
                // 本测试只要求 run 在审批决议后完整结束（exit 2 = 工具调用被拒）。
                assert_eq!(status.exit_code, Some(2));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "agent run did not complete after approval"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn run_status_shape_is_serializable() {
        let status = AgentRunStatus {
            run_id: "run-1".to_string(),
            trace_id: "trace-1".to_string(),
            status: "running".to_string(),
            started_at_ms: 1,
            finished_at_ms: None,
            exit_code: None,
            error: None,
            pending_approvals: 1,
            cancel_requested: false,
        };
        let json = status.to_json();
        assert_eq!(
            json.lookup("runId").and_then(JsonValue::as_str),
            Some("run-1")
        );
        assert_eq!(
            json.lookup("pendingApprovals")
                .and_then(JsonValue::as_integer),
            Some(1)
        );
    }

    #[test]
    fn trace_view_event_cap_sets_storage_truncated_without_breaking_pagination() {
        let envelopes: Vec<JsonValue> = (0..5)
            .map(|index| {
                object(vec![
                    ("schema", text("kitx.trace/v1")),
                    ("schemaVersion", number(1)),
                    ("traceId", text("tr-unit")),
                    ("kind", text("model_turn")),
                    ("atMs", number(1_000 + index)),
                    (
                        "payload",
                        object(vec![
                            ("atMs", number(1_000 + index)),
                            ("kind", text("model_turn")),
                        ]),
                    ),
                    (
                        "redaction",
                        object(vec![
                            ("policy", text("kitx.trace.redact.default-v1")),
                            ("fields", JsonValue::Array(Vec::new())),
                        ]),
                    ),
                ])
            })
            .collect();
        let payload = object(vec![(
            "trace",
            object(vec![
                ("schema", text("kitx.trace/v1")),
                ("schemaVersion", number(1)),
                ("traceId", text("tr-unit")),
                ("kind", text("agent.trace")),
                ("envelopes", JsonValue::Array(envelopes)),
            ]),
        )]);
        let view = build_agent_trace_view("tr-unit", &payload, 3, 1024 * 1024).expect("trace view");
        assert_eq!(view.events.len(), 3);
        assert_eq!(view.total_events, 5);
        assert!(view.storage_truncated);

        let page = page_agent_trace(&view, None, Some(2));
        assert_eq!(page.returned, 2);
        assert!(page.has_more);
        assert!(page.truncated);
        let next = page_agent_trace(&view, Some(2), Some(2));
        assert_eq!(next.returned, 1);
        assert!(!next.has_more);
        assert!(next.truncated);
    }
}

#[cfg(test)]
mod authorize_tests {
    use super::*;
    use kitx_governance::{GrantStore, Principal as GovernancePrincipal};
    use kitx_standard::contract::Standard;
    use std::path::PathBuf;

    fn host_with_run(run_id: &str) -> (AgentRunHost, Arc<GrantStore>, Arc<ApprovalRegistry>) {
        let standard =
            Standard::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../standard"));
        let kernel = Arc::new(Kernel::new("node-agent-authorize-test"));
        kernel
            .load_standard_contracts(&standard)
            .expect("standard contracts");
        let registry = ApprovalRegistry::new();
        let store = Arc::new(GrantStore::new());
        let host = AgentRunHost::new(AgentRunHostConfig {
            kernel,
            provider_manifests: vec![object(vec![("schema", text("test"))])],
            default_principal: Principal::local_user("u-test"),
            grant_store: Some(Arc::clone(&store)),
            grant_issuer: Some(GovernancePrincipal::local_user("u-test")),
            registry: Arc::clone(&registry),
            recorder_route: Arc::new(NoopRecorderRoute),
            limits: RunLimits::default(),
            include_test_only: false,
            approval_ttl_ms: DEFAULT_APPROVAL_TTL_MS,
        });
        {
            let mut table = host.inner.runs.lock().expect("runs");
            table.runs.insert(
                run_id.to_string(),
                RunEntry {
                    trace_id: run_id.to_string(),
                    status: "running".to_string(),
                    started_at_ms: 1_000,
                    finished_at_ms: None,
                    exit_code: None,
                    error: None,
                    cancel_requested: false,
                    trace: None,
                    trace_error: None,
                },
            );
        }
        (host, store, registry)
    }

    #[test]
    fn authorize_issues_narrow_grant_and_terminal_is_not_reused() {
        let run_id = "run-authorize-unit";
        let (host, store, registry) = host_with_run(run_id);
        let now = now_ms();
        let expires_at_ms = now.saturating_add(300_000);
        let mut card =
            ApprovalView::for_test("apr-authorize", run_id, "apr-authorize", now, expires_at_ms);
        card.kind = "side_effect_tool".to_string();
        card.capability = Some("kitx.system.info@1".to_string());
        let digest = card.card_digest.clone();
        let _wait = registry.register(card, now).expect("register");

        let authorization = host
            .authorize(&AgentRunAuthorizeRequest {
                run_id: run_id.to_string(),
                approval_id: "apr-authorize".to_string(),
                expected_card_digest: digest.clone(),
            })
            .expect("authorize");
        assert!(!authorization.reused);
        assert_eq!(authorization.capabilities, vec!["kitx.system.info@1"]);
        assert!(authorization.resources.is_empty());
        assert_eq!(authorization.max_calls, 1);
        assert_eq!(authorization.expires_at_ms, expires_at_ms);
        assert!(authorization.require_approval);
        assert_eq!(authorization.subject.kind, PrincipalKind::AgentSession);
        assert_eq!(authorization.subject.id, run_id);
        assert_eq!(authorization.issuer.kind, PrincipalKind::LocalUser);
        let stored = store.get(&authorization.grant_id).expect("stored grant");
        assert_eq!(stored.capabilities, vec!["kitx.system.info@1"]);
        assert_eq!(
            stored
                .constraints
                .as_ref()
                .and_then(|value| value.max_calls),
            Some(1)
        );

        let reused = host
            .authorize(&AgentRunAuthorizeRequest {
                run_id: run_id.to_string(),
                approval_id: "apr-authorize".to_string(),
                expected_card_digest: digest.clone(),
            })
            .expect("idempotent authorize");
        assert!(reused.reused);
        assert_eq!(reused.grant_id, authorization.grant_id);

        registry
            .resolve(
                "apr-authorize",
                crate::approvals::ApprovalDecision::Approve,
                None,
                Some(&digest),
                now + 1,
            )
            .expect("resolve");
        let error = host
            .authorize(&AgentRunAuthorizeRequest {
                run_id: run_id.to_string(),
                approval_id: "apr-authorize".to_string(),
                expected_card_digest: digest,
            })
            .expect_err("resolved card must not re-authorize");
        assert_eq!(error.code(), "approval.not_pending");

        host.cancel(run_id).expect("cancel");
        assert!(store
            .get(&authorization.grant_id)
            .expect("grant after cancel")
            .revoked_at
            .is_some());
        let audit = host.authorization_audit();
        assert!(audit.iter().any(|event| event.event == "grant.issued"));
        assert!(audit.iter().any(|event| event.event == "grant.revoked"));
    }

    #[test]
    fn authorize_rejects_ineligible_card_and_stale_digest() {
        let run_id = "run-authorize-reject";
        let (host, _store, registry) = host_with_run(run_id);
        let now = now_ms();
        let mut card = ApprovalView::for_test(
            "apr-ineligible",
            run_id,
            "apr-ineligible",
            now,
            now.saturating_add(300_000),
        );
        card.kind = "grant_request".to_string();
        let digest = card.card_digest.clone();
        let _wait = registry.register(card, now).expect("register");
        let error = host
            .authorize(&AgentRunAuthorizeRequest {
                run_id: run_id.to_string(),
                approval_id: "apr-ineligible".to_string(),
                expected_card_digest: digest.clone(),
            })
            .expect_err("GrantRequest card is not eligible");
        assert_eq!(error.code(), "invalid_argument");
        assert_eq!(error.reason(), Some("run.authorize_not_eligible"));

        let error = host
            .authorize(&AgentRunAuthorizeRequest {
                run_id: run_id.to_string(),
                approval_id: "apr-ineligible".to_string(),
                expected_card_digest: "sha256:wrong".to_string(),
            })
            .expect_err("stale digest");
        assert_eq!(error.code(), "approval.stale");
    }

    #[test]
    fn authorization_audit_revokes_expired_grant() {
        let run_id = "run-authorize-expiry";
        let (host, store, registry) = host_with_run(run_id);
        let now = now_ms();
        let mut card = ApprovalView::for_test(
            "apr-expiry",
            run_id,
            "apr-expiry",
            now,
            now.saturating_add(300_000),
        );
        card.kind = "side_effect_tool".to_string();
        card.capability = Some("kitx.system.info@1".to_string());
        let digest = card.card_digest.clone();
        let _wait = registry.register(card, now).expect("register");
        let authorization = host
            .authorize(&AgentRunAuthorizeRequest {
                run_id: run_id.to_string(),
                approval_id: "apr-expiry".to_string(),
                expected_card_digest: digest,
            })
            .expect("authorize");
        {
            let mut map = host.inner.authorizations.lock().expect("authorizations");
            let bindings = map.get_mut(run_id).expect("run binding");
            bindings[0].expires_at_ms = 0;
        }
        let audit = host.authorization_audit();
        assert!(audit.iter().any(|event| event.event == "grant.revoked"));
        assert!(store
            .get(&authorization.grant_id)
            .expect("grant after expiry")
            .revoked_at
            .is_some());
    }

    struct CaptureObserver(Arc<Mutex<Vec<AgentInvocationSummary>>>);

    impl AgentInvocationObserver for CaptureObserver {
        fn record(&self, summary: &AgentInvocationSummary) {
            self.0.lock().expect("observer").push(summary.clone());
        }
    }

    #[test]
    fn observer_records_tool_call_finished_without_io() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let observer = CaptureObserver(Arc::clone(&captured));
        let principal = GovernancePrincipal::agent_session("run-observer");
        // 真实 report.payload 形态：agent.trace + envelopes[]；ToolCallFinished 在 envelope.payload。
        let payload = object(vec![(
            "trace",
            object(vec![
                ("schema", text("kitx.trace/v1")),
                ("kind", text("agent.trace")),
                (
                    "envelopes",
                    JsonValue::Array(vec![
                        object(vec![
                            ("kind", text("tool_call_finished")),
                            ("atMs", number(10_500)),
                            (
                                "payload",
                                object(vec![
                                    ("kind", text("tool_call_finished")),
                                    ("invocationId", text("inv-1")),
                                    ("capability", text("kitx.system.info@1")),
                                    ("status", text("succeeded")),
                                    ("durationMs", number(500)),
                                ]),
                            ),
                        ]),
                        object(vec![
                            ("kind", text("tool_call_finished")),
                            ("atMs", number(11_000)),
                            (
                                "payload",
                                object(vec![
                                    ("kind", text("tool_call_finished")),
                                    ("invocationId", text("inv-2")),
                                    ("capability", text("kitx.gallery.latest-image@1")),
                                    ("status", text("failed")),
                                    ("durationMs", number(200)),
                                    ("failure", object(vec![("code", text("permission.denied"))])),
                                ]),
                            ),
                        ]),
                    ]),
                ),
            ]),
        )]);
        observe_agent_invocations(
            &observer,
            "run-observer",
            "trace-observer",
            &principal,
            &payload,
        );
        let summaries = captured.lock().expect("captured");
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].run_id, "run-observer");
        assert_eq!(summaries[0].invocation_id, "inv-1");
        assert_eq!(summaries[0].capability, "kitx.system.info");
        assert_eq!(summaries[0].major, 1);
        assert_eq!(summaries[0].status, "succeeded");
        assert_eq!(summaries[0].started_at_unix_ms, 10_000);
        assert_eq!(summaries[0].duration_ms, 500);
        assert!(summaries[0].error_code.is_none());
        assert_eq!(summaries[1].status, "failed");
        assert_eq!(
            summaries[1].error_code.as_deref(),
            Some("permission.denied")
        );
    }

    #[test]
    fn authorize_and_terminal_finish_race_never_leaves_active_grant() {
        use std::sync::Barrier;

        let run_id = "run-authorize-race";
        let (host, store, registry) = host_with_run(run_id);
        let now = now_ms();
        let mut card = ApprovalView::for_test(
            "apr-race",
            run_id,
            "apr-race",
            now,
            now.saturating_add(300_000),
        );
        card.kind = "side_effect_tool".to_string();
        card.capability = Some("kitx.system.info@1".to_string());
        let digest = card.card_digest.clone();
        let _wait = registry.register(card, now).expect("register");

        let barrier = Arc::new(Barrier::new(3));
        let authorize_host = host.clone();
        let finish_host = host.clone();
        let authorize_barrier = Arc::clone(&barrier);
        let finish_barrier = Arc::clone(&barrier);
        let authorize_run = run_id.to_string();
        let finish_run = run_id.to_string();
        let authorize = std::thread::spawn(move || {
            authorize_barrier.wait();
            authorize_host.authorize(&AgentRunAuthorizeRequest {
                run_id: authorize_run,
                approval_id: "apr-race".to_string(),
                expected_card_digest: digest,
            })
        });
        let finish = std::thread::spawn(move || {
            finish_barrier.wait();
            finish_host.mark_failed(&finish_run, "race terminal".to_string());
        });
        barrier.wait();
        let result = authorize.join().expect("authorize thread");
        finish.join().expect("finish thread");

        let mut authorized_grant = None;
        match result {
            Ok(authorization) => authorized_grant = Some(authorization.grant_id),
            Err(error) => assert!(
                matches!(
                    error.code(),
                    "run.authorize.run_not_running" | "approval.not_pending"
                ),
                "unexpected race error: {:?}",
                error
            ),
        }
        if let Some(grant_id) = authorized_grant {
            assert!(
                store
                    .get(&grant_id)
                    .expect("authorized grant")
                    .revoked_at
                    .is_some(),
                "terminal finish must revoke a concurrently authorized grant"
            );
        }
        assert!(
            store
                .list()
                .into_iter()
                .all(|grant| grant.subject.id != run_id || grant.revoked_at.is_some()),
            "race must not leave an active run grant"
        );
        assert!(
            host.inner
                .authorizations
                .lock()
                .expect("authorizations")
                .get(run_id)
                .is_none(),
            "terminal finish must clear run authorization bindings"
        );
    }

    #[test]
    fn authorize_rejects_missing_contract_and_invalid_resource() {
        use kitx_standard::json::parse_json;

        let run_id = "run-authorize-contract-errors";
        let (host, _store, registry) = host_with_run(run_id);
        let now = now_ms();

        let mut missing = ApprovalView::for_test(
            "apr-missing-contract",
            run_id,
            "apr-missing-contract",
            now,
            now.saturating_add(300_000),
        );
        missing.kind = "side_effect_tool".to_string();
        missing.capability = Some("kitx.missing.contract@1".to_string());
        let missing_digest = missing.card_digest.clone();
        let _wait = registry.register(missing, now).expect("register missing");
        let error = host
            .authorize(&AgentRunAuthorizeRequest {
                run_id: run_id.to_string(),
                approval_id: "apr-missing-contract".to_string(),
                expected_card_digest: missing_digest,
            })
            .expect_err("missing contract");
        assert_eq!(error.code(), "invalid_argument");
        assert_eq!(error.reason(), Some("contract_missing"));

        let contract_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../standard/samples/contracts/kitx.system.info@1.contract.json");
        let contract_text = std::fs::read_to_string(contract_path).expect("contract fixture");
        let mut document = parse_json(&contract_text).expect("parse contract");
        if let JsonValue::Object(pairs) = &mut document {
            for (key, value) in pairs.iter_mut() {
                if key == "capability" {
                    *value = text("kitx.test.badresource");
                }
                if key == "permissions" {
                    *value = JsonValue::Array(vec![object(vec![
                        ("scope", text("test.bad")),
                        ("resource", text("not-a-kind:any")),
                    ])]);
                }
            }
        }
        let digest = kitx_standard::kcj::document_digest(&document).expect("contract digest");
        if let JsonValue::Object(pairs) = &mut document {
            for (key, value) in pairs.iter_mut() {
                if key == "digest" {
                    *value = text(&digest);
                }
            }
        }
        host.inner
            .config
            .kernel
            .register_contract(document)
            .expect("register invalid-resource contract");

        let mut invalid = ApprovalView::for_test(
            "apr-invalid-resource",
            run_id,
            "apr-invalid-resource",
            now,
            now.saturating_add(300_000),
        );
        invalid.kind = "side_effect_tool".to_string();
        invalid.capability = Some("kitx.test.badresource@1".to_string());
        let invalid_digest = invalid.card_digest.clone();
        let _wait = registry.register(invalid, now).expect("register invalid");
        let error = host
            .authorize(&AgentRunAuthorizeRequest {
                run_id: run_id.to_string(),
                approval_id: "apr-invalid-resource".to_string(),
                expected_card_digest: invalid_digest,
            })
            .expect_err("invalid contract resource");
        assert_eq!(error.code(), "invalid_argument");
        assert_eq!(error.reason(), Some("resource_invalid"));
    }

    #[test]
    fn gateway_model_is_explicit_opt_in_and_config_is_validated() {
        let run_id = "run-gateway-optin";
        let (host, _store, _registry) = host_with_run(run_id);
        let invalid = crate::agent::GatewayDecisionModelConfig::new("", "m");
        assert!(host.set_gateway_model(Some(invalid)).is_err());
        let valid = crate::agent::GatewayDecisionModelConfig::new("http://127.0.0.1:1/v1", "m");
        assert!(host.set_gateway_model(Some(valid)).is_ok());
        assert!(host.set_gateway_model(None).is_ok());
    }
}
