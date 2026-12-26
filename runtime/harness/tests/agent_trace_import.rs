//! `agent.trace` → harness Trace / WorkflowDraft 导入测试（切入点 C）。
//!
//! 覆盖：
//! - 正常 `agent.trace`（tool/approval/policy/model/run_finished）导入为 Trace 并提取 Pending 草稿；
//! - 脱敏占位保持 `Value::Redacted`，且 confirm 一次性凭证门禁阻塞（不能当字面量绕过）；
//! - 非法 JSON / 截断 / 错误 schema / 缺字段 fail-closed；
//! - 既有 `workflow.run` JSONL 导入零回归。

use std::rc::Rc;

use kitx_harness::draft::{ConfirmRequest, DraftError, ExtractionOptions, WorkflowDraft};
use kitx_harness::fakes::{DemoConfirmationAuthority, ManualClock};
use kitx_harness::import::{
    import_agent_trace_json, import_agent_trace_jsonl, import_run_json, import_trace_jsonl,
    CatalogCapabilityIndex, ImportError, ImportOptions,
};
use kitx_harness::value::Value;
use kitx_harness::SpanKind;
use kitx_model_gateway::observability::REDACTED;
use kitx_workflow::kitx_standard::json::{parse_json, to_json_string, JsonValue};
use kitx_workflow::{CapabilitySignature, PortType, RecordField, StaticCatalog};

fn resource_type() -> PortType {
    PortType::resource_ref(Some("image/*"))
}

fn signatures() -> Vec<CapabilitySignature> {
    vec![CapabilitySignature::new(
        "kitx.image.styleTransfer",
        1,
        PortType::record(vec![
            RecordField::new("image", resource_type()),
            RecordField::new("style", PortType::string()),
            RecordField::new("strength", PortType::f64_()),
        ])
        .unwrap(),
        PortType::record(vec![RecordField::new("image", resource_type())]).unwrap(),
    )
    .with_effects(&["model:local"])
    .with_contract_digest("sha256:style")]
}

fn index() -> CatalogCapabilityIndex {
    CatalogCapabilityIndex::from_engine_signatures(signatures())
}

fn catalog() -> StaticCatalog {
    let mut catalog = StaticCatalog::new();
    for signature in signatures() {
        catalog.add(signature);
    }
    catalog
}

const NORMAL_AGENT_TRACE: &str = r#"{
  "schema": "kitx.trace/v1",
  "schemaVersion": 1,
  "traceId": "tr-agent-normal",
  "kind": "agent.trace",
  "envelopes": [
    {
      "schema": "kitx.trace/v1",
      "schemaVersion": 1,
      "traceId": "tr-agent-normal",
      "kind": "tool_call_started",
      "atMs": 1000,
      "payload": {
        "atMs": 1000,
        "step": 1,
        "kind": "tool_call_started",
        "capability": "kitx.image.styleTransfer@1",
        "input": {
          "image": {"digest": "sha256:src", "size": 10, "mediaType": "image/jpeg"},
          "style": "watercolor",
          "strength": 0.6
        }
      },
      "redaction": {"policy": "kitx.trace.redact.default-v1", "fields": []}
    },
    {
      "schema": "kitx.trace/v1",
      "schemaVersion": 1,
      "traceId": "tr-agent-normal",
      "kind": "approval_requested",
      "atMs": 1010,
      "payload": {
        "atMs": 1010,
        "step": 1,
        "kind": "approval_requested",
        "request": {
          "approvalId": "apr-1",
          "action": {
            "class": "side_effect_tool",
            "summary": "调用图像风格迁移",
            "capability": {"id": "kitx.image.styleTransfer", "major": 1},
            "permissions": [],
            "requiresApproval": true,
            "costUnits": 0
          },
          "reason": "副作用工具需要批准",
          "requestedAtMs": 1010
        }
      },
      "redaction": {"policy": "kitx.trace.redact.default-v1", "fields": []}
    },
    {
      "schema": "kitx.trace/v1",
      "schemaVersion": 1,
      "traceId": "tr-agent-normal",
      "kind": "approval_resolved",
      "atMs": 1020,
      "payload": {
        "atMs": 1020,
        "step": 1,
        "kind": "approval_resolved",
        "approvalId": "apr-1",
        "approved": true,
        "scope": "once",
        "reason": "用户批准一次"
      },
      "redaction": {"policy": "kitx.trace.redact.default-v1", "fields": []}
    },
    {
      "schema": "kitx.trace/v1",
      "schemaVersion": 1,
      "traceId": "tr-agent-normal",
      "kind": "policy_evaluated",
      "atMs": 1021,
      "payload": {
        "atMs": 1021,
        "step": 1,
        "kind": "policy_evaluated",
        "action": "side_effect_tool",
        "level": "ask",
        "verdict": "allow",
        "source": "policy",
        "reason": "已批准"
      },
      "redaction": {"policy": "kitx.trace.redact.default-v1", "fields": []}
    },
    {
      "schema": "kitx.trace/v1",
      "schemaVersion": 1,
      "traceId": "tr-agent-normal",
      "kind": "model_turn",
      "atMs": 1025,
      "payload": {
        "atMs": 1025,
        "step": 2,
        "kind": "model_turn",
        "purpose": "plan",
        "reason": "规划下一步",
        "usage": {"inputTokens": 1, "outputTokens": 1, "costUnits": 0}
      },
      "redaction": {"policy": "kitx.trace.redact.default-v1", "fields": []}
    },
    {
      "schema": "kitx.trace/v1",
      "schemaVersion": 1,
      "traceId": "tr-agent-normal",
      "kind": "tool_call_finished",
      "atMs": 1120,
      "payload": {
        "atMs": 1120,
        "step": 1,
        "kind": "tool_call_finished",
        "invocationId": "inv-1",
        "capability": "kitx.image.styleTransfer@1",
        "status": "succeeded",
        "output": {
          "image": {"digest": "sha256:styled", "size": 20, "mediaType": "image/png"}
        },
        "binding": {
          "providerId": "kitx.image.local",
          "providerVersion": "1.0.0",
          "node": "pc-1",
          "contractDigest": "sha256:style"
        },
        "durationMs": 120
      },
      "redaction": {"policy": "kitx.trace.redact.default-v1", "fields": []}
    },
    {
      "schema": "kitx.trace/v1",
      "schemaVersion": 1,
      "traceId": "tr-agent-normal",
      "kind": "run_finished",
      "atMs": 1200,
      "payload": {
        "atMs": 1200,
        "step": 2,
        "kind": "run_finished",
        "status": "completed",
        "summary": "水彩画生成完成",
        "steps": 2,
        "toolCalls": 1,
        "modelCalls": 1,
        "costUnits": 1
      },
      "redaction": {"policy": "kitx.trace.redact.default-v1", "fields": []}
    }
  ]
}"#;

const REDACTED_AGENT_TRACE: &str = r#"{
  "schema": "kitx.trace/v1",
  "schemaVersion": 1,
  "traceId": "tr-agent-redacted",
  "kind": "agent.trace",
  "envelopes": [
    {
      "schema": "kitx.trace/v1",
      "schemaVersion": 1,
      "traceId": "tr-agent-redacted",
      "kind": "tool_call_started",
      "atMs": 2000,
      "payload": {
        "atMs": 2000,
        "step": 1,
        "kind": "tool_call_started",
        "capability": "kitx.image.styleTransfer@1",
        "input": {
          "image": {"digest": "sha256:src", "size": 10, "mediaType": "image/jpeg"},
          "style": "[REDACTED:personal-data]",
          "strength": 0.6
        }
      },
      "redaction": {
        "policy": "kitx.trace.redact.default-v1",
        "fields": ["/payload/input/style"]
      }
    },
    {
      "schema": "kitx.trace/v1",
      "schemaVersion": 1,
      "traceId": "tr-agent-redacted",
      "kind": "tool_call_finished",
      "atMs": 2100,
      "payload": {
        "atMs": 2100,
        "step": 1,
        "kind": "tool_call_finished",
        "invocationId": "inv-redacted",
        "capability": "kitx.image.styleTransfer@1",
        "status": "succeeded",
        "output": {
          "image": {"digest": "sha256:styled", "size": 20, "mediaType": "image/png"}
        },
        "durationMs": 100
      },
      "redaction": {"policy": "kitx.trace.redact.default-v1", "fields": []}
    },
    {
      "schema": "kitx.trace/v1",
      "schemaVersion": 1,
      "traceId": "tr-agent-redacted",
      "kind": "run_finished",
      "atMs": 2200,
      "payload": {
        "atMs": 2200,
        "step": 1,
        "kind": "run_finished",
        "status": "completed",
        "summary": "done",
        "steps": 1,
        "toolCalls": 1,
        "modelCalls": 0,
        "costUnits": 0
      },
      "redaction": {"policy": "kitx.trace.redact.default-v1", "fields": []}
    }
  ]
}"#;

