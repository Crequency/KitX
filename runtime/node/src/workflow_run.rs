//! Node 侧 Workflow 运行宿主（WP-A）：把 kitx-workflow 的校验/执行接到真实 Kernel 与 Console 审批面。
//!
//! 本轮裁决（Lead）：
//! - 入口 run.start kind=workflow，定义 JSON 直接放进请求（inline；受 4 MiB 帧上限约束），不做 workflow store；
//! - workflow.validate 提供 Console 预检（校验 + availability，testOnly 默认视为不可用）；
//! - trace 走独立 run.trace，返回既有 sanitized_workflow_trace_json 脱敏视图，不塞进 run.status；
//! - 授权先用显式 dev-test identity（wildcard 测试 Grant）；u-local 无 Grant 时 fail closed。
//!   本模块不签发 Grant，也不把审批当作授权。
//!
//! 设计边界：
//! - 引擎是确定性串行执行器，不拥有线程；worker 线程、run 表、取消与期限映射由本模块拥有；
//! - 每次 run 用 capability-index 重建 catalog；调用端复用 kitx_workflow::kernel_adapter::KernelInvoker
//!   （真实 Kernel 授权/期限/幂等/错误模型）；
//! - 审批：WorkflowApprovalBroker 把 kitx_workflow::ApprovalRequest 注册成 ApprovalView
//!   （ApprovalView::from_workflow_request，只含摘要），阻塞等待 approvals.resolve；
//!   拒绝/过期/取消/注册失败一律 Deny（fail-closed）；
//! - run.trace 只返回脱敏视图；脱敏失败不落 raw（fail-closed）。

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kitx_kernel::Kernel;
use kitx_standard::json::JsonValue;
use kitx_workflow::kernel_adapter::KernelInvoker;
use kitx_workflow::{
    sanitized_workflow_trace_json, validate, ActorRef, ApprovalBroker, ApprovalDecision,
    ApprovalReport, ApprovalRequest, CancelToken, Engine, InvokeContext, IrError, NodeStatus,
    RunError, RunOptions, RunRecord, RunResult, SystemClock, ValidationReport, Workflow,
};

use crate::agent_run::RecorderRoute;
use crate::approval::{ApprovedCapability, RuntimeApprovalRecorder};
use crate::approvals::{ApprovalRegistry, ApprovalView, WaitDecision, DEFAULT_APPROVAL_TTL_MS};
use crate::ulid::{now_unix_ms, ulid};
use crate::wire::{self, WireError};
use crate::workflow::{actor_from_principal, capability_index, IndexCatalog};

/// 单 run 默认保留的 trace 事件数（超出只保留最前面的，并标 storedTruncated）。
pub const DEFAULT_MAX_TRACE_EVENTS: usize = 2_000;
/// 默认保留的 run 数（含终态）。
pub const DEFAULT_MAX_RETAINED_RUNS: usize = 32;
/// run.trace 默认/最大每页条数。
pub const DEFAULT_TRACE_LIMIT: usize = 200;
pub const MAX_TRACE_LIMIT: usize = 500;
/// workflow runId 上限：approvalId 是 `<runId>/<nodeId>`，nodeId ≤ 64，协议要求 approvalId ≤ 128。
pub const MAX_WORKFLOW_RUN_ID_CHARS: usize = 63;
/// traceId 上限（与 protocol 的 run.start 对齐）。
pub const MAX_WORKFLOW_TRACE_ID_CHARS: usize = 128;

/// 宿主配置。assembly 用 kernel + approval_registry + default principal 构造。
#[derive(Clone)]
pub struct WorkflowRunHostConfig {
    pub kernel: Arc<Kernel>,
    pub approvals: Arc<ApprovalRegistry>,
    /// Node 默认主体 JSON（{kind,id}）；无效时 start 直接 invalid_argument。
    pub principal: JsonValue,
    /// 审批卡 TTL；0 表示 DEFAULT_APPROVAL_TTL_MS。
    pub approval_ttl_ms: u64,
    /// 0 表示 DEFAULT_MAX_TRACE_EVENTS。
    pub max_trace_events: usize,
    /// 0 表示 DEFAULT_MAX_RETAINED_RUNS。
    pub max_retained_runs: usize,
    /// 只影响 workflow.validate 的 availability：testOnly 能力默认视为不可用。
    pub include_test_only: bool,
    /// 每 run 的 approval recorder 路由（assembly 的 RecorderRegistry）。
    /// 注入后 start 会按 **traceId** 注册 recorder，Approved 的审批会写成 governance challenge 可匹配的记录；
    /// 未注入时只做审批卡与执行，governance 的 approval=required 仍会拒绝（fail-closed）。
    pub recorder_route: Option<Arc<dyn RecorderRoute>>,
}

impl WorkflowRunHostConfig {
    pub fn new(
        kernel: Arc<Kernel>,
        approvals: Arc<ApprovalRegistry>,
        principal: JsonValue,
    ) -> Self {
        WorkflowRunHostConfig {
            kernel,
            approvals,
            principal,
            approval_ttl_ms: DEFAULT_APPROVAL_TTL_MS,
            max_trace_events: DEFAULT_MAX_TRACE_EVENTS,
            max_retained_runs: DEFAULT_MAX_RETAINED_RUNS,
            include_test_only: false,
            recorder_route: None,
        }
    }

    pub fn with_approval_ttl_ms(mut self, approval_ttl_ms: u64) -> Self {
        self.approval_ttl_ms = approval_ttl_ms;
        self
    }

    pub fn with_max_trace_events(mut self, max_trace_events: usize) -> Self {
        self.max_trace_events = max_trace_events;
        self
    }

    pub fn with_max_retained_runs(mut self, max_retained_runs: usize) -> Self {
        self.max_retained_runs = max_retained_runs;
        self
    }

    pub fn with_include_test_only(mut self, include_test_only: bool) -> Self {
        self.include_test_only = include_test_only;
        self
    }

    pub fn with_recorder_route(mut self, recorder_route: Arc<dyn RecorderRoute>) -> Self {
        self.recorder_route = Some(recorder_route);
        self
    }
}

/// run.start(kind=workflow) 的输入（wire -> 本结构由 protocol/server 完成）。
pub struct WorkflowRunStartRequest {
    /// IR：JSON 对象，或 JSON 文本（string）。
    pub definition: JsonValue,
    /// 工作流输入对象（键 = 输入名）；非 object 时 invalid_argument。
    pub inputs: Option<JsonValue>,
    pub run_id: Option<String>,
    pub trace_id: Option<String>,
    /// 绝对 Unix 毫秒（wire 的 deadline）。
    pub deadline_ms: Option<u64>,
}

struct WorkflowHostInner {
    config: WorkflowRunHostConfig,
    runs: Mutex<RunTable>,
}

#[derive(Default)]
struct RunTable {
    runs: HashMap<String, RunEntry>,
    finished_order: VecDeque<String>,
}

