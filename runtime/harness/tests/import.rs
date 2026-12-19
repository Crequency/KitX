//! 真实执行结果 → harness Trace → Draft 的验收测试（第五波）。
//!
//! 未运行（本轮按 Lead 要求只写码）；覆盖：
//! - 只有 run JSON（无 workflow 文件）时从 `record.trace` 还原 capability / select；
//! - 同一个 run 带上 workflow 文件时得到同样的草稿；
//! - `--trace-out` 的 `workflow.run` envelope payload 可导入；
//! - `[REDACTED:…]` 不被当成常量；
//! - 草稿可导出引擎 IR（四件套 + 守卫）而不产生确认事实。

use std::rc::Rc;

use kitx_harness::draft::{ConfirmRequest, DraftError, ExtractionOptions, NodeRole, WorkflowDraft};
use kitx_harness::fakes::{DemoConfirmationAuthority, ManualClock};
use kitx_harness::import::{
    import_run_json, import_run_result, import_trace_jsonl, CatalogCapabilityIndex, ImportOptions,
};
use kitx_harness::value::Value;
use kitx_harness::{ExportError, SpanKind};
use kitx_workflow::kitx_standard::json::parse_json;
use kitx_workflow::{
    CapabilityRef as EngineCapabilityRef, CapabilitySignature, CompareOp, InputDecl, Node,
    PortType, RecordField, RunRecord, RunResult, Source, StaticCatalog, TraceEvent, TraceEventKind,
    Usage, ValidationReport, Workflow as EngineWorkflow,
};

fn resource_type() -> PortType {
    PortType::resource_ref(Some("image/*"))
}

