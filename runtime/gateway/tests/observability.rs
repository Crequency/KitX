//! 统一 Trace 脱敏与位置证据的最小测试（未运行；交由集成 owner 排期）。

use std::sync::Arc;

use kitx_model_gateway::*;
use kitx_standard::json::{parse_json, JsonValue};

fn local_model() -> ModelDescriptor {
    ModelDescriptor::new(
        "qwen2.5-vl-7b",
        "p-local",
        ModelLocality::Local,
        Some("pc-kitx-01"),
        "qwen2.5",
    )
    .with_input_modalities(vec![Modality::Text, Modality::Image])
    .with_context_window(32_768)
    .with_tools(true)
    .with_privacy(PrivacyClass::LocalOnly)
    .with_prompt_template("kitx.style-transfer.chat", "2026-12-18.3")
}

fn local_requirement() -> ModelRequirement {
    ModelRequirement::new()
        .with_locality(ModelLocality::Local)
        .require_input_modality(Modality::Text)
        .with_max_privacy(PrivacyClass::LocalOnly)
}

fn sample_record() -> ModelCallRecord {
    ModelCallRecord {
        call_id: "call-9".to_string(),
        trace_id: Some("trace-9".to_string()),
        request_id: None,
        model_id: "qwen2.5-vl-7b".to_string(),
        provider_id: "p-local".to_string(),
        locality: ModelLocality::Local,
        device_id: Some("pc-kitx-01".to_string()),
        gateway_id: None,
        context_window: 32_768,
        prompt_template_id: "kitx.style-transfer.chat".to_string(),
        prompt_template_version: "2026-12-18.3".to_string(),
        started_at_ms: 1_000,
        duration_ms: 7,
        usage: Usage::new(3, 2, 0),
        outcome: CallOutcome::Succeeded,
        finish_reason: None,
        tool_calls: Vec::new(),
        streamed: false,
    }
}

#[test]
fn gateway_response_and_record_carry_execution_location_evidence() {
    let clock = Arc::new(ManualClock::new(1_000));
    let trace = Arc::new(InMemoryTraceSink::new());
    let mut gateway = ModelGateway::new(clock.clone()).with_trace_sink(trace.clone());
    gateway.register_model(local_model()).unwrap();
    let backend =
        Arc::new(DeterministicMockBackend::new("p-local").with_advance_clock(clock.clone(), 7));
    backend.enqueue_response(ModelOutput::text("ok", Usage::new(3, 2, 0)));
    gateway.register_backend(backend).unwrap();

    let request =
        ModelRequest::new(local_requirement()).with_message(Message::user("hello local model"));
    let control = CallControl::new().with_trace_id("trace-9");
    let response = gateway.invoke(&request, &control).unwrap();

    // 1) gateway response：证据来自实际绑定快照（execution），不是模型自述。
    let evidence = &response.location_evidence;
    assert_eq!(evidence.source, LocationEvidenceSource::Execution);
    assert_eq!(evidence.source.as_str(), "execution");
    assert_eq!(evidence.gateway, None);
    assert_eq!(evidence.node.as_deref(), Some("pc-kitx-01"));
    assert_eq!(evidence.provider.as_deref(), Some("p-local"));
    assert_eq!(evidence.model.as_deref(), Some("qwen2.5-vl-7b"));
    assert_eq!(evidence.locality, Some(ModelLocality::Local));
    assert_eq!(
        evidence.binding_source,
        Some(BindingSource::RequirementMatch)
    );
    assert!(evidence
        .binding_digest
        .as_deref()
        .unwrap()
        .starts_with("sha256:"));
    assert_eq!(evidence.call_id.as_deref(), Some(response.call_id.as_str()));
    assert_eq!(evidence.verified_locality(), Some(ModelLocality::Local));
    let json = evidence.to_json();
    assert_eq!(
        json.lookup("source").and_then(|value| value.as_str()),
        Some("execution")
    );
    assert_eq!(
        json.lookup("provider").and_then(|value| value.as_str()),
        Some("p-local")
    );
    assert_eq!(
        json.lookup("locality").and_then(|value| value.as_str()),
        Some("local")
    );
    assert_eq!(
        json.lookup("bindingSource")
            .and_then(|value| value.as_str()),
        Some("requirement_match")
    );

    // 2) ModelCallRecord：从 Trace 事实还原的证据 source = trace。
    let records = trace.records();
    assert_eq!(records.len(), 1);
    let record_evidence = records[0].location_evidence();
    assert_eq!(record_evidence.source, LocationEvidenceSource::Trace);
    assert_eq!(record_evidence.call_id.as_deref(), Some("call-1"));
    assert_eq!(record_evidence.node.as_deref(), Some("pc-kitx-01"));
    assert_eq!(record_evidence.locality, Some(ModelLocality::Local));
    assert_eq!(
        record_evidence.verified_locality(),
        Some(ModelLocality::Local)
    );

    // 3) 没有证据 / 自报来源不能被当作 local。
    let unknown = LocationEvidence::unknown();
    assert_eq!(unknown.source, LocationEvidenceSource::Unknown);
    assert!(!unknown.is_trusted());
    assert_eq!(unknown.verified_locality(), None);
    let reported = LocationEvidence::from_binding(&response.binding, Some("call-1"))
        .with_source(LocationEvidenceSource::ModelReported);
    assert!(!reported.is_trusted());
    assert_eq!(reported.verified_locality(), None);
}

