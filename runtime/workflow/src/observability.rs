//! 统一 Trace 信封适配（workflow）：把 `TraceEvent` / `RunRecord` / `RunResult` 投影成
//! `kitx.trace/v1` 信封，并默认经过 gateway 的脱敏策略（先脱敏、再输出）。
//!
//! - [`trace_event_envelope`]：单条 `TraceEvent` → 信封；脱敏前把原始 `detail` 的摘要写进
//!   `detailDigest`（`sha256:` / KCJ 摘要），脱敏后仍可对账；
//! - [`run_result_envelope`] / [`run_record_envelope`]：整次运行的 payload（含 nodes / outputs /
//!   trace）先补 `inputsDigest` / `outputsDigest` / `portsDigest` / `traceDigest`，再走 redactor；
//! - [`sanitized_workflow_trace_json`] / [`sanitized_run_result_json`]：与 `to_json()` 同形的
//!   **脱敏兼容视图**（追加 `redaction` 报告）；原始 `RunRecord::to_json()` / `RunResult::to_json()`
//!   保持不动（Harness 提取草稿仍可读原值）。
//!
//! 脱敏失败返回 [`RedactionFailure`]（fail-closed）：调用方不得把原 payload 输出或落盘。

use kitx_model_gateway::observability::{
    RedactionFailure, TraceEnvelope, TraceEnvelopeSink, TraceRedactionPolicy, TraceRedactor,
    TraceSinkError, DEFAULT_REDACTION_POLICY_ID,
};
use kitx_standard::json::{to_json_string, JsonValue};

use crate::run::{NodeRunRecord, RunRecord, RunResult, TraceEvent};

/// 整次运行（`RunResult`）的 envelope kind。
pub const WORKFLOW_RUN_ENVELOPE_KIND: &str = "workflow.run";
/// `RunRecord` 的 envelope kind。
pub const WORKFLOW_RECORD_ENVELOPE_KIND: &str = "workflow.record";

fn digest(value: &JsonValue) -> String {
    match kitx_standard::kcj::document_digest(value) {
        Ok(digest) => digest,
        Err(_) => format!(
            "sha256:{}",
            kitx_standard::sha256::sha256_hex(to_json_string(value).as_bytes())
        ),
    }
}

fn attach_digest(pairs: &mut Vec<(String, JsonValue)>, key: &str, value: String) {
    if !pairs.iter().any(|(existing, _)| existing == key) {
        pairs.push((key.to_string(), JsonValue::String(value)));
    }
}

/// 把原始 `detail` 的摘要钉在事件 payload 上（脱敏器不会改 `detailDigest`）。
fn attach_detail_digest(payload: &mut JsonValue, detail: &JsonValue) {
    if let JsonValue::Object(pairs) = payload {
        attach_digest(pairs, "detailDigest", digest(detail));
    }
}

fn attach_node_digests(payload: &mut JsonValue, node: &NodeRunRecord) {
    if let JsonValue::Object(pairs) = payload {
        attach_digest(
            pairs,
            "inputsDigest",
            digest(&JsonValue::Object(node.inputs.clone())),
        );
        attach_digest(
            pairs,
            "portsDigest",
            digest(&JsonValue::Object(node.ports.clone())),
        );
        if let Some(output) = &node.output {
            attach_digest(pairs, "outputDigest", digest(output));
        }
    }
}