fn signatures() -> Vec<CapabilitySignature> {
    let gallery = CapabilitySignature::new(
        "kitx.gallery.latestImage",
        1,
        PortType::record(vec![RecordField::new("device", PortType::string())]).unwrap(),
        PortType::record(vec![RecordField::new("image", resource_type())]).unwrap(),
    )
    .with_effects(&["read:personal-media"])
    .with_permissions(&["media.read"])
    .with_contract_digest("sha256:gallery");
    let style = CapabilitySignature::new(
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
    .with_contract_digest("sha256:style");
    let wallpaper = CapabilitySignature::new(
        "kitx.desktop.setWallpaper",
        1,
        PortType::record(vec![RecordField::new("image", resource_type())]).unwrap(),
        PortType::record(vec![RecordField::new("applied", PortType::bool_())]).unwrap(),
    )
    .with_effects(&["write:desktop-wallpaper"])
    .with_permissions(&["desktop.wallpaper.write"])
    .with_contract_digest("sha256:wallpaper");
    vec![gallery, style, wallpaper]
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

/// `--with-scenario-providers` 的真实三能力契约（ID 与 CLI fixture 一致）。
fn scenario_signatures() -> Vec<CapabilitySignature> {
    let gallery = CapabilitySignature::new(
        "kitx.gallery.latest-image",
        1,
        PortType::json(),
        PortType::record(vec![
            RecordField::new("image", resource_type()),
            RecordField::new("capturedAt", PortType::datetime()),
        ])
        .unwrap(),
    )
    .with_effects(&["reads"])
    .with_permissions(&["media.read"])
    .with_contract_digest("sha256:scenario-gallery");
    let style = CapabilitySignature::new(
        "kitx.image.style-transfer",
        1,
        PortType::record(vec![
            RecordField::new("image", resource_type()),
            RecordField::new("style", PortType::string()),
            RecordField::new("strength", PortType::f64_()),
        ])
        .unwrap(),
        PortType::record(vec![RecordField::new("image", resource_type())]).unwrap(),
    )
    .with_effects(&["reads"])
    .with_permissions(&["model.invoke.local"])
    .with_contract_digest("sha256:scenario-style");
    let wallpaper = CapabilitySignature::new(
        "kitx.desktop.set-wallpaper",
        1,
        PortType::record(vec![RecordField::new("image", resource_type())]).unwrap(),
        PortType::record(vec![RecordField::new("applied", PortType::bool_())]).unwrap(),
    )
    .with_effects(&["writes"])
    .with_permissions(&["desktop.wallpaper.write"])
    .with_contract_digest("sha256:scenario-wallpaper");
    vec![gallery, style, wallpaper]
}

fn scenario_index() -> CatalogCapabilityIndex {
    CatalogCapabilityIndex::from_engine_signatures(scenario_signatures())
}

/// 用已构建 CLI 真实跑出来的 `workflow run --json`（`--with-scenario-providers`，
/// 含 select / approval / ResourceRef），不是手写形状。
const SCENARIO_RUN: &str = include_str!("fixtures/scenario-select-run.json");
fn run_json(style_param: &str) -> String {
    format!(
        r#"{{
  "record": {{
    "runId": "run-style-1",
    "traceId": "trace-style-1",
    "workflowId": "wf-style",
    "startedAtMs": 1000,
    "endedAtMs": 2000,
    "nodes": [
      {{
        "nodeId": "gallery",
        "status": "succeeded",
        "inputs": {{ "device": "phone" }},
        "sources": [ {{ "port": "device", "source": {{ "kind": "literal", "value": "phone" }} }} ],
        "ports": {{ "image": {{ "digest": "sha256:g", "size": 10, "mediaType": "image/jpeg" }} }},
        "binding": {{ "providerId": "kitx.gallery", "providerVersion": "1.0.0", "deviceId": "phone-1", "contractDigest": "sha256:gallery" }},
        "startedAtMs": 1100,
        "endedAtMs": 1200
      }},
      {{
        "nodeId": "pick",
        "status": "succeeded",
        "inputs": {{ "condition": true, "if_false": {{ "digest": "sha256:g", "size": 10, "mediaType": "image/jpeg" }} }},
        "sources": [
          {{ "port": "condition", "source": {{ "kind": "ref", "node": "provided", "port": "result" }} }},
          {{ "port": "if_true", "source": {{ "kind": "input", "name": "photo" }} }},
          {{ "port": "if_false", "source": {{ "kind": "ref", "node": "gallery", "port": "image" }} }}
        ],
        "ports": {{ "value": {{ "digest": "sha256:g", "size": 10, "mediaType": "image/jpeg" }} }},
        "startedAtMs": 1200,
        "endedAtMs": 1200
      }},
      {{
        "nodeId": "style",
        "status": "succeeded",
        "inputs": {{ "image": {{ "digest": "sha256:g", "size": 10, "mediaType": "image/jpeg" }}, "style": "{style_param}", "strength": 0.7 }},
        "sources": [
          {{ "port": "image", "source": {{ "kind": "ref", "node": "pick", "port": "value" }} }},
          {{ "port": "style", "source": {{ "kind": "literal", "value": "{style_param}" }} }},
          {{ "port": "strength", "source": {{ "kind": "literal", "value": 0.7 }} }}
        ],
        "ports": {{ "image": {{ "digest": "sha256:styled", "size": 20, "mediaType": "image/png" }} }},
        "binding": {{ "providerId": "kitx.image.local", "providerVersion": "1.0.0", "deviceId": "pc-1", "contractDigest": "sha256:style", "model": {{ "modelId": "sd-local", "nodeId": "pc-1", "location": "local" }} }},
        "startedAtMs": 1300,
        "endedAtMs": 1500
      }},
      {{
        "nodeId": "wallpaper",
        "status": "succeeded",
        "inputs": {{ "image": {{ "digest": "sha256:styled", "size": 20, "mediaType": "image/png" }} }},
        "sources": [ {{ "port": "image", "source": {{ "kind": "ref", "node": "style", "port": "image" }} }} ],
        "ports": {{ "applied": true }},
        "binding": {{ "providerId": "kitx.desktop", "providerVersion": "1.0.0", "deviceId": "pc-1", "contractDigest": "sha256:wallpaper" }},
        "startedAtMs": 1600,
        "endedAtMs": 1700
      }}
    ],
    "outputs": {{}},
    "usage": {{}},
    "trace": [
      {{ "seq": 1, "atMs": 1100, "runId": "run-style-1", "traceId": "trace-style-1", "kind": "node.started", "nodeId": "gallery", "capability": "kitx.gallery.latestImage@1", "detail": {{}} }},
      {{ "seq": 2, "atMs": 1200, "runId": "run-style-1", "traceId": "trace-style-1", "kind": "node.succeeded", "nodeId": "pick", "detail": {{ "selected": "if_false" }} }},
      {{ "seq": 3, "atMs": 1300, "runId": "run-style-1", "traceId": "trace-style-1", "kind": "node.started", "nodeId": "style", "capability": "kitx.image.styleTransfer@1", "detail": {{}} }},
      {{ "seq": 4, "atMs": 1600, "runId": "run-style-1", "traceId": "trace-style-1", "kind": "node.started", "nodeId": "wallpaper", "capability": "kitx.desktop.setWallpaper@1", "detail": {{}} }}
    ]
  }}
}}"#
    )
}

