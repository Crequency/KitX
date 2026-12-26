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

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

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
/// Agent Trace 聚合文档 / 聚合信封的 kind（`kitx_agent_runtime::observability`）。
pub const AGENT_TRACE_ENVELOPE_KIND: &str = "agent.trace";
/// 统一 Trace 信封的 schema id。
pub const TRACE_SCHEMA_ID: &str = "kitx.trace/v1";
/// 统一 Trace 信封的 schema version。
pub const TRACE_SCHEMA_VERSION: u32 = 1;
/// 单次 Trace 导入输入文本的默认字节上限（fail-closed）。
pub const DEFAULT_MAX_TRACE_BYTES: usize = 8 * 1024 * 1024;
/// 单次 Trace 导入的默认事件上限（fail-closed）。
pub const DEFAULT_MAX_TRACE_EVENTS: usize = 2_000;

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
    /// 安全上限：输入总字节数超过即拒绝导入（fail-closed）。
    pub max_trace_bytes: usize,
    /// 安全上限：Agent Trace 事件数超过即拒绝导入（fail-closed）。
    pub max_trace_events: usize,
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
            max_trace_bytes: DEFAULT_MAX_TRACE_BYTES,
            max_trace_events: DEFAULT_MAX_TRACE_EVENTS,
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
    InvalidJson {
        detail: String,
    },
    UnsupportedSchema {
        schema: String,
    },
    MissingRunEnvelope,
    MissingRunId,
    EmptyRun,
    TooManyNodes {
        found: usize,
        limit: usize,
    },
    UnknownStatus {
        status: String,
        node_id: String,
    },
    /// Agent Trace 缺少必需字段（fail-closed）。
    MissingField {
        field: String,
    },
    /// Agent Trace 里出现无法识别的事件 kind（fail-closed）。
    UnsupportedEventKind {
        kind: String,
    },
    /// 同一个 JSONL 流里混用了 workflow.run 与 agent.trace 信封。
    MixedTraceKinds,
    /// 输入总字节数超过导入上限。
    InputTooLarge {
        bytes: usize,
        limit: usize,
    },
    /// Agent Trace 事件数超过导入上限。
    TooManyEvents {
        found: usize,
        limit: usize,
    },
    /// 没有匹配 ToolCallStarted 的孤立成功 ToolCallFinished。
    OrphanToolCallFinished {
        invocation_id: String,
    },
    /// 审批状态冲突（同一审批同时拒批/批准或被重复解析）。
    ApprovalConflict {
        detail: String,
    },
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
            ImportError::MissingField { field } => {
                format!("Agent Trace 缺少必需字段：{field}")
            }
            ImportError::UnsupportedEventKind { kind } => {
                format!("不支持的 Agent Trace 事件 kind：{kind}")
            }
            ImportError::MixedTraceKinds => {
                "JSONL 流不能同时混合 workflow.run 与 agent.trace 信封".to_string()
            }
            ImportError::InputTooLarge { bytes, limit } => {
                format!("Trace 输入有 {bytes} 字节，超过导入上限 {limit}")
            }
            ImportError::TooManyEvents { found, limit } => {
                format!("Agent Trace 有 {found} 个事件，超过导入上限 {limit}")
            }
            ImportError::OrphanToolCallFinished { invocation_id } => {
                format!("ToolCallFinished({invocation_id}) 没有匹配的 ToolCallStarted")
            }
            ImportError::ApprovalConflict { detail } => {
                format!("Agent Trace 审批状态冲突：{detail}")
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

/// 从 `--trace-out` 的 JSONL 导入：优先取 `kind = workflow.run` 的 envelope payload（既有路径不变）；
/// 若没有 workflow.run 信封，则识别 `kind = agent.trace`（聚合文档 / 聚合信封）或逐事件
/// `kitx.trace/v1` 信封，按 Agent Trace 导入。
pub fn import_trace_jsonl(
    text: &str,
    workflow: Option<&EngineWorkflow>,
    options: &ImportOptions,
) -> Result<ImportedRun, ImportError> {
    let mut run_payload: Option<JsonValue> = None;
    let mut agent_doc: Option<JsonValue> = None;
    let mut agent_envelopes: Vec<AgentEventEnvelope> = Vec::new();
    let mut agent_trace_id: Option<String> = None;
    let mut saw_agent_content = false;
    let mut saw_workflow_run = false;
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
        let kind = envelope
            .lookup("kind")
            .and_then(JsonValue::as_str)
            .map(str::to_string);
        match kind.as_deref() {
            Some(WORKFLOW_RUN_ENVELOPE_KIND) => {
                if saw_agent_content {
                    return Err(ImportError::MixedTraceKinds);
                }
                // 即使缺少 payload 也标记已见 workflow.run，防止后续 agent 事件混流。
                saw_workflow_run = true;
                // 与 origin/dev=main 保持一致：纯 workflow.run JSONL 只取首个信封载荷，
                // 重复的 workflow.run 信封不报错（不改变既有路径语义）。
                if run_payload.is_none() {
                    run_payload = envelope.lookup("payload").cloned();
                }
            }
            Some(AGENT_TRACE_ENVELOPE_KIND) => {
                // 一旦进入 agent.trace 分支立刻做字节上限检查（早退）；
                // 纯 workflow.run 路径不会走到这里，不新增大小限制。
                check_input_size(text, options)?;
                if saw_workflow_run || run_payload.is_some() {
                    return Err(ImportError::MixedTraceKinds);
                }
                if agent_doc.is_some() || !agent_envelopes.is_empty() {
                    return Err(ImportError::MixedTraceKinds);
                }
                saw_agent_content = true;
                agent_doc = Some(envelope);
            }
            Some(event_kind) if is_known_agent_event_kind(event_kind) => {
                check_input_size(text, options)?;
                if saw_workflow_run || run_payload.is_some() || agent_doc.is_some() {
                    return Err(ImportError::MixedTraceKinds);
                }
                saw_agent_content = true;
                let parsed = agent_envelope_from_trace_envelope(&envelope)?;
                record_stream_trace_id(&mut agent_trace_id, parsed.trace_id.as_deref())?;
                push_agent_envelope(&mut agent_envelopes, parsed, options)?;
            }
            _ => {}
        }
    }
    if (run_payload.is_some() || saw_workflow_run) && saw_agent_content {
        return Err(ImportError::MixedTraceKinds);
    }
    if let Some(payload) = run_payload {
        let view = view_from_json(&payload)?;
        return build(&view, workflow, options);
    }
    if let Some(doc) = agent_doc {
        check_input_size(text, options)?;
        return import_agent_trace_value(&doc, options);
    }
    if !agent_envelopes.is_empty() {
        check_input_size(text, options)?;
        let trace_id = agent_trace_id
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ImportError::MissingField {
                field: "traceId".to_string(),
            })?;
        return build_agent_trace(&agent_envelopes, trace_id, options);
    }
    Err(ImportError::MissingRunEnvelope)
}

