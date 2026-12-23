//! 结构化执行轨迹（06 §6）：Agent Runtime 记录 capability、输入、输出、结果、耗时、审批、费用。
//!
//! Trace 是 Trace→Workflow 提取的**唯一**输入：只从已发生的调用抽步骤，不做事后猜测。
//! 每个输入都带来源（上游 / 用户挑选 / 原话派生 / 常量 / 环境），这是区分「自由参数」与「固定参数」的依据。
//!
//! 与 `kitx_workflow`（M4 Workflow Engine）的 Trace 对齐：
//! `RunRecord.nodes[].sources[{port, source}]` 映射到 [`InputSource`]：
//! `Source::Ref{node,port}` → `Upstream`；`Source::Input{name}` → `UserChosen`；
//! `Source::Literal` → `Constant`；`Source::Var/Template` → `Constant` + 审查项。
//! 引擎没有「原话派生」概念（`UtteranceDerived`），因此该信息会降级为常量，不影响正确性。

use crate::autonomy::{ApprovalKind, ApprovalOutcome, ApprovalScope};
use crate::capability::BindingInfo;
use crate::json::Json;
use crate::model::ModelUsage;
use crate::value::Value;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanKind {
    Capability,
    ModelCall,
    AgentTurn,
    Approval,
    Install,
    /// 控制节点（select / branch）：不执行能力，只决定走哪一支。
    Control,
    Note,
}

impl SpanKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SpanKind::Capability => "capability",
            SpanKind::ModelCall => "model-call",
            SpanKind::AgentTurn => "agent-turn",
            SpanKind::Approval => "approval",
            SpanKind::Install => "install",
            SpanKind::Control => "control",
            SpanKind::Note => "note",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "capability" => SpanKind::Capability,
            "model-call" => SpanKind::ModelCall,
            "agent-turn" => SpanKind::AgentTurn,
            "approval" => SpanKind::Approval,
            "install" => SpanKind::Install,
            "control" => SpanKind::Control,
            "note" => SpanKind::Note,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    AgentPlanned,
    UserDirect,
    Workflow,
    Trigger,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::AgentPlanned => "agent-planned",
            Origin::UserDirect => "user-direct",
            Origin::Workflow => "workflow",
            Origin::Trigger => "trigger",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanStatus {
    Succeeded,
    Failed,
    Cancelled,
    Skipped,
    Denied,
}

impl SpanStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SpanStatus::Succeeded => "succeeded",
            SpanStatus::Failed => "failed",
            SpanStatus::Cancelled => "cancelled",
            SpanStatus::Skipped => "skipped",
            SpanStatus::Denied => "denied",
        }
    }
}

/// 输入的来源：决定它在 Workflow 草稿里是常量、输入，还是连线。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputSource {
    /// 上游某次调用的输出字段。
    Upstream { span_id: String, field: String },
    /// 用户在 UI 里挑的值（例如从相册选择）。
    UserChosen,
    /// 从用户原话派生的参数（例如「水彩画」→ style=watercolor）。
    UtteranceDerived,
    /// Agent 使用的默认常量。
    Constant,
    /// 从环境捕获（设备 id、平台、时区…）。
    Environment,
}

impl InputSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            InputSource::Upstream { .. } => "upstream",
            InputSource::UserChosen => "user-chosen",
            InputSource::UtteranceDerived => "utterance-derived",
            InputSource::Constant => "constant",
            InputSource::Environment => "environment",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TraceInput {
    pub name: String,
    pub value: Value,
    pub source: InputSource,
}

impl TraceInput {
    pub fn literal(name: impl Into<String>, value: Value, source: InputSource) -> Self {
        Self {
            name: name.into(),
            value,
            source,
        }
    }

    pub fn upstream(
        name: impl Into<String>,
        span_id: impl Into<String>,
        field: impl Into<String>,
        value: Value,
    ) -> Self {
        Self {
            name: name.into(),
            value,
            source: InputSource::Upstream {
                span_id: span_id.into(),
                field: field.into(),
            },
        }
    }

