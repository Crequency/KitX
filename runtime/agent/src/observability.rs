//! Agent 侧的可观察性桥：把 `TraceEvent` 投影成统一脱敏的 `kitx.trace/v1` 信封。
//!
//! - [`trace_event_envelope`]：单条事件 → 统一信封（默认策略脱敏，保留 `inputDigest`/`outputDigest`）；
//! - [`sanitized_trace_json`]：`TraceLog` 的脱敏兼容视图（与 `TraceLog::to_json()` 同形，追加上报摘要）；
//! - [`SanitizedTraceSink`]：实现 agent `TraceSink` 的适配器，**先脱敏再写** 统一
//!   `TraceEnvelopeSink`；脱敏失败即丢弃并计数（fail-closed），绝不写原事件。

use std::sync::Arc;

use kitx_model_gateway::observability::{
    RedactionFailure, TraceEnvelope, TraceEnvelopeSink, TraceRedactionPolicy, TraceRedactor,
    TraceSinkError, DEFAULT_REDACTION_POLICY_ID,
};
use kitx_standard::json::JsonValue;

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
            .map_err(|failure| {
                TraceSinkError::new(
                    "trace_redaction_failed",
                    format!("{}: {}", failure.code, failure.message),
                )
            })?;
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
}