/// 从 Agent run 的脱敏 `kitx.trace/v1` 文档（`kind = agent.trace`）导入为 harness [`Trace`]。
///
/// 支持两种既有形状：
/// - `agent_trace_envelopes_document`：`{schema, schemaVersion, traceId, kind:"agent.trace", envelopes:[...]}`；
/// - `trace_log_envelope` 聚合信封：`{schema, kind:"agent.trace", payload:{traceId, events:[...]}}`。
///
/// 脱敏占位（`[REDACTED…]` / `Value::Redacted` 标记）一律映射为 [`Value::Redacted`]，
/// 绝不作为真实字符串字面量进入草稿；后续 `WorkflowDraft::confirm` 门禁会阻塞含 Redacted 参数的草稿。
pub fn import_agent_trace_json(
    text: &str,
    options: &ImportOptions,
) -> Result<ImportedRun, ImportError> {
    check_input_size(text, options)?;
    let value = parse_json(text).map_err(|error| ImportError::InvalidJson {
        detail: format!("{error:?}"),
    })?;
    import_agent_trace_value(&value, options)
}

/// 从 Agent `kitx.trace/v1` 信封 JSONL 导入：支持单行 `agent.trace` 聚合文档/信封，
/// 也支持 `write_trace_log_jsonl` 写出的逐事件信封（每条 `TraceEvent` 一个 envelope）。
///
/// 全流扫描：不忽略尾部损坏/截断行；拒绝混合 workflow.run；拒绝同一流内不一致 traceId；
/// 输入超过字节上限或事件数超过上限时 fail-closed。
pub fn import_agent_trace_jsonl(
    text: &str,
    options: &ImportOptions,
) -> Result<ImportedRun, ImportError> {
    check_input_size(text, options)?;
    let mut agent_envelopes: Vec<AgentEventEnvelope> = Vec::new();
    let mut trace_id: Option<String> = None;
    let mut agent_doc: Option<JsonValue> = None;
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
        let kind = string_field(&envelope, "kind")
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ImportError::MissingField {
                field: "kind".to_string(),
            })?;
        if kind == WORKFLOW_RUN_ENVELOPE_KIND {
            return Err(ImportError::MixedTraceKinds);
        }
        if kind == AGENT_TRACE_ENVELOPE_KIND {
            if agent_doc.is_some() || !agent_envelopes.is_empty() {
                return Err(ImportError::MixedTraceKinds);
            }
            agent_doc = Some(envelope);
            continue;
        }
        if agent_doc.is_some() {
            return Err(ImportError::MixedTraceKinds);
        }
        let parsed = agent_envelope_from_trace_envelope(&envelope)?;
        record_stream_trace_id(&mut trace_id, parsed.trace_id.as_deref())?;
        push_agent_envelope(&mut agent_envelopes, parsed, options)?;
    }
    if let Some(doc) = agent_doc {
        return import_agent_trace_value(&doc, options);
    }
    if agent_envelopes.is_empty() {
        return Err(ImportError::EmptyRun);
    }
    let trace_id = trace_id
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ImportError::MissingField {
            field: "traceId".to_string(),
        })?;
    build_agent_trace(&agent_envelopes, trace_id, options)
}

fn check_input_size(text: &str, options: &ImportOptions) -> Result<(), ImportError> {
    if text.len() > options.max_trace_bytes {
        return Err(ImportError::InputTooLarge {
            bytes: text.len(),
            limit: options.max_trace_bytes,
        });
    }
    Ok(())
}

fn record_stream_trace_id(
    existing: &mut Option<String>,
    incoming: Option<&str>,
) -> Result<(), ImportError> {
    let Some(incoming) = incoming.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    if let Some(existing) = existing {
        if existing != incoming {
            return Err(ImportError::InvalidJson {
                detail: format!(
                    "JSONL 中 Agent Trace 事件 traceId 不一致：{existing} vs {incoming}"
                ),
            });
        }
    } else {
        *existing = Some(incoming.to_string());
    }
    Ok(())
}

fn push_agent_envelope(
    envelopes: &mut Vec<AgentEventEnvelope>,
    envelope: AgentEventEnvelope,
    options: &ImportOptions,
) -> Result<(), ImportError> {
    let found = envelopes.len().saturating_add(1);
    if found > options.max_trace_events {
        return Err(ImportError::TooManyEvents {
            found,
            limit: options.max_trace_events,
        });
    }
    envelopes.push(envelope);
    Ok(())
}

#[derive(Clone, Debug)]
struct AgentEventEnvelope {
    kind: String,
    at_ms: u64,
    /// 共享同一流级 traceId 字符串，避免逐事件克隆长 traceId 放大内存。
    trace_id: Option<Arc<str>>,
    payload: JsonValue,
}

fn is_known_agent_event_kind(kind: &str) -> bool {
    matches!(
        kind,
        "goal_accepted"
            | "capability_search"
            | "model_turn"
            | "policy_evaluated"
            | "approval_requested"
            | "approval_resolved"
            | "question_asked"
            | "question_answered"
            | "capability_gap"
            | "host_action_requested"
            | "host_action_result"
            | "tool_call_started"
            | "tool_call_finished"
            | "observation"
            | "limit_reached"
            | "cancellation_requested"
            | "run_finished"
    )
}

fn required_timestamp(value: &JsonValue, key: &str, field: &str) -> Result<u64, ImportError> {
    match value.lookup(key).and_then(JsonValue::as_integer) {
        Some(number) => u64::try_from(number).map_err(|_| ImportError::MissingField {
            field: field.to_string(),
        }),
        None => Err(ImportError::MissingField {
            field: field.to_string(),
        }),
    }
}

fn check_schema_and_version(
    value: &JsonValue,
    require_schema: bool,
    field_prefix: &str,
) -> Result<(), ImportError> {
    match string_field(value, "schema") {
        Some(schema) if schema == TRACE_SCHEMA_ID => {}
        Some(schema) => return Err(ImportError::UnsupportedSchema { schema }),
        None if require_schema => {
            return Err(ImportError::MissingField {
                field: format!("{field_prefix}schema"),
            })
        }
        None => {}
    }
    if let Some(version) = value.lookup("schemaVersion") {
        match version.as_integer() {
            Some(version) if version == i128::from(TRACE_SCHEMA_VERSION) => {}
            _ => {
                return Err(ImportError::InvalidJson {
                    detail: format!(
                        "{field_prefix}schemaVersion 无效（期望 {TRACE_SCHEMA_VERSION}）"
                    ),
                })
            }
        }
    }
    Ok(())
}