struct RunEntry {
    trace_id: String,
    workflow_id: String,
    workflow_revision: u32,
    /// running | succeeded | partial_failure | failed | cancelled | deadline_exceeded |
    /// budget_exceeded | invalid（终态与 kitx_workflow::RunStatus::as_str 一致）。
    status: String,
    started_at_ms: u64,
    finished_at_ms: Option<u64>,
    exit_code: Option<i32>,
    error: Option<JsonValue>,
    cancel_requested: bool,
    cancel: CancelToken,
    steps: Vec<JsonValue>,
    /// sanitized_workflow_trace_json 视图（{traceId,runId,events,redaction,totalEvents,storedTruncated}）。
    trace: Option<JsonValue>,
    trace_error: Option<String>,
    usage: JsonValue,
}

impl RunEntry {
    fn new(workflow: &Workflow, trace_id: String, cancel: CancelToken) -> Self {
        RunEntry {
            trace_id,
            workflow_id: workflow.id.clone(),
            workflow_revision: workflow.revision,
            status: "running".to_string(),
            started_at_ms: now_unix_ms(),
            finished_at_ms: None,
            exit_code: None,
            error: None,
            cancel_requested: false,
            cancel,
            steps: Vec::new(),
            trace: None,
            trace_error: None,
            usage: JsonValue::Object(Vec::new()),
        }
    }

    fn status_json(&self, run_id: &str, pending_approvals: usize) -> JsonValue {
        wire::object(vec![
            ("kind", wire::string("workflow")),
            ("runId", wire::string(run_id)),
            ("traceId", wire::string(&self.trace_id)),
            ("status", wire::string(&self.status)),
            ("startedAtMs", wire::number(self.started_at_ms as i64)),
            (
                "endedAtMs",
                self.finished_at_ms
                    .map(|value| wire::number(value as i64))
                    .unwrap_or(JsonValue::Null),
            ),
            (
                "exitCode",
                self.exit_code
                    .map(|value| wire::number(value as i64))
                    .unwrap_or(JsonValue::Null),
            ),
            ("error", self.error.clone().unwrap_or(JsonValue::Null)),
            ("pendingApprovals", wire::number(pending_approvals as i64)),
            ("cancelRequested", wire::boolean(self.cancel_requested)),
            ("workflowId", wire::string(&self.workflow_id)),
            (
                "workflowRevision",
                wire::number(self.workflow_revision as i64),
            ),
            ("stepCount", wire::number(self.steps.len() as i64)),
            ("steps", JsonValue::Array(self.steps.clone())),
            ("usage", self.usage.clone()),
        ])
    }
}

/// Node 侧 workflow 运行宿主；clone 共享同一张 run 表与审批注册表。
#[derive(Clone)]
pub struct WorkflowRunHost {
    inner: Arc<WorkflowHostInner>,
}

impl WorkflowRunHost {
    pub fn new(config: WorkflowRunHostConfig) -> Self {
        WorkflowRunHost {
            inner: Arc::new(WorkflowHostInner {
                config,
                runs: Mutex::new(RunTable::default()),
            }),
        }
    }

    /// workflow.validate：解析 + 校验 + availability。IR 解析失败是 Err；语义无效仍返回 payload（valid=false）。
    pub fn validate_definition(&self, definition: &JsonValue) -> Result<JsonValue, WireError> {
        validate_definition(
            self.inner.config.kernel.as_ref(),
            definition,
            self.inner.config.include_test_only,
        )
    }