fn engine_workflow() -> EngineWorkflow {
    EngineWorkflow::new("wf-style", "style-transfer")
        .with_description("把手机最新照片用电脑本地模型处理成水彩画，设为电脑壁纸")
        .with_input(InputDecl::new("photo", resource_type()).into_optional())
        .with_node(Node::compare(
            "provided",
            CompareOp::IsProvided,
            Source::input("photo"),
            None,
        ))
        .with_node(Node::branch(
            "gate",
            Source::reference("provided", "result"),
        ))
        .with_node(
            Node::capability(
                "gallery",
                EngineCapabilityRef::new("kitx.gallery.latestImage", 1),
            )
            .with_binding(
                "device",
                Source::literal(kitx_workflow::JsonValue::String("phone".to_string())),
            )
            .with_when(Source::reference("gate", "else")),
        )
        .with_node(Node::select(
            "pick",
            Source::reference("gate", "then"),
            Source::input("photo"),
            Source::reference("gallery", "image"),
        ))
        .with_node(
            Node::capability(
                "style",
                EngineCapabilityRef::new("kitx.image.styleTransfer", 1),
            )
            .with_binding("image", Source::reference("pick", "value")),
        )
        .with_node(
            Node::capability(
                "wallpaper",
                EngineCapabilityRef::new("kitx.desktop.setWallpaper", 1),
            )
            .with_binding("image", Source::reference("style", "image")),
        )
}

fn assert_style_draft(draft: &WorkflowDraft) {
    assert_eq!(draft.nodes.len(), 3, "gallery/style/wallpaper");
    let gallery = draft
        .nodes
        .iter()
        .find(|node| node.capability == "kitx.gallery.latestImage")
        .expect("gallery node");
    assert_eq!(
        gallery.role,
        NodeRole::Select {
            input: "photo".to_string()
        }
    );
    assert!(gallery.guard.is_some(), "select 缺省取数节点必须有守卫");
    let input = draft
        .inputs
        .iter()
        .find(|input| input.name == "photo")
        .expect("photo 输入");
    assert_eq!(input.produced_by.as_deref(), Some(gallery.node_id.as_str()));
    assert!(
        draft.select_guard_diagnostics().is_empty(),
        "select 守卫必须自洽：{:?}",
        draft.select_guard_diagnostics()
    );
    assert!(
        !draft
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.blocking),
        "不应有阻塞诊断：{:?}",
        draft.diagnostics
    );
    let engine = draft
        .to_engine_workflow_unconfirmed()
        .expect("草稿可导出引擎 IR");
    // extraction 统一给草稿节点编号 n1/n2/...（不是原始 span id）；四件套以该节点 id 为前缀。
    for suffix in ["__provided", "__gate", "__pick"] {
        let expected = format!("{}{suffix}", gallery.node_id);
        assert!(
            engine.nodes.iter().any(|node| node.id == expected),
            "缺少四件套节点 {expected}"
        );
    }
}

#[test]
fn run_json_without_workflow_reconstructs_select_and_extracts_draft() {
    let options = ImportOptions::default();
    let imported = import_run_json(&run_json("watercolor"), None, &options).expect("import");
    assert_eq!(imported.report.capability_spans, 3);
    assert_eq!(imported.report.control_spans, 1);
    assert_eq!(imported.report.redacted_values, 0);
    let draft = WorkflowDraft::extract(&imported.trace, &index(), &ExtractionOptions::default());
    assert_style_draft(&draft);
}

#[test]
fn run_json_with_workflow_reconstructs_the_same_draft() {
    let workflow = engine_workflow();
    let imported = import_run_json(
        &run_json("watercolor"),
        Some(&workflow),
        &ImportOptions::default(),
    )
    .expect("import");
    assert_eq!(imported.report.capability_spans, 3);
    assert_eq!(imported.report.control_spans, 1);
    assert_eq!(imported.report.workflow_id, "wf-style");
    let draft = WorkflowDraft::extract(&imported.trace, &index(), &ExtractionOptions::default());
    assert_style_draft(&draft);
    let catalog = catalog();
    let routed = kitx_harness::import::index_for_workflow(&workflow, &catalog);
    assert_eq!(routed.cards().len(), 3);
}