#[test]
fn normal_agent_trace_imports_and_extracts_pending_draft() {
    let imported = import_agent_trace_json(NORMAL_AGENT_TRACE, &ImportOptions::default())
        .expect("normal agent.trace must import");
    assert_eq!(imported.report.run_id, "tr-agent-normal");
    assert_eq!(imported.report.capability_spans, 1);
    assert_eq!(imported.report.approvals, 1);
    assert_eq!(imported.report.redacted_values, 0);
    let capability = imported
        .trace
        .spans
        .iter()
        .find(|span| span.kind == SpanKind::Capability)
        .expect("capability span");
    assert_eq!(capability.span_id, "inv-1");
    assert_eq!(capability.status, kitx_harness::SpanStatus::Succeeded);
    assert_eq!(capability.duration_ms(), 120);
    assert_eq!(
        capability
            .capability
            .as_ref()
            .map(|reference| reference.id()),
        Some("kitx.image.styleTransfer@1".to_string())
    );
    assert!(capability.approval.is_some(), "approval metadata attached");
    assert!(
        imported
            .trace
            .spans
            .iter()
            .any(|span| span.kind == SpanKind::Approval && span.approval.is_some()),
        "approval span present"
    );
    assert!(
        imported
            .trace
            .spans
            .iter()
            .any(|span| span.kind == SpanKind::Note),
        "run_finished / policy_evaluated note present"
    );
    // ModelTurn 只作为 ModelCall 元信息存在，不伪装成 capability span。
    assert!(
        imported
            .trace
            .spans
            .iter()
            .filter(|span| span.kind == SpanKind::Capability)
            .all(|span| span.span_id != "model-turn"),
        "model turn must not become capability"
    );

    let draft = WorkflowDraft::extract(&imported.trace, &index(), &ExtractionOptions::default());
    assert_eq!(draft.nodes.len(), 1);
    assert_eq!(draft.nodes[0].capability, "kitx.image.styleTransfer");
    assert!(
        !draft.is_blocking(),
        "clean trace must not block: {:?}",
        draft.diagnostics
    );

    // 确认凭证门禁正常放行（证明导入的草稿是可用 pending 草稿）。
    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(1_797_552_000_000)));
    let credential = authority.issue(&draft.draft_id, "user:test", 60_000, true);
    let workflow = draft
        .confirm(&ConfirmRequest::new(
            &credential,
            &authority,
            1_797_552_000_000,
        ))
        .expect("clean draft confirm");
    assert_eq!(workflow.from_draft, draft.draft_id);
    let _ = catalog();
}

#[test]
fn redacted_agent_trace_keeps_redacted_marker_and_blocks_confirm() {
    let imported = import_agent_trace_json(REDACTED_AGENT_TRACE, &ImportOptions::default())
        .expect("redacted agent.trace still imports for review");
    assert_eq!(imported.report.redacted_values, 1);
    let capability = imported
        .trace
        .spans
        .iter()
        .find(|span| span.kind == SpanKind::Capability)
        .expect("capability span");
    let style_input = capability
        .inputs
        .iter()
        .find(|input| input.name == "style")
        .expect("style input");
    assert!(
        matches!(style_input.value, Value::Redacted { .. }),
        "redacted placeholder must stay Value::Redacted, got {:?}",
        style_input.value
    );
    assert!(
        style_input.value.to_json().render().contains("Redacted"),
        "serialized value must keep Redacted marker"
    );

    let draft = WorkflowDraft::extract(&imported.trace, &index(), &ExtractionOptions::default());
    assert!(draft.is_blocking(), "Redacted param must block draft");
    let style = draft
        .nodes
        .iter()
        .find(|node| node.capability == "kitx.image.styleTransfer")
        .expect("style node");
    let style_param = style
        .params
        .iter()
        .find(|param| param.name == "style")
        .expect("style param");
    assert!(
        matches!(style_param.value, Value::Redacted { .. }),
        "draft param must be Redacted, got {:?}",
        style_param.value
    );
    assert!(
        !matches!(&style_param.value, Value::Text(text) if text.contains("REDACTED")),
        "placeholder must never become a literal Text"
    );

    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(1_797_552_000_000)));
    let credential = authority.issue(&draft.draft_id, "user:test", 60_000, true);
    let error = draft
        .confirm(&ConfirmRequest::new(
            &credential,
            &authority,
            1_797_552_000_000,
        ))
        .expect_err("confirm must reject Redacted params");
    match error {
        DraftError::BlockingDiagnostics(items) => {
            assert!(
                items
                    .iter()
                    .any(|item| item.contains("脱敏") || item.contains("redacted")),
                "blocking message should mention redaction: {items:?}"
            );
        }
        other => panic!("expected BlockingDiagnostics, got {other:?}"),
    }
    assert!(!authority.is_consumed(&credential.confirmation_id));
}

#[test]
fn invalid_agent_trace_fails_closed() {
    let options = ImportOptions::default();
    let error = import_agent_trace_json("{not-json", &options).expect_err("invalid JSON");
    assert!(matches!(error, ImportError::InvalidJson { .. }));

    let truncated = r#"{"schema":"kitx.trace/v1","kind":"agent.trace","traceId":"t","envelopes":["#;
    let error = import_agent_trace_json(truncated, &options).expect_err("truncated JSON");
    assert!(matches!(error, ImportError::InvalidJson { .. }));

    let wrong_schema = r#"{"schema":"kitx.trace/v2","schemaVersion":1,"traceId":"t","kind":"agent.trace","envelopes":[]}"#;
    let error = import_agent_trace_json(wrong_schema, &options).expect_err("wrong schema");
    assert!(matches!(error, ImportError::UnsupportedSchema { .. }));

    let missing_capability = r#"{
      "schema":"kitx.trace/v1","schemaVersion":1,"traceId":"t","kind":"agent.trace",
      "envelopes":[{
        "schema":"kitx.trace/v1","schemaVersion":1,"traceId":"t","kind":"tool_call_finished","atMs":10,
        "payload":{"atMs":10,"kind":"tool_call_finished","invocationId":"inv-x","status":"succeeded","durationMs":1},
        "redaction":{"policy":"p","fields":[]}
      }]
    }"#;
    let error =
        import_agent_trace_json(missing_capability, &options).expect_err("missing capability");
    assert!(matches!(error, ImportError::MissingField { .. }));

    let missing_trace_id = r#"{"schema":"kitx.trace/v1","kind":"agent.trace","envelopes":[]}"#;
    let error = import_agent_trace_json(missing_trace_id, &options).expect_err("missing traceId");
    assert!(matches!(error, ImportError::MissingField { .. }));

    let unknown_event = r#"{
      "schema":"kitx.trace/v1","schemaVersion":1,"traceId":"t","kind":"agent.trace",
      "envelopes":[{
        "schema":"kitx.trace/v1","schemaVersion":1,"traceId":"t","kind":"totally_unknown","atMs":1,
        "payload":{"kind":"totally_unknown"},
        "redaction":{"policy":"p","fields":[]}
      }]
    }"#;
    let error = import_agent_trace_json(unknown_event, &options).expect_err("unknown event kind");
    assert!(matches!(error, ImportError::UnsupportedEventKind { .. }));

    let error = import_agent_trace_jsonl("{not-json\n", &options).expect_err("invalid JSONL");
    assert!(matches!(error, ImportError::InvalidJson { .. }));
}