fn agent_envelope_from_document_item(value: &JsonValue) -> Result<AgentEventEnvelope, ImportError> {
    check_schema_and_version(value, true, "envelopes[].")?;
    let kind = string_field(value, "kind")
        .filter(|kind| !kind.trim().is_empty())
        .ok_or_else(|| ImportError::MissingField {
            field: "envelopes[].kind".to_string(),
        })?;
    if !is_known_agent_event_kind(&kind) {
        return Err(ImportError::UnsupportedEventKind { kind });
    }
    let at_ms = required_timestamp(value, "atMs", "envelopes[].atMs")?;
    let payload = match value.lookup("payload") {
        Some(JsonValue::Object(_)) => value.lookup("payload").cloned().unwrap_or(JsonValue::Null),
        _ => {
            return Err(ImportError::MissingField {
                field: "envelopes[].payload".to_string(),
            })
        }
    };
    Ok(AgentEventEnvelope {
        kind,
        at_ms,
        trace_id: string_field(value, "traceId").map(Arc::<str>::from),
        payload,
    })
}

fn agent_envelope_from_trace_envelope(
    value: &JsonValue,
) -> Result<AgentEventEnvelope, ImportError> {
    check_schema_and_version(value, false, "")?;
    let kind = string_field(value, "kind")
        .filter(|kind| !kind.trim().is_empty())
        .ok_or_else(|| ImportError::MissingField {
            field: "kind".to_string(),
        })?;
    if !is_known_agent_event_kind(&kind) {
        return Err(ImportError::UnsupportedEventKind { kind });
    }
    let at_ms = required_timestamp(value, "atMs", "atMs")?;
    let payload = match value.lookup("payload") {
        Some(JsonValue::Object(_)) => value.lookup("payload").cloned().unwrap_or(JsonValue::Null),
        _ => {
            return Err(ImportError::MissingField {
                field: "payload".to_string(),
            })
        }
    };
    Ok(AgentEventEnvelope {
        kind,
        at_ms,
        trace_id: string_field(value, "traceId").map(Arc::<str>::from),
        payload,
    })
}

fn import_agent_trace_value(
    value: &JsonValue,
    options: &ImportOptions,
) -> Result<ImportedRun, ImportError> {
    if value.as_object().is_none() {
        return Err(ImportError::InvalidJson {
            detail: "agent.trace 顶层必须是 JSON 对象".to_string(),
        });
    }
    check_schema_and_version(value, true, "")?;
    let kind = string_field(value, "kind")
        .filter(|kind| !kind.trim().is_empty())
        .ok_or_else(|| ImportError::MissingField {
            field: "kind".to_string(),
        })?;
    if kind != AGENT_TRACE_ENVELOPE_KIND {
        return Err(ImportError::UnsupportedEventKind { kind });
    }
    if let Some(envelopes_value) = value.lookup("envelopes") {
        let items = envelopes_value
            .as_array()
            .ok_or_else(|| ImportError::MissingField {
                field: "envelopes".to_string(),
            })?;
        let trace_id = string_field(value, "traceId")
            .filter(|trace_id| !trace_id.trim().is_empty())
            .ok_or_else(|| ImportError::MissingField {
                field: "traceId".to_string(),
            })?;
        let mut envelopes = Vec::with_capacity(items.len());
        for item in items {
            envelopes.push(agent_envelope_from_document_item(item)?);
        }
        if envelopes.is_empty() {
            return Err(ImportError::EmptyRun);
        }
        return build_agent_trace(&envelopes, trace_id, options);
    }
    if let Some(payload_value) = value.lookup("payload") {
        if payload_value.as_object().is_none() {
            return Err(ImportError::MissingField {
                field: "payload".to_string(),
            });
        }
        let trace_id = string_field(payload_value, "traceId")
            .or_else(|| string_field(value, "traceId"))
            .filter(|trace_id| !trace_id.trim().is_empty())
            .ok_or_else(|| ImportError::MissingField {
                field: "traceId".to_string(),
            })?;
        let events = payload_value
            .lookup("events")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| ImportError::MissingField {
                field: "payload.events".to_string(),
            })?;
        let mut envelopes = Vec::with_capacity(events.len());
        let trace_id_arc: Arc<str> = Arc::from(trace_id.as_str());
        for event in events {
            let kind = string_field(event, "kind")
                .filter(|kind| !kind.trim().is_empty())
                .ok_or_else(|| ImportError::MissingField {
                    field: "payload.events[].kind".to_string(),
                })?;
            if !is_known_agent_event_kind(&kind) {
                return Err(ImportError::UnsupportedEventKind { kind });
            }
            let at_ms = required_timestamp(event, "atMs", "payload.events[].atMs")?;
            envelopes.push(AgentEventEnvelope {
                kind,
                at_ms,
                trace_id: Some(Arc::clone(&trace_id_arc)),
                payload: event.clone(),
            });
        }
        if envelopes.is_empty() {
            return Err(ImportError::EmptyRun);
        }
        return build_agent_trace(&envelopes, trace_id, options);
    }
    Err(ImportError::MissingField {
        field: "envelopes".to_string(),
    })
}

struct PendingToolStart {
    input: JsonValue,
    at_ms: u64,
    approval_id: Option<String>,
    input_digest: Option<String>,
}

/// 审批关联键：真实 Agent 按 `ActionKey(capability + input/effects digest)` 记忆；
/// 真实 `tool_call_started/finished` 只带 capability+input（脱敏后仍带 inputDigest），
/// 所以隐式关联用 capability + inputDigest。旧/合成 trace 的 approval action 没有 input
/// 字段时退化为 capability 级（`input_digest: None`），保持既有导入兼容。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ApprovalActionKey {
    capability_key: String,
    input_digest: Option<String>,
}

impl ApprovalActionKey {
    fn legacy(capability_key: &str) -> Self {
        Self {
            capability_key: capability_key.to_string(),
            input_digest: None,
        }
    }
}

#[derive(Clone)]
struct ResolvedApprovalRecord {
    approval: ApprovalRef,
    capability_key: Option<String>,
    action_key: Option<ApprovalActionKey>,
    consumed: bool,
}

#[derive(Default)]
struct ApprovalState {
    pending_approvals: HashMap<String, PendingApproval>,
    resolved_approvals: HashMap<ApprovalActionKey, VecDeque<ApprovalRef>>,
    resolved_approvals_by_id: HashMap<String, ResolvedApprovalRecord>,
    resolved_approval_outcomes: HashMap<String, ApprovalOutcome>,
    remembered_approvals: HashMap<ApprovalActionKey, ApprovalRef>,
    pending_denied_approvals: HashMap<ApprovalActionKey, ApprovalRef>,
    consumed_invocations: HashSet<String>,
}