    pub fn to_json(&self) -> Json {
        let mut obj = Json::obj(vec![
            ("name", Json::str(self.name.clone())),
            ("source", Json::str(self.source.as_str())),
            ("value", self.value.to_json()),
        ]);
        if let InputSource::Upstream { span_id, field } = &self.source {
            obj = obj
                .put("fromSpan", Json::str(span_id.clone()))
                .put("fromField", Json::str(field.clone()));
        }
        obj
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TraceOutput {
    pub name: String,
    pub value: Value,
}

impl TraceOutput {
    pub fn new(name: impl Into<String>, value: Value) -> Self {
        Self {
            name: name.into(),
            value,
        }
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("name", Json::str(self.name.clone())),
            ("value", self.value.to_json()),
        ])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityRef {
    pub capability: String,
    pub major: u32,
    pub revision: String,
}

impl CapabilityRef {
    pub fn id(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("capability", Json::str(self.capability.clone())),
            ("major", Json::int(i64::from(self.major))),
            ("revision", Json::str(self.revision.clone())),
        ])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalRef {
    pub approval_id: String,
    pub kind: ApprovalKind,
    pub outcome: ApprovalOutcome,
    pub scope: ApprovalScope,
    /// `ModelDecides` 下的自动决定（留痕，可由用户查看/撤销）。
    pub auto: bool,
}

impl ApprovalRef {
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("approvalId", Json::str(self.approval_id.clone())),
            ("kind", Json::str(self.kind.as_str())),
            ("outcome", Json::str(self.outcome.as_str())),
            ("scope", Json::str(self.scope.as_str())),
            ("auto", Json::bool(self.auto)),
        ])
    }
}

/// 控制节点的决策事实（对齐 `kitx_workflow` 的 `node.succeeded.detail.selected`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlInfo {
    /// 目前只有 `select`（`compare`/`branch` 后续再补）。
    pub kind: String,
    /// `select` 的输入名（即 `is_provided` 的判定对象）。
    pub input: Option<String>,
    /// `if_true` / `if_false`。
    pub selected: String,
}

impl ControlInfo {
    pub fn select(input: impl Into<String>, selected: impl Into<String>) -> Self {
        Self {
            kind: "select".to_string(),
            input: Some(input.into()),
            selected: selected.into(),
        }
    }

    pub fn to_json(&self) -> Json {
        let mut obj = Json::obj(vec![
            ("kind", Json::str(self.kind.clone())),
            ("selected", Json::str(self.selected.clone())),
        ]);
        if let Some(input) = &self.input {
            obj = obj.put("input", Json::str(input.clone()));
        }
        obj
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub kind: SpanKind,
    pub origin: Origin,
    pub capability: Option<CapabilityRef>,
    pub binding: Option<BindingInfo>,
    pub inputs: Vec<TraceInput>,
    pub outputs: Vec<TraceOutput>,
    pub status: SpanStatus,
    pub approval: Option<ApprovalRef>,
    /// 控制节点（`kind == Control`）的分支决策。
    pub control: Option<ControlInfo>,
    /// 跳过的结构化原因（对齐引擎 `node.skipped.detail.reason`，如 `condition_false`）。
    pub skip_reason: Option<String>,
    pub started_ms: u64,
    pub ended_ms: u64,
    pub cost_units: u64,
    pub model_usage: Option<ModelUsage>,
    pub notes: Vec<String>,
}

impl Span {
    pub fn new(
        span_id: impl Into<String>,
        kind: SpanKind,
        origin: Origin,
        started_ms: u64,
    ) -> Self {
        Self {
            span_id: span_id.into(),
            parent_span_id: None,
            kind,
            origin,
            capability: None,
            binding: None,
            inputs: Vec::new(),
            outputs: Vec::new(),
            status: SpanStatus::Succeeded,
            approval: None,
            control: None,
            skip_reason: None,
            started_ms,
            ended_ms: started_ms,
            cost_units: 0,
            model_usage: None,
            notes: Vec::new(),
        }
    }

