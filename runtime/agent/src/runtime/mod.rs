//! Agent Runtime 最小状态机（06 §4/§6、08 §7）。
//!
//! 一次运行：`Goal` → 能力检索 → 模型决定 → 策略/审批 → 工具调用 → 观察 → 继续或完成。
//!
//! 设计要点：
//! - **外部驱动、可挂起**：审批与反问都返回 `RunOutcome::Awaiting*`，宿主拿到审批结果后用
//!   `resolve_approval` / `answer_question` 恢复；不阻塞线程、不持锁等待 UI。
//! - **预算/期限/取消**在每一步检查；取消是请求，终态明确为 `Cancelled`。
//! - **不越权**：安装与 Grant 只发出请求，由 `HostBridge` 执行；运行时自身不构造 Grant。
//! - **Trace** 记录结构化决定、模型位置、审批与工具结果，供 Harness 提炼 Workflow 草稿。
//!
//! 典型用法（宿主侧，伪代码）：
//! ```text
//! let mut runtime = AgentRuntime::new(config);
//! let mut outcome = runtime.start(goal)?;
//! while outcome.status == RunStatus::AwaitingApproval {
//!     let approval = outcome.approval.clone().expect("approval");
//!     // 把 approval 渲染成审批卡；用户选择后：
//!     outcome = runtime.resolve_approval(&approval.approval_id, resolution)?;
//! }
//! let trace = runtime.trace().to_json();
//! ```

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use kitx_standard::json::JsonValue;

use crate::approval::{
    ActionKey, ActionRequest, ApprovalMemory, ApprovalRequest, ApprovalResolution, ApprovalScope,
    GrantApproval, PendingQuestion,
};
use crate::autonomy::{ActionClass, AutonomyLevel, AutonomyPolicy, PolicySource, PolicyVerdict};
use crate::budget::{BudgetSnapshot, LimitKind, RunBudget, RunLimits};
use crate::capability::{
    CapabilityCard, CapabilityGap, CapabilityIndex, CapabilityQuery, CapabilityRef, GrantRequest,
    InstallRequest, ToolCall, ToolInvoker,
};
use crate::error::{AgentError, AgentResult};
use crate::goal::Goal;
use crate::host::{BaselineGuard, HostBridge};
use crate::json::Obj;
use crate::model::{
    AutonomyRequest, ModelClient, ModelDecision, ModelLocation, ModelPurpose, ModelRequest,
    ModelRequirement, ModelTurn, TranscriptEntry,
};
use crate::state::{AgentPhase, AgentStateMachine};
use crate::trace::{TraceEvent, TraceEventKind, TraceLog, TraceSink};

pub use crate::trace::is_valid_trace_id;