#[derive(Clone)]
struct PendingApproval {
    capability_key: Option<String>,
    action_key: Option<ApprovalActionKey>,
    action_class: Option<String>,
    requested_at_ms: u64,
}

fn agent_json_digest(value: &JsonValue) -> String {
    match kitx_workflow::kitx_standard::kcj::document_digest(value) {
        Ok(digest) => digest,
        Err(_) => format!(
            "sha256:{}",
            kitx_workflow::kitx_standard::sha256::sha256_hex(
                kitx_workflow::kitx_standard::json::to_json_string(value).as_bytes()
            )
        ),
    }
}

fn approval_action_key(capability_key: &str, action: &JsonValue) -> ApprovalActionKey {
    let input_digest = string_field(action, "inputDigest")
        .filter(|value| !value.trim().is_empty())
        .or_else(|| action.lookup("input").map(agent_json_digest));
    ApprovalActionKey {
        capability_key: capability_key.to_string(),
        input_digest,
    }
}

fn tool_call_input_digest(payload: &JsonValue) -> Option<String> {
    string_field(payload, "inputDigest")
        .filter(|value| !value.trim().is_empty())
        .or_else(|| payload.lookup("input").map(agent_json_digest))
}

fn approval_lookup_keys(action_key: &ApprovalActionKey) -> Vec<ApprovalActionKey> {
    let mut keys = vec![action_key.clone()];
    if action_key.input_digest.is_some() {
        keys.push(ApprovalActionKey::legacy(&action_key.capability_key));
    }
    keys
}

fn pending_denied_for_call(
    state: &ApprovalState,
    action_key: &ApprovalActionKey,
) -> Option<ApprovalRef> {
    for key in approval_lookup_keys(action_key) {
        if let Some(denied) = state.pending_denied_approvals.get(&key) {
            return Some(denied.clone());
        }
    }
    // 调用没有 input/inputDigest（targetless）时不能借 action 级拒绝绕过：同 capability
    // 任一 Denied 都保守阻断；有 inputDigest 时只匹配同 action（及旧 capability 级记录）。
    if action_key.input_digest.is_none() {
        return state
            .pending_denied_approvals
            .iter()
            .find(|(key, _)| key.capability_key == action_key.capability_key)
            .map(|(_, denied)| denied.clone());
    }
    None
}

fn approval_kind_from_class(class: Option<&str>) -> ApprovalKind {
    match class {
        Some(value) if value.contains("install") => ApprovalKind::Install,
        Some(value) if value.contains("permission") || value.contains("grant") => {
            ApprovalKind::Permission
        }
        Some(value) if value.contains("model") => ApprovalKind::ModelInvocation,
        _ => ApprovalKind::SideEffect,
    }
}

