//! 第三波：harness Trace/Span → 统一 `kitx.trace/v1` 信封的脱敏测试（未运行）。

use kitx_harness::observability::{
    emit_trace_envelopes, sanitized_harness_trace_json, span_envelope, span_envelope_with,
    trace_envelope, trace_envelope_with, trace_span_envelopes, HARNESS_SPAN_ENVELOPE_KIND_PREFIX,
    HARNESS_TRACE_ENVELOPE_KIND,
};
use kitx_harness::trace::{CapabilityRef, InputSource, TraceInput, TraceOutput};
use kitx_harness::{Origin, Span, SpanKind, Trace, Value};
use kitx_model_gateway::observability::{
    InMemoryTraceEnvelopeSink, RedactionFailure, RedactionReport, TraceRedactor,
};
use kitx_workflow::kitx_standard::json::{parse_json, to_json_string, JsonValue};

fn sample_trace() -> Trace {
    let mut span = Span::new("s1", SpanKind::Capability, Origin::AgentPlanned, 100);
    span.capability = Some(CapabilityRef {
        capability: "kitx.image.styleTransfer".to_string(),
        major: 1,
        revision: "r1".to_string(),
    });
    span.ended_ms = 160;
    span.inputs = vec![
        TraceInput::literal(
            "photo",
            Value::text("C:\\Users\\demo\\Pictures\\private.png"),
            InputSource::UserChosen,
        ),
        TraceInput::literal("token", Value::text("tok-abc-123"), InputSource::Constant),
        TraceInput::literal("style", Value::text("watercolor"), InputSource::Constant),
    ];
    span.outputs = vec![TraceOutput::new(
        "image",
        Value::text("kitx-fs://phone/photos/latest.jpg"),
    )];
    span.notes = vec!["读取 /home/alice/private.png".to_string()];
    let mut trace = Trace::new("trace-h1", "sess-1", "把照片变水彩", 100);
    trace.record(span);
    trace
}

#[test]
fn span_envelope_redacts_inputs_outputs_and_notes_and_keeps_digests() {
    let trace = sample_trace();
    let span = &trace.spans[0];
    let envelope = span_envelope(&trace.trace_id, span).expect("envelope");
    assert_eq!(envelope.trace_id.as_deref(), Some("trace-h1"));
    assert!(envelope.kind.starts_with(HARNESS_SPAN_ENVELOPE_KIND_PREFIX));
    assert!(envelope.kind.contains("capability"));
    let text = envelope.to_json_string();
    for leaked in ["tok-abc-123", "demo", "alice", "kitx-fs://"] {
        assert!(!text.contains(leaked), "leaked {leaked}: {text}");
    }
    assert!(text.contains("watercolor"));
    assert!(text.contains("valueDigest"));
    assert!(envelope
        .redaction
        .fields
        .iter()
        .any(|field| field == "/inputs/1/value"));
    assert!(envelope
        .redaction
        .fields
        .iter()
        .any(|field| field.contains("/inputs/0/value")));
    assert!(envelope
        .redaction
        .fields
        .iter()
        .any(|field| field.contains("/notes/0")));
}

#[test]
fn sanitized_harness_trace_json_is_compatible_and_redacted() {
    let trace = sample_trace();
    let sanitized = sanitized_harness_trace_json(&trace).expect("sanitized");
    assert_eq!(
        sanitized.lookup("traceId").and_then(|value| value.as_str()),
        Some("trace-h1")
    );
    assert_eq!(
        sanitized
            .lookup("sessionId")
            .and_then(|value| value.as_str()),
        Some("sess-1")
    );
    let spans = sanitized
        .lookup("spans")
        .and_then(|value| value.as_array())
        .expect("spans");
    assert_eq!(spans.len(), 1);
    assert!(spans[0].lookup("spanId").is_some());
    assert!(sanitized.lookup("redaction").is_some());
    assert!(sanitized.lookup("intentDigest").is_some());
    let text = to_json_string(&sanitized);
    for leaked in ["tok-abc-123", "demo", "alice", "kitx-fs://"] {
        assert!(!text.contains(leaked), "leaked {leaked}: {text}");
    }
    assert!(text.contains("valueDigest"));
    assert!(text.contains("watercolor"));
}

#[test]
fn trace_envelope_and_span_envelopes_share_trace_id_and_redact() {
    let trace = sample_trace();
    let envelopes = trace_span_envelopes(&trace).expect("span envelopes");
    assert_eq!(envelopes.len(), 1);
    assert_eq!(envelopes[0].trace_id.as_deref(), Some("trace-h1"));
    let whole = trace_envelope(&trace).expect("trace envelope");
    assert_eq!(whole.kind, HARNESS_TRACE_ENVELOPE_KIND);
    let text = whole.to_json_string();
    assert!(!text.contains("tok-abc-123"));
    assert!(!text.contains("demo"));
    assert!(text.contains("intentDigest"));
    assert!(text.contains("valueDigest"));
}

#[test]
fn failing_redactor_is_fail_closed_and_emit_writes_envelopes() {
    struct FailingRedactor;
    impl TraceRedactor for FailingRedactor {
        fn policy_id(&self) -> &'static str {
            "test.failing"
        }
        fn redact(&self, _payload: &mut JsonValue) -> Result<RedactionReport, RedactionFailure> {
            Err(RedactionFailure::new(
                "test_failure",
                "redactor unavailable",
            ))
        }
    }
    let trace = sample_trace();
    let failure = trace_envelope_with(&trace, &FailingRedactor).expect_err("must fail");
    assert_eq!(failure.code, "test_failure");
    let failure = span_envelope_with(&trace.trace_id, &trace.spans[0], &FailingRedactor)
        .expect_err("must fail");
    assert_eq!(failure.code, "test_failure");

    let sink = InMemoryTraceEnvelopeSink::new();
    let written = emit_trace_envelopes(&trace, &sink).expect("emit");
    assert_eq!(written, 1);
    assert_eq!(sink.len(), 1);
    let envelope = sink.last().expect("envelope");
    assert!(envelope.kind.starts_with(HARNESS_SPAN_ENVELOPE_KIND_PREFIX));
    assert!(!envelope.to_json_string().contains("tok-abc-123"));
}

#[test]
fn harness_json_round_trips_through_standard_json() {
    let trace = sample_trace();
    let raw = trace.to_json().render();
    let normalized = parse_json(&raw).expect("harness JSON is standard JSON");
    assert!(normalized.lookup("traceId").is_some());
    assert_eq!(to_json_string(&normalized).is_empty(), false);
}