/// 注入时钟，便于测试预算/超时而不用 sleep。
pub trait Clock {
    fn now_unix_ms(&self) -> u64;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// 取消令牌：可克隆给宿主；`cancel` 是请求，不承诺回滚。
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    inner: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// 请求取消；首次调用返回 true。
    pub fn cancel(&self) -> bool {
        !self.inner.swap(true, Ordering::SeqCst)
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    Completed,
    AwaitingApproval,
    AwaitingUserInput,
    BlockedByPolicy,
    BudgetExhausted,
    TimedOut,
    Cancelled,
    Failed,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Completed => "completed",
            RunStatus::AwaitingApproval => "awaiting_approval",
            RunStatus::AwaitingUserInput => "awaiting_user_input",
            RunStatus::BlockedByPolicy => "blocked_by_policy",
            RunStatus::BudgetExhausted => "budget_exhausted",
            RunStatus::TimedOut => "timed_out",
            RunStatus::Cancelled => "cancelled",
            RunStatus::Failed => "failed",
        }
    }

    pub fn is_terminal(self) -> bool {
        !matches!(
            self,
            RunStatus::AwaitingApproval | RunStatus::AwaitingUserInput
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunStateSummary {
    pub phase: AgentPhase,
    pub steps: u32,
    pub tool_calls: u32,
    pub model_calls: u32,
    pub cost_units: u64,
}

impl RunStateSummary {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("phase", self.phase.as_str())
            .u64("steps", self.steps as u64)
            .u64("toolCalls", self.tool_calls as u64)
            .u64("modelCalls", self.model_calls as u64)
            .u64("costUnits", self.cost_units)
            .build()
    }
}

/// 完成后的结果；`modelLocation` 与 `toolCallFinished.binding` 一起支撑验收里「核对模型位置与
/// 实际绑定」。
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRunResult {
    pub trace_id: String,
    pub goal_id: String,
    pub summary: String,
    pub output: JsonValue,
    pub model_location: Option<ModelLocation>,
    pub steps: u32,
    pub tool_calls: u32,
    pub model_calls: u32,
    pub cost_units: u64,
    pub elapsed_ms: u64,
}

impl AgentRunResult {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("traceId", self.trace_id.clone())
            .str("goalId", self.goal_id.clone())
            .str("summary", self.summary.clone())
            .value("output", self.output.clone())
            .opt_value(
                "modelLocation",
                self.model_location.as_ref().map(ModelLocation::to_json),
            )
            .u64("steps", self.steps as u64)
            .u64("toolCalls", self.tool_calls as u64)
            .u64("modelCalls", self.model_calls as u64)
            .u64("costUnits", self.cost_units)
            .u64("elapsedMs", self.elapsed_ms)
            .build()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlockedOutcome {
    pub class: ActionClass,
    pub source: PolicySource,
    pub reason: String,
    pub action: Option<ActionRequest>,
}

impl BlockedOutcome {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("class", self.class.as_str())
            .str("source", self.source.as_str())
            .str("reason", self.reason.clone())
            .opt_value("action", self.action.as_ref().map(ActionRequest::to_json))
            .build()
    }
}

#[derive(Clone, Debug)]
pub struct RunOutcome {
    pub status: RunStatus,
    pub summary: String,
    pub state: RunStateSummary,
    pub result: Option<AgentRunResult>,
    pub approval: Option<ApprovalRequest>,
    pub question: Option<PendingQuestion>,
    pub blocked: Option<BlockedOutcome>,
    pub limit: Option<LimitKind>,
    pub error: Option<AgentError>,
}

impl RunOutcome {
    pub fn is_terminal(&self) -> bool {
        self.status.is_terminal()
    }

    pub fn to_json(&self) -> JsonValue {
        let mut object = Obj::new()
            .str("status", self.status.as_str())
            .str("summary", self.summary.clone())
            .value("state", self.state.to_json());
        if let Some(result) = &self.result {
            object = object.value("result", result.to_json());
        }
        if let Some(approval) = &self.approval {
            object = object.value("approval", approval.to_json());
        }
        if let Some(question) = &self.question {
            object = object.value("question", question.to_json());
        }
        if let Some(blocked) = &self.blocked {
            object = object.value("blocked", blocked.to_json());
        }
        if let Some(limit) = self.limit {
            object = object.str("limit", limit.as_str());
        }
        if let Some(error) = &self.error {
            object = object.value("error", error.to_json());
        }
        object.build()
    }
}

pub struct AgentRuntimeConfig {
    pub trace_id: String,
    pub policy: AutonomyPolicy,
    pub limits: RunLimits,
    pub requirement: ModelRequirement,
    pub model: Box<dyn ModelClient>,
    pub index: Box<dyn CapabilityIndex>,
    pub tools: Box<dyn ToolInvoker>,
    pub baseline: Box<dyn BaselineGuard>,
    pub host: Box<dyn HostBridge>,
    pub clock: Box<dyn Clock>,
    pub trace_sink: Option<Box<dyn TraceSink>>,
}

impl AgentRuntimeConfig {
    pub fn new(
        trace_id: impl Into<String>,
        model: Box<dyn ModelClient>,
        index: Box<dyn CapabilityIndex>,
        tools: Box<dyn ToolInvoker>,
        baseline: Box<dyn BaselineGuard>,
        host: Box<dyn HostBridge>,
    ) -> Self {
        Self {
            trace_id: trace_id.into(),
            policy: AutonomyPolicy::default(),
            limits: RunLimits::default(),
            requirement: ModelRequirement::default(),
            model,
            index,
            tools,
            baseline,
            host,
            clock: Box::new(SystemClock),
            trace_sink: None,
        }
    }

    pub fn with_policy(mut self, policy: AutonomyPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_limits(mut self, limits: RunLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_requirement(mut self, requirement: ModelRequirement) -> Self {
        self.requirement = requirement;
        self
    }

    pub fn with_clock(mut self, clock: Box<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_trace_sink(mut self, sink: Box<dyn TraceSink>) -> Self {
        self.trace_sink = Some(sink);
        self
    }
}

enum PendingAction {
    Tool {
        call: ToolCall,
    },
    Install {
        request: InstallRequest,
    },
    /// Grant 必须携带用户批准凭证；凭证只在 `resolve_approval` 中生成。
    Grant {
        request: GrantRequest,
        approval: Option<GrantApproval>,
    },
}

enum GateOutcome {
    Proceed,
    AwaitApproval {
        request: ApprovalRequest,
    },
    Blocked {
        source: PolicySource,
        reason: String,
    },
    Limit(LimitKind),
}

pub struct AgentRuntime {
    model: Box<dyn ModelClient>,
    index: Box<dyn CapabilityIndex>,
    tools: Box<dyn ToolInvoker>,
    baseline: Box<dyn BaselineGuard>,
    host: Box<dyn HostBridge>,
    clock: Box<dyn Clock>,
    policy: AutonomyPolicy,
    limits: RunLimits,
    requirement: ModelRequirement,
    trace_id: String,
    trace: TraceLog,
    trace_sink: Option<Box<dyn TraceSink>>,
    state: AgentStateMachine,
    goal: Option<Goal>,
    cards: Vec<CapabilityCard>,
    transcript: Vec<TranscriptEntry>,
    budget: Option<RunBudget>,
    started_at_ms: Option<u64>,
    step: u32,
    seq: u32,
    pending_action: Option<PendingAction>,
    pending_request: Option<ApprovalRequest>,
    pending_question: Option<PendingQuestion>,
    approvals: ApprovalMemory,
    denied: Vec<ActionKey>,
    cancel: CancelToken,
    last_location: Option<ModelLocation>,
    /// 最近一次 TraceSink 失败（脱敏 / 写入失败，fail-closed）；在下一步开始前转为 Failed。
    trace_sink_error: Option<String>,
    outcome: Option<RunOutcome>,
}

impl AgentRuntime {
    pub fn new(config: AgentRuntimeConfig) -> Self {
        let trace_id = config.trace_id.clone();
        Self {
            model: config.model,
            index: config.index,
            tools: config.tools,
            baseline: config.baseline,
            host: config.host,
            clock: config.clock,
            policy: config.policy,
            limits: config.limits,
            requirement: config.requirement,
            trace_id: trace_id.clone(),
            trace: TraceLog::new(trace_id),
            trace_sink: config.trace_sink,
            state: AgentStateMachine::new(),
            goal: None,
            cards: Vec::new(),
            transcript: Vec::new(),
            budget: None,
            started_at_ms: None,
            step: 0,
            seq: 0,
            pending_action: None,
            pending_request: None,
            pending_question: None,
            approvals: ApprovalMemory::new(),
            denied: Vec::new(),
            cancel: CancelToken::new(),
            last_location: None,
            trace_sink_error: None,
            outcome: None,
        }
    }

    pub fn trace_id(&self) -> &str {
        &self.trace_id
    }

    pub fn phase(&self) -> AgentPhase {
        self.state.current()
    }

    pub fn trace(&self) -> &TraceLog {
        &self.trace
    }

    /// 取走 Trace（交给 Harness 提炼 Workflow 草稿）；运行内保留一份新的空日志。
    pub fn take_trace(&mut self) -> TraceLog {
        std::mem::replace(&mut self.trace, TraceLog::new(self.trace_id.clone()))
    }

    /// 脱敏后的 Trace 兼容 JSON（`{traceId, events, redaction}`）。
    /// 原始 `trace()` 仅供进程内提炼 Workflow；落盘 / 展示 / 跨设备导出前先脱敏。
    pub fn sanitized_trace_json(
        &self,
    ) -> Result<JsonValue, kitx_model_gateway::observability::RedactionFailure> {
        crate::observability::sanitized_trace_json(&self.trace)
    }

    pub fn outcome(&self) -> Option<&RunOutcome> {
        self.outcome.as_ref()
    }

    pub fn pending_approval(&self) -> Option<&ApprovalRequest> {
        self.pending_request.as_ref()
    }

    pub fn pending_question(&self) -> Option<&PendingQuestion> {
        self.pending_question.as_ref()
    }

    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    pub fn policy(&self) -> &AutonomyPolicy {
        &self.policy
    }

    pub fn approval_memory(&self) -> &ApprovalMemory {
        &self.approvals
    }

    pub fn budget_snapshot(&self) -> Option<BudgetSnapshot> {
        self.budget
            .as_ref()
            .map(|budget| budget.snapshot(self.clock.now_unix_ms()))
    }

    /// 开始一次运行。目标校验失败返回错误；其余业务失败都进入 `RunOutcome::Failed`。
    pub fn start(&mut self, goal: Goal) -> AgentResult<RunOutcome> {
        if self.started_at_ms.is_some() {
            return Err(AgentError::internal("Agent 运行已经开始，不能重复 start"));
        }
        if !is_valid_trace_id(&self.trace_id) {
            return Err(AgentError::invalid_goal(
                "traceId 必须非空且不超过 128 字符",
            ));
        }
        goal.validate()?;
        let now = self.clock.now_unix_ms();
        self.started_at_ms = Some(now);
        self.budget = Some(RunBudget::new(self.limits, now));
        self.state.transition(AgentPhase::Planning)?;
        self.record(TraceEventKind::GoalAccepted {
            goal_id: goal.id.clone(),
            goal_summary: goal.text.clone(),
            principal: goal.principal.to_json(),
        });
        self.goal = Some(goal.clone());
        if let Err(error) = self.search_capabilities(&goal.text) {
            return self.finish_failed(error);
        }
        self.drive()
    }

    /// 从当前可推进状态继续（Awaiting* 会原样返回等待项）。
    pub fn advance(&mut self) -> AgentResult<RunOutcome> {
        if let Some(outcome) = &self.outcome {
            return Ok(outcome.clone());
        }
        if self.started_at_ms.is_none() {
            return Err(AgentError::internal("Agent 运行尚未开始"));
        }
        self.drive()
    }

    /// 用户对审批卡作出选择后恢复运行。
    pub fn resolve_approval(
        &mut self,
        approval_id: &str,
        resolution: ApprovalResolution,
    ) -> AgentResult<RunOutcome> {
        if self.phase() != AgentPhase::AwaitingApproval {
            return Err(AgentError::no_pending_approval("当前没有等待审批的动作"));
        }
        let request = match self.pending_request.clone() {
            Some(request) => request,
            None => return Err(AgentError::no_pending_approval("当前没有等待审批的动作")),
        };
        if request.approval_id != approval_id {
            return Err(AgentError::unknown_approval(format!(
                "未知审批编号：{}",
                approval_id
            )));
        }
        let action = match self.pending_action.take() {
            Some(action) => action,
            None => return Err(AgentError::internal("审批状态缺少待执行动作")),
        };
        self.pending_request = None;
        let key = request.action.key();
        let approved = resolution.is_approved();
        let is_grant = request.action.class == ActionClass::GrantRequest;
        let requested_scope = resolution.scope();
        // Grant 不允许 Session/Always：即使调用方这样报，也只按一次生效且不写审批记忆。
        let effective_scope = if is_grant {
            Some(ApprovalScope::Once)
        } else {
            requested_scope
        };
        self.record(TraceEventKind::ApprovalResolved {
            approval_id: approval_id.to_string(),
            approved,
            scope: effective_scope,
            reason: resolution.reason_text(),
        });
        if approved {
            // 审批等待期间系统事实可能变化（签名吊销、来源撤回、平台不兼容等）：执行前复核底线。
            let baseline = self.baseline.check(&request.action);
            if let Some(violation) = baseline.first_violation() {
                let class = request.action.class;
                let level = self.policy.level(class);
                self.record_policy(
                    class,
                    level,
                    PolicyVerdict::Blocked,
                    PolicySource::Baseline,
                    violation.clone(),
                );
                // 从等待态先回到 Planning，再进入阻断终态（状态机允许的方向）。
                self.state.transition(AgentPhase::Planning)?;
                return self.finish_blocked(request.action, PolicySource::Baseline, violation);
            }
            if is_grant {
                let grant_request = match &action {
                    PendingAction::Grant { request, .. } => request.clone(),
                    _ => {
                        return Err(AgentError::internal("Grant 审批恢复时待执行动作不是 Grant"));
                    }
                };
                let approved_for = match self.goal.as_ref() {
                    Some(goal) => goal.principal.clone(),
                    None => return Err(AgentError::internal("缺少目标，无法构造 Grant 批准凭证")),
                };
                let approval = GrantApproval::new(
                    approval_id.to_string(),
                    &grant_request,
                    approved_for,
                    self.clock.now_unix_ms(),
                );
                self.pending_action = Some(PendingAction::Grant {
                    request: grant_request,
                    approval: Some(approval),
                });
                self.transcript.push(TranscriptEntry::PolicyNote {
                    step: self.step,
                    text: if requested_scope == Some(ApprovalScope::Once) {
                        "Grant 已获用户逐次批准；批准凭证只用于本次签发，不写入审批记忆".to_string()
                    } else {
                        "Grant 已获用户逐次批准；请求的作用域被强制降为 once（Grant 不可复用批准）"
                            .to_string()
                    },
                });
            } else {
                if let Some(scope) = requested_scope {
                    self.approvals.remember(key.clone(), scope);
                }
                self.transcript.push(TranscriptEntry::PolicyNote {
                    step: self.step,
                    text: format!(
                        "用户批准动作「{}」（作用域 {}）",
                        request.action.summary,
                        requested_scope
                            .map(|value| value.as_str())
                            .unwrap_or("once")
                    ),
                });
                self.pending_action = Some(action);
            }
            self.state.transition(AgentPhase::Acting)?;
        } else {
            self.denied.push(key);
            self.transcript.push(TranscriptEntry::PolicyNote {
                step: self.step,
                text: format!(
                    "用户拒绝动作「{}」：{}",
                    request.action.summary,
                    resolution.reason_text()
                ),
            });
            self.state.transition(AgentPhase::Planning)?;
            // 安装是 privileged 宿主动作：用户拒绝后不把控制权交回模型继续尝试，
            // 直接以 user_denial 终止本次 run（与 CLI/E2E 的 deny 不安装语义一致）。
            // 普通工具审批仍保持「拒绝后回 Planning，模型可 graceful finish」。
            if request.action.class == ActionClass::ProviderInstall || is_grant {
                return self.finish_blocked(
                    request.action,
                    PolicySource::UserDenial,
                    resolution.reason_text(),
                );
            }
        }
        self.drive()
    }

    /// 回答模型的反问后恢复运行。
    pub fn answer_question(
        &mut self,
        question_id: &str,
        answer: impl Into<String>,
    ) -> AgentResult<RunOutcome> {
        if self.phase() != AgentPhase::AwaitingUserInput {
            return Err(AgentError::no_pending_question("当前没有等待回答的问题"));
        }
        let question = match self.pending_question.clone() {
            Some(question) => question,
            None => return Err(AgentError::no_pending_question("当前没有等待回答的问题")),
        };
        if question.question_id != question_id {
            return Err(AgentError::unknown_question(format!(
                "未知问题编号：{}",
                question_id
            )));
        }
        let answer = answer.into();
        if answer.trim().is_empty() {
            return Err(AgentError::invalid_goal("回答不能为空"));
        }
        self.pending_question = None;
        self.record(TraceEventKind::QuestionAnswered {
            question_id: question_id.to_string(),
            answer: answer.clone(),
        });
        self.transcript.push(TranscriptEntry::Observation {
            step: self.step,
            succeeded: true,
            summary: format!("用户回答：{}", answer),
            detail: None,
        });
        self.state.transition(AgentPhase::Planning)?;
        self.drive()
    }

    /// 请求取消。取消是请求：已完成的外部副作用不回滚。
    pub fn cancel(&mut self) -> AgentResult<RunOutcome> {
        if self.phase().is_terminal() {
            return match &self.outcome {
                Some(outcome) => Ok(outcome.clone()),
                None => Err(AgentError::internal("终态缺少结果")),
            };
        }
        self.cancel.cancel();
        self.record(TraceEventKind::CancellationRequested);
        self.finish_cancelled()
    }

    fn drive(&mut self) -> AgentResult<RunOutcome> {
        loop {
            if self.cancel.is_cancelled() {
                return self.finish_cancelled();
            }
            let now = self.clock.now_unix_ms();
            if elapsed_exceeds(self.started_at_ms, now, self.limits.max_wall_ms) {
                return self.finish_limit(LimitKind::WallClock);
            }
            if let Some(error) = self.trace_sink_error.take() {
                return self.finish_failed(AgentError::internal(format!(
                    "TraceSink 写入失败（fail-closed）：{}",
                    error
                )));
            }
            match self.phase() {
                AgentPhase::Planning => {
                    if let Some(outcome) = self.step_planning(now)? {
                        return Ok(outcome);
                    }
                }
                AgentPhase::Acting => {
                    if let Some(outcome) = self.step_acting(now)? {
                        return Ok(outcome);
                    }
                }
                AgentPhase::Observing => {
                    self.state.transition(AgentPhase::Planning)?;
                }
                AgentPhase::AwaitingApproval => return Ok(self.awaiting_approval_outcome()),
                AgentPhase::AwaitingUserInput => return Ok(self.awaiting_input_outcome()),
                AgentPhase::Idle => {
                    return Err(AgentError::internal("Agent 运行尚未开始"));
                }
                _ => return Ok(self.stored_or_failed_outcome()),
            }
        }
    }

    fn step_planning(&mut self, now: u64) -> AgentResult<Option<RunOutcome>> {
        if let Err(limit) = self.budget_mut()?.try_step(now) {
            return Ok(Some(self.finish_limit(limit)?));
        }
        if let Err(limit) = self.budget_mut()?.try_model_call(now) {
            return Ok(Some(self.finish_limit(limit)?));
        }
        self.step += 1;
        let budget = match self.budget.as_ref() {
            Some(budget) => budget.snapshot(now),
            None => return Err(AgentError::internal("缺少运行预算")),
        };
        let response = {
            let goal = match self.goal.as_ref() {
                Some(goal) => goal,
                None => return Err(AgentError::internal("缺少目标")),
            };
            let request = ModelRequest {
                purpose: ModelPurpose::Plan,
                goal,
                requirements: &self.requirement,
                cards: &self.cards,
                transcript: &self.transcript,
                budget: &budget,
            };
            self.model.respond(request)
        };
        let turn = match response {
            Ok(turn) => turn,
            Err(error) => return Ok(Some(self.finish_failed(error)?)),
        };
        if self.cancel.is_cancelled() {
            return Ok(Some(self.finish_cancelled()?));
        }
        let ModelTurn {
            decision,
            location,
            usage,
            evidence,
        } = turn;
        if !location.is_complete() {
            return Ok(Some(self.finish_failed(AgentError::invalid_decision(
                "模型未返回完整的执行位置（gateway / node / model）",
            ))?));
        }
        // 位置判定只认可信来源的 LocationEvidence；模型 / 适配器自报的 local 不变为 local。
        let location = match evidence {
            Some(evidence) => location.with_evidence(evidence),
            None => location,
        };
        self.last_location = Some(location.clone());
        self.record(TraceEventKind::ModelTurn {
            purpose: ModelPurpose::Plan,
            location,
            decision: decision.clone(),
            usage,
        });
        self.transcript.push(TranscriptEntry::Decision {
            step: self.step,
            summary: decision.summary(),
            reason: decision.reason().to_string(),
        });
        if let Err(limit) = self.budget_mut()?.add_cost(usage.cost_units) {
            return Ok(Some(self.finish_limit(limit)?));
        }
        // 模型调用可能很慢：返回后必须重读时钟。否则 Finish / AskUser / 直接进入等待审批都会
        // 绕过墙钟预算；后续门控与计划处理也应使用刷新后的时间。
        let now = self.clock.now_unix_ms();
        if elapsed_exceeds(self.started_at_ms, now, self.limits.max_wall_ms) {
            return Ok(Some(self.finish_limit(LimitKind::WallClock)?));
        }
        match decision {
            ModelDecision::SearchCapabilities { query, .. } => {
                if query.trim().is_empty() {
                    return Ok(Some(self.finish_failed(AgentError::invalid_decision(
                        "能力检索关键词不能为空",
                    ))?));
                }
                if let Err(error) = self.search_capabilities(&query) {
                    return Ok(Some(self.finish_failed(error)?));
                }
                Ok(None)
            }
            ModelDecision::CallTool {
                capability,
                major,
                input,
                reason,
            } => self.plan_tool(capability, major, input, reason, now),
            ModelDecision::RequestInstall {
                request,
                gap,
                reason,
            } => self.plan_install(request, gap, reason, now),
            ModelDecision::RequestGrant { request, reason } => {
                self.plan_grant(request, reason, now)
            }
            ModelDecision::ReportGap { gap, .. } => {
                self.record(TraceEventKind::CapabilityGap { gap: gap.clone() });
                self.transcript.push(TranscriptEntry::PolicyNote {
                    step: self.step,
                    text: format!("能力缺口：{}（{}）", gap.requirement, gap.detail),
                });
                Ok(None)
            }
            ModelDecision::AskUser { question } => {
                if question.trim().is_empty() {
                    return Ok(Some(self.finish_failed(AgentError::invalid_decision(
                        "反问用户的问题不能为空",
                    ))?));
                }
                self.seq += 1;
                let pending = PendingQuestion {
                    question_id: format!("ask-{:04}", self.seq),
                    question,
                    asked_at_ms: now,
                };
                self.record(TraceEventKind::QuestionAsked {
                    question: pending.clone(),
                });
                self.transcript.push(TranscriptEntry::PolicyNote {
                    step: self.step,
                    text: "模型请求用户补充信息".to_string(),
                });
                self.pending_question = Some(pending);
                self.state.transition(AgentPhase::AwaitingUserInput)?;
                Ok(Some(self.awaiting_input_outcome()))
            }
            ModelDecision::Finish { summary, result } => {
                let summary = if summary.trim().is_empty() {
                    "任务完成".to_string()
                } else {
                    summary
                };
                Ok(Some(self.finish_completed(summary, result)?))
            }
        }
    }

    fn plan_tool(
        &mut self,
        capability: String,
        major: u32,
        input: JsonValue,
        _reason: String,
        now: u64,
    ) -> AgentResult<Option<RunOutcome>> {
        let capability = CapabilityRef::new(capability, major);
        if let Err(error) = capability.validate() {
            return Ok(Some(self.finish_failed(error)?));
        }
        let schema = match self.index.describe(&capability) {
            Ok(Some(schema)) => schema,
            Ok(None) => {
                let gap = CapabilityGap::new(
                    capability.target(),
                    "能力索引中不存在该契约（不能虚构能力）",
                );
                self.record(TraceEventKind::CapabilityGap { gap: gap.clone() });
                self.transcript.push(TranscriptEntry::PolicyNote {
                    step: self.step,
                    text: format!("能力缺口：{}", gap.detail),
                });
                return Ok(None);
            }
            Err(error) => return Ok(Some(self.finish_failed(error)?)),
        };
        let card = self
            .cards
            .iter()
            .find(|card| card.capability == capability)
            .cloned();
        if let Some(card) = &card {
            if !card.available {
                let gap = CapabilityGap::new(
                    capability.target(),
                    "能力索引标记该实现当前不可用（available=false）",
                );
                self.record(TraceEventKind::CapabilityGap { gap: gap.clone() });
                self.transcript.push(TranscriptEntry::PolicyNote {
                    step: self.step,
                    text: format!("能力缺口：{}", gap.detail),
                });
                return Ok(None);
            }
        }
        let summary = format!("调用能力 {}", capability.target());
        let requires_approval = schema.requires_approval
            || card
                .as_ref()
                .map(|card| card.requires_approval)
                .unwrap_or(false);
        let mut action = ActionRequest::for_tool(
            capability.clone(),
            summary,
            schema.effects,
            requires_approval,
        );
        let node = schema
            .node
            .clone()
            .or_else(|| card.as_ref().and_then(|card| card.node.clone()));
        if let Some(node) = node {
            action = action.with_node(node);
        }
        let provider = schema
            .provider
            .clone()
            .or_else(|| card.as_ref().and_then(|card| card.provider.clone()));
        if let Some(provider) = provider {
            action = action.with_provider(provider);
        }
        let permissions = if schema.permissions.is_empty() {
            card.as_ref()
                .map(|card| card.permissions.clone())
                .unwrap_or_default()
        } else {
            schema.permissions.clone()
        };
        if !permissions.is_empty() {
            action = action.with_permissions(permissions);
        }
        if schema.cost_units > 0 {
            action = action.with_cost_units(schema.cost_units);
        }
        // 审批卡要展示具体参数；key() 的摘要也覆盖 input，换参数不复用旧批准。
        action = action.with_input(input.clone());
        let pending = PendingAction::Tool {
            call: ToolCall::new(capability, input),
        };
        self.apply_gate(action, pending, now)
    }

    fn plan_install(
        &mut self,
        request: InstallRequest,
        gap: Option<CapabilityGap>,
        _reason: String,
        now: u64,
    ) -> AgentResult<Option<RunOutcome>> {
        if let Some(gap) = gap {
            self.record(TraceEventKind::CapabilityGap { gap: gap.clone() });
            self.transcript.push(TranscriptEntry::PolicyNote {
                step: self.step,
                text: format!("能力缺口：{}（{}）", gap.requirement, gap.detail),
            });
        }
        if let Err(error) = request.validate() {
            return Ok(Some(self.finish_failed(error)?));
        }
        let summary = format!("安装 Provider {}", request.provider_id);
        let action = ActionRequest::for_install(request.clone(), summary);
        let pending = PendingAction::Install { request };
        self.apply_gate_without_schema(action, pending, now)
    }

    fn plan_grant(
        &mut self,
        request: GrantRequest,
        _reason: String,
        now: u64,
    ) -> AgentResult<Option<RunOutcome>> {
        if let Err(error) = request.validate() {
            return Ok(Some(self.finish_failed(error)?));
        }
        let principal = match self.goal.as_ref() {
            Some(goal) => goal.principal.clone(),
            None => return Err(AgentError::internal("缺少目标")),
        };
        // 必须完整相等：subject 上附加 on_behalf_of / account_id / device_id 也是对主体的改写，
        // 不能只比 kind + id。
        if request.subject != principal {
            return Ok(Some(self.finish_failed(AgentError::invalid_decision(
                "Grant 请求主体必须与当前 Agent 会话完全一致（不能替他人申请授权）",
            ))?));
        }
        let summary = format!("申请授权 {}", request.capabilities.join(", "));
        let action = ActionRequest::for_grant(request.clone(), summary);
        let pending = PendingAction::Grant {
            request,
            approval: None,
        };
        self.apply_gate_without_schema(action, pending, now)
    }

    fn apply_gate_without_schema(
        &mut self,
        action: ActionRequest,
        pending: PendingAction,
        now: u64,
    ) -> AgentResult<Option<RunOutcome>> {
        match self.gate(&action, now) {
            Ok(GateOutcome::Proceed) => {
                self.pending_action = Some(pending);
                self.state.transition(AgentPhase::Acting)?;
                Ok(None)
            }
            Ok(GateOutcome::AwaitApproval { request }) => {
                self.suspend_approval(request, pending)?;
                Ok(Some(self.awaiting_approval_outcome()))
            }
            Ok(GateOutcome::Blocked { source, reason }) => {
                Ok(Some(self.finish_blocked(action, source, reason)?))
            }
            Ok(GateOutcome::Limit(limit)) => Ok(Some(self.finish_limit(limit)?)),
            Err(error) => Ok(Some(self.finish_failed(error)?)),
        }
    }

    fn apply_gate(
        &mut self,
        action: ActionRequest,
        pending: PendingAction,
        now: u64,
    ) -> AgentResult<Option<RunOutcome>> {
        self.apply_gate_without_schema(action, pending, now)
    }

    fn gate(&mut self, action: &ActionRequest, now: u64) -> AgentResult<GateOutcome> {
        let class = action.class;
        let level = self.policy.level(class);
        let baseline = self.baseline.check(action);
        if let Some(violation) = baseline.first_violation() {
            self.record_policy(
                class,
                level,
                PolicyVerdict::Blocked,
                PolicySource::Baseline,
                violation.clone(),
            );
            return Ok(GateOutcome::Blocked {
                source: PolicySource::Baseline,
                reason: violation,
            });
        }
        let action = action.clone().with_baseline(baseline);
        let key = action.key();
        if self.denied.iter().any(|denied| denied == &key) {
            let reason = "用户此前已拒绝同一动作".to_string();
            self.record_policy(
                class,
                level,
                PolicyVerdict::Blocked,
                PolicySource::UserDenial,
                reason.clone(),
            );
            return Ok(GateOutcome::Blocked {
                source: PolicySource::UserDenial,
                reason,
            });
        }
        if level == AutonomyLevel::Forbidden {
            let reason = format!("动作类别「{}」被自主性策略设为 forbidden", class.as_str());
            self.record_policy(
                class,
                level,
                PolicyVerdict::Blocked,
                PolicySource::Policy,
                reason.clone(),
            );
            return Ok(GateOutcome::Blocked {
                source: PolicySource::Policy,
                reason,
            });
        }
        // Grant 是授权申请：无论 AutonomyPolicy 档位（含 ModelDecides→Proceed）、`requires_approval`
        // 或历史 Session/Always 批准如何，都必须逐次询问用户；此分支不查审批记忆，也不调用模型
        // 自主判断。`GrantApproval` 只能由 `resolve_approval` 在用户批准后构造。
        if class == ActionClass::GrantRequest {
            let reason =
                "Grant 申请必须逐次用户批准（不能被 autonomy policy 或历史批准替代）".to_string();
            let request = self.make_approval_request(action, now, reason.clone());
            self.record_policy(
                class,
                level,
                PolicyVerdict::AwaitApproval,
                PolicySource::Policy,
                reason,
            );
            return Ok(GateOutcome::AwaitApproval { request });
        }
        if action.requires_approval {
            if let Some(scope) = self.approvals.allows(&key) {
                let reason = format!("契约要求审批，已有 {} 批准", scope.as_str());
                self.record_policy(
                    class,
                    level,
                    PolicyVerdict::Permitted,
                    PolicySource::RememberedApproval,
                    reason,
                );
                return Ok(GateOutcome::Proceed);
            }
            let request =
                self.make_approval_request(action.clone(), now, "契约要求逐次审批".to_string());
            self.record_policy(
                class,
                level,
                PolicyVerdict::AwaitApproval,
                PolicySource::Contract,
                request.reason.clone(),
            );
            return Ok(GateOutcome::AwaitApproval { request });
        }
        match level {
            AutonomyLevel::Ask => {
                if let Some(scope) = self.approvals.allows(&key) {
                    let reason = format!("已有 {} 批准，沿用", scope.as_str());
                    self.record_policy(
                        class,
                        level,
                        PolicyVerdict::Permitted,
                        PolicySource::RememberedApproval,
                        reason,
                    );
                    return Ok(GateOutcome::Proceed);
                }
                let request =
                    self.make_approval_request(action, now, "自主性策略：Ask".to_string());
                self.record_policy(
                    class,
                    level,
                    PolicyVerdict::AwaitApproval,
                    PolicySource::Policy,
                    request.reason.clone(),
                );
                Ok(GateOutcome::AwaitApproval { request })
            }
            AutonomyLevel::ModelDecides => {
                if let Some(scope) = self.approvals.allows(&key) {
                    let reason = format!("已有 {} 批准，沿用", scope.as_str());
                    self.record_policy(
                        class,
                        level,
                        PolicyVerdict::Permitted,
                        PolicySource::RememberedApproval,
                        reason,
                    );
                    return Ok(GateOutcome::Proceed);
                }
                if let Err(limit) = self.budget_mut()?.try_model_call(now) {
                    return Ok(GateOutcome::Limit(limit));
                }
                let preset = self
                    .policy
                    .preset_prompt(class)
                    .map(|prompt| prompt.to_string());
                let judgment = {
                    let request = AutonomyRequest {
                        action: &action,
                        preset_prompt: preset.as_deref(),
                        requirements: &self.requirement,
                    };
                    self.model.decide_autonomy(request)
                };
                let judgment = match judgment {
                    Ok(judgment) => judgment,
                    Err(error) => return Err(error),
                };
                match judgment.advice {
                    crate::autonomy::AutonomyAdvice::Proceed => {
                        self.record_policy(
                            class,
                            level,
                            PolicyVerdict::Permitted,
                            PolicySource::Model,
                            judgment.rationale.clone(),
                        );
                        self.transcript.push(TranscriptEntry::PolicyNote {
                            step: self.step,
                            text: format!("模型自主判断允许：{}", judgment.rationale),
                        });
                        Ok(GateOutcome::Proceed)
                    }
                    crate::autonomy::AutonomyAdvice::AskUser => {
                        let reason = if judgment.rationale.trim().is_empty() {
                            "模型不确定，交回用户确认".to_string()
                        } else {
                            judgment.rationale.clone()
                        };
                        let request = self.make_approval_request(action, now, reason.clone());
                        self.record_policy(
                            class,
                            level,
                            PolicyVerdict::AwaitApproval,
                            PolicySource::Model,
                            reason,
                        );
                        Ok(GateOutcome::AwaitApproval { request })
                    }
                    crate::autonomy::AutonomyAdvice::Decline => {
                        let reason = if judgment.rationale.trim().is_empty() {
                            "模型判断不应执行该动作".to_string()
                        } else {
                            judgment.rationale.clone()
                        };
                        self.record_policy(
                            class,
                            level,
                            PolicyVerdict::Blocked,
                            PolicySource::Model,
                            reason.clone(),
                        );
                        self.transcript.push(TranscriptEntry::PolicyNote {
                            step: self.step,
                            text: format!("模型自主判断拒绝：{}", reason.clone()),
                        });
                        Ok(GateOutcome::Blocked {
                            source: PolicySource::Model,
                            reason,
                        })
                    }
                }
            }
            AutonomyLevel::Forbidden => Ok(GateOutcome::Blocked {
                source: PolicySource::Policy,
                reason: "forbidden".to_string(),
            }),
        }
    }

    fn make_approval_request(
        &mut self,
        action: ActionRequest,
        now: u64,
        reason: String,
    ) -> ApprovalRequest {
        self.seq += 1;
        ApprovalRequest {
            approval_id: format!("apr-{:04}", self.seq),
            action,
            reason,
            requested_at_ms: now,
        }
    }

    fn suspend_approval(
        &mut self,
        request: ApprovalRequest,
        pending: PendingAction,
    ) -> AgentResult<()> {
        self.record(TraceEventKind::ApprovalRequested {
            request: request.clone(),
        });
        self.pending_request = Some(request);
        self.pending_action = Some(pending);
        self.state.transition(AgentPhase::AwaitingApproval)?;
        Ok(())
    }

    fn step_acting(&mut self, now: u64) -> AgentResult<Option<RunOutcome>> {
        let pending = match self.pending_action.take() {
            Some(pending) => pending,
            None => return Err(AgentError::internal("Acting 阶段缺少待执行动作")),
        };
        match pending {
            PendingAction::Tool { call } => {
                if let Err(limit) = self.budget_mut()?.try_tool_call(now) {
                    return Ok(Some(self.finish_limit(limit)?));
                }
                let capability = call.capability.target();
                self.record(TraceEventKind::ToolCallStarted {
                    capability: capability.clone(),
                    input: call.input.clone(),
                });
                let outcome = match self.tools.invoke(&call) {
                    Ok(outcome) => outcome,
                    Err(error) => return Ok(Some(self.finish_failed(error)?)),
                };
                self.record(TraceEventKind::ToolCallFinished {
                    invocation_id: outcome.invocation_id.clone(),
                    capability,
                    status: outcome.status,
                    output: outcome.output.clone(),
                    failure: outcome.failure.clone(),
                    binding: outcome.binding.clone(),
                    evidence: outcome.evidence.clone(),
                    duration_ms: outcome.duration_ms,
                });
                if let Some(failure) = &outcome.failure {
                    if failure.is_capability_gap() {
                        self.record(TraceEventKind::CapabilityGap {
                            gap: CapabilityGap::new(
                                call.capability.target(),
                                failure.message.clone(),
                            ),
                        });
                    }
                }
                let succeeded = outcome.is_success();
                self.transcript.push(TranscriptEntry::Observation {
                    step: self.step,
                    succeeded,
                    summary: outcome.summary(),
                    detail: outcome.output.clone(),
                });
                self.state.transition(AgentPhase::Observing)?;
                Ok(None)
            }
            PendingAction::Install { request } => {
                self.record(TraceEventKind::HostActionRequested {
                    class: ActionClass::ProviderInstall,
                    summary: format!("安装 Provider {}", request.provider_id),
                });
                let outcome = match self.host.install_provider(&request) {
                    Ok(outcome) => outcome,
                    Err(error) => return Ok(Some(self.finish_failed(error)?)),
                };
                self.record(TraceEventKind::HostActionResult {
                    class: ActionClass::ProviderInstall,
                    succeeded: outcome.installed,
                    detail: outcome.detail.clone(),
                });
                self.transcript.push(TranscriptEntry::Observation {
                    step: self.step,
                    succeeded: outcome.installed,
                    summary: format!("安装结果：{}", outcome.detail),
                    detail: Some(outcome.to_json()),
                });
                self.state.transition(AgentPhase::Observing)?;
                Ok(None)
            }
            PendingAction::Grant { request, approval } => {
                // 结构性兜底：没有用户批准凭证就绝不调用宿主签发；即使未来 gate 出错，也不会
                // 让 Grant 在无审批的情况下到达 GrantStore。
                let Some(approval) = approval else {
                    return Ok(Some(self.finish_failed(AgentError::internal(
                        "Grant 执行缺少用户批准凭证（不得无审批签发）",
                    ))?));
                };
                if !approval.matches(&request) {
                    return Ok(Some(self.finish_failed(AgentError::internal(
                        "Grant 批准凭证与当前请求不一致（已拒绝签发）",
                    ))?));
                }
                if approval.approved_for() != &request.subject {
                    return Ok(Some(self.finish_failed(AgentError::internal(
                        "Grant 批准凭证的批准主体与请求 subject 不一致（已拒绝签发）",
                    ))?));
                }
                self.record(TraceEventKind::HostActionRequested {
                    class: ActionClass::GrantRequest,
                    summary: format!("申请授权 {}", request.capabilities.join(", ")),
                });
                let outcome = match self.host.request_grant(&request, &approval) {
                    Ok(outcome) => outcome,
                    Err(error) => return Ok(Some(self.finish_failed(error)?)),
                };
                self.record(TraceEventKind::HostActionResult {
                    class: ActionClass::GrantRequest,
                    succeeded: true,
                    detail: format!("已由宿主签发 {}（Agent 不签发 Grant）", outcome.grant_id),
                });
                self.transcript.push(TranscriptEntry::Observation {
                    step: self.step,
                    succeeded: true,
                    summary: format!("授权已签发：{}（由宿主/治理签发）", outcome.grant_id),
                    detail: Some(outcome.to_json()),
                });
                self.state.transition(AgentPhase::Observing)?;
                Ok(None)
            }
        }
    }

    fn search_capabilities(&mut self, query: &str) -> AgentResult<()> {
        let cards = self.index.search(&CapabilityQuery::new(query))?;
        let capabilities: Vec<String> = cards.iter().map(|card| card.capability.target()).collect();
        let found = cards.len();
        self.cards = cards;
        self.record(TraceEventKind::CapabilitySearch {
            query: query.to_string(),
            found,
            capabilities,
        });
        self.transcript.push(TranscriptEntry::Observation {
            step: self.step,
            succeeded: true,
            summary: format!("能力检索「{}」命中 {} 个契约", query, found),
            detail: None,
        });
        Ok(())
    }

    fn record(&mut self, kind: TraceEventKind) {
        let event = TraceEvent {
            at_ms: self.clock.now_unix_ms(),
            step: self.step,
            kind,
        };
        self.trace.record(event.clone());
        if let Some(sink) = self.trace_sink.as_mut() {
            if let Err(error) = sink.try_record(&event) {
                self.trace_sink_error = Some(error.to_string());
            }
        }
    }

    fn record_policy(
        &mut self,
        class: ActionClass,
        level: AutonomyLevel,
        verdict: PolicyVerdict,
        source: PolicySource,
        reason: impl Into<String>,
    ) {
        self.record(TraceEventKind::PolicyEvaluated {
            class,
            level,
            verdict,
            source,
            reason: reason.into(),
        });
    }

    fn budget_mut(&mut self) -> AgentResult<&mut RunBudget> {
        self.budget
            .as_mut()
            .ok_or_else(|| AgentError::internal("缺少运行预算"))
    }

    fn counters(&self) -> (u32, u32, u32, u64) {
        match self.budget.as_ref() {
            Some(budget) => (
                budget.steps(),
                budget.tool_calls(),
                budget.model_calls(),
                budget.cost_units(),
            ),
            None => (0, 0, 0, 0),
        }
    }

    fn state_summary(&self) -> RunStateSummary {
        let (steps, tool_calls, model_calls, cost_units) = self.counters();
        RunStateSummary {
            phase: self.phase(),
            steps,
            tool_calls,
            model_calls,
            cost_units,
        }
    }

    fn awaiting_approval_outcome(&self) -> RunOutcome {
        RunOutcome {
            status: RunStatus::AwaitingApproval,
            summary: "等待用户审批".to_string(),
            state: self.state_summary(),
            result: None,
            approval: self.pending_request.clone(),
            question: None,
            blocked: None,
            limit: None,
            error: None,
        }
    }

    fn awaiting_input_outcome(&self) -> RunOutcome {
        RunOutcome {
            status: RunStatus::AwaitingUserInput,
            summary: "等待用户补充信息".to_string(),
            state: self.state_summary(),
            result: None,
            approval: None,
            question: self.pending_question.clone(),
            blocked: None,
            limit: None,
            error: None,
        }
    }

    fn stored_or_failed_outcome(&self) -> RunOutcome {
        if let Some(outcome) = &self.outcome {
            return outcome.clone();
        }
        RunOutcome {
            status: RunStatus::Failed,
            summary: "运行异常结束且没有结果".to_string(),
            state: self.state_summary(),
            result: None,
            approval: None,
            question: None,
            blocked: None,
            limit: None,
            error: Some(AgentError::internal("运行异常结束且没有结果")),
        }
    }

    /// 终态不再保留任何待审批/待回答项，避免宿主拿着旧卡继续操作。
    fn clear_pending(&mut self) {
        self.pending_action = None;
        self.pending_request = None;
        self.pending_question = None;
    }

    fn finish_completed(&mut self, summary: String, output: JsonValue) -> AgentResult<RunOutcome> {
        self.state.transition(AgentPhase::Completed)?;
        self.clear_pending();
        let (steps, tool_calls, model_calls, cost_units) = self.counters();
        let result = AgentRunResult {
            trace_id: self.trace_id.clone(),
            goal_id: self
                .goal
                .as_ref()
                .map(|goal| goal.id.clone())
                .unwrap_or_default(),
            summary: summary.clone(),
            output: output.clone(),
            model_location: self.last_location.clone(),
            steps,
            tool_calls,
            model_calls,
            cost_units,
            elapsed_ms: self.elapsed_ms(),
        };
        self.record_run_finished("completed", &summary, Some(output));
        let outcome = RunOutcome {
            status: RunStatus::Completed,
            summary,
            state: self.state_summary(),
            result: Some(result),
            approval: None,
            question: None,
            blocked: None,
            limit: None,
            error: None,
        };
        self.outcome = Some(outcome.clone());
        Ok(outcome)
    }

    fn finish_failed(&mut self, error: AgentError) -> AgentResult<RunOutcome> {
        let summary = format!("运行失败：{}", error.message);
        self.state.transition(AgentPhase::Failed)?;
        self.clear_pending();
        self.record_run_finished("failed", &summary, None);
        let outcome = RunOutcome {
            status: RunStatus::Failed,
            summary,
            state: self.state_summary(),
            result: None,
            approval: None,
            question: None,
            blocked: None,
            limit: None,
            error: Some(error),
        };
        self.outcome = Some(outcome.clone());
        Ok(outcome)
    }

    fn finish_blocked(
        &mut self,
        action: ActionRequest,
        source: PolicySource,
        reason: String,
    ) -> AgentResult<RunOutcome> {
        let class = action.class;
        let summary = format!("被策略阻断（{}）：{}", source.as_str(), reason);
        self.state.transition(AgentPhase::BlockedByPolicy)?;
        self.clear_pending();
        self.record_run_finished("blocked_by_policy", &summary, None);
        let outcome = RunOutcome {
            status: RunStatus::BlockedByPolicy,
            summary,
            state: self.state_summary(),
            result: None,
            approval: None,
            question: None,
            blocked: Some(BlockedOutcome {
                class,
                source,
                reason,
                action: Some(action),
            }),
            limit: None,
            error: None,
        };
        self.outcome = Some(outcome.clone());
        Ok(outcome)
    }

    fn finish_limit(&mut self, limit: LimitKind) -> AgentResult<RunOutcome> {
        let timed_out = limit == LimitKind::WallClock;
        let summary = if timed_out {
            format!("运行超时（上限 {} 毫秒）", self.limits.max_wall_ms)
        } else {
            format!("运行预算耗尽：{}", limit.as_str())
        };
        let (phase, status) = if timed_out {
            (AgentPhase::TimedOut, RunStatus::TimedOut)
        } else {
            (AgentPhase::BudgetExhausted, RunStatus::BudgetExhausted)
        };
        self.record(TraceEventKind::LimitReached { limit });
        self.state.transition(phase)?;
        self.clear_pending();
        self.record_run_finished(status.as_str(), &summary, None);
        let outcome = RunOutcome {
            status,
            summary,
            state: self.state_summary(),
            result: None,
            approval: None,
            question: None,
            blocked: None,
            limit: Some(limit),
            error: None,
        };
        self.outcome = Some(outcome.clone());
        Ok(outcome)
    }

    fn finish_cancelled(&mut self) -> AgentResult<RunOutcome> {
        let summary = "运行已取消（取消是请求，不承诺回滚已完成的外部副作用）".to_string();
        self.state.transition(AgentPhase::Cancelled)?;
        self.clear_pending();
        self.record_run_finished("cancelled", &summary, None);
        let outcome = RunOutcome {
            status: RunStatus::Cancelled,
            summary,
            state: self.state_summary(),
            result: None,
            approval: None,
            question: None,
            blocked: None,
            limit: None,
            error: None,
        };
        self.outcome = Some(outcome.clone());
        Ok(outcome)
    }

    fn record_run_finished(&mut self, status: &str, summary: &str, output: Option<JsonValue>) {
        let (steps, tool_calls, model_calls, cost_units) = self.counters();
        self.record(TraceEventKind::RunFinished {
            status: status.to_string(),
            summary: summary.to_string(),
            output,
            model_location: self.last_location.clone(),
            steps,
            tool_calls,
            model_calls,
            cost_units,
        });
    }

    fn elapsed_ms(&self) -> u64 {
        match (&self.budget, self.started_at_ms) {
            (Some(budget), Some(_)) => budget.elapsed_ms(self.clock.now_unix_ms()),
            _ => 0,
        }
    }
}

fn elapsed_exceeds(started_at_ms: Option<u64>, now_ms: u64, max_wall_ms: u64) -> bool {
    match started_at_ms {
        Some(started) => now_ms.saturating_sub(started) > max_wall_ms,
        None => false,
    }
}

#[cfg(test)]
mod tests;