    pub fn capability(
        span_id: impl Into<String>,
        origin: Origin,
        capability: CapabilityRef,
        started_ms: u64,
    ) -> Self {
        let mut span = Span::new(span_id, SpanKind::Capability, origin, started_ms);
        span.capability = Some(capability);
        span
    }

    /// 控制节点：`selected` 记录走了 `if_true` 还是 `if_false`。
    pub fn control(
        span_id: impl Into<String>,
        origin: Origin,
        started_ms: u64,
        input: impl Into<String>,
        selected: impl Into<String>,
    ) -> Self {
        let mut span = Span::new(span_id, SpanKind::Control, origin, started_ms);
        span.control = Some(ControlInfo::select(input, selected));
        span
    }

    pub fn with_binding(mut self, binding: BindingInfo) -> Self {
        self.binding = Some(binding);
        self
    }

    pub fn with_status(mut self, status: SpanStatus) -> Self {
        self.status = status;
        self
    }

    pub fn with_skip_reason(mut self, reason: impl Into<String>) -> Self {
        self.skip_reason = Some(reason.into());
        self
    }

    pub fn with_end(mut self, ended_ms: u64) -> Self {
        self.ended_ms = ended_ms;
        self
    }

    pub fn with_cost(mut self, cost_units: u64) -> Self {
        self.cost_units = cost_units;
        self
    }

    pub fn with_approval(mut self, approval: ApprovalRef) -> Self {
        self.approval = Some(approval);
        self
    }

    pub fn with_model_usage(mut self, usage: ModelUsage) -> Self {
        self.model_usage = Some(usage);
        self
    }

    pub fn with_inputs(mut self, inputs: Vec<TraceInput>) -> Self {
        self.inputs = inputs;
        self
    }

    pub fn with_outputs(mut self, outputs: Vec<TraceOutput>) -> Self {
        self.outputs = outputs;
        self
    }

    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    pub fn output(&self, field: &str) -> Option<&Value> {
        self.outputs
            .iter()
            .find(|output| output.name == field)
            .map(|output| &output.value)
    }

    pub fn duration_ms(&self) -> u64 {
        self.ended_ms.saturating_sub(self.started_ms)
    }

