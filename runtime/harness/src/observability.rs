//! 统一 Trace 信封适配（harness）：把 `Trace` / `Span` 投影成 `kitx.trace/v1` 信封并默认脱敏。
//!
//! - [`span_envelope`] / [`trace_span_envelopes`]：每个 Span 一个信封（kind=`harness.span.<kind>`），
//!   `trace_id` 来自所属 `Trace`；
//! - [`trace_envelope`]：整个 `Trace` 一个信封（kind=`harness.trace`）；
//! - [`sanitized_harness_trace_json`]：与 `Trace::to_json()` 同形的脱敏兼容视图（追加 `redaction`）；
//! - 脱敏前把原始 input/output 的值摘要写进 `valueDigest`（`sha256:`，基于 harness `Json::render()`），
//!   把 intent 摘要写进 `intentDigest`；脱敏后仍保留这些最小审计事实。
//!
//! 原始 `Trace::to_json()` / `Span::to_json()` 不变（Harness 草稿提取仍读原值）；
//! 对外展示 / 落盘 / 跨设备导出应走本模块的脱敏视图或统一 `TraceEnvelopeSink`。
//! 脱敏失败返回 [`RedactionFailure`]（fail-closed）。

use kitx_model_gateway::observability::{
    RedactionFailure, TraceEnvelope, TraceEnvelopeSink, TraceRedactionPolicy, TraceRedactor,
    TraceSinkError, REDACTED,
};
use kitx_workflow::kitx_standard::json::parse_json;
use kitx_workflow::JsonValue;

use crate::json::Json;
use crate::trace::{Span, Trace};

/// 整个 `Trace` 的 envelope kind。
pub const HARNESS_TRACE_ENVELOPE_KIND: &str = "harness.trace";
/// Span envelope kind 的前缀（完整 kind 为 `harness.span.<SpanKind>`）。
pub const HARNESS_SPAN_ENVELOPE_KIND_PREFIX: &str = "harness.span.";

/// harness `Json` → 标准 `JsonValue`（经 `render()` + 标准严格解析器）。
fn normalize(json: &Json) -> Result<JsonValue, RedactionFailure> {
    parse_json(&json.render()).map_err(|_| {
        RedactionFailure::new(
            "invalid_harness_trace_json",
            "harness trace JSON could not be normalized",
        )
    })
}

/// 值摘要：对 harness 自己的 JSON 渲染文本做 `sha256:`（不依赖标准 JsonValue 的 KCJ 规则）。
fn digest_harness_json(json: &Json) -> String {
    format!(
        "sha256:{}",
        kitx_workflow::kitx_standard::sha256::sha256_hex(json.render().as_bytes())
    )
}

fn attach_digest(pairs: &mut Vec<(String, JsonValue)>, key: &str, value: String) {
    if !pairs.iter().any(|(existing, _)| existing == key) {
        pairs.push((key.to_string(), JsonValue::String(value)));
    }
}

fn attach_value_digest(item: &mut JsonValue, digest: String) {
    if let JsonValue::Object(pairs) = item {
        attach_digest(pairs, "valueDigest", digest);
    }
}