fn build_agent_trace(
    envelopes: &[AgentEventEnvelope],
    trace_id: String,
    options: &ImportOptions,
) -> Result<ImportedRun, ImportError> {
    if trace_id.trim().is_empty() {
        return Err(ImportError::MissingField {
            field: "traceId".to_string(),
        });
    }
    if envelopes.len() > options.max_trace_events {
        return Err(ImportError::TooManyEvents {
            found: envelopes.len(),
            limit: options.max_trace_events,
        });
    }
    for envelope in envelopes {
        if let Some(incoming) = envelope
            .trace_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            if incoming != trace_id {
                return Err(ImportError::InvalidJson {
                    detail: format!("Agent Trace 事件 traceId 不一致：{trace_id} vs {incoming}"),
                });
            }
        }
    }
    let finished_calls = envelopes
        .iter()
        .filter(|envelope| envelope.kind == "tool_call_finished")
        .count();
    if finished_calls > options.max_nodes {
        return Err(ImportError::TooManyNodes {
            found: finished_calls,
            limit: options.max_nodes,
        });
    }
    let started_ms = envelopes
        .iter()
        .map(|envelope| envelope.at_ms)
        .min()
        .unwrap_or(0);
    let ended_ms = envelopes
        .iter()
        .map(|envelope| envelope.at_ms)
        .max()
        .unwrap_or(started_ms);
    let mut run_summary: Option<String> = None;
    for envelope in envelopes {
        if envelope.kind == "run_finished" {
            if let Some(summary) = string_field(&envelope.payload, "summary") {
                if !summary.trim().is_empty() {
                    run_summary = Some(summary);
                }
            }
        }
    }
    let intent = options
        .intent
        .clone()
        .or(run_summary)
        .unwrap_or_else(|| format!("agent trace {trace_id}"));
    let session_id = options
        .session_id
        .clone()
        .unwrap_or_else(|| format!("agent:{trace_id}"));
    let mut trace = Trace::new(trace_id.clone(), session_id, intent, started_ms);
    trace.ended_ms = ended_ms.max(started_ms);

    let mut warnings: Vec<String> = Vec::new();
    let mut pending_starts: HashMap<String, VecDeque<PendingToolStart>> = HashMap::new();
    let mut approval_state = ApprovalState::default();
    let mut capability_spans = 0usize;
    let mut approvals = 0usize;
    let mut redacted_values = 0usize;
    let mut event_seq = 0usize;

    for envelope in envelopes {
        event_seq += 1;
        match envelope.kind.as_str() {
            "tool_call_started" => {
                let capability = string_field(&envelope.payload, "capability")
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| ImportError::MissingField {
                        field: "tool_call_started.capability".to_string(),
                    })?;
                let input = envelope
                    .payload
                    .lookup("input")
                    .cloned()
                    .unwrap_or(JsonValue::Null);
                let approval_id = string_field(&envelope.payload, "approvalId")
                    .filter(|value| !value.trim().is_empty());
                let input_digest = tool_call_input_digest(&envelope.payload);
                pending_starts
                    .entry(capability)
                    .or_default()
                    .push_back(PendingToolStart {
                        input,
                        at_ms: envelope.at_ms,
                        approval_id,
                        input_digest,
                    });
            }
            "tool_call_finished" => {
                let (span, redacted) = agent_tool_span(
                    envelope,
                    &mut pending_starts,
                    &mut approval_state,
                    options,
                    &mut warnings,
                )?;
                redacted_values += redacted;
                capability_spans += 1;
                trace.record(span);
            }
            "approval_requested" => {
                let request = envelope
                    .payload
                    .lookup("request")
                    .filter(|request| request.as_object().is_some())
                    .ok_or_else(|| ImportError::MissingField {
                        field: "approval_requested.request".to_string(),
                    })?;
                let approval_id = string_field(request, "approvalId")
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| ImportError::MissingField {
                        field: "approval_requested.request.approvalId".to_string(),
                    })?;
                let action = request
                    .lookup("action")
                    .filter(|action| action.as_object().is_some())
                    .ok_or_else(|| ImportError::MissingField {
                        field: "approval_requested.request.action".to_string(),
                    })?;
                let capability_key = action.lookup("capability").and_then(|capability| {
                    let id = capability.lookup("id").and_then(JsonValue::as_str)?;
                    let major = capability.lookup("major").and_then(JsonValue::as_integer)?;
                    let raw = format!("{id}@{major}");
                    Some(normalize_capability_key(&raw, options.default_major))
                });
                let action_class = string_field(action, "class");
                let action_key = capability_key
                    .as_deref()
                    .map(|capability_key| approval_action_key(capability_key, action));
                let requested_at_ms = u64_field(request, "requestedAtMs").unwrap_or(envelope.at_ms);
                if approval_state.pending_approvals.contains_key(&approval_id)
                    || approval_state
                        .resolved_approval_outcomes
                        .contains_key(&approval_id)
                {
                    return Err(ImportError::ApprovalConflict {
                        detail: format!("审批 {approval_id} 被重复请求"),
                    });
                }
                approval_state.pending_approvals.insert(
                    approval_id,
                    PendingApproval {
                        capability_key,
                        action_key,
                        action_class,
                        requested_at_ms,
                    },
                );
            }
            "approval_resolved" => {
                let approval_id = string_field(&envelope.payload, "approvalId")
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| ImportError::MissingField {
                        field: "approval_resolved.approvalId".to_string(),
                    })?;
                let approved = envelope
                    .payload
                    .lookup("approved")
                    .and_then(JsonValue::as_bool)
                    .ok_or_else(|| ImportError::MissingField {
                        field: "approval_resolved.approved".to_string(),
                    })?;
                let scope = match string_field(&envelope.payload, "scope").as_deref() {
                    Some("session") => ApprovalScope::Session,
                    Some("always") => ApprovalScope::Always,
                    _ => ApprovalScope::Once,
                };
                let outcome = if approved {
                    ApprovalOutcome::Approved
                } else {
                    ApprovalOutcome::Denied
                };
                if let Some(previous) = approval_state.resolved_approval_outcomes.get(&approval_id)
                {
                    let detail = if previous != &outcome {
                        format!("同一审批 {approval_id} 同时出现拒批与批准")
                    } else {
                        format!("同一审批 {approval_id} 被重复解析")
                    };
                    return Err(ImportError::ApprovalConflict { detail });
                }
                approval_state
                    .resolved_approval_outcomes
                    .insert(approval_id.clone(), outcome);
                let pending = approval_state.pending_approvals.remove(&approval_id);
                let capability_key = pending
                    .as_ref()
                    .and_then(|entry| entry.capability_key.clone());
                let action_key = pending.as_ref().and_then(|entry| entry.action_key.clone());
                let kind = approval_kind_from_class(
                    pending
                        .as_ref()
                        .and_then(|entry| entry.action_class.as_deref()),
                );
                let approval = ApprovalRef {
                    approval_id: approval_id.clone(),
                    kind,
                    outcome,
                    scope,
                    auto: false,
                };
                let requested_at = pending
                    .as_ref()
                    .map(|entry| entry.requested_at_ms)
                    .unwrap_or(envelope.at_ms);
                let started = requested_at.min(envelope.at_ms);
                let mut span = Span::new(
                    format!("approval:{approval_id}"),
                    SpanKind::Approval,
                    Origin::AgentPlanned,
                    started,
                );
                span.ended_ms = envelope.at_ms.max(started);
                span.status = if approved {
                    SpanStatus::Succeeded
                } else {
                    SpanStatus::Denied
                };
                span.approval = Some(approval.clone());
                approval_state.resolved_approvals_by_id.insert(
                    approval_id.clone(),
                    ResolvedApprovalRecord {
                        approval: approval.clone(),
                        capability_key: capability_key.clone(),
                        action_key: action_key.clone(),
                        consumed: false,
                    },
                );
                match outcome {
                    ApprovalOutcome::Approved => {
                        if let Some(action_key) = action_key {
                            approval_state.pending_denied_approvals.remove(&action_key);
                            if matches!(scope, ApprovalScope::Session | ApprovalScope::Always) {
                                approval_state
                                    .remembered_approvals
                                    .insert(action_key.clone(), approval.clone());
                            }
                            approval_state
                                .resolved_approvals
                                .entry(action_key)
                                .or_default()
                                .push_back(approval);
                        }
                    }
                    ApprovalOutcome::Denied => {
                        if let Some(action_key) = action_key {
                            // 新的拒批只清除**同一 action** 的旧 Always/Session 记忆与旧待消费
                            // Approved 队列，并让同一 action 的旧已批准显式记录失效；同 capability
                            // 不同 input 的批准不受影响（Agent 按 ActionKey 记忆）。
                            // 同时清掉无 input 的旧 capability 级记录（保守兼容旧 trace）。
                            let mut clear_keys = vec![action_key.clone()];
                            if action_key.input_digest.is_some() {
                                clear_keys
                                    .push(ApprovalActionKey::legacy(&action_key.capability_key));
                            }
                            for key in &clear_keys {
                                approval_state.remembered_approvals.remove(key);
                                approval_state.resolved_approvals.remove(key);
                            }
                            approval_state
                                .resolved_approvals_by_id
                                .retain(|_id, record| {
                                    !(record
                                        .action_key
                                        .as_ref()
                                        .map(|key| clear_keys.contains(key))
                                        .unwrap_or(false)
                                        && record.approval.outcome == ApprovalOutcome::Approved)
                                });
                            approval_state
                                .pending_denied_approvals
                                .insert(action_key, approval);
                        }
                    }
                    ApprovalOutcome::Blocked => {}
                }
                approvals += 1;
                trace.record(span);
            }
            "policy_evaluated" => {
                let verdict = string_field(&envelope.payload, "verdict").ok_or_else(|| {
                    ImportError::MissingField {
                        field: "policy_evaluated.verdict".to_string(),
                    }
                })?;
                let action = string_field(&envelope.payload, "action").unwrap_or_default();
                let level = string_field(&envelope.payload, "level").unwrap_or_default();
                let source = string_field(&envelope.payload, "source").unwrap_or_default();
                let mut span = Span::new(
                    format!("policy:{event_seq}"),
                    SpanKind::Note,
                    Origin::AgentPlanned,
                    envelope.at_ms,
                );
                span.ended_ms = envelope.at_ms;
                span.status = if verdict.contains("deny") || verdict.contains("block") {
                    SpanStatus::Denied
                } else {
                    SpanStatus::Succeeded
                };
                span.notes.push(format!(
                    "策略判定：action={action} level={level} verdict={verdict} source={source}"
                ));
                trace.record(span);
            }
            "model_turn" => {
                let mut span = Span::new(
                    format!("model-turn:{event_seq}"),
                    SpanKind::ModelCall,
                    Origin::AgentPlanned,
                    envelope.at_ms,
                );
                span.ended_ms = envelope.at_ms;
                match string_field(&envelope.payload, "purpose") {
                    Some(purpose) => span.notes.push(format!(
                        "模型轮次（仅元信息，不进入草稿）：purpose={purpose}"
                    )),
                    None => span
                        .notes
                        .push("模型轮次（仅元信息，不进入草稿）".to_string()),
                }
                trace.record(span);
            }
            "run_finished" => {
                let status = string_field(&envelope.payload, "status").ok_or_else(|| {
                    ImportError::MissingField {
                        field: "run_finished.status".to_string(),
                    }
                })?;
                let span_status = match status.as_str() {
                    "completed" | "succeeded" => SpanStatus::Succeeded,
                    "cancelled" => SpanStatus::Cancelled,
                    "blocked" | "blocked_by_policy" => SpanStatus::Denied,
                    _ => SpanStatus::Failed,
                };
                let mut span = Span::new(
                    format!("run:finished:{event_seq}"),
                    SpanKind::Note,
                    Origin::AgentPlanned,
                    envelope.at_ms,
                );
                span.ended_ms = envelope.at_ms;
                span.status = span_status;
                let steps = u64_field(&envelope.payload, "steps").unwrap_or(0);
                let tool_calls = u64_field(&envelope.payload, "toolCalls").unwrap_or(0);
                let model_calls = u64_field(&envelope.payload, "modelCalls").unwrap_or(0);
                let cost_units = u64_field(&envelope.payload, "costUnits").unwrap_or(0);
                span.notes.push(format!(
                    "运行结束：{status}（steps={steps} toolCalls={tool_calls} modelCalls={model_calls} costUnits={cost_units}）"
                ));
                trace.record(span);
            }
            "goal_accepted"
            | "capability_search"
            | "question_asked"
            | "question_answered"
            | "capability_gap"
            | "host_action_requested"
            | "host_action_result"
            | "observation"
            | "limit_reached"
            | "cancellation_requested" => {}
            other => {
                return Err(ImportError::UnsupportedEventKind {
                    kind: other.to_string(),
                })
            }
        }
    }

    for (approval_id, pending) in approval_state.pending_approvals {
        let approval = ApprovalRef {
            approval_id: approval_id.clone(),
            kind: approval_kind_from_class(pending.action_class.as_deref()),
            outcome: ApprovalOutcome::Blocked,
            scope: ApprovalScope::Once,
            auto: false,
        };
        let mut span = Span::new(
            format!("approval:{approval_id}"),
            SpanKind::Approval,
            Origin::AgentPlanned,
            pending.requested_at_ms,
        );
        span.ended_ms = pending.requested_at_ms;
        span.status = SpanStatus::Skipped;
        span.approval = Some(approval);
        span.notes
            .push("审批请求未落定（没有 approval_resolved）".to_string());
        approvals += 1;
        trace.record(span);
    }

    if trace.spans.is_empty() {
        return Err(ImportError::EmptyRun);
    }
    if redacted_values > 0 {
        warnings.push(format!(
            "{redacted_values} 个输入/输出值在 Agent Trace 里已是脱敏占位，草稿中记为已脱敏"
        ));
    }
    trace.spans.sort_by_key(|span| span.started_ms);
    let spans = trace.spans.len();
    let report = ImportReport {
        run_id: trace_id.clone(),
        trace_id: trace.trace_id.clone(),
        workflow_id: "agent".to_string(),
        nodes: capability_spans,
        spans,
        capability_spans,
        control_spans: 0,
        skipped_nodes: 0,
        approvals,
        redacted_values,
        warnings,
    };
    Ok(ImportedRun { trace, report })
}