    pub fn to_json(&self) -> Json {
        let mut obj = Json::obj(vec![
            ("spanId", Json::str(self.span_id.clone())),
            ("kind", Json::str(self.kind.as_str())),
            ("origin", Json::str(self.origin.as_str())),
            ("status", Json::str(self.status.as_str())),
            ("startedAtMs", Json::int(self.started_ms as i64)),
            ("endedAtMs", Json::int(self.ended_ms as i64)),
            ("costUnits", Json::int(self.cost_units as i64)),
        ]);
        if let Some(parent) = &self.parent_span_id {
            obj = obj.put("parentSpanId", Json::str(parent.clone()));
        }
        if let Some(capability) = &self.capability {
            obj = obj.put("capability", capability.to_json());
        }
        if let Some(binding) = &self.binding {
            obj = obj.put("binding", binding.to_json());
        }
        if let Some(approval) = &self.approval {
            obj = obj.put("approval", approval.to_json());
        }
        if let Some(control) = &self.control {
            obj = obj.put("control", control.to_json());
        }
        if let Some(reason) = &self.skip_reason {
            obj = obj.put("skipReason", Json::str(reason.clone()));
        }
        if let Some(usage) = &self.model_usage {
            obj = obj.put("modelUsage", usage.to_json());
        }
        obj = obj.put(
            "inputs",
            Json::arr(self.inputs.iter().map(TraceInput::to_json).collect()),
        );
        obj = obj.put(
            "outputs",
            Json::arr(self.outputs.iter().map(TraceOutput::to_json).collect()),
        );
        if !self.notes.is_empty() {
            obj = obj.put(
                "notes",
                Json::arr(
                    self.notes
                        .iter()
                        .map(|note| Json::str(note.clone()))
                        .collect(),
                ),
            );
        }
        obj
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Trace {
    pub trace_id: String,
    pub session_id: String,
    pub intent: String,
    pub started_ms: u64,
    pub ended_ms: u64,
    pub spans: Vec<Span>,
}

impl Trace {
    pub fn new(
        trace_id: impl Into<String>,
        session_id: impl Into<String>,
        intent: impl Into<String>,
        started_ms: u64,
    ) -> Self {
        Self {
            trace_id: trace_id.into(),
            session_id: session_id.into(),
            intent: intent.into(),
            started_ms,
            ended_ms: started_ms,
            spans: Vec::new(),
        }
    }

    pub fn record(&mut self, span: Span) -> String {
        let span_id = span.span_id.clone();
        self.ended_ms = self.ended_ms.max(span.ended_ms);
        self.spans.push(span);
        span_id
    }

    pub fn span(&self, span_id: &str) -> Option<&Span> {
        self.spans.iter().find(|span| span.span_id == span_id)
    }

    pub fn capability_spans(&self) -> Vec<&Span> {
        self.spans
            .iter()
            .filter(|span| span.kind == SpanKind::Capability)
            .collect()
    }

    pub fn count_kind(&self, kind: SpanKind) -> usize {
        self.spans.iter().filter(|span| span.kind == kind).count()
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("schemaVersion", Json::int(i64::from(SCHEMA_VERSION))),
            ("traceId", Json::str(self.trace_id.clone())),
            ("sessionId", Json::str(self.session_id.clone())),
            ("intent", Json::str(self.intent.clone())),
            ("startedAtMs", Json::int(self.started_ms as i64)),
            ("endedAtMs", Json::int(self.ended_ms as i64)),
            (
                "spans",
                Json::arr(self.spans.iter().map(Span::to_json).collect()),
            ),
        ])
    }

    /// 演示/记录用的一行摘要。
    pub fn render_lines(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "trace {}（{} 个 span，{} 个能力调用，意图：{}）",
            self.trace_id,
            self.spans.len(),
            self.count_kind(SpanKind::Capability),
            self.intent
        )];
        for span in &self.spans {
            let target = match (&span.capability, &span.binding, &span.control) {
                (Some(capability), Some(binding), _) => {
                    format!(
                        "{} → {}（{}）",
                        capability.id(),
                        binding.device_label,
                        binding.provider_id
                    )
                }
                (Some(capability), None, _) => capability.id(),
                (None, Some(binding), _) => binding.describe(),
                (None, None, Some(control)) => format!(
                    "{}:{} → {}",
                    control.kind,
                    control.input.clone().unwrap_or_default(),
                    control.selected
                ),
                (None, None, None) => span.kind.as_str().to_string(),
            };
            let approval = match &span.approval {
                Some(approval) => format!(
                    " [{} {} {}{}]",
                    approval.kind.as_str(),
                    approval.outcome.as_str(),
                    approval.scope.as_str(),
                    if approval.auto { " 自动" } else { "" }
                ),
                None => String::new(),
            };
            let model = match &span.model_usage {
                Some(usage) => format!(" 模型={}@{}", usage.model_id, usage.location.as_str()),
                None => String::new(),
            };
            lines.push(format!(
                "  {} {:<10} {:<28} {}ms {}{}{}",
                span.span_id,
                span.kind.as_str(),
                target,
                span.duration_ms(),
                span.status.as_str(),
                model,
                approval
            ));
            if let Some(reason) = &span.skip_reason {
                lines.push(format!("      ↳ skipped: {reason}"));
            }
            for note in &span.notes {
                lines.push(format!("      · {note}"));
            }
        }
        lines
    }
}
