//! 第三波：workflow Trace → 统一 `kitx.trace/v1` 信封的脱敏测试（未运行，交由集成 owner 排期）。

use kitx_model_gateway::observability::{
    InMemoryTraceEnvelopeSink, RedactionFailure, RedactionReport, TraceRedactor,
};
use kitx_standard::json::{parse_json, to_json_string, JsonValue};
use kitx_workflow::observability::{
    emit_run_result_envelopes, run_result_envelope, sanitized_run_result_json,
    sanitized_workflow_trace_json, trace_event_envelope, trace_event_envelope_with,
    WORKFLOW_RUN_ENVELOPE_KIND,
};
use kitx_workflow::{
    NodeRunRecord, NodeStatus, RunRecord, RunResult, RunStatus, TraceEvent, TraceEventKind, Usage,
    ValidationReport,
};

fn secret_detail() -> JsonValue {
    parse_json(
        r#"{"resolvedInputs":{"photo":"C:\\Users\\demo\\Pictures\\private.png","token":"tok-abc-123","style":"watercolor"}}"#,
    )
    .expect("valid fixture")
}

fn sample_event() -> TraceEvent {
    TraceEvent {
        seq: 1,
        at_ms: 100,
        run_id: "run-1".to_string(),
        trace_id: "trace-1".to_string(),
        kind: TraceEventKind::NodeSkipped,
        node_id: Some("style".to_string()),
        capability: Some("kitx.image.styleTransfer".to_string()),
        detail: secret_detail(),
    }
}

