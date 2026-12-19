//! Agent 侧的可观察性桥：把 `TraceEvent` 投影成统一脱敏的 `kitx.trace/v1` 信封。
//!
//! - [`trace_event_envelope`]：单条事件 → 统一信封（默认策略脱敏，保留 `inputDigest`/`outputDigest`）；
//! - [`sanitized_trace_json`]：`TraceLog` 的脱敏兼容视图（与 `TraceLog::to_json()` 同形，追加上报摘要）；
//! - [`SanitizedTraceSink`]：实现 agent `TraceSink` 的适配器，**先脱敏再写** 统一
//!   `TraceEnvelopeSink`；脱敏失败即丢弃并计数（fail-closed），绝不写原事件。

use std::path::PathBuf;
use std::sync::Arc;

use kitx_model_gateway::observability::{
    JsonlTraceEnvelopeSink, RedactionFailure, RedactionReport, TraceEnvelope, TraceEnvelopeSink,
    TraceRedactionPolicy, TraceRedactor, TraceSinkError, DEFAULT_REDACTION_POLICY_ID,
    TRACE_SCHEMA_ID, TRACE_SCHEMA_VERSION,
};
use kitx_standard::json::{JsonValue, Number};

use crate::json::digest;
use crate::trace::{TraceEvent, TraceEventKind, TraceLog, TraceSink};

/// 单条 `TraceEvent` → 统一信封；先把原始 input/output 的摘要钉进 payload，再脱敏。
pub fn trace_event_envelope(
    trace_id: &str,
    event: &TraceEvent,
) -> Result<TraceEnvelope, RedactionFailure> {
    trace_event_envelope_with(trace_id, event, &TraceRedactionPolicy::default())
}

/// 单条 `TraceEvent` → 统一信封（自定义脱敏器）。
pub fn trace_event_envelope_with(
    trace_id: &str,
    event: &TraceEvent,
    redactor: &dyn TraceRedactor,
) -> Result<TraceEnvelope, RedactionFailure> {
    let mut payload = event.to_json();
    attach_payload_digests(&mut payload, event);
    TraceEnvelope::from_payload(
        Some(trace_id.to_string()),
        event.kind.kind_str(),
        event.at_ms,
        payload,
        redactor,
    )
}

/// 原始 payload 的摘要不可被脱敏抹掉：先算 `sha256:` 摘要加入 payload，再交给脱敏器。
fn attach_payload_digests(payload: &mut JsonValue, event: &TraceEvent) {
    let digest_entry = match &event.kind {
        TraceEventKind::ToolCallStarted { input, .. } => Some(("inputDigest", digest(input))),
        TraceEventKind::ToolCallFinished {
            output: Some(output),
            ..
        } => Some(("outputDigest", digest(output))),
        TraceEventKind::RunFinished {
            output: Some(output),
            ..
        } => Some(("outputDigest", digest(output))),
        _ => None,
    };
    if let Some((name, value)) = digest_entry {
        if let JsonValue::Object(pairs) = payload {
            if !pairs.iter().any(|(key, _)| key == name) {
                pairs.push((name.to_string(), JsonValue::String(value)));
            }
        }
    }
}

/// `TraceLog` 的脱敏兼容视图：`{traceId, events:[<与 TraceEvent::to_json 同形>], redaction}`。
pub fn sanitized_trace_json(log: &TraceLog) -> Result<JsonValue, RedactionFailure> {
    let redactor = TraceRedactionPolicy::default();
    let mut events: Vec<JsonValue> = Vec::new();
    let mut fields: Vec<String> = Vec::new();
    for (index, event) in log.events().iter().enumerate() {
        let envelope = trace_event_envelope_with(log.trace_id(), event, &redactor)?;
        for field in &envelope.redaction.fields {
            fields.push(format!("/events/{}{}", index, field));
        }
        events.push(envelope.payload);
    }
    Ok(JsonValue::Object(vec![
        (
            "traceId".to_string(),
            JsonValue::String(log.trace_id().to_string()),
        ),
        ("events".to_string(), JsonValue::Array(events)),
        (
            "redaction".to_string(),
            JsonValue::Object(vec![
                (
                    "policy".to_string(),
                    JsonValue::String(DEFAULT_REDACTION_POLICY_ID.to_string()),
                ),
                (
                    "fields".to_string(),
                    JsonValue::Array(fields.into_iter().map(JsonValue::String).collect()),
                ),
            ]),
        ),
    ]))
}

