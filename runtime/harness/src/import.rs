//! 真实执行结果 → harness Trace 适配（第五波）。
//!
//! 输入是 `kitx_workflow` 的一次真实运行（`RunResult`，或它落盘后的 JSON / `--trace-out` 的统一
//! `TraceEnvelope` JSONL），输出是 harness 自己的 [`Trace`]，可直接交给
//! [`WorkflowDraft::extract`](crate::draft::WorkflowDraft::extract)。
//!
//! 设计约束：
//! - **不猜**：只读运行记录里的 `sources` / `ports` / `binding` / `trace` 事件；没有证据就不补节点。
//! - **不泄原文**：`trace-out` / `--json` 在落盘前已经脱敏；导入时把 `[REDACTED:…]` 映射为
//!   [`Value::Redacted`]，避免把占位串当成常量写进草稿。原始 typed `RunResult` 也允许导入，
//!   但草稿提取阶段仍按 harness 的脱敏规则处理。
//! - **workflow 可选**：CLI 只有 run 文件时，从 `record.trace` 的 `node.*.capability` 与
//!   `select` 的 `selected` 事实还原节点类型；有 workflow 文件时用 `capability_ref()` /
//!   `NodeKind::Select` 得到精确的 major 与 select 连线。
//! - **select 是四件套**：引擎的 select 节点会变成 harness 的 Control span（span_id 用引擎
//!   节点 id，正好接上下游的 `Source::Ref`），提取器再把它还原成 `NodeRole::Select` +
//!   `when = gate.else`。

use std::collections::HashMap;

use kitx_workflow::kitx_standard::json::parse_json;
use kitx_workflow::{
    BindingSnapshot, CapabilityCatalog, CapabilitySignature, JsonValue, NodeKind, NodeRunRecord,
    NodeStatus, PortType, RunResult, Source, TraceEvent, Workflow as EngineWorkflow,
};

use crate::autonomy::{ApprovalKind, ApprovalOutcome, ApprovalScope};
use crate::capability::{BindingInfo, CapabilityCard, CapabilityTraits, DeviceRole, PinSpec};
use crate::model::{ModelLocation, ModelPlacement};
use crate::trace::{
    ApprovalRef, CapabilityRef, InputSource, Origin, Span, SpanKind, SpanStatus, Trace, TraceInput,
    TraceOutput,
};
use crate::traits::CapabilityIndex;
use crate::value::{ResourceRef, Value};

/// JSONL 里承载整次运行的 envelope kind（`kitx_workflow::observability`）。
pub const WORKFLOW_RUN_ENVELOPE_KIND: &str = "workflow.run";
/// 统一 Trace 信封的 schema id。
pub const TRACE_SCHEMA_ID: &str = "kitx.trace/v1";