fn sample_record() -> RunRecord {
    let mut node = NodeRunRecord::new("style");
    node.status = NodeStatus::Succeeded;
    node.attempts = 1;
    node.inputs = vec![(
        "photo".to_string(),
        parse_json(r#"{"path":"C:\\Users\\demo\\private.png","token":"tok-abc-123"}"#)
            .expect("valid fixture"),
    )];
    node.ports = vec![(
        "image".to_string(),
        parse_json(r#"{"uri":"kitx-fs://phone/photos/latest.jpg"}"#).expect("valid fixture"),
    )];
    node.output =
        Some(parse_json(r#"{"uri":"kitx-fs://phone/photos/latest.jpg"}"#).expect("valid fixture"));
    node.invocation_id = Some("inv-1".to_string());
    node.started_at_ms = Some(10);
    node.ended_at_ms = Some(20);
    RunRecord {
        run_id: "run-1".to_string(),
        trace_id: "trace-1".to_string(),
        workflow_id: "wf-1".to_string(),
        workflow_revision: 1,
        status: RunStatus::Succeeded,
        started_at_ms: 10,
        ended_at_ms: 20,
        nodes: vec![node],
        outputs: vec![(
            "wallpaper".to_string(),
            parse_json(r#"{"path":"C:\\Users\\demo\\wall.png"}"#).expect("valid fixture"),
        )],
        usage: Usage::default(),
        error: None,
        trace: vec![sample_event()],
    }
}

fn sample_result() -> RunResult {
    let record = sample_record();
    RunResult {
        run_id: "run-1".to_string(),
        status: RunStatus::Succeeded,
        outputs: record.outputs.clone(),
        record,
        validation: ValidationReport::default(),
        error: None,
    }
}

#[test]
fn workflow_event_envelope_redacts_detail_and_keeps_digest() {
    let envelope = trace_event_envelope(&sample_event()).expect("envelope");
    assert_eq!(envelope.trace_id.as_deref(), Some("trace-1"));
    assert_eq!(envelope.kind, "node.skipped");
    assert_eq!(envelope.at_ms, 100);
    let text = to_json_string(&envelope.to_json());
    assert!(!text.contains("tok-abc-123"), "{text}");
    assert!(!text.contains("demo"), "{text}");
    assert!(text.contains("watercolor"));
    assert!(text.contains("detailDigest"));
    assert!(envelope
        .redaction
        .fields
        .contains(&"/detail/resolvedInputs/token".to_string()));
    assert!(envelope
        .redaction
        .fields
        .contains(&"/detail/resolvedInputs/photo".to_string()));
}

#[test]
fn run_result_envelope_redacts_outputs_nodes_and_trace_but_keeps_digests() {
    let result = sample_result();
    let envelope = run_result_envelope(&result).expect("envelope");
    assert_eq!(envelope.kind, WORKFLOW_RUN_ENVELOPE_KIND);
    assert_eq!(envelope.trace_id.as_deref(), Some("trace-1"));
    let text = to_json_string(&envelope.to_json());
    for leaked in ["tok-abc-123", "demo", "kitx-fs://"] {
        assert!(!text.contains(leaked), "leaked {leaked}: {text}");
    }
    assert!(text.contains("outputsDigest"));
    assert!(text.contains("inputsDigest"));
    assert!(text.contains("portsDigest"));
    assert!(text.contains("traceDigest"));
    assert!(text.contains("detailDigest"));
    assert!(text.contains("kitx.image.styleTransfer"));
    assert!(!envelope.redaction.is_empty());
}

#[test]
fn sanitized_workflow_trace_json_is_compatible_and_redacted() {
    let record = sample_record();
    let sanitized = sanitized_workflow_trace_json(&record).expect("sanitized");
    assert_eq!(
        sanitized.lookup("traceId").and_then(|value| value.as_str()),
        Some("trace-1")
    );
    assert_eq!(
        sanitized.lookup("runId").and_then(|value| value.as_str()),
        Some("run-1")
    );
    let events = sanitized
        .lookup("events")
        .and_then(|value| value.as_array())
        .expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].lookup("kind").and_then(|value| value.as_str()),
        Some("node.skipped")
    );
    assert_eq!(
        events[0].lookup("seq").and_then(|value| value.as_integer()),
        Some(1)
    );
    assert!(events[0].lookup("detailDigest").is_some());
    assert!(sanitized.lookup("redaction").is_some());
    let text = to_json_string(&sanitized);
    assert!(!text.contains("tok-abc-123"));
    assert!(!text.contains("demo"));
}

#[test]
fn sanitized_run_result_json_redacts_every_embedded_value_and_emits_envelopes() {
    let result = sample_result();
    let sanitized = sanitized_run_result_json(&result).expect("sanitized");
    let text = to_json_string(&sanitized);
    for leaked in ["tok-abc-123", "demo", "kitx-fs://"] {
        assert!(!text.contains(leaked), "leaked {leaked}: {text}");
    }
    assert!(sanitized.lookup("outputsDigest").is_some());
    assert!(sanitized.lookup("redaction").is_some());
    let record = sanitized.lookup("record").expect("record");
    assert!(record.lookup("traceDigest").is_some());
    let nodes = record
        .lookup("nodes")
        .and_then(|value| value.as_array())
        .expect("nodes");
    assert_eq!(nodes.len(), 1);
    assert!(nodes[0].lookup("inputsDigest").is_some());

    let sink = InMemoryTraceEnvelopeSink::new();
    let written = emit_run_result_envelopes(&result, &sink).expect("emit");
    assert_eq!(written, 1);
    assert_eq!(sink.len(), 1);
    let envelope = sink.last().expect("envelope");
    assert_eq!(envelope.kind, "node.skipped");
}

#[test]
fn failing_redactor_is_fail_closed() {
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
    let event = sample_event();
    let failure = trace_event_envelope_with(&event, &FailingRedactor).expect_err("must fail");
    assert_eq!(failure.code, "test_failure");
    let result = sample_result();
    let failure =
        kitx_workflow::observability::sanitized_run_result_json_with(&result, &FailingRedactor)
            .expect_err("must fail");
    assert_eq!(failure.code, "test_failure");
    let sink = InMemoryTraceEnvelopeSink::new();
    assert!(emit_run_result_envelopes(&result, &sink).is_ok());
}