/// 实现 agent `TraceSink` 的脱敏适配器：先脱敏成统一信封，再写 `TraceEnvelopeSink`。
///
/// 脱敏失败 / 写入失败时**不写原事件**：`try_record` 返回 Err，`record` 丢弃并计数。
pub struct SanitizedTraceSink<O: TraceEnvelopeSink> {
    trace_id: String,
    outlet: O,
    redactor: Arc<dyn TraceRedactor>,
    dropped: u64,
    last_error: Option<String>,
}

impl<O: TraceEnvelopeSink> SanitizedTraceSink<O> {
    pub fn new(trace_id: impl Into<String>, outlet: O) -> Self {
        Self::with_redactor(trace_id, outlet, Arc::new(TraceRedactionPolicy::default()))
    }

    pub fn with_redactor(
        trace_id: impl Into<String>,
        outlet: O,
        redactor: Arc<dyn TraceRedactor>,
    ) -> Self {
        Self {
            trace_id: trace_id.into(),
            outlet,
            redactor,
            dropped: 0,
            last_error: None,
        }
    }

    pub fn outlet(&self) -> &O {
        &self.outlet
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// 可失败出口：脱敏失败 / sink 写入失败都返回 Err（fail-closed，不写原事件）。
    pub fn try_record(&mut self, event: &TraceEvent) -> Result<(), TraceSinkError> {
        let envelope = trace_event_envelope_with(&self.trace_id, event, self.redactor.as_ref())
            .map_err(redaction_sink_error)?;
        self.outlet.write(&envelope)
    }
}

impl<O: TraceEnvelopeSink> TraceSink for SanitizedTraceSink<O> {
    fn record(&mut self, event: &TraceEvent) {
        if let Err(error) = SanitizedTraceSink::try_record(self, event) {
            self.dropped = self.dropped.saturating_add(1);
            self.last_error = Some(error.to_string());
        }
    }