fn agent_tool_span(
    envelope: &AgentEventEnvelope,
    pending_starts: &mut HashMap<String, VecDeque<PendingToolStart>>,
    approval_state: &mut ApprovalState,
    options: &ImportOptions,
    warnings: &mut Vec<String>,
) -> Result<(Span, usize), ImportError> {
    let payload = &envelope.payload;
    let invocation_id = string_field(payload, "invocationId")
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ImportError::MissingField {
            field: "tool_call_finished.invocationId".to_string(),
        })?;
    let capability_target = string_field(payload, "capability")
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ImportError::MissingField {
            field: "tool_call_finished.capability".to_string(),
        })?;
    let status_text = string_field(payload, "status")
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ImportError::MissingField {
            field: "tool_call_finished.status".to_string(),
        })?;
    let status = match status_text.as_str() {
        "succeeded" => SpanStatus::Succeeded,
        "failed" | "timed_out" | "unknown" => SpanStatus::Failed,
        "cancelled" => SpanStatus::Cancelled,
        other => {
            return Err(ImportError::UnknownStatus {
                status: other.to_string(),
                node_id: invocation_id,
            })
        }
    };
    let duration_ms = u64_field(payload, "durationMs").unwrap_or(0);
    let ended_ms = envelope.at_ms;
    let pending = pending_starts
        .get_mut(&capability_target)
        .and_then(|queue| queue.pop_front());
    if pending.is_none() && status == SpanStatus::Succeeded {
        return Err(ImportError::OrphanToolCallFinished { invocation_id });
    }
    let finished_approval_id =
        string_field(payload, "approvalId").filter(|value| !value.trim().is_empty());
    let start_approval_id = pending.as_ref().and_then(|start| start.approval_id.clone());
    if let (Some(start_id), Some(finished_id)) = (
        start_approval_id.as_deref(),
        finished_approval_id.as_deref(),
    ) {
        if start_id != finished_id {
            return Err(ImportError::ApprovalConflict {
                detail: format!(
                    "调用 {invocation_id} 的 tool_call_started approvalId={start_id} 与 tool_call_finished approvalId={finished_id} 不一致"
                ),
            });
        }
    }
    let explicit_approval_id = finished_approval_id.or(start_approval_id);
    let normalized_target = normalize_capability_key(&capability_target, options.default_major);
    let call_action_key = ApprovalActionKey {
        capability_key: normalized_target.clone(),
        input_digest: pending
            .as_ref()
            .and_then(|start| start.input_digest.clone()),
    };
    let approval = match explicit_approval_id {
        Some(approval_id) => resolve_explicit_approval(
            approval_state,
            &approval_id,
            &call_action_key,
            &invocation_id,
            status,
        )?,
        None => {
            resolve_implicit_approval(approval_state, &call_action_key, &invocation_id, status)?
        }
    };
    let started_ms = if duration_ms > 0 {
        ended_ms.saturating_sub(duration_ms)
    } else {
        pending
            .as_ref()
            .map(|start| start.at_ms.min(ended_ms))
            .unwrap_or(ended_ms)
    };
    if !capability_target.contains('@') {
        warnings.push(format!(
            "Agent 工具调用 {} 的 capability 没有 @major，按默认主版本 {} 导入",
            invocation_id, options.default_major
        ));
    }
    let (capability, major) = split_capability(&capability_target, options.default_major);
    let revision = payload
        .lookup("binding")
        .and_then(|binding| string_field(binding, "contractDigest"))
        .unwrap_or_default();
    let binding = agent_binding_info(
        &capability,
        major,
        &revision,
        payload.lookup("binding"),
        options,
    );
    let mut span = Span::capability(
        invocation_id,
        Origin::AgentPlanned,
        CapabilityRef {
            capability: capability.clone(),
            major,
            revision,
        },
        started_ms,
    );
    span.status = status;
    span.ended_ms = ended_ms.max(started_ms);
    span.binding = Some(binding);
    span.approval = approval;

    let mut redacted = 0usize;
    if let Some(start) = pending {
        if !start.input.is_null() {
            match &start.input {
                JsonValue::Object(pairs) => {
                    for (name, item) in pairs {
                        let (value, was_redacted) = agent_value_from_json(item);
                        if was_redacted {
                            redacted += 1;
                        }
                        span.inputs.push(TraceInput::literal(
                            name.clone(),
                            value,
                            InputSource::Constant,
                        ));
                    }
                }
                other => {
                    let (value, was_redacted) = agent_value_from_json(other);
                    if was_redacted {
                        redacted += 1;
                    }
                    span.inputs
                        .push(TraceInput::literal("input", value, InputSource::Constant));
                }
            }
        }
    }
    if let Some(output) = payload.lookup("output") {
        if !output.is_null() {
            match output {
                JsonValue::Object(pairs) => {
                    for (name, item) in pairs {
                        let (value, was_redacted) = agent_value_from_json(item);
                        if was_redacted {
                            redacted += 1;
                        }
                        span.outputs.push(TraceOutput::new(name.clone(), value));
                    }
                }
                other => {
                    let (value, was_redacted) = agent_value_from_json(other);
                    if was_redacted {
                        redacted += 1;
                    }
                    span.outputs.push(TraceOutput::new("output", value));
                }
            }
        }
    }
    if let Some(code) = payload
        .lookup("failure")
        .and_then(|failure| string_field(failure, "code"))
    {
        span.notes.push(format!("工具失败：{code}"));
    }
    Ok((span, redacted))
}