#[test]
fn sanitized_model_trace_sink_writes_only_redacted_envelopes() {
    let clock = Arc::new(ManualClock::new(1_000));
    let outlet = Arc::new(InMemoryTraceEnvelopeSink::new());
    let sanitized = Arc::new(SanitizedModelTraceSink::new(outlet.clone()));
    let mut gateway = ModelGateway::new(clock.clone()).with_trace_sink(sanitized.clone());
    gateway.register_model(local_model()).unwrap();
    let backend = Arc::new(DeterministicMockBackend::new("p-local"));
    backend.enqueue_response(ModelOutput::text("ok", Usage::new(3, 2, 0)));
    gateway.register_backend(backend).unwrap();

    let request = ModelRequest::new(local_requirement())
        .with_message(Message::user("这句 prompt 不应出现在 Trace 信封里"));
    let control = CallControl::new()
        .with_trace_id("trace-redact")
        .with_request_id("req-1");
    gateway.invoke(&request, &control).unwrap();

    assert_eq!(sanitized.dropped(), 0);
    assert_eq!(outlet.len(), 1);
    let envelope = outlet.last().expect("one envelope");
    assert_eq!(envelope.kind, "model_call");
    assert_eq!(envelope.schema_version, TRACE_SCHEMA_VERSION);
    assert_eq!(envelope.trace_id.as_deref(), Some("trace-redact"));
    assert_eq!(envelope.redaction.policy, DEFAULT_REDACTION_POLICY_ID);
    assert_eq!(
        envelope
            .payload
            .lookup("modelId")
            .and_then(|value| value.as_str()),
        Some("qwen2.5-vl-7b")
    );
    let text = envelope.to_json_string();
    assert!(!text.contains("这句 prompt"));
    let parsed = parse_json(&text).expect("envelope JSON is parseable");
    assert_eq!(parsed, envelope.to_json());
}

#[test]
fn sanitized_model_trace_sink_drops_the_record_when_redaction_fails() {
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

    let outlet = Arc::new(InMemoryTraceEnvelopeSink::new());
    let sink = SanitizedModelTraceSink::with_redactor(outlet.clone(), Arc::new(FailingRedactor));
    let record = sample_record();
    sink.record(&record);
    assert!(outlet.is_empty(), "fail-closed: 不得写出未脱敏记录");
    assert_eq!(sink.dropped(), 1);
    assert!(sink
        .last_error()
        .expect("last error")
        .contains("trace_redaction_failed"));
    let error = sink.try_record(&record).expect_err("still failing");
    assert_eq!(error.code, "trace_redaction_failed");
    assert!(outlet.is_empty());
}

#[test]
fn jsonl_sink_appends_one_sanitized_envelope_per_line() {
    let record = sample_record();
    let envelope = model_call_envelope(&record).expect("default redaction");
    let path = std::env::temp_dir().join(format!(
        "kitx-gateway-trace-observability-{}-{}.jsonl",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    let file_sink = JsonlTraceEnvelopeSink::new(path.clone());
    file_sink.write(&envelope).expect("first line");
    file_sink.write(&envelope).expect("second line");
    let text = std::fs::read_to_string(&path).expect("read back");
    let _ = std::fs::remove_file(&path);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2);
    let parsed = parse_json(lines[0]).expect("JSONL line is JSON");
    assert_eq!(
        parsed.lookup("kind").and_then(|value| value.as_str()),
        Some("model_call")
    );
}

#[test]
fn jsonl_sink_write_all_and_shared_append_helper_batch_lines() {
    let record = sample_record();
    let envelope = model_call_envelope(&record).expect("default redaction");
    let path = std::env::temp_dir().join(format!(
        "kitx-gateway-trace-jsonl-batch-{}-{}.jsonl",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    let sink = JsonlTraceEnvelopeSink::new(path.clone());
    assert_eq!(sink.write_all(&[]).expect("empty batch"), 0);
    assert!(!path.exists(), "空切片不应创建文件");
    let written = sink
        .write_all(&[envelope.clone(), envelope.clone()])
        .expect("batch write");
    assert_eq!(written, 2);
    let appended = append_trace_envelopes_jsonl(path.clone(), std::slice::from_ref(&envelope))
        .expect("shared append");
    assert_eq!(appended, 1);
    let text = std::fs::read_to_string(&path).expect("read back");
    let _ = std::fs::remove_file(&path);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3);
    for line in lines {
        let parsed = parse_json(line).expect("JSONL line is JSON");
        assert_eq!(
            parsed.lookup("schema").and_then(|value| value.as_str()),
            Some(TRACE_SCHEMA_ID)
        );
    }
}