    fn try_record(&mut self, event: &TraceEvent) -> Result<(), TraceSinkError> {
        SanitizedTraceSink::try_record(self, event)
    }
}

/// 聚合信封的 kind（整条 `TraceLog` 一个信封时）。
pub const AGENT_TRACE_ENVELOPE_KIND: &str = "agent.trace";

fn redaction_sink_error(failure: RedactionFailure) -> TraceSinkError {
    TraceSinkError::new(
        "trace_redaction_failed",
        format!("{}: {}", failure.code, failure.message),
    )
}

/// 整条 `TraceLog` → 统一信封列表（每条 `TraceEvent` 一个，顺序与 `events()` 一致）。
/// 任一条脱敏失败 → 整体 Err（不返回部分结果）。
pub fn trace_log_envelopes(log: &TraceLog) -> Result<Vec<TraceEnvelope>, RedactionFailure> {
    trace_log_envelopes_with(log, &TraceRedactionPolicy::default())
}

pub fn trace_log_envelopes_with(
    log: &TraceLog,
    redactor: &dyn TraceRedactor,
) -> Result<Vec<TraceEnvelope>, RedactionFailure> {
    log.events()
        .iter()
        .map(|event| trace_event_envelope_with(log.trace_id(), event, redactor))
        .collect()
}

/// 整条 `TraceLog` → 单个聚合信封（kind=`agent.trace`）：
/// payload = `{traceId, events:[<与 sanitized_trace_json 同形的脱敏事件>]}`；
/// `redaction.fields` 是逐事件字段的聚合（前缀 `/events/<i>`）。
pub fn trace_log_envelope(log: &TraceLog) -> Result<TraceEnvelope, RedactionFailure> {
    trace_log_envelope_with(log, &TraceRedactionPolicy::default())
}

pub fn trace_log_envelope_with(
    log: &TraceLog,
    redactor: &dyn TraceRedactor,
) -> Result<TraceEnvelope, RedactionFailure> {
    let envelopes = trace_log_envelopes_with(log, redactor)?;
    let mut fields: Vec<String> = Vec::new();
    let mut events: Vec<JsonValue> = Vec::new();
    let mut at_ms: u64 = 0;
    for (index, envelope) in envelopes.into_iter().enumerate() {
        at_ms = at_ms.max(envelope.at_ms);
        for field in &envelope.redaction.fields {
            fields.push(format!("/events/{}{}", index, field));
        }
        events.push(envelope.payload);
    }
    Ok(TraceEnvelope {
        schema_version: TRACE_SCHEMA_VERSION,
        trace_id: Some(log.trace_id().to_string()),
        kind: AGENT_TRACE_ENVELOPE_KIND.to_string(),
        at_ms,
        payload: JsonValue::Object(vec![
            (
                "traceId".to_string(),
                JsonValue::String(log.trace_id().to_string()),
            ),
            ("events".to_string(), JsonValue::Array(events)),
        ]),
        redaction: RedactionReport::new(redactor.policy_id(), fields),
    })
}

/// CLI 可直接放进 `agent run` payload 的 `kitx.trace/v1` 文档：
/// `{schema, schemaVersion, traceId, kind:"agent.trace", envelopes:[<TraceEnvelope JSON>...]}`。
pub fn agent_trace_envelopes_document(log: &TraceLog) -> Result<JsonValue, RedactionFailure> {
    let envelopes = trace_log_envelopes(log)?;
    Ok(JsonValue::Object(vec![
        (
            "schema".to_string(),
            JsonValue::String(TRACE_SCHEMA_ID.to_string()),
        ),
        (
            "schemaVersion".to_string(),
            JsonValue::Number(Number::new(TRACE_SCHEMA_VERSION.to_string())),
        ),
        (
            "traceId".to_string(),
            JsonValue::String(log.trace_id().to_string()),
        ),
        (
            "kind".to_string(),
            JsonValue::String(AGENT_TRACE_ENVELOPE_KIND.to_string()),
        ),
        (
            "envelopes".to_string(),
            JsonValue::Array(envelopes.iter().map(TraceEnvelope::to_json).collect()),
        ),
    ]))
}

/// 把整条 `TraceLog` 的信封写进统一 sink；先全部构造（任一条脱敏失败 → 一条都不写）。
pub fn emit_trace_log_envelopes(
    log: &TraceLog,
    sink: &dyn TraceEnvelopeSink,
) -> Result<usize, TraceSinkError> {
    let envelopes = trace_log_envelopes(log).map_err(redaction_sink_error)?;
    for envelope in &envelopes {
        sink.write(envelope)?;
    }
    Ok(envelopes.len())
}

/// 共享 JSONL sink 的 agent 侧入口：把 `TraceLog` 的每条事件信封追加到 `path`（每行一个）。
pub fn write_trace_log_jsonl(
    path: impl Into<PathBuf>,
    log: &TraceLog,
) -> Result<usize, TraceSinkError> {
    let envelopes = trace_log_envelopes(log).map_err(redaction_sink_error)?;
    JsonlTraceEnvelopeSink::new(path).write_all(&envelopes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_model_gateway::observability::{InMemoryTraceEnvelopeSink, RedactionReport};
    use kitx_standard::json::{parse_json, to_json_string};

    use crate::trace::TraceEvent;

    fn tool_started(input: JsonValue) -> TraceEvent {
        TraceEvent {
            at_ms: 10,
            step: 2,
            kind: TraceEventKind::ToolCallStarted {
                capability: "kitx.image.styleTransfer@1".to_string(),
                input,
            },
        }
    }

    fn sensitive_input() -> JsonValue {
        parse_json(
            r#"{"token":"tok-abc-123","password":"hunter2","photoPath":"C:\\Users\\demo\\photo.jpg","email":"demo@example.com","style":"watercolor"}"#,
        )
        .expect("valid fixture")
    }

    #[test]
    fn default_envelope_redacts_sensitive_input_and_keeps_audit_facts() {
        let event = tool_started(sensitive_input());
        let envelope = trace_event_envelope("tr-1", &event).expect("default redaction");
        let text = to_json_string(&envelope.to_json());
        for leaked in ["tok-abc-123", "hunter2", "demo@example.com", "demo"] {
            assert!(!text.contains(leaked), "leaked {leaked}: {text}");
        }
        assert!(text.contains("watercolor"));
        assert!(text.contains("kitx.image.styleTransfer@1"));
        assert!(text.contains("inputDigest"));
        assert_eq!(envelope.kind, "tool_call_started");
        assert_eq!(envelope.trace_id.as_deref(), Some("tr-1"));
        assert_eq!(envelope.redaction.policy, DEFAULT_REDACTION_POLICY_ID);
        assert!(envelope
            .redaction
            .fields
            .contains(&"/input/token".to_string()));
        assert!(envelope
            .redaction
            .fields
            .contains(&"/input/password".to_string()));
        assert!(envelope
            .redaction
            .fields
            .contains(&"/input/photoPath".to_string()));
    }

    #[test]
    fn sanitized_trace_log_stays_compatible_with_existing_trace_json() {
        let mut log = TraceLog::new("tr-1");
        log.record(tool_started(sensitive_input()));
        let raw = log.to_json();
        let sanitized = log.to_sanitized_json().expect("default redaction");
        assert_eq!(
            sanitized.lookup("traceId").and_then(|value| value.as_str()),
            raw.lookup("traceId").and_then(|value| value.as_str())
        );
        let sanitized_events = sanitized
            .lookup("events")
            .and_then(|value| value.as_array())
            .expect("events array");
        let raw_events = raw
            .lookup("events")
            .and_then(|value| value.as_array())
            .expect("events array");
        assert_eq!(sanitized_events.len(), raw_events.len());
        for key in ["atMs", "step", "kind", "capability"] {
            assert_eq!(sanitized_events[0].lookup(key), raw_events[0].lookup(key));
        }
        assert!(sanitized_events[0].lookup("input").is_some());
        assert!(sanitized.lookup("redaction").is_some());
        let text = to_json_string(&sanitized);
        assert!(!text.contains("hunter2"));
        assert!(!text.contains("tok-abc-123"));
        assert!(text.contains("watercolor"));
    }

    #[test]
    fn sanitized_sink_writes_redacted_envelopes_to_the_outlet() {
        let outlet = Arc::new(InMemoryTraceEnvelopeSink::new());
        let mut sink = SanitizedTraceSink::new("tr-1", outlet.clone());
        let event = tool_started(sensitive_input());
        TraceSink::record(&mut sink, &event);
        assert_eq!(sink.dropped(), 0);
        assert_eq!(outlet.len(), 1);
        let envelope = outlet.last().expect("one envelope");
        assert_eq!(envelope.kind, "tool_call_started");
        let text = envelope.to_json_string();
        assert!(!text.contains("hunter2"));
        assert!(!text.contains("tok-abc-123"));
        assert!(text.contains("watercolor"));
    }

    #[test]
    fn sanitized_sink_is_fail_closed_when_redaction_fails() {
        struct FailingRedactor;
        impl TraceRedactor for FailingRedactor {
            fn policy_id(&self) -> &'static str {
                "test.failing"
            }
            fn redact(
                &self,
                _payload: &mut JsonValue,
            ) -> Result<RedactionReport, RedactionFailure> {
                Err(RedactionFailure::new(
                    "test_failure",
                    "redactor unavailable",
                ))
            }
        }
        let outlet = Arc::new(InMemoryTraceEnvelopeSink::new());
        let mut sink =
            SanitizedTraceSink::with_redactor("tr-1", outlet.clone(), Arc::new(FailingRedactor));
        let event = tool_started(sensitive_input());
        TraceSink::record(&mut sink, &event);
        assert!(outlet.is_empty(), "fail-closed: 不得写出原事件");
        assert_eq!(sink.dropped(), 1);
        assert!(sink
            .last_error()
            .expect("last error")
            .contains("trace_redaction_failed"));
        let error = TraceSink::try_record(&mut sink, &event).expect_err("still failing");
        assert_eq!(error.code, "trace_redaction_failed");
        assert!(outlet.is_empty());
    }

    #[test]
    fn missing_or_untrusted_evidence_is_unknown_not_local() {
        let location =
            crate::model::ModelLocation::new("gw-local", "pc-node", "qwen3-8b-local", true);
        assert_eq!(location.effective_locality(), "unknown");
        let json = location.to_json();
        assert_eq!(
            json.lookup("locality").and_then(|v| v.as_str()),
            Some("unknown")
        );
        assert_eq!(json.lookup("local").and_then(|v| v.as_bool()), Some(true));
        assert!(json.lookup("evidence").expect("evidence key").is_null());

        let reported = location
            .clone()
            .with_evidence(crate::model::LocationEvidence {
                source: crate::model::LocationEvidenceSource::ModelReported,
                gateway: Some("gw-local".to_string()),
                node: Some("pc-node".to_string()),
                provider: Some("p-local".to_string()),
                model: Some("qwen3-8b-local".to_string()),
                locality: Some(crate::model::ModelLocality::Local),
                binding_source: None,
                binding_digest: None,
                call_id: None,
            });
        assert_eq!(reported.effective_locality(), "unknown");

        let conflicting = location
            .clone()
            .with_evidence(crate::model::LocationEvidence {
                source: crate::model::LocationEvidenceSource::Execution,
                gateway: Some("gw-local".to_string()),
                node: Some("some-other-node".to_string()),
                provider: Some("p-local".to_string()),
                model: Some("qwen3-8b-local".to_string()),
                locality: Some(crate::model::ModelLocality::Local),
                binding_source: None,
                binding_digest: None,
                call_id: None,
            });
        assert_eq!(conflicting.effective_locality(), "unknown");

        let verified = location.with_evidence(crate::model::LocationEvidence {
            source: crate::model::LocationEvidenceSource::Execution,
            gateway: Some("gw-local".to_string()),
            node: Some("pc-node".to_string()),
            provider: Some("p-local".to_string()),
            model: Some("qwen3-8b-local".to_string()),
            locality: Some(crate::model::ModelLocality::Local),
            binding_source: Some(kitx_model_gateway::BindingSource::ExplicitRef),
            binding_digest: Some("sha256:demo".to_string()),
            call_id: None,
        });
        assert_eq!(verified.effective_locality(), "local");
    }

    #[test]
    fn trace_log_envelopes_cover_every_event_with_redaction() {
        let mut log = TraceLog::new("tr-1");
        log.record(tool_started(sensitive_input()));
        let mut second = tool_started(sensitive_input());
        second.at_ms = 20;
        second.step = 3;
        log.record(second);
        let envelopes = trace_log_envelopes(&log).expect("envelopes");
        assert_eq!(envelopes.len(), 2);
        assert_eq!(envelopes[0].kind, "tool_call_started");
        assert_eq!(envelopes[1].at_ms, 20);
        assert_eq!(envelopes[1].trace_id.as_deref(), Some("tr-1"));
        assert_eq!(envelopes[0].schema_version, TRACE_SCHEMA_VERSION);
        let text = envelopes[1].to_json_string();
        assert!(!text.contains("hunter2"));
        assert!(!text.contains("tok-abc-123"));
        assert!(text.contains("inputDigest"));
        assert!(envelopes[1]
            .redaction
            .fields
            .contains(&"/input/token".to_string()));
    }

    #[test]
    fn trace_log_envelope_aggregates_events_and_redaction_fields() {
        let mut log = TraceLog::new("tr-agg");
        log.record(tool_started(sensitive_input()));
        let mut second = tool_started(sensitive_input());
        second.at_ms = 25;
        log.record(second);
        let envelope = trace_log_envelope(&log).expect("aggregate");
        assert_eq!(envelope.kind, AGENT_TRACE_ENVELOPE_KIND);
        assert_eq!(envelope.kind, "agent.trace");
        assert_eq!(envelope.trace_id.as_deref(), Some("tr-agg"));
        assert_eq!(envelope.at_ms, 25);
        assert_eq!(envelope.schema_version, TRACE_SCHEMA_VERSION);
        assert_eq!(
            envelope
                .payload
                .lookup("traceId")
                .and_then(|value| value.as_str()),
            Some("tr-agg")
        );
        let events = envelope
            .payload
            .lookup("events")
            .and_then(|value| value.as_array())
            .expect("events");
        assert_eq!(events.len(), 2);
        assert!(envelope
            .redaction
            .fields
            .contains(&"/events/0/input/token".to_string()));
        assert!(envelope
            .redaction
            .fields
            .contains(&"/events/1/input/password".to_string()));
        assert_eq!(envelope.redaction.policy, DEFAULT_REDACTION_POLICY_ID);
        let text = envelope.to_json_string();
        assert!(!text.contains("hunter2"));
        assert!(!text.contains("tok-abc-123"));
        assert!(text.contains("inputDigest"));
    }

    #[test]
    fn agent_trace_envelopes_document_is_kitx_trace_v1() {
        let mut log = TraceLog::new("tr-doc");
        log.record(tool_started(sensitive_input()));
        let doc = agent_trace_envelopes_document(&log).expect("doc");
        assert_eq!(
            doc.lookup("schema").and_then(|value| value.as_str()),
            Some(TRACE_SCHEMA_ID)
        );
        assert_eq!(
            doc.lookup("schemaVersion")
                .and_then(|value| value.as_integer()),
            Some(1)
        );
        assert_eq!(
            doc.lookup("traceId").and_then(|value| value.as_str()),
            Some("tr-doc")
        );
        let envelopes = doc
            .lookup("envelopes")
            .and_then(|value| value.as_array())
            .expect("envelopes");
        assert_eq!(envelopes.len(), 1);
        assert_eq!(
            envelopes[0]
                .lookup("schema")
                .and_then(|value| value.as_str()),
            Some(TRACE_SCHEMA_ID)
        );
        assert_eq!(
            envelopes[0].lookup("kind").and_then(|value| value.as_str()),
            Some("tool_call_started")
        );
        let text = to_json_string(&doc);
        assert!(!text.contains("hunter2"));
        assert!(!text.contains("tok-abc-123"));
        // 既有兼容视图保持不变。
        let compat = sanitized_trace_json(&log).expect("compat");
        assert!(compat.lookup("events").is_some());
        assert!(compat.lookup("redaction").is_some());
    }

    #[test]
    fn write_trace_log_jsonl_appends_one_envelope_per_line() {
        let mut log = TraceLog::new("tr-jsonl");
        log.record(tool_started(sensitive_input()));
        let mut second = tool_started(sensitive_input());
        second.at_ms = 20;
        log.record(second);
        let path = std::env::temp_dir().join(format!(
            "kitx-agent-trace-jsonl-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let written = write_trace_log_jsonl(path.clone(), &log).expect("write jsonl");
        assert_eq!(written, 2);
        let text = std::fs::read_to_string(&path).expect("read back");
        let _ = std::fs::remove_file(&path);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let parsed = parse_json(lines[0]).expect("JSONL line is JSON");
        assert_eq!(
            parsed.lookup("schema").and_then(|value| value.as_str()),
            Some(TRACE_SCHEMA_ID)
        );
        assert_eq!(
            parsed.lookup("kind").and_then(|value| value.as_str()),
            Some("tool_call_started")
        );
        assert_eq!(
            parsed.lookup("traceId").and_then(|value| value.as_str()),
            Some("tr-jsonl")
        );
        assert!(!lines[0].contains("tok-abc-123"));
    }

    #[test]
    fn emit_trace_log_envelopes_writes_through_shared_sink() {
        let mut log = TraceLog::new("tr-emit");
        log.record(tool_started(sensitive_input()));
        let sink = InMemoryTraceEnvelopeSink::new();
        let written = emit_trace_log_envelopes(&log, &sink).expect("emit");
        assert_eq!(written, 1);
        assert_eq!(sink.len(), 1);
        assert_eq!(sink.last().expect("envelope").kind, "tool_call_started");
        assert!(!sink.last().unwrap().to_json_string().contains("hunter2"));
    }

    #[test]
    fn trace_log_envelopes_with_failing_redactor_is_err() {
        struct FailingRedactor;
        impl TraceRedactor for FailingRedactor {
            fn policy_id(&self) -> &'static str {
                "test.failing"
            }
            fn redact(
                &self,
                _payload: &mut JsonValue,
            ) -> Result<RedactionReport, RedactionFailure> {
                Err(RedactionFailure::new(
                    "test_failure",
                    "redactor unavailable",
                ))
            }
        }
        let mut log = TraceLog::new("tr-fail");
        log.record(tool_started(sensitive_input()));
        let failure = trace_log_envelopes_with(&log, &FailingRedactor).expect_err("must fail");
        assert_eq!(failure.code, "test_failure");
        let failure = trace_log_envelope_with(&log, &FailingRedactor).expect_err("must fail");
        assert_eq!(failure.code, "test_failure");
    }
}