fn remove_approval_from_queues(
    resolved_approvals: &mut HashMap<ApprovalActionKey, VecDeque<ApprovalRef>>,
    approval_id: &str,
) {
    for queue in resolved_approvals.values_mut() {
        queue.retain(|reference| reference.approval_id != approval_id);
    }
}

fn resolve_explicit_approval(
    state: &mut ApprovalState,
    approval_id: &str,
    action_key: &ApprovalActionKey,
    invocation_id: &str,
    status: SpanStatus,
) -> Result<Option<ApprovalRef>, ImportError> {
    let Some(record) = state.resolved_approvals_by_id.get(approval_id) else {
        return Err(ImportError::ApprovalConflict {
            detail: format!("调用 {invocation_id} 引用了未知或未落定的审批 {approval_id}"),
        });
    };
    match record.capability_key.as_deref() {
        Some(bound) if bound == action_key.capability_key => {}
        Some(bound) => {
            return Err(ImportError::ApprovalConflict {
                detail: format!(
                    "审批 {approval_id} 绑定的 capability {bound} 与调用 {invocation_id} 的 capability {} 不一致",
                    action_key.capability_key
                ),
            });
        }
        None => {
            return Err(ImportError::ApprovalConflict {
                detail: format!(
                    "审批 {approval_id} 缺少 capability 目标绑定，不能通过显式 approvalId 绑定到调用 {invocation_id}"
                ),
            });
        }
    }
    if let Some(bound_action) = &record.action_key {
        if bound_action.input_digest.is_some()
            && bound_action.input_digest != action_key.input_digest
        {
            return Err(ImportError::ApprovalConflict {
                detail: format!(
                    "审批 {approval_id} 绑定的 action input digest 与调用 {invocation_id} 不一致"
                ),
            });
        }
    }
    let bound_action_key = record
        .action_key
        .clone()
        .unwrap_or_else(|| action_key.clone());
    let reference = record.approval.clone();
    let already_consumed = record.consumed;
    if reference.outcome == ApprovalOutcome::Denied && status == SpanStatus::Succeeded {
        return Err(ImportError::ApprovalConflict {
            detail: format!("调用 {invocation_id} 在拒批状态下成功执行"),
        });
    }
    if reference.scope == ApprovalScope::Once && already_consumed {
        return Err(ImportError::ApprovalConflict {
            detail: format!("调用 {invocation_id} 试图重复消费已用尽的单次审批 {approval_id}"),
        });
    }
    if !state.consumed_invocations.insert(invocation_id.to_string()) {
        return Err(ImportError::ApprovalConflict {
            detail: format!("调用 {invocation_id} 重复消费审批 {approval_id}"),
        });
    }
    if let Some(record) = state.resolved_approvals_by_id.get_mut(approval_id) {
        record.consumed = true;
    }
    remove_approval_from_queues(&mut state.resolved_approvals, approval_id);
    let mut reference = reference;
    if reference.outcome == ApprovalOutcome::Approved {
        state.pending_denied_approvals.remove(&bound_action_key);
        if matches!(
            reference.scope,
            ApprovalScope::Session | ApprovalScope::Always
        ) {
            if already_consumed {
                reference.auto = true;
            }
            state
                .remembered_approvals
                .insert(bound_action_key, reference.clone());
        }
    }
    Ok(Some(reference))
}

