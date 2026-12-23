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
    import_agent_trace_json, import_agent_trace_jsonl, import_trace_jsonl, CatalogCapabilityIndex,
    ImportError, ImportOptions,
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

    // 一次批准只能被一个工具调用消费；第二次消费必须拒绝（不能覆盖复用）。
    let reused = edge_agent_trace(&[
        started,
        approval_requested,
        approval_approved,
        finished_one,
        started_two,
        finished_two,
    ]);
    let error = import_agent_trace_json(&reused, &options).expect_err("approval reuse");
    assert!(
        matches!(error, ImportError::ApprovalConflict { .. }),
        "unexpected reuse error: {error:?}"
    );
}