#[test]
fn agent_trace_jsonl_and_unified_entry_work_via_agent_trace_kind() {
    let options = ImportOptions::default();
    let parsed = parse_json(NORMAL_AGENT_TRACE).expect("fixture JSON");
    let compact = to_json_string(&parsed);
    let imported = import_trace_jsonl(&compact, None, &options)
        .expect("import_trace_jsonl recognizes kind=agent.trace");
    assert_eq!(imported.report.run_id, "tr-agent-normal");
    assert_eq!(imported.report.capability_spans, 1);

    let imported_via_new = import_agent_trace_jsonl(&compact, &options)
        .expect("import_agent_trace_jsonl handles agent.trace document line");
    assert_eq!(imported_via_new.report.run_id, "tr-agent-normal");

    // 逐事件 JSONL（write_trace_log_jsonl 形状）：每条 envelope 一行，无外层 agent.trace 文档。
    let doc = parse_json(NORMAL_AGENT_TRACE).expect("fixture JSON");
    let envelopes = doc
        .lookup("envelopes")
        .and_then(|value| value.as_array())
        .expect("envelopes array");
    let lines: Vec<String> = envelopes.iter().map(to_json_string).collect();
    let jsonl = lines.join("\n");
    let imported_events =
        import_agent_trace_jsonl(&jsonl, &options).expect("per-event envelope JSONL imports");
    assert_eq!(imported_events.report.run_id, "tr-agent-normal");
    assert_eq!(imported_events.report.capability_spans, 1);

    let imported_unified = import_trace_jsonl(&jsonl, None, &options)
        .expect("import_trace_jsonl falls back to per-event agent envelopes");
    assert_eq!(imported_unified.report.run_id, "tr-agent-normal");
}

#[test]
fn workflow_run_jsonl_import_path_is_unchanged() {
    let payload =
        parse_json(include_str!("fixtures/scenario-select-run.json")).expect("scenario fixture");
    let compact = to_json_string(&payload);
    let envelope = format!(
        r#"{{"schema":"kitx.trace/v1","schemaVersion":1,"kind":"workflow.run","atMs":2000,"payload":{},"redaction":{{}}}}"#,
        compact
    );
    let imported = import_trace_jsonl(&envelope, None, &ImportOptions::default())
        .expect("workflow.run import unchanged");
    assert!(
        imported.report.run_id.starts_with("run-"),
        "workflow.run runId preserved: {}",
        imported.report.run_id
    );
    assert_eq!(imported.report.capability_spans, 3);
    assert_eq!(imported.report.control_spans, 1);
    assert_eq!(imported.report.approvals, 1);

    // 重复 workflow.run 信封与 origin/dev=main 一致：取首个信封载荷，不报 MixedTraceKinds。
    let repeated = format!("{envelope}\n{envelope}");
    let repeated_imported = import_trace_jsonl(&repeated, None, &ImportOptions::default())
        .expect("duplicate workflow.run envelopes keep origin semantics");
    assert_eq!(repeated_imported.report.run_id, imported.report.run_id);
    assert_eq!(repeated_imported.report.capability_spans, 3);

    // 输入大小上限只作用于 agent.trace 路径，不改变既有 workflow.run / run.json 路径。
    let tiny_bytes = ImportOptions {
        max_trace_bytes: 16,
        ..ImportOptions::default()
    };
    assert!(import_trace_jsonl(&envelope, None, &tiny_bytes).is_ok());
    assert!(import_run_json(&compact, None, &tiny_bytes).is_ok());

    // workflow.run 与 agent.trace 混排仍必须报 MixedTraceKinds。
    let agent_line = normal_agent_envelope_lines()
        .into_iter()
        .next()
        .expect("agent envelope line");
    let mixed = import_trace_jsonl(
        &format!("{envelope}\n{agent_line}"),
        None,
        &ImportOptions::default(),
    )
    .expect_err("workflow.run + agent.trace mixed");
    assert!(matches!(mixed, ImportError::MixedTraceKinds));

    let error = import_trace_jsonl(
        "{\"schema\":\"kitx.trace/v1\",\"kind\":\"other\"}",
        None,
        &ImportOptions::default(),
    )
    .expect_err("no workflow.run envelope still MissingRunEnvelope");
    assert_eq!(error, ImportError::MissingRunEnvelope);
}

fn normal_agent_trace_compact() -> String {
    let doc = parse_json(NORMAL_AGENT_TRACE).expect("fixture JSON");
    to_json_string(&doc)
}

fn normal_agent_envelope_lines() -> Vec<String> {
    let doc = parse_json(NORMAL_AGENT_TRACE).expect("fixture JSON");
    doc.lookup("envelopes")
        .and_then(JsonValue::as_array)
        .expect("envelopes")
        .iter()
        .map(to_json_string)
        .collect()
}

fn mutate_agent_envelopes(source: &str, mutate: impl FnOnce(&mut Vec<JsonValue>)) -> String {
    let mut doc = parse_json(source).expect("fixture JSON");
    if let JsonValue::Object(pairs) = &mut doc {
        if let Some((_, JsonValue::Array(items))) =
            pairs.iter_mut().find(|(key, _)| key == "envelopes")
        {
            mutate(items);
        }
    }
    to_json_string(&doc)
}

fn trace_envelope(kind: &str, at_ms: u64, payload: &str) -> String {
    format!(
        r#"{{"schema":"kitx.trace/v1","schemaVersion":1,"traceId":"tr-edge","kind":"{kind}","atMs":{at_ms},"payload":{payload},"redaction":{{"policy":"p","fields":[]}}}}"#
    )
}

fn edge_agent_trace(events: &[String]) -> String {
    format!(
        r#"{{"schema":"kitx.trace/v1","schemaVersion":1,"traceId":"tr-edge","kind":"agent.trace","envelopes":[{}]}}"#,
        events.join(",")
    )
}

fn real_input_digest(input: &str) -> String {
    let value = parse_json(input).expect("real input JSON");
    kitx_workflow::kitx_standard::kcj::document_digest(&value).expect("KCJ digest")
}

fn real_tool_started(at_ms: u64, input: &str, digest: &str) -> String {
    real_tool_started_with_approval(at_ms, input, digest, None)
}