#[test]
fn trace_out_envelope_payload_is_importable() {
    let payload = parse_json(&run_json("watercolor")).expect("run json");
    let compact = kitx_workflow::kitx_standard::json::to_json_string(&payload);
    let envelope = format!(
        r#"{{"schema":"kitx.trace/v1","schemaVersion":1,"kind":"workflow.run","atMs":2000,"payload":{},"redaction":{{}}}}"#,
        compact
    );
    let imported = import_trace_jsonl(&envelope, None, &ImportOptions::default()).expect("import");
    assert_eq!(imported.run_id(), "run-style-1");
    assert!(
        imported
            .report
            .warnings
            .iter()
            .any(|warning| warning.contains("--trace-out"))
            || imported.report.capability_spans == 3
    );
}

#[test]
fn sanitized_values_are_not_treated_as_constants() {
    let imported = import_run_json(
        &run_json("[REDACTED:personal-data]"),
        None,
        &ImportOptions::default(),
    )
    .expect("import");
    assert_eq!(imported.report.redacted_values, 1);
    let draft = WorkflowDraft::extract(&imported.trace, &index(), &ExtractionOptions::default());
    let style = draft
        .nodes
        .iter()
        .find(|node| node.capability == "kitx.image.styleTransfer")
        .expect("style node");
    assert!(
        style
            .params
            .iter()
            .any(|param| matches!(param.value, Value::Redacted { .. })),
        "脱敏占位必须保持 Redacted：{:?}",
        style.params
    );
}