    /// run.start kind=workflow：同步解析/校验/输入检查，通过后才建 run 并起 worker 线程。
    pub fn start(&self, request: WorkflowRunStartRequest) -> Result<JsonValue, WireError> {
        let workflow = parse_definition(&request.definition)?;
        let index = build_index(self.inner.config.kernel.as_ref())?;
        let catalog = IndexCatalog::new(&index);
        let report = validate(&workflow, &catalog);
        if !report.is_valid() {
            return Err(workflow_invalid_error(&report));
        }
        let actor = actor_from_principal(&self.inner.config.principal).ok_or_else(|| {
            invalid_with_reason(
                "workflow_principal_invalid",
                "node default principal is missing kind/id; workflow run cannot start",
            )
        })?;
        let inputs = normalize_inputs(&workflow, request.inputs.as_ref())?;
        let run_id = match request.run_id.clone() {
            Some(value) => check_run_id(&value)?,
            None => format!("run-{}", ulid()),
        };
        let trace_id = match request.trace_id.clone() {
            Some(value) => check_trace_id(&value)?,
            None => run_id.clone(),
        };
        let cancel = CancelToken::new();
        // 按 traceId 注册 recorder：Node 的 GovernanceAuthorizer 通常没有 run_id，dispatcher 会
        // 以 challenge.trace_id() 作为 route_id / view.run_id。
        let recorder = match &self.inner.config.recorder_route {
            Some(route) => {
                let recorder = Arc::new(RuntimeApprovalRecorder::new());
                route.register(&trace_id, Arc::clone(&recorder));
                Some(recorder)
            }
            None => None,
        };
        {
            let mut table = self.lock_runs()?;
            let duplicate_run = table.runs.contains_key(&run_id);
            let duplicate_trace = table
                .runs
                .values()
                .any(|entry| entry.status == "running" && entry.trace_id == trace_id);
            if duplicate_run || duplicate_trace {
                drop(table);
                self.unregister_recorder(&trace_id);
                return Err(if duplicate_run {
                    invalid_with_reason(
                        "workflow_run_duplicate",
                        format!("workflow runId already exists: {run_id}"),
                    )
                } else {
                    invalid_with_reason(
                        "workflow_trace_id_in_use",
                        format!(
                            "workflow traceId is already used by a running workflow: {trace_id}"
                        ),
                    )
                });
            }
            table.runs.insert(
                run_id.clone(),
                RunEntry::new(&workflow, trace_id.clone(), cancel.clone()),
            );
        }
        let inner = Arc::clone(&self.inner);
        let worker_run_id = run_id.clone();
        let worker_trace_id = trace_id.clone();
        let worker_cancel = cancel.clone();
        let worker_workflow = workflow.clone();
        let worker_inputs = inputs.clone();
        let worker_recorder = recorder.clone();
        let deadline_ms = request.deadline_ms;
        let thread_name = format!(
            "kitx-workflow-{}",
            run_id.chars().take(32).collect::<String>()
        );
        let spawned = std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                run_worker(
                    inner,
                    worker_run_id,
                    worker_trace_id,
                    worker_cancel,
                    worker_workflow,
                    actor,
                    worker_inputs,
                    worker_recorder,
                    deadline_ms,
                );
            });
        if let Err(error) = spawned {
            if let Ok(mut table) = self.inner.runs.lock() {
                table.runs.remove(&run_id);
            }
            self.unregister_recorder(&trace_id);
            return Err(WireError::from_code(
                "internal",
                format!("workflow worker failed to start: {error}"),
            ));
        }
        Ok(wire::object(vec![
            ("runId", wire::string(&run_id)),
            ("traceId", wire::string(&trace_id)),
            ("status", wire::string("running")),
            ("workflowId", wire::string(&workflow.id)),
            ("workflowRevision", wire::number(workflow.revision as i64)),
        ]))
    }

    /// run.status（workflow 表）；未知 runId 返回 None。
    pub fn status(&self, run_id: &str) -> Option<JsonValue> {
        let pending = self.inner.config.approvals.pending_count_for_run(run_id);
        let table = self.inner.runs.lock().ok()?;
        table
            .runs
            .get(run_id)
            .map(|entry| entry.status_json(run_id, pending))
    }

    /// run.cancel（workflow 表）：只请求取消 + 取消该 run 的 pending 审批；不强制中断正在执行的调用。
    pub fn cancel(&self, run_id: &str) -> Option<JsonValue> {
        let status = {
            let mut table = self.inner.runs.lock().ok()?;
            let entry = table.runs.get_mut(run_id)?;
            entry.cancel_requested = true;
            entry.cancel.cancel();
            entry.status.clone()
        };
        let pending_before = self.inner.config.approvals.pending_count_for_run(run_id);
        let cancelled_approvals =
            self.inner
                .config
                .approvals
                .cancel_run(run_id, "run_cancelled", now_unix_ms());
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("runId", wire::string(run_id)),
            ("cancelled", wire::boolean(status == "running")),
            ("cancelRequested", wire::boolean(true)),
            (
                "pendingApprovalsCancelled",
                wire::number(cancelled_approvals as i64),
            ),
            ("status", wire::string(&status)),
            (
                "note",
                wire::string(if pending_before > 0 {
                    "cancel requested: pending approvals were denied; in-flight capability calls are not forcibly interrupted"
                } else {
                    "cancel requested: no pending approval; in-flight capability calls are not forcibly interrupted"
                }),
            ),
        ]))
    }

    /// run.trace：脱敏 trace 视图（分页）。未知 runId => Err(run.not_found)。
    pub fn trace(
        &self,
        run_id: &str,
        after_seq: Option<u64>,
        limit: Option<usize>,
    ) -> Result<JsonValue, WireError> {
        let (status, trace_id, trace, trace_error) = {
            let table = self.lock_runs()?;
            match table.runs.get(run_id) {
                Some(entry) => (
                    entry.status.clone(),
                    entry.trace_id.clone(),
                    entry.trace.clone(),
                    entry.trace_error.clone(),
                ),
                None => return Err(run_not_found_error(run_id)),
            }
        };
        let Some(view) = trace else {
            let reason = if status == "running" {
                "run_running".to_string()
            } else {
                trace_error.unwrap_or_else(|| "trace_unavailable".to_string())
            };
            return Ok(wire::object(vec![
                ("runId", wire::string(run_id)),
                ("traceId", wire::string(&trace_id)),
                ("available", wire::boolean(false)),
                ("reason", wire::string(&reason)),
                ("events", JsonValue::Array(Vec::new())),
                ("total", wire::number(0)),
                ("returned", wire::number(0)),
                ("truncated", wire::boolean(false)),
            ]));
        };
        let page = page_trace(&view, after_seq, limit);
        let mut pairs: Vec<(&str, JsonValue)> = vec![
            ("runId", wire::string(run_id)),
            ("traceId", wire::string(&trace_id)),
            ("available", wire::boolean(true)),
            ("events", JsonValue::Array(page.events)),
            ("total", wire::number(page.total as i64)),
            ("returned", wire::number(page.returned as i64)),
            ("truncated", wire::boolean(page.truncated)),
        ];
        if let Some(after) = after_seq {
            pairs.push(("afterSeq", wire::number(after as i64)));
        }
        pairs.push(("redaction", page.redaction));
        Ok(wire::object(pairs))
    }

    pub fn has_run(&self, run_id: &str) -> bool {
        self.inner
            .runs
            .lock()
            .map(|table| table.runs.contains_key(run_id))
            .unwrap_or(false)
    }

    /// Node shutdown：请求取消所有 run 并取消它们的 pending 审批。
    pub fn cancel_all(&self, reason: &str) {
        let run_ids: Vec<String> = match self.inner.runs.lock() {
            Ok(table) => table
                .runs
                .iter()
                .filter(|(_, entry)| entry.status == "running")
                .map(|(run_id, _)| run_id.clone())
                .collect(),
            Err(_) => return,
        };
        for run_id in run_ids {
            if let Ok(mut table) = self.inner.runs.lock() {
                if let Some(entry) = table.runs.get_mut(&run_id) {
                    entry.cancel_requested = true;
                    entry.cancel.cancel();
                }
            }
            self.inner
                .config
                .approvals
                .cancel_run(&run_id, reason, now_unix_ms());
        }
    }

    fn unregister_recorder(&self, trace_id: &str) {
        if let Some(route) = &self.inner.config.recorder_route {
            route.unregister(trace_id);
        }
    }

    fn lock_runs(&self) -> Result<std::sync::MutexGuard<'_, RunTable>, WireError> {
        self.inner
            .runs
            .lock()
            .map_err(|_| WireError::from_code("internal", "workflow run table lock poisoned"))
    }
}

/// workflow.validate 的独立入口（Node 方法可直接委托）。
pub fn validate_definition(
    kernel: &Kernel,
    definition: &JsonValue,
    include_test_only: bool,
) -> Result<JsonValue, WireError> {
    let workflow = parse_definition(definition)?;
    let index = build_index(kernel)?;
    let catalog = IndexCatalog::new(&index);
    let report = validate(&workflow, &catalog);
    Ok(validation_payload(
        &workflow,
        &report,
        kernel,
        include_test_only,
    ))
}

fn build_index(kernel: &Kernel) -> Result<kitx_capability_index::CapabilityIndex, WireError> {
    capability_index(kernel).map_err(|message| {
        WireError::from_code(
            "internal",
            format!("workflow capability index unavailable: {message}"),
        )
    })
}

fn validation_payload(
    workflow: &Workflow,
    report: &ValidationReport,
    kernel: &Kernel,
    include_test_only: bool,
) -> JsonValue {
    let mut pairs: Vec<(String, JsonValue)> = vec![
        ("workflowId".to_string(), wire::string(&workflow.id)),
        (
            "workflowRevision".to_string(),
            wire::number(workflow.revision as i64),
        ),
    ];
    if let JsonValue::Object(report_pairs) = report.to_json() {
        pairs.extend(report_pairs);
    }
    let catalogue = kernel.catalogue();
    let mut availability: Vec<JsonValue> = Vec::new();
    let mut runnable = true;
    for capability in report.requirements.capabilities.iter() {
        let mut entry: Option<&kitx_kernel::CatalogueEntry> = None;
        if let Some((name, major)) = split_capability_key(capability) {
            for candidate in catalogue.iter() {
                if candidate.capability == name && candidate.major == major {
                    entry = Some(candidate);
                    break;
                }
            }
        }
        let (available, test_only, reason) = match entry {
            Some(entry) => {
                let hidden_test_only = entry.test_only && !include_test_only;
                let available = entry.available && !hidden_test_only;
                let reason = if hidden_test_only {
                    Some("test_only".to_string())
                } else {
                    entry.unavailable_reason.clone()
                };
                (available, entry.test_only, reason)
            }
            None => (false, false, Some("contract_missing".to_string())),
        };
        if !available {
            runnable = false;
        }
        availability.push(wire::object(vec![
            ("capability", wire::string(capability)),
            ("available", wire::boolean(available)),
            ("testOnly", wire::boolean(test_only)),
            (
                "reason",
                reason
                    .map(|value| wire::string(&value))
                    .unwrap_or(JsonValue::Null),
            ),
        ]));
    }
    pairs.push(("availability".to_string(), JsonValue::Array(availability)));
    pairs.push(("runnable".to_string(), wire::boolean(runnable)));
    JsonValue::Object(pairs)
}