fn resolve_implicit_approval(
    state: &mut ApprovalState,
    action_key: &ApprovalActionKey,
    invocation_id: &str,
    status: SpanStatus,
) -> Result<Option<ApprovalRef>, ImportError> {
    let lookup_keys = approval_lookup_keys(action_key);
    if let Some(denied) = pending_denied_for_call(state, action_key) {
        if status == SpanStatus::Succeeded {
            return Err(ImportError::ApprovalConflict {
                detail: format!("调用 {invocation_id} 在拒批状态下成功执行"),
            });
        }
        return Ok(Some(denied));
    }
    for key in &lookup_keys {
        let Some(reference) = state
            .resolved_approvals
            .get_mut(key)
            .and_then(|queue| queue.pop_front())
        else {
            continue;
        };
        if reference.outcome == ApprovalOutcome::Denied {
            if status == SpanStatus::Succeeded {
                return Err(ImportError::ApprovalConflict {
                    detail: format!("调用 {invocation_id} 在拒批状态下成功执行"),
                });
            }
            return Ok(Some(reference));
        }
        if !state.consumed_invocations.insert(invocation_id.to_string()) {
            return Err(ImportError::ApprovalConflict {
                detail: format!(
                    "调用 {invocation_id} 重复消费审批 {}",
                    reference.approval_id
                ),
            });
        }
        if let Some(record) = state
            .resolved_approvals_by_id
            .get_mut(&reference.approval_id)
        {
            record.consumed = true;
        }
        if matches!(
            reference.scope,
            ApprovalScope::Session | ApprovalScope::Always
        ) {
            state
                .remembered_approvals
                .insert(key.clone(), reference.clone());
        }
        return Ok(Some(reference));
    }
    for key in &lookup_keys {
        if let Some(mut remembered) = state.remembered_approvals.get(key).cloned() {
            if !state.consumed_invocations.insert(invocation_id.to_string()) {
                return Err(ImportError::ApprovalConflict {
                    detail: format!("调用 {invocation_id} 重复消费审批记忆"),
                });
            }
            remembered.auto = true;
            return Ok(Some(remembered));
        }
    }
    Ok(None)
}

fn agent_binding_info(
    capability: &str,
    major: u32,
    revision: &str,
    binding: Option<&JsonValue>,
    options: &ImportOptions,
) -> BindingInfo {
    let provider_id = binding
        .and_then(|value| string_field(value, "providerId"))
        .unwrap_or_else(|| "agent.invoker".to_string());
    let provider_version = binding
        .and_then(|value| string_field(value, "providerVersion"))
        .unwrap_or_else(|| "0".to_string());
    let device_id = binding
        .and_then(|value| string_field(value, "node"))
        .unwrap_or_else(|| "agent".to_string());
    let device_label = options
        .device_label
        .clone()
        .unwrap_or_else(|| device_id.clone());
    BindingInfo {
        capability: capability.to_string(),
        major,
        revision: revision.to_string(),
        provider_id,
        provider_version,
        device_id,
        device_label,
        device_role: options.device_role,
        model: None,
    }
}

fn is_redacted_placeholder(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.starts_with("[REDACTED")
        || trimmed.contains("[REDACTED]")
        || trimmed.contains("[REDACTED:")
        || trimmed == "Redacted"
}

/// 递归判断任意 JSON 值（含对象/数组子字段）是否含脱敏占位。
/// ResourceRef 对象在映射到 `Value::Resource` 前必须先过这一检查，避免脱敏占位被
/// 当作普通摘要/URI 绕过 `WorkflowDraft::confirm` 的 Redacted 门禁。
fn json_contains_redacted_placeholder(value: &JsonValue) -> bool {
    match value {
        JsonValue::String(text) => is_redacted_placeholder(text),
        JsonValue::Array(items) => items.iter().any(json_contains_redacted_placeholder),
        JsonValue::Object(pairs) => {
            redacted_marker_from_pairs(pairs).is_some()
                || pairs
                    .iter()
                    .any(|(_, item)| json_contains_redacted_placeholder(item))
        }
        _ => false,
    }
}

fn redacted_marker_from_pairs(pairs: &[(String, JsonValue)]) -> Option<Value> {
    let marker = pairs
        .iter()
        .find(|(key, _)| key == "type")
        .and_then(|(_, value)| value.as_str())?;
    if marker != "Redacted" {
        return None;
    }
    let kind = pairs
        .iter()
        .find(|(key, _)| key == "kind")
        .and_then(|(_, value)| value.as_str())
        .unwrap_or("agent-trace-redaction")
        .to_string();
    let hint = pairs
        .iter()
        .find(|(key, _)| key == "hint")
        .and_then(|(_, value)| value.as_str())
        .unwrap_or("Agent Trace 已脱敏占位")
        .to_string();
    Some(Value::Redacted { kind, hint })
}

fn agent_value_from_json(value: &JsonValue) -> (Value, bool) {
    match value {
        JsonValue::Null => (Value::Unit, false),
        JsonValue::Bool(flag) => (Value::Bool(*flag), false),
        JsonValue::Number(number) => match number.as_i64() {
            Some(integer) => (Value::Int(integer), false),
            None => (Value::Float(number.as_f64().unwrap_or(0.0)), false),
        },
        JsonValue::String(text) => {
            if is_redacted_placeholder(text) {
                (
                    Value::Redacted {
                        kind: "agent-trace-redaction".to_string(),
                        hint: "Agent Trace 落盘前已脱敏".to_string(),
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
                let (value, was_redacted) = agent_value_from_json(item);
                redacted |= was_redacted;
                values.push(value);
            }
            (Value::List(values), redacted)
        }
        JsonValue::Object(pairs) => {
            if let Some(marker) = redacted_marker_from_pairs(pairs) {
                return (marker, true);
            }
            if let Some(resource) = resource_from_pairs(pairs) {
                if pairs
                    .iter()
                    .any(|(_, item)| json_contains_redacted_placeholder(item))
                {
                    return (
                        Value::Redacted {
                            kind: "agent-trace-redaction".to_string(),
                            hint: "资源引用字段含 Agent Trace 脱敏占位".to_string(),
                        },
                        true,
                    );
                }
                return (Value::Resource(resource), false);
            }
            let mut fields = Vec::with_capacity(pairs.len());
            let mut redacted = false;
            for (name, item) in pairs {
                let (value, was_redacted) = agent_value_from_json(item);
                redacted |= was_redacted;
                fields.push((name.clone(), value));
            }
            (Value::Record(fields), redacted)
        }
    }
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

fn normalize_capability_key(text: &str, default_major: u32) -> String {
    let (name, major) = split_capability(text, default_major);
    format!("{name}@{major}")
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
            if redact && is_redacted_placeholder(text) {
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
                if redact
                    && pairs
                        .iter()
                        .any(|(_, item)| json_contains_redacted_placeholder(item))
                {
                    return (
                        Value::Redacted {
                            kind: "trace-redaction".to_string(),
                            hint: "运行记录里的资源引用含脱敏占位".to_string(),
                        },
                        true,
                    );
                }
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