// ---------------------------------------------------------------------------
// 选项 / 结果 / 错误
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportOptions {
    /// 会话 id；缺省 `workflow:<runId>`。
    pub session_id: Option<String>,
    /// Trace 的 intent；缺省取 workflow.description / title。
    pub intent: Option<String>,
    /// `BindingSnapshot` 没有设备标签时用的展示名。
    pub device_label: Option<String>,
    /// `BindingSnapshot` 没有设备角色时按这个角色归类。
    pub device_role: DeviceRole,
    /// 事件里的 capability 不带 `@major` 时按这个主版本（默认 1，并在报告里留 warning）。
    pub default_major: u32,
    /// 把 `[REDACTED:…]` 映射成 `Value::Redacted`（默认开）。
    pub redact_values: bool,
    /// 安全上限：节点数超过即拒绝导入。
    pub max_nodes: usize,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            session_id: None,
            intent: None,
            device_label: None,
            device_role: DeviceRole::Computer,
            default_major: 1,
            redact_values: true,
            max_nodes: 256,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub run_id: String,
    pub trace_id: String,
    pub workflow_id: String,
    /// 图里声明的节点数（含控制 / 审批 / 常量）。
    pub nodes: usize,
    /// 导入后 trace 里的 span 数。
    pub spans: usize,
    pub capability_spans: usize,
    pub control_spans: usize,
    pub skipped_nodes: usize,
    pub approvals: usize,
    /// 被脱敏的输入/输出值数量。
    pub redacted_values: usize,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportedRun {
    pub trace: Trace,
    pub report: ImportReport,
}

impl ImportedRun {
    pub fn run_id(&self) -> &str {
        &self.report.run_id
    }

    pub fn workflow_id(&self) -> &str {
        &self.report.workflow_id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportError {
    InvalidJson { detail: String },
    UnsupportedSchema { schema: String },
    MissingRunEnvelope,
    MissingRunId,
    EmptyRun,
    TooManyNodes { found: usize, limit: usize },
    UnknownStatus { status: String, node_id: String },
}

impl ImportError {
    pub fn message(&self) -> String {
        match self {
            ImportError::InvalidJson { detail } => format!("无法解析运行记录：{detail}"),
            ImportError::UnsupportedSchema { schema } => {
                format!("不支持的 Trace 信封 schema：{schema}（期望 {TRACE_SCHEMA_ID}）")
            }
            ImportError::MissingRunEnvelope => {
                "trace-out 里没有 workflow.run 信封；请确认 --trace-out 包含整次运行记录"
                    .to_string()
            }
            ImportError::MissingRunId => "运行记录缺少 record.runId".to_string(),
            ImportError::EmptyRun => "运行记录里没有可导入的 capability / control 节点".to_string(),
            ImportError::TooManyNodes { found, limit } => {
                format!("运行记录有 {found} 个节点，超过导入上限 {limit}")
            }
            ImportError::UnknownStatus { status, node_id } => {
                format!("节点 {node_id} 的状态无法识别：{status}")
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 入口：typed / JSON / JSONL
// ---------------------------------------------------------------------------

/// 从进程内的 `RunResult` 导入（首选；无落盘脱敏损失）。
pub fn import_run_result(
    run: &RunResult,
    workflow: Option<&EngineWorkflow>,
    options: &ImportOptions,
) -> Result<ImportedRun, ImportError> {
    let view = view_from_run_result(run);
    build(&view, workflow, options)
}

/// 从 `kitx workflow run --json` 的输出导入。
pub fn import_run_json(
    text: &str,
    workflow: Option<&EngineWorkflow>,
    options: &ImportOptions,
) -> Result<ImportedRun, ImportError> {
    let value = parse_json(text).map_err(|error| ImportError::InvalidJson {
        detail: format!("{error:?}"),
    })?;
    let view = view_from_json(&value)?;
    build(&view, workflow, options)
}

/// 从 `--trace-out` 的 JSONL 导入：取 `kind = workflow.run` 的 envelope payload。
pub fn import_trace_jsonl(
    text: &str,
    workflow: Option<&EngineWorkflow>,
    options: &ImportOptions,
) -> Result<ImportedRun, ImportError> {
    let mut run_payload: Option<JsonValue> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let envelope = parse_json(line).map_err(|error| ImportError::InvalidJson {
            detail: format!("JSONL: {error:?}"),
        })?;
        let schema = envelope
            .lookup("schema")
            .and_then(JsonValue::as_str)
            .unwrap_or(TRACE_SCHEMA_ID);
        if schema != TRACE_SCHEMA_ID {
            return Err(ImportError::UnsupportedSchema {
                schema: schema.to_string(),
            });
        }
        if envelope.lookup("kind").and_then(JsonValue::as_str) == Some(WORKFLOW_RUN_ENVELOPE_KIND) {
            run_payload = envelope.lookup("payload").cloned();
            break;
        }
    }
    let payload = run_payload.ok_or(ImportError::MissingRunEnvelope)?;
    let view = view_from_json(&payload)?;
    build(&view, workflow, options)
}

// ---------------------------------------------------------------------------
// 运行视图（typed 与 JSON 共用）
// ---------------------------------------------------------------------------

struct NodeView {
    node_id: String,
    status: NodeStatus,
    inputs: Vec<(String, JsonValue)>,
    sources: Vec<(String, Source)>,
    ports: Vec<(String, JsonValue)>,
    binding: Option<BindingSnapshot>,
    started_ms: u64,
    ended_ms: u64,
    skipped_reason: Option<String>,
    error_code: Option<String>,
    deadline_overran: bool,
}

struct EventView {
    kind: String,
    node_id: Option<String>,
    capability: Option<String>,
    detail: JsonValue,
}

struct RunView {
    run_id: String,
    trace_id: String,
    workflow_id: String,
    started_ms: u64,
    ended_ms: u64,
    nodes: Vec<NodeView>,
    events: Vec<EventView>,
}

fn view_from_run_result(run: &RunResult) -> RunView {
    let record = &run.record;
    RunView {
        run_id: record.run_id.clone(),
        trace_id: record.trace_id.clone(),
        workflow_id: record.workflow_id.clone(),
        started_ms: record.started_at_ms,
        ended_ms: record.ended_at_ms,
        nodes: record.nodes.iter().map(node_view_from_record).collect(),
        events: record.trace.iter().map(event_view_from_event).collect(),
    }
}

fn node_view_from_record(node: &NodeRunRecord) -> NodeView {
    NodeView {
        node_id: node.node_id.clone(),
        status: node.status,
        inputs: node.inputs.clone(),
        sources: node.sources.clone(),
        ports: node.ports.clone(),
        binding: node.binding.clone(),
        started_ms: node.started_at_ms.unwrap_or(0),
        ended_ms: node.ended_at_ms.unwrap_or(node.started_at_ms.unwrap_or(0)),
        skipped_reason: node.skipped_reason.clone(),
        error_code: node.error.as_ref().map(|error| error.code.clone()),
        deadline_overran: node.deadline_overran,
    }
}

fn event_view_from_event(event: &TraceEvent) -> EventView {
    EventView {
        kind: event.kind.as_str().to_string(),
        node_id: event.node_id.clone(),
        capability: event.capability.clone(),
        detail: event.detail.clone(),
    }
}

fn view_from_json(value: &JsonValue) -> Result<RunView, ImportError> {
    let record = value.lookup("record").unwrap_or(value);
    let run_id = string_field(record, "runId").ok_or(ImportError::MissingRunId)?;
    let trace_id = string_field(record, "traceId").unwrap_or_else(|| run_id.clone());
    let workflow_id = string_field(record, "workflowId").unwrap_or_else(|| "workflow".to_string());
    let started_ms = u64_field(record, "startedAtMs").unwrap_or(0);
    let ended_ms = u64_field(record, "endedAtMs").unwrap_or(started_ms);
    let mut nodes = Vec::new();
    if let Some(items) = record.lookup("nodes").and_then(JsonValue::as_array) {
        for item in items {
            nodes.push(node_view_from_json(item)?);
        }
    }
    let mut events = Vec::new();
    if let Some(items) = record.lookup("trace").and_then(JsonValue::as_array) {
        for item in items {
            events.push(event_view_from_json(item));
        }
    }
    Ok(RunView {
        run_id,
        trace_id,
        workflow_id,
        started_ms,
        ended_ms,
        nodes,
        events,
    })
}

fn node_view_from_json(value: &JsonValue) -> Result<NodeView, ImportError> {
    let node_id = string_field(value, "nodeId").ok_or_else(|| ImportError::InvalidJson {
        detail: "node.nodeId 缺失".to_string(),
    })?;
    let status_text = string_field(value, "status").unwrap_or_else(|| "not_executed".to_string());
    let status = parse_node_status(&status_text).ok_or_else(|| ImportError::UnknownStatus {
        status: status_text,
        node_id: node_id.clone(),
    })?;
    let mut inputs = Vec::new();
    for (name, item) in object_pairs(value, "inputs") {
        inputs.push((name, item));
    }
    let mut sources = Vec::new();
    if let Some(items) = value.lookup("sources").and_then(JsonValue::as_array) {
        for item in items {
            let port = string_field(item, "port").unwrap_or_default();
            if let Some(source) = item.lookup("source") {
                if let Ok(parsed) = Source::from_json(source) {
                    sources.push((port, parsed));
                }
            }
        }
    }
    let ports = object_pairs(value, "ports");
    let binding = value.lookup("binding").and_then(binding_from_json);
    Ok(NodeView {
        node_id,
        status,
        inputs,
        sources,
        ports,
        binding,
        started_ms: u64_field(value, "startedAtMs").unwrap_or(0),
        ended_ms: u64_field(value, "endedAtMs")
            .unwrap_or_else(|| u64_field(value, "startedAtMs").unwrap_or(0)),
        skipped_reason: string_field(value, "skippedReason"),
        error_code: value
            .lookup("error")
            .and_then(|error| string_field(error, "code")),
        deadline_overran: value
            .lookup("deadlineOverran")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
    })
}

fn event_view_from_json(value: &JsonValue) -> EventView {
    EventView {
        kind: string_field(value, "kind").unwrap_or_default(),
        node_id: string_field(value, "nodeId"),
        capability: string_field(value, "capability"),
        detail: value.lookup("detail").cloned().unwrap_or(JsonValue::Null),
    }
}

fn binding_from_json(value: &JsonValue) -> Option<BindingSnapshot> {
    let provider_id = string_field(value, "providerId")?;
    let provider_version = string_field(value, "providerVersion").unwrap_or_default();
    let mut binding = BindingSnapshot::new(provider_id, provider_version);
    if let Some(device) = string_field(value, "deviceId") {
        binding = binding.with_device_id(device);
    }
    if let Some(digest) = string_field(value, "contractDigest") {
        binding = binding.with_contract_digest(digest);
    }
    if let Some(model) = value.lookup("model") {
        let model_id = string_field(model, "modelId").unwrap_or_default();
        let node_id = string_field(model, "nodeId").unwrap_or_default();
        let location = string_field(model, "location").unwrap_or_else(|| "local".to_string());
        binding = binding.with_model(kitx_workflow::ModelSnapshot::new(
            model_id, node_id, location,
        ));
    }
    Some(binding)
}

// ---------------------------------------------------------------------------
// 构造 Trace
// ---------------------------------------------------------------------------

fn build(
    view: &RunView,
    workflow: Option<&EngineWorkflow>,
    options: &ImportOptions,
) -> Result<ImportedRun, ImportError> {
    if view.run_id.trim().is_empty() {
        return Err(ImportError::MissingRunId);
    }
    if view.nodes.len() > options.max_nodes {
        return Err(ImportError::TooManyNodes {
            found: view.nodes.len(),
            limit: options.max_nodes,
        });
    }

    let mut warnings: Vec<String> = Vec::new();
    let trace_id = if view.trace_id.trim().is_empty() {
        view.run_id.clone()
    } else {
        view.trace_id.clone()
    };
    let session_id = options
        .session_id
        .clone()
        .unwrap_or_else(|| format!("workflow:{}", view.run_id));
    let intent = options
        .intent
        .clone()
        .or_else(|| workflow.and_then(|flow| flow.description.clone()))
        .filter(|text| !text.trim().is_empty())
        .or_else(|| workflow.map(|flow| flow.title.clone()))
        .unwrap_or_else(|| format!("workflow {}", view.run_id));
    let mut trace = Trace::new(trace_id, session_id, intent, view.started_ms);
    trace.ended_ms = view.ended_ms.max(view.started_ms);

    let mut capability_by_node: HashMap<String, String> = HashMap::new();
    let mut selected_by_node: HashMap<String, String> = HashMap::new();
    let mut approval_by_node: HashMap<String, ApprovalRef> = HashMap::new();
    for event in &view.events {
        let Some(node_id) = &event.node_id else {
            continue;
        };
        if let Some(capability) = &event.capability {
            capability_by_node
                .entry(node_id.clone())
                .or_insert_with(|| capability.clone());
        }
        if let Some(selected) = event.detail.lookup("selected").and_then(JsonValue::as_str) {
            selected_by_node.insert(node_id.clone(), selected.to_string());
        }
        if event.kind == "approval.decided" {
            if let Some(approval) = approval_from_detail(&event.detail) {
                approval_by_node.insert(node_id.clone(), approval);
            }
        }
    }

    let node_index: HashMap<&str, &NodeView> = view
        .nodes
        .iter()
        .map(|node| (node.node_id.as_str(), node))
        .collect();
    let mut capability_spans = 0usize;
    let mut control_spans = 0usize;
    let mut skipped_nodes = 0usize;
    let mut redacted_values = 0usize;
    let approvals = approval_by_node.len();

    match workflow {
        Some(flow) => {
            for node in &flow.nodes {
                let record = node_index.get(node.id.as_str()).copied();
                match &node.kind {
                    NodeKind::Capability { capability, .. } => {
                        let (span, redacted) = capability_span(
                            node.id.clone(),
                            capability.capability.clone(),
                            capability.major,
                            record,
                            &approval_by_node,
                            options,
                        );
                        if span.status == SpanStatus::Skipped {
                            skipped_nodes += 1;
                        }
                        redacted_values += redacted;
                        capability_spans += 1;
                        trace.record(span);
                    }
                    NodeKind::Select {
                        condition,
                        if_true,
                        if_false,
                        ..
                    } => {
                        let input = select_input_from_condition(flow, condition)
                            .or_else(|| source_input_name(if_true))
                            .unwrap_or_else(|| "input".to_string());
                        let sources = vec![
                            ("if_true".to_string(), if_true.clone()),
                            ("if_false".to_string(), if_false.clone()),
                        ];
                        let selected = selected_by_node
                            .get(&node.id)
                            .cloned()
                            .unwrap_or_else(|| selected_fallback(record));
                        let span = control_span(
                            node.id.clone(),
                            &input,
                            &selected,
                            &sources,
                            record,
                            &approval_by_node,
                            options,
                        );
                        redacted_values += span
                            .inputs
                            .iter()
                            .filter(|input| input.value.is_redacted())
                            .count();
                        if span.status == SpanStatus::Skipped {
                            skipped_nodes += 1;
                        }
                        control_spans += 1;
                        trace.record(span);
                    }
                    _ => {}
                }
            }
        }
        None => {
            for node in &view.nodes {
                if let Some(selected) = selected_by_node.get(&node.node_id) {
                    let input = source_input_name_from_sources(&node.sources)
                        .unwrap_or_else(|| "input".to_string());
                    let span = control_span(
                        node.node_id.clone(),
                        &input,
                        selected,
                        &node.sources,
                        Some(node),
                        &approval_by_node,
                        options,
                    );
                    redacted_values += span
                        .inputs
                        .iter()
                        .filter(|input| input.value.is_redacted())
                        .count();
                    if span.status == SpanStatus::Skipped {
                        skipped_nodes += 1;
                    }
                    control_spans += 1;
                    trace.record(span);
                    continue;
                }
                // 审批节点在 run 事件里也带 capability，但它是 Approval 事实，不是能力执行；
                // 留给后面的 Approval span 循环，避免误计为 capability span。
                if approval_by_node.contains_key(&node.node_id) {
                    continue;
                }
                let Some(capability) = capability_by_node.get(&node.node_id) else {
                    continue;
                };
                if !capability.contains('@') {
                    warnings.push(format!(
                        "节点 {} 的事件 capability 没有 @major，按默认主版本 {} 导入",
                        node.node_id, options.default_major
                    ));
                }
                let (name, major) = split_capability(capability, options.default_major);
                let (span, redacted) = capability_span(
                    node.node_id.clone(),
                    name,
                    major,
                    Some(node),
                    &approval_by_node,
                    options,
                );
                if span.status == SpanStatus::Skipped {
                    skipped_nodes += 1;
                }
                redacted_values += redacted;
                capability_spans += 1;
                trace.record(span);
            }
        }
    }

    // 审批节点本身不执行能力，但它是运行事实（谁批准了什么）；提取器会丢弃这个 span，
    // 草稿不因此多节点，Trace 仍保留可审计的 Approval 证据。
    for (node_id, approval) in &approval_by_node {
        if trace
            .spans
            .iter()
            .any(|span| span.span_id.as_str() == node_id.as_str())
        {
            continue;
        }
        let record = node_index.get(node_id.as_str()).copied();
        let (status, started_ms, ended_ms, _, error_code, _) = span_status(record);
        let mut span = Span::new(
            node_id.clone(),
            SpanKind::Approval,
            Origin::Workflow,
            started_ms,
        );
        span.status = status;
        span.ended_ms = ended_ms;
        span.approval = Some(approval.clone());
        if let Some(code) = &error_code {
            span.notes.push(format!("引擎错误：{code}"));
        }
        trace.record(span);
    }

    if trace.spans.is_empty() {
        return Err(ImportError::EmptyRun);
    }
    if redacted_values > 0 {
        warnings.push(format!(
            "{redacted_values} 个输入/输出值在运行记录里已是 [REDACTED] 占位，草稿中记为已脱敏",
        ));
    }
    trace.spans.sort_by_key(|span| span.started_ms);
    let spans = trace.spans.len();
    let report = ImportReport {
        run_id: view.run_id.clone(),
        trace_id: trace.trace_id.clone(),
        workflow_id: view.workflow_id.clone(),
        nodes: view.nodes.len(),
        spans,
        capability_spans,
        control_spans,
        skipped_nodes,
        approvals,
        redacted_values,
        warnings,
    };
    Ok(ImportedRun { trace, report })
}

// ---------------------------------------------------------------------------
// span 构造
// ---------------------------------------------------------------------------

fn capability_span(
    node_id: String,
    capability: String,
    major: u32,
    record: Option<&NodeView>,
    approvals: &HashMap<String, ApprovalRef>,
    options: &ImportOptions,
) -> (Span, usize) {
    let (status, started_ms, ended_ms, skipped_reason, error_code, deadline_overran) =
        span_status(record);
    let revision = record
        .and_then(|node| node.binding.as_ref())
        .and_then(|binding| binding.contract_digest.clone())
        .unwrap_or_default();
    let binding = binding_info(&capability, major, &revision, record, options);
    let mut span = Span::capability(
        node_id.clone(),
        Origin::Workflow,
        CapabilityRef {
            capability: capability.clone(),
            major,
            revision,
        },
        started_ms,
    );
    span.status = status;
    span.ended_ms = ended_ms;
    span.binding = Some(binding);
    span.skip_reason = skipped_reason.clone();
    span.approval = approvals.get(&node_id).cloned();

    let mut redacted = 0usize;
    if let Some(record) = record {
        for (port, value) in &record.inputs {
            let source = record
                .sources
                .iter()
                .find(|(name, _)| name.as_str() == port)
                .map(|(_, source)| source);
            let (converted, was_redacted) = value_from_json(value, options.redact_values);
            if was_redacted {
                redacted += 1;
            }
            span.inputs.push(input_with_source(port, converted, source));
        }
        for (port, value) in &record.ports {
            let (converted, was_redacted) = value_from_json(value, options.redact_values);
            if was_redacted {
                redacted += 1;
            }
            span.outputs.push(TraceOutput::new(port.clone(), converted));
        }
    }
    if let Some(reason) = &skipped_reason {
        span.notes.push(format!("引擎跳过：{reason}"));
    }
    if let Some(code) = &error_code {
        span.notes.push(format!("引擎错误：{code}"));
    }
    if deadline_overran {
        span.notes
            .push("结果已返回但超过节点期限（deadlineOverran）".to_string());
    }
    if record.and_then(|node| node.binding.as_ref()).is_none() {
        span.notes
            .push("运行记录没有绑定快照；导入时按默认 Provider 占位".to_string());
    }
    (span, redacted)
}

fn control_span(
    node_id: String,
    input: &str,
    selected: &str,
    sources: &[(String, Source)],
    record: Option<&NodeView>,
    approvals: &HashMap<String, ApprovalRef>,
    options: &ImportOptions,
) -> Span {
    let (status, started_ms, ended_ms, skipped_reason, error_code, _) = span_status(record);
    let mut span = Span::control(
        node_id.clone(),
        Origin::Workflow,
        started_ms,
        input,
        selected,
    );
    span.status = status;
    span.ended_ms = ended_ms;
    span.skip_reason = skipped_reason.clone();
    span.approval = approvals.get(&node_id).cloned();
    if let Some(record) = record {
        for port in ["if_true", "if_false"] {
            let source = sources
                .iter()
                .find(|(name, _)| name.as_str() == port)
                .map(|(_, source)| source);
            let raw = record
                .inputs
                .iter()
                .find(|(name, _)| name.as_str() == port)
                .map(|(_, value)| value.clone());
            let value = match raw {
                Some(raw) => value_from_json(&raw, options.redact_values).0,
                None => Value::Unit,
            };
            span.inputs.push(input_with_source(port, value, source));
        }
        let chosen = record
            .ports
            .iter()
            .find(|(name, _)| name.as_str() == "value")
            .map(|(_, value)| value)
            .or_else(|| {
                record
                    .inputs
                    .iter()
                    .find(|(name, _)| name.as_str() == selected)
                    .map(|(_, value)| value)
            });
        if let Some(value) = chosen {
            let (converted, _) = value_from_json(value, options.redact_values);
            span.outputs.push(TraceOutput::new("value", converted));
        }
    }
    if selected != "if_true" && selected != "if_false" {
        span.notes.push(format!(
            "select 的 selected 值不是 if_true/if_false：{selected}"
        ));
    }
    if let Some(code) = &error_code {
        span.notes.push(format!("引擎错误：{code}"));
    }
    span
}

fn span_status(
    record: Option<&NodeView>,
) -> (SpanStatus, u64, u64, Option<String>, Option<String>, bool) {
    let Some(record) = record else {
        return (
            SpanStatus::Skipped,
            0,
            0,
            Some("not_executed".to_string()),
            None,
            false,
        );
    };
    let status = match record.status {
        NodeStatus::Succeeded => SpanStatus::Succeeded,
        NodeStatus::Failed => SpanStatus::Failed,
        NodeStatus::Cancelled => SpanStatus::Cancelled,
        NodeStatus::Skipped | NodeStatus::NotExecuted => SpanStatus::Skipped,
        NodeStatus::DeadlineExceeded | NodeStatus::BudgetExceeded => SpanStatus::Failed,
    };
    (
        status,
        record.started_ms,
        record.ended_ms,
        record.skipped_reason.clone(),
        record.error_code.clone(),
        record.deadline_overran,
    )
}

fn binding_info(
    capability: &str,
    major: u32,
    revision: &str,
    record: Option<&NodeView>,
    options: &ImportOptions,
) -> BindingInfo {
    let snapshot = record.and_then(|node| node.binding.as_ref());
    let device_id = snapshot
        .and_then(|binding| binding.device_id.clone())
        .unwrap_or_else(|| "workflow".to_string());
    let device_label = options
        .device_label
        .clone()
        .unwrap_or_else(|| device_id.clone());
    let model = snapshot.and_then(|binding| {
        binding.model.as_ref().map(|model| ModelPlacement {
            model_id: model.model_id.clone(),
            node_id: model.node_id.clone(),
            location: ModelLocation::parse(&model.location).unwrap_or(ModelLocation::Local),
        })
    });
    BindingInfo {
        capability: capability.to_string(),
        major,
        revision: revision.to_string(),
        provider_id: snapshot
            .map(|binding| binding.provider_id.clone())
            .unwrap_or_else(|| "workflow.invoker".to_string()),
        provider_version: snapshot
            .map(|binding| binding.provider_version.clone())
            .unwrap_or_else(|| "0".to_string()),
        device_id,
        device_label,
        device_role: options.device_role,
        model,
    }
}

fn input_with_source(port: &str, value: Value, source: Option<&Source>) -> TraceInput {
    match source {
        Some(Source::Ref { node, port: field }) => {
            TraceInput::upstream(port, node.clone(), field.clone(), value)
        }
        Some(Source::Input { .. }) => TraceInput::literal(port, value, InputSource::UserChosen),
        _ => TraceInput::literal(port, value, InputSource::Constant),
    }
}

fn select_input_from_condition(flow: &EngineWorkflow, condition: &Source) -> Option<String> {
    let Source::Ref { node, .. } = condition else {
        return None;
    };
    let compare = flow.nodes.iter().find(|candidate| candidate.id == *node)?;
    if let NodeKind::Compare {
        op: kitx_workflow::CompareOp::IsProvided,
        left,
        ..
    } = &compare.kind
    {
        return source_input_name(left);
    }
    None
}

fn source_input_name(source: &Source) -> Option<String> {
    match source {
        Source::Input { name } => Some(name.clone()),
        _ => None,
    }
}

fn source_input_name_from_sources(sources: &[(String, Source)]) -> Option<String> {
    sources
        .iter()
        .find(|(port, _)| port.as_str() == "if_true")
        .and_then(|(_, source)| source_input_name(source))
}

fn selected_fallback(record: Option<&NodeView>) -> String {
    let Some(record) = record else {
        return "if_true".to_string();
    };
    if record
        .inputs
        .iter()
        .any(|(name, _)| name.as_str() == "if_false")
    {
        "if_false".to_string()
    } else {
        "if_true".to_string()
    }
}

fn approval_from_detail(detail: &JsonValue) -> Option<ApprovalRef> {
    let approval_id = string_field(detail, "approvalId")?;
    let outcome = match string_field(detail, "decision").as_deref() {
        Some("denied") => ApprovalOutcome::Denied,
        _ => ApprovalOutcome::Approved,
    };
    let kind = match string_field(detail, "kind").as_deref() {
        Some("install") => ApprovalKind::Install,
        Some("permission") => ApprovalKind::Permission,
        Some("model") => ApprovalKind::ModelInvocation,
        _ => ApprovalKind::SideEffect,
    };
    let scope = match string_field(detail, "scope").as_deref() {
        Some("session") => ApprovalScope::Session,
        Some("always") => ApprovalScope::Always,
        _ => ApprovalScope::Once,
    };
    let auto = detail
        .lookup("automatic")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    Some(ApprovalRef {
        approval_id,
        kind,
        outcome,
        scope,
        auto,
    })
}

fn string_field(value: &JsonValue, key: &str) -> Option<String> {
    value
        .lookup(key)
        .and_then(JsonValue::as_str)
        .map(|text| text.to_string())
}

fn u64_field(value: &JsonValue, key: &str) -> Option<u64> {
    value
        .lookup(key)
        .and_then(JsonValue::as_integer)
        .map(|number| number.max(0) as u64)
}

fn object_pairs(value: &JsonValue, key: &str) -> Vec<(String, JsonValue)> {
    match value.lookup(key) {
        Some(JsonValue::Object(pairs)) => pairs.clone(),
        _ => Vec::new(),
    }
}

fn parse_node_status(text: &str) -> Option<NodeStatus> {
    Some(match text {
        "not_executed" => NodeStatus::NotExecuted,
        "succeeded" => NodeStatus::Succeeded,
        "failed" => NodeStatus::Failed,
        "skipped" => NodeStatus::Skipped,
        "cancelled" => NodeStatus::Cancelled,
        "deadline_exceeded" => NodeStatus::DeadlineExceeded,
        "budget_exceeded" => NodeStatus::BudgetExceeded,
        _ => return None,
    })
}

fn split_capability(text: &str, default_major: u32) -> (String, u32) {
    if let Some((name, major)) = text.rsplit_once('@') {
        if let Ok(major) = major.parse::<u32>() {
            if major > 0 && !name.trim().is_empty() {
                return (name.to_string(), major);
            }
        }
    }
    (text.to_string(), default_major)
}

fn value_from_json(value: &JsonValue, redact: bool) -> (Value, bool) {
    match value {
        JsonValue::Null => (Value::Unit, false),
        JsonValue::Bool(flag) => (Value::Bool(*flag), false),
        JsonValue::Number(number) => match number.as_i64() {
            Some(integer) => (Value::Int(integer), false),
            None => (Value::Float(number.as_f64().unwrap_or(0.0)), false),
        },
        JsonValue::String(text) => {
            if redact && text.starts_with("[REDACTED") {
                (
                    Value::Redacted {
                        kind: "trace-redaction".to_string(),
                        hint: "运行记录落盘前已脱敏".to_string(),
                    },
                    true,
                )
            } else {
                (Value::Text(text.clone()), false)
            }
        }
        JsonValue::Array(items) => {
            let mut values = Vec::with_capacity(items.len());
            let mut redacted = false;
            for item in items {
                let (value, was_redacted) = value_from_json(item, redact);
                redacted |= was_redacted;
                values.push(value);
            }
            (Value::List(values), redacted)
        }
        JsonValue::Object(pairs) => {
            if let Some(resource) = resource_from_pairs(pairs) {
                return (Value::Resource(resource), false);
            }
            let mut fields = Vec::with_capacity(pairs.len());
            let mut redacted = false;
            for (name, item) in pairs {
                let (value, was_redacted) = value_from_json(item, redact);
                redacted |= was_redacted;
                fields.push((name.clone(), value));
            }
            (Value::Record(fields), redacted)
        }
    }
}

fn resource_from_pairs(pairs: &[(String, JsonValue)]) -> Option<ResourceRef> {
    let field = |name: &str| {
        pairs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    };
    let digest = field("digest")
        .and_then(JsonValue::as_str)
        .or_else(|| field("fileId").and_then(JsonValue::as_str))?;
    let media_type = field("mediaType")
        .and_then(JsonValue::as_str)
        .or_else(|| field("mime").and_then(JsonValue::as_str))
        .unwrap_or("application/octet-stream");
    let size = field("size")
        .and_then(JsonValue::as_integer)
        .map(|number| number.max(0) as u64)
        .unwrap_or(0);
    let mut resource = ResourceRef::new(digest.to_string(), size, media_type.to_string());
    if let Some(origin) = field("originNode").and_then(JsonValue::as_str) {
        resource = resource.with_origin(origin.to_string());
    }
    Some(resource)
}

// ---------------------------------------------------------------------------
// 能力索引适配（从 workflow 目录构造 harness 索引）
// ---------------------------------------------------------------------------

/// 内存能力索引：把 `kitx_workflow::CapabilitySignature` 转成 harness 的 `CapabilityCard`。
#[derive(Clone, Debug, Default)]
pub struct CatalogCapabilityIndex {
    cards: Vec<CapabilityCard>,
}

impl CatalogCapabilityIndex {
    pub fn new() -> Self {
        Self { cards: Vec::new() }
    }

    pub fn insert(&mut self, card: CapabilityCard) {
        self.cards.retain(|existing| {
            !(existing.capability == card.capability && existing.major == card.major)
        });
        self.cards.push(card);
    }

    pub fn cards(&self) -> &[CapabilityCard] {
        &self.cards
    }

    pub fn from_engine_signatures(
        signatures: impl IntoIterator<Item = CapabilitySignature>,
    ) -> Self {
        let mut index = Self::new();
        index.extend_engine_signatures(signatures);
        index
    }

    pub fn extend_engine_signatures(
        &mut self,
        signatures: impl IntoIterator<Item = CapabilitySignature>,
    ) {
        for signature in signatures {
            self.insert(card_from_engine_signature(&signature));
        }
    }
}

impl CapabilityIndex for CatalogCapabilityIndex {
    fn search(&self, query: &str, limit: usize) -> Vec<CapabilityCard> {
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|token| token.to_ascii_lowercase())
            .collect();
        let mut matched: Vec<CapabilityCard> = self
            .cards
            .iter()
            .filter(|card| {
                let text = card.searchable();
                tokens.iter().all(|token| text.contains(token))
            })
            .cloned()
            .collect();
        matched.truncate(limit);
        matched
    }

    fn card(&self, capability: &str, major: u32) -> Option<CapabilityCard> {
        self.cards
            .iter()
            .find(|card| card.capability == capability && card.major == major)
            .cloned()
    }
}

/// 引擎契约摘要 → harness CapabilityCard（类型 / 权限 / effects / revision 都保留）。
pub fn card_from_engine_signature(signature: &CapabilitySignature) -> CapabilityCard {
    let effects = signature.effects.clone();
    let mut traits = CapabilityTraits::pure();
    if effects.iter().any(|effect| effect.contains("model")) {
        traits = traits.model();
    }
    let tags: Vec<String> = signature
        .capability
        .split('.')
        .map(|part| part.to_string())
        .chain(effects.iter().cloned())
        .collect();
    CapabilityCard {
        capability: signature.capability.clone(),
        major: signature.major,
        title: signature.capability.clone(),
        summary: format!(
            "来自 workflow 目录；effects: {}；permissions: {}",
            effects.join(","),
            signature.permissions.join(",")
        ),
        tags,
        inputs: pins_from_port(&signature.request, "input"),
        outputs: pins_from_port(&signature.response, "output"),
        effects,
        permissions: signature.permissions.clone(),
        traits,
        revision: signature.contract_digest.clone().unwrap_or_default(),
    }
}

fn pins_from_port(port: &PortType, fallback: &str) -> Vec<PinSpec> {
    let fields = port.record_fields();
    if fields.is_empty() {
        if port.is_unit() {
            return Vec::new();
        }
        return vec![PinSpec::new(fallback, pin_type(port))];
    }
    fields
        .into_iter()
        .map(|field| PinSpec::new(field.name, pin_type(&field.ty)))
        .collect()
}

/// `PortType::describe()` 对 resourceRef 只给 `ResourceRef`，会丢掉媒体约束；
/// 草稿/导出需要 `ResourceRef<image/*>` 这种形状，才能与契约输入做类型检查。
fn pin_type(port: &PortType) -> String {
    if port.kind() == "resourceRef" {
        if let Some(media) = port
            .as_ktm()
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("mediaType"))
            .and_then(JsonValue::as_str)
        {
            return format!("ResourceRef<{media}>");
        }
        return "ResourceRef".to_string();
    }
    port.describe()
}

/// 按 workflow 图中出现的契约，从目录逐个 resolve 出索引（不需要目录可枚举）。
pub fn index_for_workflow(
    workflow: &EngineWorkflow,
    catalog: &dyn CapabilityCatalog,
) -> CatalogCapabilityIndex {
    let mut index = CatalogCapabilityIndex::new();
    for node in &workflow.nodes {
        if let Some(capability) = node.capability_ref() {
            if let Some(signature) = catalog.resolve(&capability.capability, capability.major) {
                index.insert(card_from_engine_signature(&signature));
            }
        }
    }
    index
}

/// 按 trace 里出现的契约构造索引（只有 run 文件、没有 workflow 文件时用）。
pub fn index_for_trace(trace: &Trace, catalog: &dyn CapabilityCatalog) -> CatalogCapabilityIndex {
    let mut index = CatalogCapabilityIndex::new();
    for span in &trace.spans {
        if let Some(capability) = &span.capability {
            if let Some(signature) = catalog.resolve(&capability.capability, capability.major) {
                index.insert(card_from_engine_signature(&signature));
            }
        }
    }
    index
}
