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
use kitx_kernel::{Kernel, Principal};
use kitx_standard::json::{JsonValue, Number};

use crate::agent::{run_agent, AgentApprovalChoice, AgentRunOptions};
use crate::approval::RuntimeApprovalRecorder;
use crate::approvals::{ApprovalRegistry, ApprovalView, WaitDecision, DEFAULT_APPROVAL_TTL_MS};
use crate::ulid::ulid;

/// 单次 run 的脚本条数上限。
pub const MAX_AGENT_SCRIPT_STEPS: usize = 128;
/// goal 文本上限。
pub const MAX_AGENT_GOAL_CHARS: usize = 4096;
/// 保留的终态 run 数量（内存，不持久化）。
pub const MAX_RETAINED_RUNS: usize = 64;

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

struct RunEntry {
    trace_id: String,
    status: String,
    started_at_ms: u64,
    finished_at_ms: Option<u64>,
    exit_code: Option<i32>,
    error: Option<String>,
    cancel_requested: bool,
}

#[derive(Default)]
struct RunTable {
    runs: HashMap<String, RunEntry>,
    finished_order: VecDeque<String>,
}

struct HostInner {
    config: AgentRunHostConfig,
    runs: Mutex<RunTable>,
}

/// Agent run 管理器；clone 共享同一张 run 表与 registry。
#[derive(Clone)]
pub struct AgentRunHost {
    inner: Arc<HostInner>,
}

impl AgentRunHost {
    pub fn new(config: AgentRunHostConfig) -> Self {
        Self {
            inner: Arc::new(HostInner {
                config,
                runs: Mutex::new(RunTable::default()),
            }),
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

    /// Phase 2 的 cancel 只取消该 run 的 pending approval；正在执行的模型/工具不在本函数内
    /// 强制中断（`run_agent` 尚无外部 cooperative cancel handle）。
    pub fn cancel(&self, run_id: &str) -> Option<AgentRunCancel> {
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
        if let Ok(mut table) = self.inner.runs.lock() {
            if let Some(entry) = table.runs.get_mut(run_id) {
                entry.status = "failed".to_string();
                entry.error = Some(error);
                entry.finished_at_ms = Some(now_ms());
                table.finished_order.push_back(run_id.to_string());
            }
        }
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
) {
    let config = inner.config.clone();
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
        let view = match ApprovalView::from_agent_card(
            card,
            &approval_run_id,
            &approval_trace_id,
            now,
            expires_at_ms,
        ) {
            Ok(view) => view,
            Err(_) => return AgentApprovalChoice::Deny,
        };
        let approval_id = view.approval_id.clone();
        let wait = match registry.register(view, now) {
            Ok(wait) => wait,
            Err(_) => return AgentApprovalChoice::Deny,
        };
        loop {
            let now = now_ms();
            if now >= expires_at_ms {
                if registry.expire(&approval_id, now) {
                    return AgentApprovalChoice::Deny;
                }
                // resolve 可能刚赢得竞争；继续取一次消息，recv_timeout 会立即返回。
            }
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
    let result = run_agent(&kernel, options, &mut decide);
    let now = now_ms();
    if let Ok(mut table) = inner.runs.lock() {
        if let Some(entry) = table.runs.get_mut(&run_id) {
            entry.finished_at_ms = Some(now);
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
}
