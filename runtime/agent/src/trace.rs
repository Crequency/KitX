//! 结构化 Trace：Agent 运行的可回放事实（06 §6、08 §7）。
//!
//! 记录内容：目标、能力检索、模型位置与结构化决定（含可展示理由）、策略判定、审批请求/结果、
//! 工具调用（输入摘要与输出）、能力缺口、宿主动作、预算/期限/取消、最终结果。
//! **不记录**模型的隐藏思维链；`ModelDecision::reason` 是模型明确给出的理由。
//!
//! Trace → Workflow 草稿由 `runtime/harness` 消费本模块的事件完成；本 crate 只负责产生事件。

use kitx_standard::json::JsonValue;

use crate::approval::{ApprovalRequest, ApprovalScope, PendingQuestion};
use crate::autonomy::{ActionClass, AutonomyLevel, PolicySource, PolicyVerdict};
use crate::budget::LimitKind;
use crate::capability::{CapabilityGap, ToolBinding, ToolFailure, ToolStatus};
use crate::json::{strings, Obj};
use crate::model::{LocationEvidence, ModelDecision, ModelLocation, ModelPurpose, ModelUsage};

/// TraceId 由宿主（Node）分配，形状与 Kernel 一致：非空、≤128 字符。
pub fn is_valid_trace_id(value: &str) -> bool {
    !value.trim().is_empty() && value.chars().count() <= 128
}

#[derive(Clone, Debug, PartialEq)]
pub enum TraceEventKind {
    GoalAccepted {
        goal_id: String,
        goal_summary: String,
        principal: JsonValue,
    },
    CapabilitySearch {
        query: String,
        found: usize,
        capabilities: Vec<String>,
    },
    ModelTurn {
        purpose: ModelPurpose,
        location: ModelLocation,
        decision: ModelDecision,
        usage: ModelUsage,
    },
    PolicyEvaluated {
        class: ActionClass,
        level: AutonomyLevel,
        verdict: PolicyVerdict,
        source: PolicySource,
        reason: String,
    },
    ApprovalRequested {
        request: ApprovalRequest,
    },
    ApprovalResolved {
        approval_id: String,
        approved: bool,
        scope: Option<ApprovalScope>,
        reason: String,
    },
    QuestionAsked {
        question: PendingQuestion,
    },
    QuestionAnswered {
        question_id: String,
        answer: String,
    },
    CapabilityGap {
        gap: CapabilityGap,
    },
    HostActionRequested {
        class: ActionClass,
        summary: String,
    },
    HostActionResult {
        class: ActionClass,
        succeeded: bool,
        detail: String,
    },
    ToolCallStarted {
        capability: String,
        input: JsonValue,
    },
    ToolCallFinished {
        invocation_id: String,
        capability: String,
        status: ToolStatus,
        output: Option<JsonValue>,
        failure: Option<ToolFailure>,
        binding: Option<ToolBinding>,
        /// 执行端给出的证据（None → 未验证）。
        evidence: Option<LocationEvidence>,
        duration_ms: u64,
    },
    Observation {
        summary: String,
        succeeded: bool,
    },
    LimitReached {
        limit: LimitKind,
    },
    CancellationRequested,
    RunFinished {
        status: String,
        summary: String,
        output: Option<JsonValue>,
        model_location: Option<ModelLocation>,
        steps: u32,
        tool_calls: u32,
        model_calls: u32,
        cost_units: u64,
    },
}