fn attach_record_digests(
    payload: &mut JsonValue,
    record: &RunRecord,
    outputs_digest: String,
    trace_digest: String,
) {
    if let JsonValue::Object(pairs) = payload {
        attach_digest(pairs, "outputsDigest", outputs_digest);
        attach_digest(pairs, "traceDigest", trace_digest);
        for (key, child) in pairs.iter_mut() {
            match key.as_str() {
                "nodes" => {
                    if let JsonValue::Array(nodes) = child {
                        for (index, node_payload) in nodes.iter_mut().enumerate() {
                            if let Some(node) = record.nodes.get(index) {
                                attach_node_digests(node_payload, node);
                            }
                        }
                    }
                }
                "trace" => {
                    if let JsonValue::Array(events) = child {
                        for (index, event_payload) in events.iter_mut().enumerate() {
                            if let Some(event) = record.trace.get(index) {
                                attach_detail_digest(event_payload, &event.detail);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn attach_result_digests(payload: &mut JsonValue, result: &RunResult) {
    let outputs_digest = digest(&JsonValue::Object(result.outputs.clone()));
    let record_outputs_digest = digest(&JsonValue::Object(result.record.outputs.clone()));
    let trace_digest = digest(&JsonValue::Array(
        result
            .record
            .trace
            .iter()
            .map(TraceEvent::to_json)
            .collect(),
    ));
    if let JsonValue::Object(pairs) = payload {
        attach_digest(pairs, "outputsDigest", outputs_digest.clone());
        for (key, child) in pairs.iter_mut() {
            if key.as_str() == "record" {
                attach_record_digests(
                    child,
                    &result.record,
                    record_outputs_digest.clone(),
                    trace_digest.clone(),
                );
            }
        }
    }
}

/// 单条 workflow `TraceEvent` → 统一信封（默认策略脱敏）。
pub fn trace_event_envelope(event: &TraceEvent) -> Result<TraceEnvelope, RedactionFailure> {
    trace_event_envelope_with(event, &TraceRedactionPolicy::default())
}

/// 单条 workflow `TraceEvent` → 统一信封（可注入脱敏器）。
pub fn trace_event_envelope_with(
    event: &TraceEvent,
    redactor: &dyn TraceRedactor,
) -> Result<TraceEnvelope, RedactionFailure> {
    let mut payload = event.to_json();
    attach_detail_digest(&mut payload, &event.detail);
    TraceEnvelope::from_payload(
        Some(event.trace_id.clone()),
        event.kind.as_str(),
        event.at_ms,
        payload,
        redactor,
    )
}

/// `RunRecord.trace` 的全部事件 → 信封列表（按 seq 顺序；任一条失败则整体 Err，不产出部分结果）。
pub fn run_record_trace_envelopes(
    record: &RunRecord,
) -> Result<Vec<TraceEnvelope>, RedactionFailure> {
    run_record_trace_envelopes_with(record, &TraceRedactionPolicy::default())
}

pub fn run_record_trace_envelopes_with(
    record: &RunRecord,
    redactor: &dyn TraceRedactor,
) -> Result<Vec<TraceEnvelope>, RedactionFailure> {
    record
        .trace
        .iter()
        .map(|event| trace_event_envelope_with(event, redactor))
        .collect()
}

/// `RunResult.record.trace` 的全部事件 → 信封列表。
pub fn run_result_trace_envelopes(
    result: &RunResult,
) -> Result<Vec<TraceEnvelope>, RedactionFailure> {
    run_record_trace_envelopes(&result.record)
}

/// `RunResult` 整体 → 一个信封（kind=`workflow.run`）：payload 是脱敏后的 `RunResult::to_json()`，
/// 并带 `outputsDigest` / `inputsDigest` / `outputDigest` / `portsDigest` / `traceDigest` / `detailDigest`。
pub fn run_result_envelope(result: &RunResult) -> Result<TraceEnvelope, RedactionFailure> {
    run_result_envelope_with(result, &TraceRedactionPolicy::default())
}

pub fn run_result_envelope_with(
    result: &RunResult,
    redactor: &dyn TraceRedactor,
) -> Result<TraceEnvelope, RedactionFailure> {
    let mut payload = result.to_json();
    attach_result_digests(&mut payload, result);
    TraceEnvelope::from_payload(
        Some(result.record.trace_id.clone()),
        WORKFLOW_RUN_ENVELOPE_KIND,
        result.record.ended_at_ms,
        payload,
        redactor,
    )
}

/// `RunRecord` 整体 → 一个信封（kind=`workflow.record`）。
pub fn run_record_envelope(record: &RunRecord) -> Result<TraceEnvelope, RedactionFailure> {
    let mut payload = record.to_json();
    let outputs_digest = digest(&JsonValue::Object(record.outputs.clone()));
    let trace_digest = digest(&JsonValue::Array(
        record.trace.iter().map(TraceEvent::to_json).collect(),
    ));
    attach_record_digests(&mut payload, record, outputs_digest, trace_digest);
    TraceEnvelope::from_payload(
        Some(record.trace_id.clone()),
        WORKFLOW_RECORD_ENVELOPE_KIND,
        record.ended_at_ms,
        payload,
        &TraceRedactionPolicy::default(),
    )
}

/// `record.trace` 的脱敏兼容视图：`{traceId, runId, events:[<脱敏后 TraceEvent JSON>], redaction}`。
/// 事件形状与 `TraceEvent::to_json()` 一致（仅新增 `detailDigest` 与被替换的字段）。
pub fn sanitized_workflow_trace_json(record: &RunRecord) -> Result<JsonValue, RedactionFailure> {
    sanitized_workflow_trace_json_with(record, &TraceRedactionPolicy::default())
}

pub fn sanitized_workflow_trace_json_with(
    record: &RunRecord,
    redactor: &dyn TraceRedactor,
) -> Result<JsonValue, RedactionFailure> {
    let mut events: Vec<JsonValue> = Vec::new();
    let mut fields: Vec<String> = Vec::new();
    for (index, event) in record.trace.iter().enumerate() {
        let envelope = trace_event_envelope_with(event, redactor)?;
        for field in &envelope.redaction.fields {
            fields.push(format!("/events/{}{}", index, field));
        }
        events.push(envelope.payload);
    }
    Ok(JsonValue::Object(vec![
        (
            "traceId".to_string(),
            JsonValue::String(record.trace_id.clone()),
        ),
        (
            "runId".to_string(),
            JsonValue::String(record.run_id.clone()),
        ),
        ("events".to_string(), JsonValue::Array(events)),
        (
            "redaction".to_string(),
            JsonValue::Object(vec![
                (
                    "policy".to_string(),
                    JsonValue::String(redactor.policy_id().to_string()),
                ),
                (
                    "fields".to_string(),
                    JsonValue::Array(fields.into_iter().map(JsonValue::String).collect()),
                ),
            ]),
        ),
    ]))
}

/// 整个 `RunResult` 的脱敏兼容视图：与 `RunResult::to_json()` 同形（nodes / outputs / record /
/// validation 全部脱敏）+ 顶层 `redaction` 报告；脱敏前补摘要字段。
pub fn sanitized_run_result_json(result: &RunResult) -> Result<JsonValue, RedactionFailure> {
    sanitized_run_result_json_with(result, &TraceRedactionPolicy::default())
}

pub fn sanitized_run_result_json_with(
    result: &RunResult,
    redactor: &dyn TraceRedactor,
) -> Result<JsonValue, RedactionFailure> {
    let mut payload = result.to_json();
    attach_result_digests(&mut payload, result);
    let mut report = redactor.redact(&mut payload)?;
    report.policy = redactor.policy_id().to_string();
    if let JsonValue::Object(pairs) = &mut payload {
        pairs.push(("redaction".to_string(), report.to_json()));
    }
    Ok(payload)
}

/// 把 `RunResult.record.trace` 的事件信封写进统一 sink；先全部构造（任一条失败 → 不写任何一条）。
pub fn emit_run_result_envelopes(
    result: &RunResult,
    sink: &dyn TraceEnvelopeSink,
) -> Result<usize, TraceSinkError> {
    let envelopes = run_result_trace_envelopes(result).map_err(|failure| {
        TraceSinkError::new(
            "trace_redaction_failed",
            format!("{}: {}", failure.code, failure.message),
        )
    })?;
    for envelope in &envelopes {
        sink.write(envelope)?;
    }
    Ok(envelopes.len())
}

/// 把整个 `RunResult` 信封写进统一 sink（先脱敏后写；失败不写）。
pub fn emit_run_result_envelope(
    result: &RunResult,
    sink: &dyn TraceEnvelopeSink,
) -> Result<(), TraceSinkError> {
    let envelope = run_result_envelope(result).map_err(|failure| {
        TraceSinkError::new(
            "trace_redaction_failed",
            format!("{}: {}", failure.code, failure.message),
        )
    })?;
    sink.write(&envelope)
}

/// `RunRecord` 的脱敏兼容视图（与 `RunRecord::to_json()` 同形 + 顶层 `redaction`）。
pub fn sanitized_run_record_json(record: &RunRecord) -> Result<JsonValue, RedactionFailure> {
    sanitized_run_record_json_with(record, &TraceRedactionPolicy::default())
}

pub fn sanitized_run_record_json_with(
    record: &RunRecord,
    redactor: &dyn TraceRedactor,
) -> Result<JsonValue, RedactionFailure> {
    let mut payload = record.to_json();
    let outputs_digest = digest(&JsonValue::Object(record.outputs.clone()));
    let trace_digest = digest(&JsonValue::Array(
        record.trace.iter().map(TraceEvent::to_json).collect(),
    ));
    attach_record_digests(&mut payload, record, outputs_digest, trace_digest);
    let mut report = redactor.redact(&mut payload)?;
    report.policy = redactor.policy_id().to_string();
    if let JsonValue::Object(pairs) = &mut payload {
        pairs.push(("redaction".to_string(), report.to_json()));
    }
    Ok(payload)
}

/// 默认策略 id 的便捷再导出（测试/文档用）。
pub fn default_redaction_policy_id() -> &'static str {
    DEFAULT_REDACTION_POLICY_ID
}