fn real_tool_started_with_approval(
    at_ms: u64,
    input: &str,
    digest: &str,
    approval_id: Option<&str>,
) -> String {
    let approval = approval_id
        .map(|id| format!(r#","approvalId":"{id}""#))
        .unwrap_or_default();
    let payload = r#"{"atMs":__AT__,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","input":__INPUT__,"inputDigest":"__DIGEST__"__APPROVAL__}"#
        .replace("__AT__", &at_ms.to_string())
        .replace("__INPUT__", input)
        .replace("__DIGEST__", digest)
        .replace("__APPROVAL__", &approval);
    trace_envelope("tool_call_started", at_ms, &payload)
}

fn real_tool_finished(at_ms: u64, invocation_id: &str, status: &str) -> String {
    real_tool_finished_with_approval(at_ms, invocation_id, status, None)
}

fn real_tool_finished_with_approval(
    at_ms: u64,
    invocation_id: &str,
    status: &str,
    approval_id: Option<&str>,
) -> String {
    let approval = approval_id
        .map(|id| format!(r#","approvalId":"{id}""#))
        .unwrap_or_default();
    let payload = r#"{"atMs":__AT__,"kind":"tool_call_finished","invocationId":"__INV__","capability":"kitx.image.styleTransfer@1","status":"__STATUS__","durationMs":100__APPROVAL__}"#
        .replace("__AT__", &at_ms.to_string())
        .replace("__INV__", invocation_id)
        .replace("__STATUS__", status)
        .replace("__APPROVAL__", &approval);
    trace_envelope("tool_call_finished", at_ms, &payload)
}

fn real_approval_requested(at_ms: u64, approval_id: &str, input: &str, digest: &str) -> String {
    let payload = r#"{"atMs":__AT__,"kind":"approval_requested","request":{"approvalId":"__ID__","action":{"class":"side_effect_tool","capability":{"id":"kitx.image.styleTransfer","major":1},"effects":"writes","input":__INPUT__,"inputDigest":"__DIGEST__","requiresApproval":true,"costUnits":0},"requestedAtMs":__AT__}}"#
        .replace("__AT__", &at_ms.to_string())
        .replace("__ID__", approval_id)
        .replace("__INPUT__", input)
        .replace("__DIGEST__", digest);
    trace_envelope("approval_requested", at_ms, &payload)
}

fn real_approval_resolved(at_ms: u64, approval_id: &str, approved: bool, scope: &str) -> String {
    let payload = r#"{"atMs":__AT__,"kind":"approval_resolved","approvalId":"__ID__","approved":__APPROVED__,"scope":"__SCOPE__"}"#
        .replace("__AT__", &at_ms.to_string())
        .replace("__ID__", approval_id)
        .replace("__APPROVED__", if approved { "true" } else { "false" })
        .replace("__SCOPE__", scope);
    trace_envelope("approval_resolved", at_ms, &payload)
}

#[test]
fn resource_ref_with_redacted_digest_maps_to_redacted_and_blocks_confirm() {
    let trace_json = NORMAL_AGENT_TRACE.replace("sha256:src", REDACTED);
    let imported = import_agent_trace_json(&trace_json, &ImportOptions::default())
        .expect("trace with redacted resource digest still imports for review");
    assert_eq!(imported.report.redacted_values, 1);
    let capability = imported
        .trace
        .spans
        .iter()
        .find(|span| span.kind == SpanKind::Capability)
        .expect("capability span");
    let image_input = capability
        .inputs
        .iter()
        .find(|input| input.name == "image")
        .expect("image input");
    assert!(
        matches!(image_input.value, Value::Redacted { .. }),
        "redacted ResourceRef digest must map to Value::Redacted, got {:?}",
        image_input.value
    );

    let draft = WorkflowDraft::extract(&imported.trace, &index(), &ExtractionOptions::default());
    assert!(draft.is_blocking(), "redacted resource must block draft");
    let node = draft
        .nodes
        .iter()
        .find(|node| node.capability == "kitx.image.styleTransfer")
        .expect("style node");
    let image_param = node
        .params
        .iter()
        .find(|param| param.name == "image")
        .expect("image param");
    assert!(
        matches!(image_param.value, Value::Redacted { .. }),
        "draft image param must be Redacted, got {:?}",
        image_param.value
    );

    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(1_797_552_000_000)));
    let credential = authority.issue(&draft.draft_id, "user:test", 60_000, true);
    let error = draft
        .confirm(&ConfirmRequest::new(
            &credential,
            &authority,
            1_797_552_000_000,
        ))
        .expect_err("confirm must reject redacted resource");
    assert!(matches!(error, DraftError::BlockingDiagnostics(_)));
    assert!(!authority.is_consumed(&credential.confirmation_id));
}

#[test]
fn trace_jsonl_stream_validation_rejects_mixed_corrupt_inconsistent_and_oversized() {
    let options = ImportOptions::default();
    let agent_doc = normal_agent_trace_compact();
    let envelope_lines = normal_agent_envelope_lines();
    let agent_jsonl = envelope_lines.join("\n");

    // 混合 workflow.run + agent.trace：两种入口都 fail-closed。
    let workflow_payload =
        parse_json(include_str!("fixtures/scenario-select-run.json")).expect("scenario fixture");
    let workflow_compact = to_json_string(&workflow_payload);
    let workflow_envelope = format!(
        r#"{{"schema":"kitx.trace/v1","schemaVersion":1,"kind":"workflow.run","atMs":2000,"payload":{},"redaction":{{}}}}"#,
        workflow_compact
    );
    let mixed = format!("{workflow_envelope}\n{agent_jsonl}");
    let error = import_trace_jsonl(&mixed, None, &options).expect_err("mixed workflow+agent");
    assert!(
        matches!(error, ImportError::MixedTraceKinds),
        "unexpected mixed error: {error:?}"
    );
    let error = import_agent_trace_jsonl(
        &format!("{workflow_envelope}\n{}", envelope_lines[0]),
        &options,
    )
    .expect_err("agent import must reject workflow.run line");
    assert!(matches!(error, ImportError::MixedTraceKinds));

    // workflow.run 后面的尾部损坏行不能被 break 忽略。
    let mixed_with_tail = format!("{workflow_envelope}\n{{broken-tail");
    let error = import_trace_jsonl(&mixed_with_tail, None, &options)
        .expect_err("tail corruption after workflow.run");
    assert!(matches!(error, ImportError::InvalidJson { .. }));

    // Agent 逐事件流尾部截断/损坏行必须拒绝。
    let truncated_tail = format!("{agent_jsonl}\n{{\"schema\":\"kitx.trace/v1\"");
    let error = import_agent_trace_jsonl(&truncated_tail, &options)
        .expect_err("truncated trailing JSONL line");
    assert!(matches!(error, ImportError::InvalidJson { .. }));
    let error = import_trace_jsonl(&truncated_tail, None, &options)
        .expect_err("unified importer also rejects truncated tail");
    assert!(matches!(error, ImportError::InvalidJson { .. }));

    // 同一流内 traceId 不一致必须拒绝。
    let mut inconsistent = envelope_lines.clone();
    inconsistent[1] = inconsistent[1].replacen("tr-agent-normal", "tr-agent-other", 1);
    let inconsistent_jsonl = inconsistent.join("\n");
    assert!(matches!(
        import_agent_trace_jsonl(&inconsistent_jsonl, &options),
        Err(ImportError::InvalidJson { .. })
    ));
    assert!(matches!(
        import_trace_jsonl(&inconsistent_jsonl, None, &options),
        Err(ImportError::InvalidJson { .. })
    ));

    // 字节上限与事件数上限都必须 fail-closed。
    let small_bytes = ImportOptions {
        max_trace_bytes: 32,
        ..ImportOptions::default()
    };
    assert!(matches!(
        import_agent_trace_json(&agent_doc, &small_bytes),
        Err(ImportError::InputTooLarge { .. })
    ));
    assert!(matches!(
        import_agent_trace_jsonl(&agent_jsonl, &small_bytes),
        Err(ImportError::InputTooLarge { .. })
    ));
    assert!(matches!(
        import_trace_jsonl(&agent_doc, None, &small_bytes),
        Err(ImportError::InputTooLarge { .. })
    ));

    let small_events = ImportOptions {
        max_trace_events: 2,
        ..ImportOptions::default()
    };
    assert!(matches!(
        import_agent_trace_json(&agent_doc, &small_events),
        Err(ImportError::TooManyEvents { .. })
    ));
    assert!(matches!(
        import_agent_trace_jsonl(&agent_jsonl, &small_events),
        Err(ImportError::TooManyEvents { .. })
    ));
    assert!(matches!(
        import_trace_jsonl(&agent_jsonl, None, &small_events),
        Err(ImportError::TooManyEvents { .. })
    ));
}

#[test]
fn orphan_finished_and_reused_or_conflicting_approvals_are_rejected() {
    let options = ImportOptions::default();

    let orphan = mutate_agent_envelopes(NORMAL_AGENT_TRACE, |items| {
        items.retain(|item| {
            item.lookup("kind").and_then(JsonValue::as_str) != Some("tool_call_started")
        });
    });
    let error = import_agent_trace_json(&orphan, &options).expect_err("orphan finished");
    assert!(
        matches!(error, ImportError::OrphanToolCallFinished { .. }),
        "unexpected orphan error: {error:?}"
    );

    let started = trace_envelope(
        "tool_call_started",
        1000,
        r#"{"atMs":1000,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","input":{"style":"watercolor"}}"#,
    );
    let approval_requested = trace_envelope(
        "approval_requested",
        1010,
        r#"{"atMs":1010,"kind":"approval_requested","request":{"approvalId":"apr-dup","action":{"class":"side_effect_tool","capability":{"id":"kitx.image.styleTransfer","major":1}},"requestedAtMs":1010}}"#,
    );
    let approval_approved = trace_envelope(
        "approval_resolved",
        1020,
        r#"{"atMs":1020,"kind":"approval_resolved","approvalId":"apr-dup","approved":true,"scope":"once"}"#,
    );
    let approval_denied = trace_envelope(
        "approval_resolved",
        1021,
        r#"{"atMs":1021,"kind":"approval_resolved","approvalId":"apr-dup","approved":false,"scope":"once"}"#,
    );
    let finished_one = trace_envelope(
        "tool_call_finished",
        1100,
        r#"{"atMs":1100,"kind":"tool_call_finished","invocationId":"inv-1","capability":"kitx.image.styleTransfer@1","status":"succeeded","durationMs":100}"#,
    );
    let started_two = trace_envelope(
        "tool_call_started",
        1110,
        r#"{"atMs":1110,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","input":{"style":"watercolor"}}"#,
    );
    let finished_two = trace_envelope(
        "tool_call_finished",
        1200,
        r#"{"atMs":1200,"kind":"tool_call_finished","invocationId":"inv-2","capability":"kitx.image.styleTransfer@1","status":"succeeded","durationMs":90}"#,
    );

    // 同一审批同时出现批准与拒批：冲突必须拒绝。
    let conflicting = edge_agent_trace(&[
        started.clone(),
        approval_requested.clone(),
        approval_approved.clone(),
        approval_denied,
    ]);
    let error = import_agent_trace_json(&conflicting, &options).expect_err("approval conflict");
    assert!(
        matches!(error, ImportError::ApprovalConflict { .. }),
        "unexpected conflict error: {error:?}"
    );

    // 同一 Once approvalId 被两个不同 invocationId 显式复用必须拒绝。
    let started_explicit = trace_envelope(
        "tool_call_started",
        1000,
        r#"{"atMs":1000,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","approvalId":"apr-dup","input":{"style":"watercolor"}}"#,
    );
    let finished_one_explicit = trace_envelope(
        "tool_call_finished",
        1100,
        r#"{"atMs":1100,"kind":"tool_call_finished","invocationId":"inv-1","capability":"kitx.image.styleTransfer@1","approvalId":"apr-dup","status":"succeeded","durationMs":100}"#,
    );
    let finished_two_explicit = trace_envelope(
        "tool_call_finished",
        1200,
        r#"{"atMs":1200,"kind":"tool_call_finished","invocationId":"inv-2","capability":"kitx.image.styleTransfer@1","approvalId":"apr-dup","status":"succeeded","durationMs":90}"#,
    );
    let reused = edge_agent_trace(&[
        started_explicit,
        approval_requested.clone(),
        approval_approved.clone(),
        finished_one_explicit,
        started_two,
        finished_two_explicit,
    ]);
    let error = import_agent_trace_json(&reused, &options).expect_err("approval reuse");
    assert!(
        matches!(error, ImportError::ApprovalConflict { .. }),
        "unexpected reuse error: {error:?}"
    );

    // 同一 capability 的后续调用即使没有新审批事件也不得误报冲突（Once 已消费）。
    let once_then_next = edge_agent_trace(&[
        started,
        approval_requested,
        approval_approved,
        finished_one,
        trace_envelope(
            "tool_call_started",
            1110,
            r#"{"atMs":1110,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","input":{"style":"watercolor"}}"#,
        ),
        finished_two,
    ]);
    let imported = import_agent_trace_json(&once_then_next, &options)
        .expect("Once approval does not reject later calls without new events");
    assert_eq!(imported.report.capability_spans, 2);
    let deny_started = trace_envelope(
        "tool_call_started",
        2000,
        r#"{"atMs":2000,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","input":{"style":"watercolor"}}"#,
    );
    let deny_requested = trace_envelope(
        "approval_requested",
        2010,
        r#"{"atMs":2010,"kind":"approval_requested","request":{"approvalId":"apr-deny","action":{"class":"side_effect_tool","capability":{"id":"kitx.image.styleTransfer","major":1}},"requestedAtMs":2010}}"#,
    );
    let deny_resolved = trace_envelope(
        "approval_resolved",
        2020,
        r#"{"atMs":2020,"kind":"approval_resolved","approvalId":"apr-deny","approved":false,"scope":"once"}"#,
    );
    let deny_finished = trace_envelope(
        "tool_call_finished",
        2100,
        r#"{"atMs":2100,"kind":"tool_call_finished","invocationId":"inv-deny","capability":"kitx.image.styleTransfer@1","status":"succeeded","durationMs":100}"#,
    );
    let denied_succeeded =
        edge_agent_trace(&[deny_started, deny_requested, deny_resolved, deny_finished]);
    let error = import_agent_trace_json(&denied_succeeded, &options)
        .expect_err("denied approval followed by succeeded tool call must conflict");
    assert!(
        matches!(error, ImportError::ApprovalConflict { .. }),
        "unexpected denied success error: {error:?}"
    );
}

#[test]
fn repeated_capability_calls_reuse_always_and_session_approval_memory() {
    let options = ImportOptions::default();
    for scope in ["always", "session"] {
        let started_one = trace_envelope(
            "tool_call_started",
            1000,
            r#"{"atMs":1000,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","input":{"style":"watercolor"}}"#,
        );
        let requested = trace_envelope(
            "approval_requested",
            1010,
            r#"{"atMs":1010,"kind":"approval_requested","request":{"approvalId":"apr-scope","action":{"class":"side_effect_tool","capability":{"id":"kitx.image.styleTransfer","major":1}},"requestedAtMs":1010}}"#,
        );
        let resolved = trace_envelope(
            "approval_resolved",
            1020,
            &format!(
                r#"{{"atMs":1020,"kind":"approval_resolved","approvalId":"apr-scope","approved":true,"scope":"{scope}"}}"#
            ),
        );
        let finished_one = trace_envelope(
            "tool_call_finished",
            1100,
            r#"{"atMs":1100,"kind":"tool_call_finished","invocationId":"inv-1","capability":"kitx.image.styleTransfer@1","status":"succeeded","durationMs":100}"#,
        );
        let started_two = trace_envelope(
            "tool_call_started",
            1110,
            r#"{"atMs":1110,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","input":{"style":"watercolor"}}"#,
        );
        let finished_two = trace_envelope(
            "tool_call_finished",
            1200,
            r#"{"atMs":1200,"kind":"tool_call_finished","invocationId":"inv-2","capability":"kitx.image.styleTransfer@1","status":"succeeded","durationMs":90}"#,
        );
        let started_three = trace_envelope(
            "tool_call_started",
            1210,
            r#"{"atMs":1210,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","input":{"style":"watercolor"}}"#,
        );
        let finished_three = trace_envelope(
            "tool_call_finished",
            1300,
            r#"{"atMs":1300,"kind":"tool_call_finished","invocationId":"inv-3","capability":"kitx.image.styleTransfer@1","status":"succeeded","durationMs":90}"#,
        );
        let trace = edge_agent_trace(&[
            started_one,
            requested,
            resolved,
            finished_one,
            started_two,
            finished_two,
            started_three,
            finished_three,
        ]);
        let imported = import_agent_trace_json(&trace, &options)
            .expect("Always/Session approval memory must allow repeated calls");
        assert_eq!(imported.report.capability_spans, 3);
        let capability_spans: Vec<_> = imported
            .trace
            .spans
            .iter()
            .filter(|span| span.kind == SpanKind::Capability)
            .collect();
        assert_eq!(capability_spans.len(), 3);
        assert!(capability_spans[0].approval.is_some());
        assert!(capability_spans[1]
            .approval
            .as_ref()
            .map(|approval| approval.auto)
            .unwrap_or(false));
        assert!(capability_spans[2]
            .approval
            .as_ref()
            .map(|approval| approval.auto)
            .unwrap_or(false));
    }
}

#[test]
fn approval_id_binding_unknown_and_start_finished_mismatch_fail_closed() {
    let options = ImportOptions::default();

    let started = trace_envelope(
        "tool_call_started",
        1000,
        r#"{"atMs":1000,"kind":"tool_call_started","capability":"kitx.system.info@1","approvalId":"apr-cross","input":{"style":"watercolor"}}"#,
    );
    let requested = trace_envelope(
        "approval_requested",
        1010,
        r#"{"atMs":1010,"kind":"approval_requested","request":{"approvalId":"apr-cross","action":{"class":"side_effect_tool","capability":{"id":"kitx.image.styleTransfer","major":1}},"requestedAtMs":1010}}"#,
    );
    let approved = trace_envelope(
        "approval_resolved",
        1020,
        r#"{"atMs":1020,"kind":"approval_resolved","approvalId":"apr-cross","approved":true,"scope":"once"}"#,
    );
    let finished_other_capability = trace_envelope(
        "tool_call_finished",
        1100,
        r#"{"atMs":1100,"kind":"tool_call_finished","invocationId":"inv-cross","capability":"kitx.system.info@1","approvalId":"apr-cross","status":"succeeded","durationMs":100}"#,
    );
    let cross = edge_agent_trace(&[
        started.clone(),
        requested.clone(),
        approved.clone(),
        finished_other_capability,
    ]);
    assert!(matches!(
        import_agent_trace_json(&cross, &options),
        Err(ImportError::ApprovalConflict { .. })
    ));

    // 未知 approvalId（从未发生 approval_resolved）必须冲突。
    let unknown = edge_agent_trace(&[
        trace_envelope(
            "tool_call_started",
            1000,
            r#"{"atMs":1000,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","approvalId":"apr-unknown","input":{"style":"watercolor"}}"#,
        ),
        trace_envelope(
            "tool_call_finished",
            1100,
            r#"{"atMs":1100,"kind":"tool_call_finished","invocationId":"inv-unknown","capability":"kitx.image.styleTransfer@1","approvalId":"apr-unknown","status":"succeeded","durationMs":100}"#,
        ),
    ]);
    assert!(matches!(
        import_agent_trace_json(&unknown, &options),
        Err(ImportError::ApprovalConflict { .. })
    ));

    // 审批已请求但未落定时同样视为未知/未落定。
    let unresolved = edge_agent_trace(&[
        trace_envelope(
            "approval_requested",
            1010,
            r#"{"atMs":1010,"kind":"approval_requested","request":{"approvalId":"apr-pending","action":{"class":"side_effect_tool","capability":{"id":"kitx.image.styleTransfer","major":1}},"requestedAtMs":1010}}"#,
        ),
        trace_envelope(
            "tool_call_started",
            1000,
            r#"{"atMs":1000,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","approvalId":"apr-pending","input":{"style":"watercolor"}}"#,
        ),
        trace_envelope(
            "tool_call_finished",
            1100,
            r#"{"atMs":1100,"kind":"tool_call_finished","invocationId":"inv-pending","capability":"kitx.image.styleTransfer@1","approvalId":"apr-pending","status":"succeeded","durationMs":100}"#,
        ),
    ]);
    assert!(matches!(
        import_agent_trace_json(&unresolved, &options),
        Err(ImportError::ApprovalConflict { .. })
    ));

    // start / finished 两端 approvalId 不一致必须冲突。
    let requested_other = trace_envelope(
        "approval_requested",
        1011,
        r#"{"atMs":1011,"kind":"approval_requested","request":{"approvalId":"apr-other","action":{"class":"side_effect_tool","capability":{"id":"kitx.image.styleTransfer","major":1}},"requestedAtMs":1011}}"#,
    );
    let approved_other = trace_envelope(
        "approval_resolved",
        1021,
        r#"{"atMs":1021,"kind":"approval_resolved","approvalId":"apr-other","approved":true,"scope":"once"}"#,
    );
    let started_mismatch = trace_envelope(
        "tool_call_started",
        1000,
        r#"{"atMs":1000,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","approvalId":"apr-cross","input":{"style":"watercolor"}}"#,
    );
    let mismatched = edge_agent_trace(&[
        started_mismatch,
        requested,
        approved,
        requested_other,
        approved_other,
        trace_envelope(
            "tool_call_finished",
            1100,
            r#"{"atMs":1100,"kind":"tool_call_finished","invocationId":"inv-mismatch","capability":"kitx.image.styleTransfer@1","approvalId":"apr-other","status":"succeeded","durationMs":100}"#,
        ),
    ]);
    assert!(matches!(
        import_agent_trace_json(&mismatched, &options),
        Err(ImportError::ApprovalConflict { .. })
    ));
}

#[test]
fn old_always_approval_cannot_bypass_new_denial_and_once_replay_same_invocation_fails() {
    let options = ImportOptions::default();

    // 旧 Always 批准被拒批清除后，即使中间有一次失败调用，后续成功调用仍必须冲突。
    let always_started = trace_envelope(
        "tool_call_started",
        1000,
        r#"{"atMs":1000,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","input":{"style":"watercolor"}}"#,
    );
    let always_requested = trace_envelope(
        "approval_requested",
        1010,
        r#"{"atMs":1010,"kind":"approval_requested","request":{"approvalId":"apr-always","action":{"class":"side_effect_tool","capability":{"id":"kitx.image.styleTransfer","major":1}},"requestedAtMs":1010}}"#,
    );
    let always_resolved = trace_envelope(
        "approval_resolved",
        1020,
        r#"{"atMs":1020,"kind":"approval_resolved","approvalId":"apr-always","approved":true,"scope":"always"}"#,
    );
    let always_finished = trace_envelope(
        "tool_call_finished",
        1100,
        r#"{"atMs":1100,"kind":"tool_call_finished","invocationId":"inv-always-1","capability":"kitx.image.styleTransfer@1","status":"succeeded","durationMs":100}"#,
    );
    let deny_requested = trace_envelope(
        "approval_requested",
        1210,
        r#"{"atMs":1210,"kind":"approval_requested","request":{"approvalId":"apr-new-deny","action":{"class":"side_effect_tool","capability":{"id":"kitx.image.styleTransfer","major":1}},"requestedAtMs":1210}}"#,
    );
    let deny_resolved = trace_envelope(
        "approval_resolved",
        1220,
        r#"{"atMs":1220,"kind":"approval_resolved","approvalId":"apr-new-deny","approved":false,"scope":"once"}"#,
    );
    let failed_started = trace_envelope(
        "tool_call_started",
        1230,
        r#"{"atMs":1230,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","input":{"style":"watercolor"}}"#,
    );
    let failed_finished = trace_envelope(
        "tool_call_finished",
        1300,
        r#"{"atMs":1300,"kind":"tool_call_finished","invocationId":"inv-failed-after-deny","capability":"kitx.image.styleTransfer@1","status":"failed","durationMs":70}"#,
    );
    let succeeded_started = trace_envelope(
        "tool_call_started",
        1310,
        r#"{"atMs":1310,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","input":{"style":"watercolor"}}"#,
    );
    let succeeded_finished = trace_envelope(
        "tool_call_finished",
        1400,
        r#"{"atMs":1400,"kind":"tool_call_finished","invocationId":"inv-succeeded-after-deny","capability":"kitx.image.styleTransfer@1","status":"succeeded","durationMs":90}"#,
    );
    let denied_bypass = edge_agent_trace(&[
        always_started.clone(),
        always_requested.clone(),
        always_resolved.clone(),
        always_finished,
        deny_requested,
        deny_resolved,
        failed_started,
        failed_finished,
        succeeded_started,
        succeeded_finished,
    ]);
    assert!(matches!(
        import_agent_trace_json(&denied_bypass, &options),
        Err(ImportError::ApprovalConflict { .. })
    ));

    // 同一 invocationId 重复出现也不能重放 Once 审批。
    let started_once = trace_envelope(
        "tool_call_started",
        2000,
        r#"{"atMs":2000,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","approvalId":"apr-once","input":{"style":"watercolor"}}"#,
    );
    let requested_once = trace_envelope(
        "approval_requested",
        2010,
        r#"{"atMs":2010,"kind":"approval_requested","request":{"approvalId":"apr-once","action":{"class":"side_effect_tool","capability":{"id":"kitx.image.styleTransfer","major":1}},"requestedAtMs":2010}}"#,
    );
    let resolved_once = trace_envelope(
        "approval_resolved",
        2020,
        r#"{"atMs":2020,"kind":"approval_resolved","approvalId":"apr-once","approved":true,"scope":"once"}"#,
    );
    let finished_once_first = trace_envelope(
        "tool_call_finished",
        2100,
        r#"{"atMs":2100,"kind":"tool_call_finished","invocationId":"inv-same","capability":"kitx.image.styleTransfer@1","approvalId":"apr-once","status":"succeeded","durationMs":100}"#,
    );
    let started_once_again = trace_envelope(
        "tool_call_started",
        2110,
        r#"{"atMs":2110,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","approvalId":"apr-once","input":{"style":"watercolor"}}"#,
    );
    let finished_once_replay = trace_envelope(
        "tool_call_finished",
        2200,
        r#"{"atMs":2200,"kind":"tool_call_finished","invocationId":"inv-same","capability":"kitx.image.styleTransfer@1","approvalId":"apr-once","status":"succeeded","durationMs":90}"#,
    );
    let replay_same_invocation = edge_agent_trace(&[
        started_once,
        requested_once,
        resolved_once,
        finished_once_first,
        started_once_again,
        finished_once_replay,
    ]);
    assert!(matches!(
        import_agent_trace_json(&replay_same_invocation, &options),
        Err(ImportError::ApprovalConflict { .. })
    ));
}

#[test]
fn orphan_approval_resolved_cannot_bind_explicitly_or_clear_existing_denial() {
    let options = ImportOptions::default();

    // 孤立 approval_resolved（无 approval_requested / 无 capability 目标）被显式 approvalId 引用必须冲突。
    let orphan = trace_envelope(
        "approval_resolved",
        1020,
        r#"{"atMs":1020,"kind":"approval_resolved","approvalId":"apr-orphan","approved":true,"scope":"once"}"#,
    );
    let orphan_started = trace_envelope(
        "tool_call_started",
        1000,
        r#"{"atMs":1000,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","approvalId":"apr-orphan","input":{"style":"watercolor"}}"#,
    );
    let orphan_finished = trace_envelope(
        "tool_call_finished",
        1100,
        r#"{"atMs":1100,"kind":"tool_call_finished","invocationId":"inv-orphan","capability":"kitx.image.styleTransfer@1","approvalId":"apr-orphan","status":"succeeded","durationMs":100}"#,
    );
    let orphan_trace = edge_agent_trace(&[orphan_started, orphan.clone(), orphan_finished]);
    let error = import_agent_trace_json(&orphan_trace, &options)
        .expect_err("orphan approval_resolved must not bind to explicit approvalId");
    assert!(
        matches!(error, ImportError::ApprovalConflict { .. }),
        "unexpected orphan approval error: {error:?}"
    );

    // 该工具此前已有 Denied；孤立批准不得借显式绑定清掉 denied_capabilities。
    let deny_requested = trace_envelope(
        "approval_requested",
        2010,
        r#"{"atMs":2010,"kind":"approval_requested","request":{"approvalId":"apr-deny","action":{"class":"side_effect_tool","capability":{"id":"kitx.image.styleTransfer","major":1}},"requestedAtMs":2010}}"#,
    );
    let deny_resolved = trace_envelope(
        "approval_resolved",
        2020,
        r#"{"atMs":2020,"kind":"approval_resolved","approvalId":"apr-deny","approved":false,"scope":"once"}"#,
    );
    let orphan_after_deny = trace_envelope(
        "approval_resolved",
        2030,
        r#"{"atMs":2030,"kind":"approval_resolved","approvalId":"apr-orphan-after-deny","approved":true,"scope":"once"}"#,
    );
    let deny_started = trace_envelope(
        "tool_call_started",
        2040,
        r#"{"atMs":2040,"kind":"tool_call_started","capability":"kitx.image.styleTransfer@1","approvalId":"apr-orphan-after-deny","input":{"style":"watercolor"}}"#,
    );
    let deny_finished = trace_envelope(
        "tool_call_finished",
        2100,
        r#"{"atMs":2100,"kind":"tool_call_finished","invocationId":"inv-orphan-after-deny","capability":"kitx.image.styleTransfer@1","approvalId":"apr-orphan-after-deny","status":"succeeded","durationMs":100}"#,
    );
    let deny_trace = edge_agent_trace(&[
        deny_requested,
        deny_resolved,
        orphan_after_deny,
        deny_started,
        deny_finished,
    ]);
    let error = import_agent_trace_json(&deny_trace, &options)
        .expect_err("orphan approval must not clear an existing denial");
    assert!(
        matches!(error, ImportError::ApprovalConflict { .. }),
        "unexpected orphan-after-deny error: {error:?}"
    );
}

#[test]
fn real_trace_approval_is_keyed_by_input_digest_not_capability() {
    let options = ImportOptions::default();
    let input_a = r#"{"style":"watercolor"}"#;
    let input_b = r#"{"style":"oil"}"#;
    let digest_a = real_input_digest(input_a);
    let digest_b = real_input_digest(input_b);
    let trace = edge_agent_trace(&[
        real_tool_started(1000, input_a, &digest_a),
        real_approval_requested(1010, "apr-a", input_a, &digest_a),
        real_approval_resolved(1020, "apr-a", true, "always"),
        real_tool_finished(1100, "inv-a1", "succeeded"),
        real_approval_requested(1210, "apr-b", input_b, &digest_b),
        real_approval_resolved(1220, "apr-b", false, "once"),
        real_tool_started(1300, input_a, &digest_a),
        real_tool_finished(1400, "inv-a2", "succeeded"),
    ]);
    let imported = import_agent_trace_json(&trace, &options)
        .expect("denying input B must not clear the remembered approval for input A");
    let capabilities: Vec<_> = imported
        .trace
        .spans
        .iter()
        .filter(|span| span.kind == SpanKind::Capability)
        .collect();
    assert_eq!(capabilities.len(), 2);
    assert_eq!(
        capabilities[0]
            .approval
            .as_ref()
            .map(|approval| approval.approval_id.as_str()),
        Some("apr-a")
    );
    assert_eq!(
        capabilities[1]
            .approval
            .as_ref()
            .map(|approval| approval.approval_id.as_str()),
        Some("apr-a")
    );
    assert_eq!(
        capabilities[1]
            .approval
            .as_ref()
            .map(|approval| approval.auto),
        Some(true)
    );
}

#[test]
fn real_trace_once_approval_is_consumed_once_and_explicit_reuse_conflicts() {
    let options = ImportOptions::default();
    let input = r#"{"style":"watercolor"}"#;
    let digest = real_input_digest(input);
    let implicit = edge_agent_trace(&[
        real_tool_started(1000, input, &digest),
        real_approval_requested(1010, "apr-once", input, &digest),
        real_approval_resolved(1020, "apr-once", true, "once"),
        real_tool_finished(1100, "inv-once-1", "succeeded"),
        real_tool_started(1110, input, &digest),
        real_tool_finished(1200, "inv-once-2", "succeeded"),
    ]);
    let imported = import_agent_trace_json(&implicit, &options)
        .expect("Once is not remembered; a later call without approval is not auto-approved");
    let capabilities: Vec<_> = imported
        .trace
        .spans
        .iter()
        .filter(|span| span.kind == SpanKind::Capability)
        .collect();
    assert_eq!(capabilities.len(), 2);
    assert!(capabilities[0].approval.is_some());
    assert!(
        capabilities[1].approval.is_none(),
        "Once must not be reused as remembered approval"
    );

    let explicit = edge_agent_trace(&[
        real_tool_started_with_approval(2000, input, &digest, Some("apr-once")),
        real_approval_requested(2010, "apr-once", input, &digest),
        real_approval_resolved(2020, "apr-once", true, "once"),
        real_tool_finished_with_approval(2100, "inv-once-1", "succeeded", Some("apr-once")),
        real_tool_started_with_approval(2110, input, &digest, Some("apr-once")),
        real_tool_finished_with_approval(2200, "inv-once-2", "succeeded", Some("apr-once")),
    ]);
    assert!(matches!(
        import_agent_trace_json(&explicit, &options),
        Err(ImportError::ApprovalConflict { .. })
    ));
}

#[test]
fn real_trace_explicit_approval_id_is_bound_to_action_input_digest() {
    let options = ImportOptions::default();
    let input_a = r#"{"style":"watercolor"}"#;
    let input_b = r#"{"style":"oil"}"#;
    let digest_a = real_input_digest(input_a);
    let digest_b = real_input_digest(input_b);
    let trace = edge_agent_trace(&[
        real_tool_started_with_approval(1000, input_b, &digest_b, Some("apr-a")),
        real_approval_requested(1010, "apr-a", input_a, &digest_a),
        real_approval_resolved(1020, "apr-a", true, "once"),
        real_tool_finished_with_approval(1100, "inv-wrong-input", "succeeded", Some("apr-a")),
    ]);
    assert!(matches!(
        import_agent_trace_json(&trace, &options),
        Err(ImportError::ApprovalConflict { .. })
    ));
}

#[test]
fn real_trace_new_denial_overrides_same_action_but_not_other_action() {
    let options = ImportOptions::default();
    let input_a = r#"{"style":"watercolor"}"#;
    let input_b = r#"{"style":"oil"}"#;
    let digest_a = real_input_digest(input_a);
    let digest_b = real_input_digest(input_b);
    let mut events = vec![
        real_tool_started(1000, input_a, &digest_a),
        real_approval_requested(1010, "apr-a", input_a, &digest_a),
        real_approval_resolved(1020, "apr-a", true, "always"),
        real_tool_finished(1100, "inv-a1", "succeeded"),
        real_tool_started(1110, input_b, &digest_b),
        real_approval_requested(1120, "apr-b", input_b, &digest_b),
        real_approval_resolved(1130, "apr-b", true, "always"),
        real_tool_finished(1200, "inv-b1", "succeeded"),
        real_approval_requested(1310, "apr-a-deny", input_a, &digest_a),
        real_approval_resolved(1320, "apr-a-deny", false, "once"),
        real_tool_started(1400, input_b, &digest_b),
        real_tool_finished(1500, "inv-b2", "succeeded"),
    ];
    let allowed = import_agent_trace_json(&edge_agent_trace(&events), &options)
        .expect("denying A must not clear the remembered approval for B");
    let capabilities: Vec<_> = allowed
        .trace
        .spans
        .iter()
        .filter(|span| span.kind == SpanKind::Capability)
        .collect();
    assert_eq!(capabilities.len(), 3);
    assert_eq!(
        capabilities[2]
            .approval
            .as_ref()
            .map(|approval| approval.auto),
        Some(true)
    );

    events.push(real_tool_started(1510, input_a, &digest_a));
    events.push(real_tool_finished(1600, "inv-a2", "succeeded"));
    let error = import_agent_trace_json(&edge_agent_trace(&events), &options)
        .expect_err("new denial for A must override the old Always approval for A");
    match error {
        ImportError::ApprovalConflict { detail } => assert!(detail.contains("inv-a2")),
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn real_tool_events_without_approval_id_match_redacted_input_by_digest() {
    let options = ImportOptions::default();
    let input = r#"{"style":"watercolor"}"#;
    let digest = real_input_digest(input);
    let redacted_input = r#"{"style":"[REDACTED:secret]"}"#;
    let trace = edge_agent_trace(&[
        real_tool_started(1000, redacted_input, &digest),
        real_approval_requested(1010, "apr-redacted", input, &digest),
        real_approval_resolved(1020, "apr-redacted", true, "once"),
        real_tool_finished(1100, "inv-redacted", "succeeded"),
    ]);
    let imported = import_agent_trace_json(&trace, &options)
        .expect("redacted tool input still matches approval via inputDigest");
    let capabilities: Vec<_> = imported
        .trace
        .spans
        .iter()
        .filter(|span| span.kind == SpanKind::Capability)
        .collect();
    assert_eq!(capabilities.len(), 1);
    assert!(capabilities[0].approval.is_some());
    assert!(imported.report.redacted_values >= 1);
}

#[test]
fn workflow_run_without_payload_still_blocks_agent_mixing_and_agent_path_checks_bytes_early() {
    let options = ImportOptions::default();
    let workflow_without_payload =
        r#"{"schema":"kitx.trace/v1","schemaVersion":1,"kind":"workflow.run","atMs":2000}"#;
    let agent_line = normal_agent_envelope_lines()
        .into_iter()
        .next()
        .expect("agent envelope line");
    let mixed = format!("{workflow_without_payload}\n{agent_line}");
    assert!(matches!(
        import_trace_jsonl(&mixed, None, &options),
        Err(ImportError::MixedTraceKinds)
    ));
    let agent_doc = normal_agent_trace_compact();
    let mixed_doc = format!("{workflow_without_payload}\n{agent_doc}");
    assert!(matches!(
        import_trace_jsonl(&mixed_doc, None, &options),
        Err(ImportError::MixedTraceKinds)
    ));

    // 一旦识别到第一条 agent 事件行就前置检查字节上限：即使后续行是损坏 JSON，
    // 也必须先返回 InputTooLarge，而不是扫完整段后再报 InvalidJson。
    let tiny_bytes = ImportOptions {
        max_trace_bytes: 16,
        ..ImportOptions::default()
    };
    let early = format!("{agent_line}\n{{broken-tail");
    assert!(matches!(
        import_trace_jsonl(&early, None, &tiny_bytes),
        Err(ImportError::InputTooLarge { .. })
    ));
}

#[test]
fn embedded_redacted_marker_in_strings_and_resource_refs_maps_to_redacted() {
    let trace_json = NORMAL_AGENT_TRACE
        .replace(
            "\"style\": \"watercolor\"",
            "\"style\": \"Bearer [REDACTED]\"",
        )
        .replace(
            "\"digest\": \"sha256:src\"",
            "\"digest\": \"prefix [REDACTED] suffix\"",
        );
    let imported = import_agent_trace_json(&trace_json, &ImportOptions::default())
        .expect("embedded redacted trace still imports for review");
    assert_eq!(imported.report.redacted_values, 2);
    let capability = imported
        .trace
        .spans
        .iter()
        .find(|span| span.kind == SpanKind::Capability)
        .expect("capability span");
    for name in ["style", "image"] {
        let input = capability
            .inputs
            .iter()
            .find(|input| input.name == name)
            .expect("input present");
        assert!(
            matches!(input.value, Value::Redacted { .. }),
            "embedded [REDACTED] in {name} must map to Value::Redacted, got {:?}",
            input.value
        );
    }
    let draft = WorkflowDraft::extract(&imported.trace, &index(), &ExtractionOptions::default());
    assert!(draft.is_blocking(), "embedded redaction must block confirm");
    assert!(!matches!(
        &draft.nodes[0]
            .params
            .iter()
            .find(|param| param.name == "style")
            .map(|param| &param.value),
        Some(Value::Text(text)) if text.contains("[REDACTED]")
    ));
}