impl TraceEventKind {
    pub fn kind_str(&self) -> &'static str {
        match self {
            TraceEventKind::GoalAccepted { .. } => "goal_accepted",
            TraceEventKind::CapabilitySearch { .. } => "capability_search",
            TraceEventKind::ModelTurn { .. } => "model_turn",
            TraceEventKind::PolicyEvaluated { .. } => "policy_evaluated",
            TraceEventKind::ApprovalRequested { .. } => "approval_requested",
            TraceEventKind::ApprovalResolved { .. } => "approval_resolved",
            TraceEventKind::QuestionAsked { .. } => "question_asked",
            TraceEventKind::QuestionAnswered { .. } => "question_answered",
            TraceEventKind::CapabilityGap { .. } => "capability_gap",
            TraceEventKind::HostActionRequested { .. } => "host_action_requested",
            TraceEventKind::HostActionResult { .. } => "host_action_result",
            TraceEventKind::ToolCallStarted { .. } => "tool_call_started",
            TraceEventKind::ToolCallFinished { .. } => "tool_call_finished",
            TraceEventKind::Observation { .. } => "observation",
            TraceEventKind::LimitReached { .. } => "limit_reached",
            TraceEventKind::CancellationRequested => "cancellation_requested",
            TraceEventKind::RunFinished { .. } => "run_finished",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TraceEvent {
    /// Unix epoch 毫秒（由注入的 Clock 提供，便于测试）。
    pub at_ms: u64,
    /// 运行内的决策步号（0 表示目标接受/初次检索等运行前事件）。
    pub step: u32,
    pub kind: TraceEventKind,
}

impl TraceEvent {
    fn base(&self, kind: &str) -> Obj {
        Obj::new()
            .u64("atMs", self.at_ms)
            .u64("step", self.step as u64)
            .str("kind", kind)
    }

    pub fn to_json(&self) -> JsonValue {
        match &self.kind {
            TraceEventKind::GoalAccepted {
                goal_id,
                goal_summary,
                principal,
            } => self
                .base(self.kind.kind_str())
                .str("goalId", goal_id.clone())
                .str("goal", goal_summary.clone())
                .value("principal", principal.clone())
                .build(),
            TraceEventKind::CapabilitySearch {
                query,
                found,
                capabilities,
            } => self
                .base(self.kind.kind_str())
                .str("query", query.clone())
                .u64("found", *found as u64)
                .value("capabilities", strings(capabilities))
                .build(),
            TraceEventKind::ModelTurn {
                purpose,
                location,
                decision,
                usage,
            } => self
                .base(self.kind.kind_str())
                .str("purpose", purpose.as_str())
                .value("location", location.to_json())
                .value("decision", decision.to_json())
                .str("reason", decision.reason())
                .value("usage", usage.to_json())
                .build(),
            TraceEventKind::PolicyEvaluated {
                class,
                level,
                verdict,
                source,
                reason,
            } => self
                .base(self.kind.kind_str())
                .str("action", class.as_str())
                .str("level", level.as_str())
                .str("verdict", verdict.as_str())
                .str("source", source.as_str())
                .str("reason", reason.clone())
                .build(),
            TraceEventKind::ApprovalRequested { request } => self
                .base(self.kind.kind_str())
                .value("request", request.to_json())
                .build(),
            TraceEventKind::ApprovalResolved {
                approval_id,
                approved,
                scope,
                reason,
            } => self
                .base(self.kind.kind_str())
                .str("approvalId", approval_id.clone())
                .bool("approved", *approved)
                .opt_str("scope", (*scope).map(|scope| scope.as_str().to_string()))
                .str("reason", reason.clone())
                .build(),
            TraceEventKind::QuestionAsked { question } => self
                .base(self.kind.kind_str())
                .value("question", question.to_json())
                .build(),
            TraceEventKind::QuestionAnswered {
                question_id,
                answer,
            } => self
                .base(self.kind.kind_str())
                .str("questionId", question_id.clone())
                .str("answer", answer.clone())
                .build(),
            TraceEventKind::CapabilityGap { gap } => self
                .base(self.kind.kind_str())
                .value("gap", gap.to_json())
                .build(),
            TraceEventKind::HostActionRequested { class, summary } => self
                .base(self.kind.kind_str())
                .str("action", class.as_str())
                .str("summary", summary.clone())
                .build(),
            TraceEventKind::HostActionResult {
                class,
                succeeded,
                detail,
            } => self
                .base(self.kind.kind_str())
                .str("action", class.as_str())
                .bool("succeeded", *succeeded)
                .str("detail", detail.clone())
                .build(),
            TraceEventKind::ToolCallStarted { capability, input } => self
                .base(self.kind.kind_str())
                .str("capability", capability.clone())
                .value("input", input.clone())
                .build(),
            TraceEventKind::ToolCallFinished {
                invocation_id,
                capability,
                status,
                output,
                failure,
                binding,
                evidence,
                duration_ms,
            } => self
                .base(self.kind.kind_str())
                .str("invocationId", invocation_id.clone())
                .str("capability", capability.clone())
                .str("status", status.as_str())
                .opt_value("output", output.clone())
                .opt_value("failure", failure.as_ref().map(ToolFailure::to_json))
                .opt_value("binding", binding.as_ref().map(ToolBinding::to_json))
                .opt_value("evidence", evidence.as_ref().map(LocationEvidence::to_json))
                .u64("durationMs", *duration_ms)
                .build(),
            TraceEventKind::Observation { summary, succeeded } => self
                .base(self.kind.kind_str())
                .str("summary", summary.clone())
                .bool("succeeded", *succeeded)
                .build(),
            TraceEventKind::LimitReached { limit } => self
                .base(self.kind.kind_str())
                .str("limit", limit.as_str())
                .build(),
            TraceEventKind::CancellationRequested => self.base(self.kind.kind_str()).build(),
            TraceEventKind::RunFinished {
                status,
                summary,
                output,
                model_location,
                steps,
                tool_calls,
                model_calls,
                cost_units,
            } => self
                .base(self.kind.kind_str())
                .str("status", status.clone())
                .str("summary", summary.clone())
                .opt_value("output", output.clone())
                .opt_value(
                    "modelLocation",
                    model_location.as_ref().map(ModelLocation::to_json),
                )
                .u64("steps", *steps as u64)
                .u64("toolCalls", *tool_calls as u64)
                .u64("modelCalls", *model_calls as u64)
                .u64("costUnits", *cost_units)
                .build(),
        }
    }
}

pub trait TraceSink {
    fn record(&mut self, event: &TraceEvent);

    /// 可失败出口：脱敏 / 写入失败时返回 Err（fail-closed）。默认实现复用 `record`。
    fn try_record(
        &mut self,
        event: &TraceEvent,
    ) -> Result<(), kitx_model_gateway::observability::TraceSinkError> {
        self.record(event);
        Ok(())
    }
}

/// 内存 Trace；Node/Harness 可再把事件持久化或转 Workflow 草稿。
#[derive(Clone, Debug)]
pub struct TraceLog {
    trace_id: String,
    events: Vec<TraceEvent>,
}

impl TraceLog {
    pub fn new(trace_id: impl Into<String>) -> Self {
        Self {
            trace_id: trace_id.into(),
            events: Vec::new(),
        }
    }

    pub fn trace_id(&self) -> &str {
        &self.trace_id
    }

    pub fn record(&mut self, event: TraceEvent) {
        self.events.push(event);
    }

    pub fn events(&self) -> &[TraceEvent] {
        &self.events
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("traceId", self.trace_id.clone())
            .value(
                "events",
                JsonValue::Array(self.events.iter().map(TraceEvent::to_json).collect()),
            )
            .build()
    }

    /// 脱敏后的兼容视图：事件形状与 `to_json()` 一致（追加顶层 `redaction`），
    /// 敏感字段 / 值全部替换为占位符；脱敏失败返回 Err（不得退回落原始 JSON）。
    pub fn to_sanitized_json(
        &self,
    ) -> Result<JsonValue, kitx_model_gateway::observability::RedactionFailure> {
        crate::observability::sanitized_trace_json(self)
    }
}

impl TraceSink for TraceLog {
    fn record(&mut self, event: &TraceEvent) {
        self.events.push(event.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval::ActionRequest;
    use crate::capability::CapabilityRef;
    use kitx_kernel::Effects;

    fn sample_event() -> TraceEvent {
        TraceEvent {
            at_ms: 1_700_000_000_000,
            step: 1,
            kind: TraceEventKind::PolicyEvaluated {
                class: ActionClass::ReadOnlyTool,
                level: AutonomyLevel::Ask,
                verdict: PolicyVerdict::AwaitApproval,
                source: PolicySource::Policy,
                reason: "默认 Ask".to_string(),
            },
        }
    }

    #[test]
    fn events_serialize_with_kind_and_time() {
        let json = sample_event().to_json();
        assert_eq!(
            json.lookup("kind").and_then(|v| v.as_str()),
            Some("policy_evaluated")
        );
        assert_eq!(
            json.lookup("atMs").and_then(|v| v.as_integer()),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            json.lookup("verdict").and_then(|v| v.as_str()),
            Some("await_approval")
        );
    }

    #[test]
    fn logs_carry_the_trace_id_and_events() {
        let mut log = TraceLog::new("tr-1");
        log.record(sample_event());
        assert_eq!(log.len(), 1);
        let json = log.to_json();
        let sanitized = log
            .to_sanitized_json()
            .expect("default redaction of a policy event never fails");
        assert_eq!(
            sanitized.lookup("traceId").and_then(|value| value.as_str()),
            Some("tr-1")
        );
        assert_eq!(
            sanitized
                .lookup("events")
                .and_then(|value| value.as_array())
                .map(Vec::len),
            Some(1)
        );
        assert_eq!(
            json.lookup("traceId").and_then(|v| v.as_str()),
            Some("tr-1")
        );
        assert_eq!(
            json.lookup("events")
                .and_then(|v| v.as_array())
                .map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn trace_ids_match_the_kernel_shape() {
        assert!(is_valid_trace_id("tr-01JB8Q0000000000000000000"));
        assert!(!is_valid_trace_id(""));
        assert!(!is_valid_trace_id(&"x".repeat(129)));
    }

    #[test]
    fn approval_requests_are_recorded_verbatim() {
        let action = ActionRequest::for_tool(
            CapabilityRef::new("kitx.desktop.setWallpaper", 1),
            "设置壁纸",
            Effects::Writes,
            false,
        );
        let request = ApprovalRequest {
            approval_id: "apr-0001".to_string(),
            action,
            reason: "有副作用操作".to_string(),
            requested_at_ms: 10,
        };
        let event = TraceEvent {
            at_ms: 10,
            step: 2,
            kind: TraceEventKind::ApprovalRequested {
                request: request.clone(),
            },
        };
        let json = event.to_json();
        assert_eq!(
            json.lookup("kind").and_then(|v| v.as_str()),
            Some("approval_requested")
        );
        assert!(json.lookup("request").is_some());
    }
}