#[test]
fn typed_run_result_import_smoke() {
    let style = "[REDACTED:personal-data]";
    let parse = |text: &str| parse_json(text).expect("json");
    let mut record = RunRecord {
        run_id: "run-typed".to_string(),
        trace_id: "trace-typed".to_string(),
        workflow_id: "wf-style".to_string(),
        workflow_revision: 1,
        status: kitx_workflow::RunStatus::Succeeded,
        started_at_ms: 1,
        ended_at_ms: 2,
        nodes: Vec::new(),
        outputs: Vec::new(),
        usage: Usage::default(),
        error: None,
        trace: vec![TraceEvent {
            seq: 1,
            at_ms: 1,
            run_id: "run-typed".to_string(),
            trace_id: "trace-typed".to_string(),
            kind: TraceEventKind::NodeStarted,
            node_id: Some("style".to_string()),
            capability: Some("kitx.image.styleTransfer@1".to_string()),
            detail: parse("{}"),
        }],
    };
    let node = kitx_workflow::NodeRunRecord {
        node_id: "style".to_string(),
        status: kitx_workflow::NodeStatus::Succeeded,
        attempts: 1,
        inputs: vec![
            (
                "image".to_string(),
                parse(r#"{"digest":"sha256:g","size":10,"mediaType":"image/jpeg"}"#),
            ),
            ("style".to_string(), parse(&format!("\"{style}\""))),
        ],
        sources: vec![(
            "style".to_string(),
            Source::literal(parse(&format!("\"{style}\""))),
        )],
        ports: vec![(
            "image".to_string(),
            parse(r#"{"digest":"sha256:s","size":20,"mediaType":"image/png"}"#),
        )],
        output: None,
        error: None,
        invocation_id: None,
        binding: Some(kitx_workflow::BindingSnapshot::new(
            "kitx.image.local",
            "1.0.0",
        )),
        started_at_ms: Some(1),
        ended_at_ms: Some(2),
        deadline_overran: false,
        skipped_reason: None,
    };
    record.nodes.push(node);
    let run = RunResult {
        run_id: record.run_id.clone(),
        status: kitx_workflow::RunStatus::Succeeded,
        outputs: Vec::new(),
        record,
        validation: ValidationReport::new(),
        error: None,
    };
    let imported = import_run_result(&run, None, &ImportOptions::default()).expect("import");
    assert_eq!(imported.report.capability_spans, 1);
    assert_eq!(
        imported.report.redacted_values, 1,
        "typed 导入也按默认策略脱敏"
    );
}

/// node-link 的 `workflow run --json` 会在顶层塞入脱敏后的 `workflowDefinition`；
/// 导入器只读 `record`，对未知顶层字段必须保持兼容。
#[test]
fn unknown_top_level_fields_do_not_break_import() {
    let payload = parse_json(&run_json("watercolor")).expect("run json");
    let mut pairs = match payload {
        kitx_workflow::JsonValue::Object(pairs) => pairs,
        _ => panic!("run json 顶层必须是对象"),
    };
    pairs.push((
        "workflowDefinition".to_string(),
        parse_json(r#"{"schema":"kitx.workflow/1","id":"wf-style"}"#).expect("definition"),
    ));
    let text = kitx_workflow::kitx_standard::json::to_json_string(
        &kitx_workflow::JsonValue::Object(pairs),
    );
    let imported = import_run_json(&text, None, &ImportOptions::default()).expect("import");
    assert_eq!(imported.run_id(), "run-style-1");
    assert_eq!(imported.report.capability_spans, 3);
}

/// 真实 `--with-scenario-providers` trace：select + approval + ResourceRef 都能导入并提取，
/// 且安全值（`watercolor`/`0.6`/fileId+digest）不被一刀切。
#[test]
fn real_scenario_trace_imports_select_approval_and_resource_ref() {
    let imported = import_run_json(SCENARIO_RUN, None, &ImportOptions::default()).expect("import");
    assert_eq!(imported.report.capability_spans, 3);
    assert_eq!(imported.report.control_spans, 1);
    assert_eq!(imported.report.approvals, 1);
    assert!(
        imported
            .trace
            .spans
            .iter()
            .any(|span| span.kind == SpanKind::Approval && span.approval.is_some()),
        "approval 事实应保留为 span"
    );

    let style_span = imported
        .trace
        .spans
        .iter()
        .find(|span| span.span_id == "style")
        .expect("style span");
    match style_span.output("image") {
        Some(Value::Resource(resource)) => {
            assert_eq!(resource.media_type, "image/png");
            assert!(resource.digest.starts_with("sha256:"), "digest 应保留");
        }
        other => panic!("style.image 应为 ResourceRef，实际 {other:?}"),
    }

    let draft = WorkflowDraft::extract(
        &imported.trace,
        &scenario_index(),
        &ExtractionOptions::default(),
    );
    assert_eq!(draft.nodes.len(), 3, "gallery/style/wallpaper");
    assert!(
        draft.redacted_value_diagnostics().is_empty(),
        "验收图没有脱敏参数，不应被阻塞：{:?}",
        draft.redacted_value_diagnostics()
    );
    let gallery = draft
        .nodes
        .iter()
        .find(|node| node.capability == "kitx.gallery.latest-image")
        .expect("gallery");
    assert_eq!(
        gallery.role,
        NodeRole::Select {
            input: "image".to_string()
        }
    );
    let style = draft
        .nodes
        .iter()
        .find(|node| node.capability == "kitx.image.style-transfer")
        .expect("style");
    assert!(
        style
            .params
            .iter()
            .any(|param| param.name == "style" && param.value == Value::text("watercolor")),
        "style 参数应保留 watercolor"
    );
    assert!(
        style
            .params
            .iter()
            .any(|param| param.name == "strength" && param.value == Value::Float(0.6)),
        "strength 参数应保留 0.6"
    );
    assert!(
        !draft
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.blocking),
        "安全 trace 不应有 blocking：{:?}",
        draft.diagnostics
    );
    draft
        .to_engine_workflow_unconfirmed()
        .expect("安全草稿应可导出引擎 IR");
}

/// R9-P2-1：含 `Value::Redacted` 参数的草稿不能确认，也不能导出为字面量。
#[test]
fn redacted_param_blocks_confirm_and_export() {
    let imported = import_run_json(
        &run_json("[REDACTED:personal-data]"),
        None,
        &ImportOptions::default(),
    )
    .expect("import");
    let draft = WorkflowDraft::extract(&imported.trace, &index(), &ExtractionOptions::default());
    assert_eq!(draft.redacted_value_diagnostics().len(), 1);
    assert!(
        draft
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code.as_str() == "redacted-value" && diagnostic.blocking),
        "extract 必须产出 blocking 诊断：{:?}",
        draft.diagnostics
    );
    assert!(
        draft
            .blocking_messages()
            .iter()
            .any(|message| message.contains("脱敏占位")),
        "blocking_messages 必须包含脱敏事实"
    );
    assert!(matches!(
        draft.to_engine_workflow_unconfirmed(),
        Err(ExportError::UnresolvedRedacted { .. })
    ));

    let clock = Rc::new(ManualClock::new(10_000));
    let authority = DemoConfirmationAuthority::new(clock);
    let credential = authority.issue(&draft.draft_id, "user-1", 60_000, true);
    let error = draft
        .confirm(&ConfirmRequest::new(&credential, &authority, 10_000))
        .expect_err("含 Redacted 的草稿必须被拒绝");
    assert!(
        matches!(error, DraftError::BlockingDiagnostics(_)),
        "{error:?}"
    );
}