fn split_capability_key(key: &str) -> Option<(String, u32)> {
    let (name, major) = key.rsplit_once('@')?;
    let major = major.parse::<u32>().ok()?;
    Some((name.to_string(), major))
}

fn parse_definition(definition: &JsonValue) -> Result<Workflow, WireError> {
    match definition {
        JsonValue::String(text) => Workflow::from_json_text(text).map_err(parse_definition_error),
        _ => Workflow::from_json(definition).map_err(parse_definition_error),
    }
}

fn parse_definition_error(error: IrError) -> WireError {
    let mut pairs: Vec<(&str, JsonValue)> = vec![
        ("reason", wire::string("workflow_parse_error")),
        ("irCode", wire::string(&error.code)),
        ("message", wire::string(&error.message)),
    ];
    if let Some(path) = &error.path {
        pairs.push(("path", wire::string(path)));
    }
    invalid_argument(format!("workflow IR invalid: {error}")).with_details(wire::object(pairs))
}

fn check_run_id(value: &str) -> Result<String, WireError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(invalid_with_reason(
            "workflow_run_id_invalid",
            "workflow runId must be a non-empty string",
        ));
    }
    if trimmed.chars().count() > MAX_WORKFLOW_RUN_ID_CHARS {
        return Err(invalid_with_reason(
            "workflow_run_id_too_long",
            format!(
                "workflow runId must be at most {MAX_WORKFLOW_RUN_ID_CHARS} characters (approvalId = runId/nodeId must stay <= 128)"
            ),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(invalid_with_reason(
            "workflow_run_id_invalid",
            "workflow runId must not contain control characters",
        ));
    }
    Ok(trimmed.to_string())
}

fn check_trace_id(value: &str) -> Result<String, WireError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_WORKFLOW_TRACE_ID_CHARS {
        return Err(invalid_with_reason(
            "workflow_trace_id_invalid",
            format!(
                "workflow traceId must be a non-empty string of at most {MAX_WORKFLOW_TRACE_ID_CHARS} characters"
            ),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(invalid_with_reason(
            "workflow_trace_id_invalid",
            "workflow traceId must not contain control characters",
        ));
    }
    Ok(trimmed.to_string())
}

fn normalize_inputs(
    workflow: &Workflow,
    inputs: Option<&JsonValue>,
) -> Result<Vec<(String, JsonValue)>, WireError> {
    let pairs: Vec<(String, JsonValue)> = match inputs {
        None | Some(JsonValue::Null) => Vec::new(),
        Some(JsonValue::Object(pairs)) => pairs.clone(),
        Some(_) => {
            return Err(invalid_with_reason(
                "workflow_input_type_mismatch",
                "run.start.params.inputs must be a JSON object",
            ))
        }
    };
    for (name, _) in pairs.iter() {
        if workflow.input(name).is_none() {
            return Err(invalid_with_reason(
                "workflow_input_unknown",
                format!("workflow does not declare input {name}"),
            ));
        }
    }
    for declaration in workflow.inputs.iter() {
        let provided = pairs
            .iter()
            .find(|pair| pair.0 == declaration.name)
            .map(|pair| &pair.1);
        match provided {
            Some(value) => {
                if let Err(message) = declaration.ty.check_value(value) {
                    return Err(invalid_with_reason(
                        "workflow_input_type_mismatch",
                        format!(
                            "workflow input {} does not match its type: {message}",
                            declaration.name
                        ),
                    ));
                }
            }
            None => {
                if declaration.default.is_some() {
                    continue;
                }
                if declaration.required {
                    return Err(invalid_with_reason(
                        "workflow_input_missing",
                        format!("missing required workflow input {}", declaration.name),
                    ));
                }
            }
        }
    }
    Ok(pairs)
}

fn invalid_argument(message: impl Into<String>) -> WireError {
    WireError::from_code("invalid_argument", message)
}

fn invalid_with_reason(reason: &str, message: impl Into<String>) -> WireError {
    invalid_argument(message).with_details(wire::object(vec![("reason", wire::string(reason))]))
}

fn workflow_invalid_error(report: &ValidationReport) -> WireError {
    let first = report
        .first_error()
        .unwrap_or_else(|| "workflow validation failed".to_string());
    let issues = report
        .to_json()
        .lookup("issues")
        .cloned()
        .unwrap_or(JsonValue::Array(Vec::new()));
    invalid_argument(format!("workflow is invalid: {first}")).with_details(wire::object(vec![
        ("reason", wire::string("workflow_invalid")),
        ("issues", issues),
    ]))
}

/// 与 node.rs 的私有版本同形：code=run.not_found, layer=lifecycle, details{reason,runId}。
pub fn run_not_found_error(run_id: &str) -> WireError {
    WireError::new(
        "run.not_found",
        "lifecycle",
        false,
        format!("run not found: {run_id}"),
    )
    .with_details(wire::object(vec![
        ("reason", wire::string("run.not_found")),
        ("runId", wire::string(run_id)),
    ]))
}

/// 被门禁节点的能力画像：审批通过后写 recorder 时用它（通用审批没有 approvalCapability 时）。
#[derive(Clone)]
struct GateProfile {
    capability: String,
    effects: Vec<String>,
}

fn gate_profiles(
    workflow: &Workflow,
    catalog: &dyn kitx_workflow::CapabilityCatalog,
) -> HashMap<String, GateProfile> {
    let mut profiles: HashMap<String, GateProfile> = HashMap::new();
    for node in workflow.nodes.iter() {
        let Some(reference) = node.capability_ref() else {
            continue;
        };
        let effects = catalog
            .resolve(&reference.capability, reference.major)
            .map(|signature| signature.effects)
            .unwrap_or_default();
        profiles.insert(
            node.id.clone(),
            GateProfile {
                capability: reference.key(),
                effects,
            },
        );
    }
    profiles
}

/// 审批 broker：注册脱敏审批卡，阻塞等待 Console 的 approvals.resolve。
struct WorkflowApprovalBroker {
    registry: Arc<ApprovalRegistry>,
    ttl_ms: u64,
    cancel: CancelToken,
    gate_profiles: HashMap<String, GateProfile>,
}

impl ApprovalBroker for WorkflowApprovalBroker {
    fn decide(&self, request: &ApprovalRequest, ctx: &InvokeContext<'_>) -> ApprovalDecision {
        let now = now_unix_ms();
        let ttl = if self.ttl_ms == 0 {
            DEFAULT_APPROVAL_TTL_MS
        } else {
            self.ttl_ms
        };
        let mut expires_at_ms = now.saturating_add(ttl);
        if let Some(deadline) = ctx.deadline_ms {
            expires_at_ms = expires_at_ms.min(deadline.max(now.saturating_add(1)));
        }
        let view = ApprovalView::from_workflow_request(request, now, expires_at_ms);
        let approval_id = view.approval_id.clone();
        let wait = match self.registry.register(view, now) {
            Ok(wait) => wait,
            // 重复 / 超限 / 已过期 / 卡片过大：一律 fail closed。
            Err(_) => return ApprovalDecision::Denied,
        };
        loop {
            if self.cancel.is_cancelled() {
                // 取消时卡未必到期，expire 只在 due 时生效；必须显式取消 pending，避免
                // run 已取消却留下可被 Console 继续操作的卡。
                self.registry
                    .cancel_run(&request.run_id, "run_cancelled", now_unix_ms());
                return ApprovalDecision::Denied;
            }
            let now = now_unix_ms();
            if now >= expires_at_ms {
                self.registry.expire(&approval_id, now);
                return ApprovalDecision::Denied;
            }
            if ctx
                .deadline_ms
                .map(|deadline| now >= deadline)
                .unwrap_or(false)
            {
                self.registry.expire(&approval_id, now);
                return ApprovalDecision::Denied;
            }
            match wait.recv_timeout(Duration::from_millis(200)) {
                Ok(WaitDecision::Approved) => return ApprovalDecision::Approved,
                Ok(WaitDecision::Denied { .. })
                | Ok(WaitDecision::Expired)
                | Ok(WaitDecision::Cancelled { .. }) => return ApprovalDecision::Denied,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return ApprovalDecision::Denied,
            }
        }
    }

    fn report(
        &self,
        _request: &ApprovalRequest,
        _ctx: &InvokeContext<'_>,
        decision: ApprovalDecision,
    ) -> ApprovalReport {
        ApprovalReport::new(decision)
            .with_scope("once")
            .with_reason("workflow approval resolved by Node Console")
    }
}

/// 在审批 broker 外再包一层：Approved 时把上下文写进 RuntimeApprovalRecorder。
///
/// Node 的 GovernanceAuthorizer 通常没有 per-run run_id，dispatcher 的 route_id 会回退到
/// challenge.trace_id()，并把 view.run_id 设成同一个 trace_id；因此这里 **按 traceId 记录**
/// （entry.run_id = entry.trace_id = ctx.trace_id），自定义 traceId 也能匹配。
struct WorkflowRecordingBroker {
    inner: WorkflowApprovalBroker,
    recorder: Arc<RuntimeApprovalRecorder>,
}

impl ApprovalBroker for WorkflowRecordingBroker {
    fn decide(&self, request: &ApprovalRequest, ctx: &InvokeContext<'_>) -> ApprovalDecision {
        let decision = self.inner.decide(request, ctx);
        if decision == ApprovalDecision::Approved {
            record_workflow_approval(&self.recorder, request, ctx, &self.inner.gate_profiles);
        }
        decision
    }

    fn report(
        &self,
        request: &ApprovalRequest,
        ctx: &InvokeContext<'_>,
        decision: ApprovalDecision,
    ) -> ApprovalReport {
        self.inner.report(request, ctx, decision)
    }
}

/// 写 ApprovedCapability：request_id 必须与 KernelInvoker 的 run_id.node_id 一致，
/// effects 与 principal 来自审批上下文/契约；通用审批（无 approvalCapability）用 gate 画像补齐。
fn record_workflow_approval(
    recorder: &Arc<RuntimeApprovalRecorder>,
    request: &ApprovalRequest,
    ctx: &InvokeContext<'_>,
    gate_profiles: &HashMap<String, GateProfile>,
) {
    for gate in request.gates.iter() {
        let profile = gate_profiles.get(gate);
        let capability = match request
            .capability
            .clone()
            .or_else(|| profile.map(|profile| profile.capability.clone()))
        {
            Some(capability) => capability,
            None => continue,
        };
        let effects = if request.effects.is_empty() {
            profile
                .map(|profile| profile.effects.clone())
                .unwrap_or_default()
        } else {
            request.effects.clone()
        };
        recorder.record_approved(ApprovedCapability {
            origin: "workflow".to_string(),
            approval_id: request.approval_id.clone(),
            // dispatcher: route_id = challenge.run_id().or_else(trace_id)，view.run_id = route_id。
            run_id: ctx.trace_id.to_string(),
            trace_id: ctx.trace_id.to_string(),
            principal_kind: ctx.actor.kind.clone(),
            principal_id: ctx.actor.id.clone(),
            capability,
            effects,
            gate_node: Some(gate.clone()),
            // KernelInvoker: request id = run_id.node_id。
            request_id: format!("{}.{}", ctx.run_id, gate),
        });
    }
}

fn run_worker(
    inner: Arc<WorkflowHostInner>,
    run_id: String,
    trace_id: String,
    cancel: CancelToken,
    workflow: Workflow,
    actor: ActorRef,
    inputs: Vec<(String, JsonValue)>,
    recorder: Option<Arc<RuntimeApprovalRecorder>>,
    deadline_ms: Option<u64>,
) {
    let result = execute(
        &inner.config,
        &run_id,
        &trace_id,
        &cancel,
        &workflow,
        &actor,
        &inputs,
        recorder,
        deadline_ms,
    );
    finish(inner, &run_id, &workflow, result, cancel.is_cancelled());
}

fn execute(
    config: &WorkflowRunHostConfig,
    run_id: &str,
    trace_id: &str,
    cancel: &CancelToken,
    workflow: &Workflow,
    actor: &ActorRef,
    inputs: &[(String, JsonValue)],
    recorder: Option<Arc<RuntimeApprovalRecorder>>,
    deadline_ms: Option<u64>,
) -> Result<RunResult, String> {
    let index = capability_index(config.kernel.as_ref())?;
    let catalog = IndexCatalog::new(&index);
    let invoker = KernelInvoker::new(config.kernel.as_ref());
    let gate_profiles = gate_profiles(workflow, &catalog);
    let inner_broker = WorkflowApprovalBroker {
        registry: Arc::clone(&config.approvals),
        ttl_ms: config.approval_ttl_ms,
        cancel: cancel.clone(),
        gate_profiles,
    };
    // 有 recorder 时包一层：Approved 的审批写成 governance challenge 可匹配的记录。
    let broker: Box<dyn ApprovalBroker> = match recorder {
        Some(recorder) => Box::new(WorkflowRecordingBroker {
            inner: inner_broker,
            recorder,
        }),
        None => Box::new(inner_broker),
    };
    let clock = SystemClock;
    let engine = Engine::new(&invoker, &catalog, broker.as_ref(), &clock);
    let mut options = RunOptions::new(actor.clone())
        .with_run_id(run_id)
        .with_trace_id(trace_id)
        .with_cancel(cancel.clone());
    if let Some(deadline) = deadline_ms {
        options = options.with_deadline_ms(deadline);
    }
    for (name, value) in inputs.iter() {
        options = options.with_input(name.clone(), value.clone());
    }
    Ok(engine.run(workflow, &options))
}

fn finish(
    inner: Arc<WorkflowHostInner>,
    run_id: &str,
    workflow: &Workflow,
    result: Result<RunResult, String>,
    cancel_requested: bool,
) {
    let max_trace_events = if inner.config.max_trace_events == 0 {
        DEFAULT_MAX_TRACE_EVENTS
    } else {
        inner.config.max_trace_events
    };
    let mut trace_error: Option<String> = None;
    let (status, exit_code, error, steps, trace, usage) = match result {
        Ok(run) => {
            let mut status = run.status.as_str().to_string();
            // 取消导致审批被拒时，对外呈现为 cancelled（error 保留原始原因）。
            if cancel_requested
                && status == "failed"
                && run
                    .error
                    .as_ref()
                    .map(|error| error.code == "workflow.approval_denied")
                    .unwrap_or(false)
            {
                status = "cancelled".to_string();
            }
            let exit_code = exit_code_for(&status, run.error.as_ref());
            let error = run.error.as_ref().map(|error| error.to_json());
            let steps = step_summaries(workflow, &run.record);
            let trace = match sanitized_workflow_trace_json(&run.record) {
                Ok(view) => Some(truncate_trace(view, max_trace_events)),
                Err(failure) => {
                    trace_error = Some(format!("trace_redaction_failed:{}", failure.code));
                    None
                }
            };
            let usage = run.record.usage.to_json();
            (status, exit_code, error, steps, trace, usage)
        }
        Err(message) => {
            trace_error = Some("run_execution_failed".to_string());
            (
                "failed".to_string(),
                Some(70),
                Some(wire::object(vec![
                    ("code", wire::string("internal")),
                    ("message", wire::string(&message)),
                ])),
                Vec::new(),
                None,
                JsonValue::Object(Vec::new()),
            )
        }
    };
    let finished_at_ms = now_unix_ms();
    let Ok(mut table) = inner.runs.lock() else {
        return;
    };
    let Some(entry) = table.runs.get_mut(run_id) else {
        return;
    };
    entry.status = status;
    entry.finished_at_ms = Some(finished_at_ms);
    entry.exit_code = exit_code;
    entry.error = error;
    entry.steps = steps;
    entry.trace = trace;
    entry.trace_error = trace_error;
    entry.usage = usage;
    let trace_id = entry.trace_id.clone();
    table.finished_order.push_back(run_id.to_string());
    let max_retained = if inner.config.max_retained_runs == 0 {
        DEFAULT_MAX_RETAINED_RUNS
    } else {
        inner.config.max_retained_runs
    };
    while table.runs.len() > max_retained {
        let Some(oldest) = table.finished_order.pop_front() else {
            break;
        };
        table.runs.remove(&oldest);
    }
    drop(table);
    if let Some(route) = &inner.config.recorder_route {
        route.unregister(&trace_id);
    }
    // 终态 run 不应留下 pending 审批（正常结束/失败都撤掉；worker 不会在 pending 时结束，
    // 除非审批等待因为取消/期限被拒，此时卡片也已被 broker expire）。
    inner
        .config
        .approvals
        .cancel_run(run_id, "run_finished", finished_at_ms);
}

fn step_summaries(workflow: &Workflow, record: &RunRecord) -> Vec<JsonValue> {
    record
        .nodes
        .iter()
        .map(|node| {
            let capability = workflow
                .node(&node.node_id)
                .and_then(|definition| definition.capability_ref())
                .map(|reference| reference.key());
            let mut pairs: Vec<(&str, JsonValue)> = vec![
                ("nodeId", wire::string(&node.node_id)),
                ("status", wire::string(node.status.as_str())),
                (
                    "durationMs",
                    node.duration_ms()
                        .map(|value| wire::number(value as i64))
                        .unwrap_or(JsonValue::Null),
                ),
                (
                    "errorCode",
                    node.error
                        .as_ref()
                        .map(|error| wire::string(&error.code))
                        .unwrap_or(JsonValue::Null),
                ),
                (
                    "capability",
                    capability
                        .map(|key| wire::string(&key))
                        .unwrap_or(JsonValue::Null),
                ),
            ];
            if node.status == NodeStatus::Skipped {
                pairs.push((
                    "skippedReason",
                    node.skipped_reason
                        .as_ref()
                        .map(|reason| wire::string(reason))
                        .unwrap_or(JsonValue::Null),
                ));
            }
            wire::object(pairs)
        })
        .collect()
}

fn truncate_trace(mut view: JsonValue, max_events: usize) -> JsonValue {
    let mut total = 0usize;
    if let JsonValue::Object(pairs) = &mut view {
        for (key, value) in pairs.iter_mut() {
            if key.as_str() == "events" {
                if let JsonValue::Array(items) = value {
                    total = items.len();
                    if total > max_events {
                        items.truncate(max_events);
                    }
                }
            }
        }
        pairs.push(("totalEvents".to_string(), wire::number(total as i64)));
        pairs.push((
            "storedTruncated".to_string(),
            wire::boolean(total > max_events),
        ));
    }
    view
}

struct TracePage {
    events: Vec<JsonValue>,
    total: usize,
    returned: usize,
    truncated: bool,
    redaction: JsonValue,
}

fn page_trace(view: &JsonValue, after_seq: Option<u64>, limit: Option<usize>) -> TracePage {
    let empty: Vec<JsonValue> = Vec::new();
    let events = view
        .lookup("events")
        .and_then(JsonValue::as_array)
        .unwrap_or(&empty);
    let stored_total = view
        .lookup("totalEvents")
        .and_then(JsonValue::as_integer)
        .map(|total| total.max(0) as usize)
        .unwrap_or(events.len());
    let stored_truncated = view
        .lookup("storedTruncated")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let after = after_seq.unwrap_or(0);
    let limit = limit
        .unwrap_or(DEFAULT_TRACE_LIMIT)
        .clamp(1, MAX_TRACE_LIMIT);
    let filtered: Vec<JsonValue> = events
        .iter()
        .filter(|event| {
            event
                .lookup("seq")
                .and_then(JsonValue::as_integer)
                .map(|seq| seq > after as i128)
                .unwrap_or(true)
        })
        .cloned()
        .collect();
    let filtered_count = filtered.len();
    let returned = filtered_count.min(limit);
    let page: Vec<JsonValue> = filtered.into_iter().take(limit).collect();
    let truncated = filtered_count > returned || stored_truncated;
    TracePage {
        events: page,
        total: stored_total.max(events.len()),
        returned,
        truncated,
        redaction: view.lookup("redaction").cloned().unwrap_or(JsonValue::Null),
    }
}

fn exit_code_for(status: &str, error: Option<&RunError>) -> Option<i32> {
    if status == "succeeded" {
        return Some(0);
    }
    if let Some(code) = error.map(|error| error.code.as_str()) {
        if let Some(exit) = kitx_standard::error::exit_code_for(code) {
            return Some(i32::from(exit));
        }
    }
    match status {
        "invalid" => Some(2),
        "cancelled" => Some(6),
        "deadline_exceeded" => Some(7),
        "budget_exceeded" => Some(5),
        "partial_failure" => Some(70),
        _ => Some(5),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use kitx_workflow::{approval_id_for, InputDecl, PortType};

    fn json(text: &str) -> JsonValue {
        kitx_standard::json::parse_json(text).expect("valid json")
    }

    fn workflow_with_inputs() -> Workflow {
        Workflow::new("wf-test", "输入检查")
            .with_input(InputDecl::new("name", PortType::string()))
            .with_input(InputDecl::optional("flag", PortType::bool_()))
    }

    #[test]
    fn inputs_are_checked_before_any_run() {
        let workflow = workflow_with_inputs();
        assert!(
            normalize_inputs(&workflow, None).is_err(),
            "missing required input must be rejected"
        );
        assert!(normalize_inputs(&workflow, Some(&json(r#"{"name":"kitx"}"#))).is_ok());
        assert!(normalize_inputs(&workflow, Some(&json(r#"{"name":"kitx","flag":true}"#))).is_ok());
        let unknown = normalize_inputs(&workflow, Some(&json(r#"{"name":"kitx","extra":1}"#)))
            .expect_err("unknown input must be rejected");
        assert_eq!(
            unknown
                .details
                .as_ref()
                .and_then(|details| details.lookup("reason"))
                .and_then(JsonValue::as_str),
            Some("workflow_input_unknown")
        );
        let mismatch = normalize_inputs(&workflow, Some(&json(r#"{"name":1}"#)))
            .expect_err("type mismatch must be rejected");
        assert_eq!(
            mismatch
                .details
                .as_ref()
                .and_then(|details| details.lookup("reason"))
                .and_then(JsonValue::as_str),
            Some("workflow_input_type_mismatch")
        );
        assert!(normalize_inputs(&workflow, Some(&json("[1]"))).is_err());
    }

    #[test]
    fn run_and_trace_ids_are_bounded() {
        assert!(check_run_id("run-1").is_ok());
        assert!(check_run_id("").is_err());
        assert!(check_run_id("bad\nid").is_err());
        assert!(check_run_id(&"x".repeat(MAX_WORKFLOW_RUN_ID_CHARS + 1)).is_err());
        assert!(check_trace_id("trace-1").is_ok());
        assert!(check_trace_id("").is_err());
        assert!(check_trace_id(&"x".repeat(MAX_WORKFLOW_TRACE_ID_CHARS + 1)).is_err());
    }

    #[test]
    fn malformed_definition_is_a_structured_error() {
        let error = parse_definition(&json(r#"{"schema":"kitx.workflow/1"}"#))
            .expect_err("missing id must fail");
        assert_eq!(error.code, "invalid_argument");
        assert_eq!(
            error
                .details
                .as_ref()
                .and_then(|details| details.lookup("reason"))
                .and_then(JsonValue::as_str),
            Some("workflow_parse_error")
        );
    }

    #[test]
    fn exit_codes_follow_status_and_error_codes() {
        assert_eq!(exit_code_for("succeeded", None), Some(0));
        assert_eq!(exit_code_for("invalid", None), Some(2));
        assert_eq!(exit_code_for("cancelled", None), Some(6));
        assert_eq!(exit_code_for("deadline_exceeded", None), Some(7));
        assert_eq!(exit_code_for("budget_exceeded", None), Some(5));
        assert_eq!(exit_code_for("partial_failure", None), Some(70));
        assert_eq!(exit_code_for("failed", None), Some(5));
        let denied = RunError::new("permission.denied", "denied");
        assert_eq!(
            exit_code_for("failed", Some(&denied)),
            kitx_standard::error::exit_code_for("permission.denied").map(i32::from)
        );
    }

    #[test]
    fn trace_paging_filters_by_seq_and_limit() {
        let view = json(
            r#"{"traceId":"t","runId":"r","events":[{"seq":1},{"seq":2},{"seq":3}],"redaction":{"policy":"p","fields":[]},"totalEvents":3,"storedTruncated":false}"#,
        );
        let page = page_trace(&view, None, Some(2));
        assert_eq!(page.total, 3);
        assert_eq!(page.returned, 2);
        assert!(page.truncated, "more events must be reported");
        let page = page_trace(&view, Some(1), None);
        assert_eq!(page.returned, 2);
        assert!(!page.truncated);
        let page = page_trace(&view, Some(3), None);
        assert_eq!(page.returned, 0);
        assert!(!page.truncated);
    }

    #[test]
    fn trace_truncation_marks_stored_truncated() {
        let view = json(
            r#"{"traceId":"t","runId":"r","events":[{"seq":1},{"seq":2},{"seq":3},{"seq":4},{"seq":5}],"redaction":null}"#,
        );
        let truncated = truncate_trace(view, 3);
        assert_eq!(
            truncated
                .lookup("totalEvents")
                .and_then(JsonValue::as_integer),
            Some(5)
        );
        assert_eq!(
            truncated
                .lookup("storedTruncated")
                .and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            truncated
                .lookup("events")
                .and_then(JsonValue::as_array)
                .map(|events| events.len()),
            Some(3)
        );
    }

    fn broker_request() -> ApprovalRequest {
        ApprovalRequest {
            approval_id: approval_id_for("run-broker", "approve"),
            run_id: "run-broker".to_string(),
            trace_id: "trace-broker".to_string(),
            node_id: "approve".to_string(),
            prompt: "允许把生成的水彩画设为桌面壁纸？".to_string(),
            capability: Some("kitx.desktop.set-wallpaper@1".to_string()),
            permissions: Vec::new(),
            effects: vec!["writes".to_string()],
            gates: vec!["wallpaper".to_string()],
            ..Default::default()
        }
    }

    fn broker_context<'a>(actor: &'a ActorRef, cancel: &'a CancelToken) -> InvokeContext<'a> {
        InvokeContext {
            run_id: "run-broker",
            trace_id: "trace-broker",
            node_id: "approve",
            actor,
            cancel,
            deadline_ms: None,
            now_ms: 0,
            parent_invocation_id: None,
            idempotency_key: None,
        }
    }

    fn wait_for_pending(registry: &Arc<ApprovalRegistry>, run_id: &str) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if registry.pending_count_for_run(run_id) > 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn broker_approves_when_console_resolves_the_card() {
        let registry = ApprovalRegistry::new();
        let broker = WorkflowApprovalBroker {
            registry: Arc::clone(&registry),
            ttl_ms: 5_000,
            cancel: CancelToken::new(),
            gate_profiles: HashMap::new(),
        };
        let actor = ActorRef::local_user("tester");
        let cancel = CancelToken::new();
        let context = broker_context(&actor, &cancel);
        let request = broker_request();
        let approval_id = request.approval_id.clone();
        let resolver = {
            let registry = Arc::clone(&registry);
            std::thread::spawn(move || {
                assert!(
                    wait_for_pending(&registry, "run-broker"),
                    "approval card was not registered"
                );
                let view = registry
                    .pending_view(&approval_id)
                    .expect("pending workflow approval card");
                assert_eq!(view.source, "workflow");
                assert_eq!(view.kind, "workflow_approval");
                assert!(
                    view.workflow.is_some(),
                    "workflow material must be present on the card"
                );
                registry
                    .resolve(
                        &approval_id,
                        crate::approvals::ApprovalDecision::Approve,
                        Some("test approve"),
                        None,
                        now_unix_ms(),
                    )
                    .expect("resolve approval");
            })
        };
        assert_eq!(
            broker.decide(&request, &context),
            ApprovalDecision::Approved
        );
        resolver.join().expect("resolver thread");
        assert_eq!(registry.pending_count_for_run("run-broker"), 0);
    }

    #[test]
    fn broker_denies_when_console_denies_the_card() {
        let registry = ApprovalRegistry::new();
        let broker = WorkflowApprovalBroker {
            registry: Arc::clone(&registry),
            ttl_ms: 5_000,
            cancel: CancelToken::new(),
            gate_profiles: HashMap::new(),
        };
        let actor = ActorRef::local_user("tester");
        let cancel = CancelToken::new();
        let context = broker_context(&actor, &cancel);
        let request = broker_request();
        let approval_id = request.approval_id.clone();
        let resolver = {
            let registry = Arc::clone(&registry);
            std::thread::spawn(move || {
                assert!(wait_for_pending(&registry, "run-broker"));
                registry
                    .resolve(
                        &approval_id,
                        crate::approvals::ApprovalDecision::Deny,
                        Some("test deny"),
                        None,
                        now_unix_ms(),
                    )
                    .expect("resolve approval");
            })
        };
        assert_eq!(broker.decide(&request, &context), ApprovalDecision::Denied);
        resolver.join().expect("resolver thread");
        assert_eq!(registry.pending_count_for_run("run-broker"), 0);
    }

    #[test]
    fn broker_denies_when_the_run_is_cancelled_while_waiting() {
        let registry = ApprovalRegistry::new();
        let cancel = CancelToken::new();
        let broker = WorkflowApprovalBroker {
            registry: Arc::clone(&registry),
            ttl_ms: 5_000,
            cancel: cancel.clone(),
            gate_profiles: HashMap::new(),
        };
        let actor = ActorRef::local_user("tester");
        let context = broker_context(&actor, &cancel);
        let request = broker_request();
        let canceller = {
            let registry = Arc::clone(&registry);
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                assert!(wait_for_pending(&registry, "run-broker"));
                cancel.cancel();
            })
        };
        assert_eq!(broker.decide(&request, &context), ApprovalDecision::Denied);
        canceller.join().expect("canceller thread");
        assert_eq!(registry.pending_count_for_run("run-broker"), 0);
    }

    #[test]
    fn broker_denies_when_the_card_expires() {
        let registry = ApprovalRegistry::new();
        let broker = WorkflowApprovalBroker {
            registry: Arc::clone(&registry),
            ttl_ms: 20,
            cancel: CancelToken::new(),
            gate_profiles: HashMap::new(),
        };
        let actor = ActorRef::local_user("tester");
        let cancel = CancelToken::new();
        let context = broker_context(&actor, &cancel);
        let request = broker_request();
        let started = std::time::Instant::now();
        assert_eq!(broker.decide(&request, &context), ApprovalDecision::Denied);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "expired card must not block the worker"
        );
        assert_eq!(registry.pending_count_for_run("run-broker"), 0);
    }

    #[test]
    fn cancelling_an_unknown_run_cancels_no_approval() {
        let registry = ApprovalRegistry::new();
        assert_eq!(registry.pending_count_for_run("run-x"), 0);
        assert_eq!(
            registry.cancel_run("run-x", "run_finished", now_unix_ms()),
            0
        );
    }

    fn workflow_approval_request(run_id: &str, trace_id: &str) -> ApprovalRequest {
        ApprovalRequest {
            approval_id: approval_id_for(run_id, "approve"),
            run_id: run_id.to_string(),
            trace_id: trace_id.to_string(),
            node_id: "approve".to_string(),
            prompt: "允许把生成的水彩画设为桌面壁纸？".to_string(),
            capability: Some("kitx.desktop.set-wallpaper@1".to_string()),
            permissions: Vec::new(),
            effects: vec!["writes".to_string()],
            gates: vec!["wallpaper".to_string()],
            ..Default::default()
        }
    }

    fn challenge_view<'a>(
        run_id: &'a str,
        trace_id: &'a str,
        principal_id: &'a str,
        capability: &'a str,
        request_id: &'a str,
    ) -> crate::approval::ApprovalChallengeView<'a> {
        crate::approval::ApprovalChallengeView {
            run_id: Some(run_id),
            trace_id: Some(trace_id),
            principal_kind: "local_user",
            principal_id,
            capability,
            request_id: Some(request_id),
            effects: "writes",
        }
    }

    #[test]
    fn recorded_workflow_approval_matches_governance_challenge() {
        let recorder = Arc::new(RuntimeApprovalRecorder::new());
        let actor = ActorRef::local_user("u-kitx-test-console-ui");
        let cancel = CancelToken::new();
        let context = InvokeContext {
            run_id: "run-wf-1",
            trace_id: "run-wf-1",
            node_id: "approve",
            actor: &actor,
            cancel: &cancel,
            deadline_ms: None,
            now_ms: 0,
            parent_invocation_id: None,
            idempotency_key: None,
        };
        let request = workflow_approval_request("run-wf-1", "run-wf-1");
        record_workflow_approval(&recorder, &request, &context, &HashMap::new());
        let view = challenge_view(
            "run-wf-1",
            "run-wf-1",
            "u-kitx-test-console-ui",
            "kitx.desktop.set-wallpaper@1",
            "run-wf-1.wallpaper",
        );
        assert!(recorder.approve_challenge(&view));
    }

    #[test]
    fn recorded_workflow_approval_matches_custom_trace_id() {
        let recorder = Arc::new(RuntimeApprovalRecorder::new());
        let actor = ActorRef::local_user("u-kitx-test-console-ui");
        let cancel = CancelToken::new();
        let context = InvokeContext {
            run_id: "run-wf-2",
            trace_id: "trace-wf-2",
            node_id: "approve",
            actor: &actor,
            cancel: &cancel,
            deadline_ms: None,
            now_ms: 0,
            parent_invocation_id: None,
            idempotency_key: None,
        };
        let request = workflow_approval_request("run-wf-2", "trace-wf-2");
        record_workflow_approval(&recorder, &request, &context, &HashMap::new());
        // dispatcher 在 challenge.run_id 缺省时用 trace_id 作为 route_id / view.run_id。
        let view = challenge_view(
            "trace-wf-2",
            "trace-wf-2",
            "u-kitx-test-console-ui",
            "kitx.desktop.set-wallpaper@1",
            "run-wf-2.wallpaper",
        );
        assert!(recorder.approve_challenge(&view));
    }

    #[test]
    fn generic_approval_uses_gate_profile_for_recorder() {
        let recorder = Arc::new(RuntimeApprovalRecorder::new());
        let actor = ActorRef::local_user("u-kitx-test-console-ui");
        let cancel = CancelToken::new();
        let context = InvokeContext {
            run_id: "run-wf-3",
            trace_id: "run-wf-3",
            node_id: "approve",
            actor: &actor,
            cancel: &cancel,
            deadline_ms: None,
            now_ms: 0,
            parent_invocation_id: None,
            idempotency_key: None,
        };
        let mut request = workflow_approval_request("run-wf-3", "run-wf-3");
        request.capability = None;
        request.effects = Vec::new();
        let mut profiles: HashMap<String, GateProfile> = HashMap::new();
        profiles.insert(
            "wallpaper".to_string(),
            GateProfile {
                capability: "kitx.desktop.set-wallpaper@1".to_string(),
                effects: vec!["writes".to_string()],
            },
        );
        record_workflow_approval(&recorder, &request, &context, &profiles);
        let view = challenge_view(
            "run-wf-3",
            "run-wf-3",
            "u-kitx-test-console-ui",
            "kitx.desktop.set-wallpaper@1",
            "run-wf-3.wallpaper",
        );
        assert!(recorder.approve_challenge(&view));
    }
}