/// 给 Span 的 payload 中每个 input/output 条目补 `valueDigest`（来自脱敏前的原始值）。
fn attach_span_digests(payload: &mut JsonValue, span: &Span) {
    if let JsonValue::Object(pairs) = payload {
        for (key, child) in pairs.iter_mut() {
            match key.as_str() {
                "inputs" => {
                    if let JsonValue::Array(items) = child {
                        for (index, item) in items.iter_mut().enumerate() {
                            if let Some(input) = span.inputs.get(index) {
                                attach_value_digest(
                                    item,
                                    digest_harness_json(&input.value.to_json()),
                                );
                            }
                        }
                    }
                }
                "outputs" => {
                    if let JsonValue::Array(items) = child {
                        for (index, item) in items.iter_mut().enumerate() {
                            if let Some(output) = span.outputs.get(index) {
                                attach_value_digest(
                                    item,
                                    digest_harness_json(&output.value.to_json()),
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn attach_trace_digests(payload: &mut JsonValue, trace: &Trace) {
    if let JsonValue::Object(pairs) = payload {
        attach_digest(
            pairs,
            "intentDigest",
            digest_harness_json(&Json::str(trace.intent.clone())),
        );
        for (key, child) in pairs.iter_mut() {
            if key.as_str() == "spans" {
                if let JsonValue::Array(spans) = child {
                    for (index, span_payload) in spans.iter_mut().enumerate() {
                        if let Some(span) = trace.spans.get(index) {
                            attach_span_digests(span_payload, span);
                        }
                    }
                }
            }
        }
    }
}

/// harness 的 `inputs` / `outputs` 是 `{name, source, value}` 数组：`name` 是值而不是对象键，
/// 所以默认按字段名的脱敏看不到它。这里先用同一套默认策略的 `is_sensitive_key` 判断条目名，
/// 命中则把该条目的 `value` 整体替换为 `[REDACTED]`（随后仍会跑 redactor 做值级脱敏）。
fn pre_redact_named_entries(payload: &mut JsonValue, policy: &TraceRedactionPolicy) -> Vec<String> {
    let mut fields: Vec<String> = Vec::new();
    if let JsonValue::Object(pairs) = payload {
        for (key, child) in pairs.iter_mut() {
            if key.as_str() != "inputs" && key.as_str() != "outputs" {
                continue;
            }
            if let JsonValue::Array(items) = child {
                for (index, item) in items.iter_mut().enumerate() {
                    let name = item
                        .lookup("name")
                        .and_then(|value| value.as_str())
                        .unwrap_or("");
                    if !policy.is_sensitive_key(name) {
                        continue;
                    }
                    if let JsonValue::Object(entry) = item {
                        if let Some((_, value)) =
                            entry.iter_mut().find(|(key, _)| key.as_str() == "value")
                        {
                            *value = JsonValue::String(REDACTED.to_string());
                            fields.push(format!("/{}/{}/value", key, index));
                        }
                    }
                }
            }
        }
    }
    fields
}

fn pre_redact_trace_named_entries(
    payload: &mut JsonValue,
    policy: &TraceRedactionPolicy,
) -> Vec<String> {
    let mut fields: Vec<String> = Vec::new();
    if let JsonValue::Object(pairs) = payload {
        for (key, child) in pairs.iter_mut() {
            if key.as_str() != "spans" {
                continue;
            }
            if let JsonValue::Array(spans) = child {
                for (index, span_payload) in spans.iter_mut().enumerate() {
                    for field in pre_redact_named_entries(span_payload, policy) {
                        fields.push(format!("/spans/{}{}", index, field));
                    }
                }
            }
        }
    }
    fields
}

/// 单个 `Span` → 统一信封（kind=`harness.span.<kind>`，trace_id 由调用方给出）。
pub fn span_envelope(trace_id: &str, span: &Span) -> Result<TraceEnvelope, RedactionFailure> {
    span_envelope_with(trace_id, span, &TraceRedactionPolicy::default())
}

pub fn span_envelope_with(
    trace_id: &str,
    span: &Span,
    redactor: &dyn TraceRedactor,
) -> Result<TraceEnvelope, RedactionFailure> {
    let mut payload = normalize(&span.to_json())?;
    attach_span_digests(&mut payload, span);
    let extra_fields = pre_redact_named_entries(&mut payload, &TraceRedactionPolicy::default());
    let mut envelope = TraceEnvelope::from_payload(
        Some(trace_id.to_string()),
        format!("harness.span.{}", span.kind.as_str()),
        span.started_ms,
        payload,
        redactor,
    )?;
    envelope.redaction.fields.extend(extra_fields);
    Ok(envelope)
}

/// 整个 `Trace` → 一个信封（kind=`harness.trace`）。
pub fn trace_envelope(trace: &Trace) -> Result<TraceEnvelope, RedactionFailure> {
    trace_envelope_with(trace, &TraceRedactionPolicy::default())
}

pub fn trace_envelope_with(
    trace: &Trace,
    redactor: &dyn TraceRedactor,
) -> Result<TraceEnvelope, RedactionFailure> {
    let mut payload = normalize(&trace.to_json())?;
    attach_trace_digests(&mut payload, trace);
    let extra_fields =
        pre_redact_trace_named_entries(&mut payload, &TraceRedactionPolicy::default());
    let mut envelope = TraceEnvelope::from_payload(
        Some(trace.trace_id.clone()),
        HARNESS_TRACE_ENVELOPE_KIND,
        trace.started_ms,
        payload,
        redactor,
    )?;
    envelope.redaction.fields.extend(extra_fields);
    Ok(envelope)
}

/// `Trace.spans` 的每个 Span → 信封列表（顺序同 `trace.spans`；任一条失败 → 整体 Err）。
pub fn trace_span_envelopes(trace: &Trace) -> Result<Vec<TraceEnvelope>, RedactionFailure> {
    trace_span_envelopes_with(trace, &TraceRedactionPolicy::default())
}

pub fn trace_span_envelopes_with(
    trace: &Trace,
    redactor: &dyn TraceRedactor,
) -> Result<Vec<TraceEnvelope>, RedactionFailure> {
    trace
        .spans
        .iter()
        .map(|span| span_envelope_with(&trace.trace_id, span, redactor))
        .collect()
}

/// `Trace` 的脱敏兼容视图：与 `Trace::to_json()` 同形（spans 全部脱敏 + 摘要字段）+ 顶层 `redaction`。
pub fn sanitized_harness_trace_json(trace: &Trace) -> Result<JsonValue, RedactionFailure> {
    sanitized_harness_trace_json_with(trace, &TraceRedactionPolicy::default())
}

pub fn sanitized_harness_trace_json_with(
    trace: &Trace,
    redactor: &dyn TraceRedactor,
) -> Result<JsonValue, RedactionFailure> {
    let mut payload = normalize(&trace.to_json())?;
    attach_trace_digests(&mut payload, trace);
    let extra_fields =
        pre_redact_trace_named_entries(&mut payload, &TraceRedactionPolicy::default());
    let mut report = redactor.redact(&mut payload)?;
    report.policy = redactor.policy_id().to_string();
    report.fields.extend(extra_fields);
    if let JsonValue::Object(pairs) = &mut payload {
        pairs.push(("redaction".to_string(), report.to_json()));
    }
    Ok(payload)
}

/// 把每个 Span 信封写进统一 sink（先全部构造；任一条脱敏失败 → 一条都不写）。
pub fn emit_trace_envelopes(
    trace: &Trace,
    sink: &dyn TraceEnvelopeSink,
) -> Result<usize, TraceSinkError> {
    let envelopes = trace_span_envelopes(trace).map_err(|failure| {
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

/// 把整个 `Trace` 信封写进统一 sink（先脱敏后写；失败不写）。
pub fn emit_trace_envelope(
    trace: &Trace,
    sink: &dyn TraceEnvelopeSink,
) -> Result<(), TraceSinkError> {
    let envelope = trace_envelope(trace).map_err(|failure| {
        TraceSinkError::new(
            "trace_redaction_failed",
            format!("{}: {}", failure.code, failure.message),
        )
    })?;
    sink.write(&envelope)
}
