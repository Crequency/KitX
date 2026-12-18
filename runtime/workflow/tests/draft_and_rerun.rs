mod common;

use common::{catalog, small_catalog, text, Behaviour, FakeInvoker};
use kitx_workflow::{
    ActorRef, BindingDecl, CapabilityRef, DraftOrigin, Edge, Engine, InputDecl, Node, OutputDecl,
    PortType, RunOptions, RunStatus, Source, Workflow, WorkflowDraft,
};

fn actor() -> ActorRef {
    ActorRef::local_user("tester")
}

fn greet_workflow() -> Workflow {
    Workflow::new("wf-greet", "按名字打招呼")
        .with_input(InputDecl::new("name", PortType::string()))
        .with_node(
            Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::input("name")),
        )
        .with_output(OutputDecl::new(
            "message",
            PortType::string(),
            "greet",
            "message",
        ))
}

#[test]
fn draft_from_run_becomes_a_workflow_and_runs_again_with_new_input() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let first = engine.run(
        &greet_workflow(),
        &RunOptions::new(actor()).with_input("name", text("Alice")),
    );
    assert_eq!(first.status, RunStatus::Succeeded);

    let mut draft = WorkflowDraft::from_run(&first, greet_workflow());
    assert_eq!(
        draft.origin.trace_id.as_deref(),
        Some(first.record.trace_id.as_str())
    );
    let report = draft.validate(&registry);
    assert!(report.is_valid(), "issues: {:?}", report.issues);
    assert!(draft.is_acceptable());

    let workflow = draft.accept().expect("用户确认后保存");
    let provenance = workflow.provenance.clone().expect("provenance");
    assert_eq!(provenance.origin, "trace");
    assert_eq!(provenance.run_id.as_deref(), Some(first.run_id.as_str()));

    // 换一张照片（这里换成另一个输入）重复运行：图不变，输入与结果变
    let second = engine.run(
        &workflow,
        &RunOptions::new(actor()).with_input("name", text("Bob")),
    );
    assert_eq!(second.status, RunStatus::Succeeded);
    assert_ne!(
        first.output("message").and_then(|value| value.as_str()),
        second.output("message").and_then(|value| value.as_str())
    );
    assert_eq!(invoker.call_count(), 2);
    assert_ne!(first.run_id, second.run_id);
}

#[test]
fn unvalidated_draft_cannot_be_accepted() {
    let draft = WorkflowDraft::new("d1", greet_workflow(), DraftOrigin::manual());
    let error = draft.accept().expect_err("未校验不能被接受");
    assert_eq!(error.code, "draft.not_validated");
}

#[test]
fn draft_round_trips_but_never_trusts_persisted_validation() {
    let mut draft = WorkflowDraft::new("d1", greet_workflow(), DraftOrigin::manual())
        .with_note("从 run-1 提取")
        .with_assumption("名字取自工作流输入，第一次运行用 Alice");
    assert!(draft.validate(&catalog()).is_valid());

    let text_value = draft.to_json_text();
    let parsed = WorkflowDraft::from_json_text(&text_value).expect("草稿能重新解析");
    assert_eq!(parsed.draft_id, draft.draft_id);
    assert_eq!(parsed.notes, draft.notes);
    assert_eq!(parsed.assumptions, draft.assumptions);
    assert!(!parsed.validated);
    assert!(!parsed.is_acceptable());
    assert_eq!(parsed.accept().unwrap_err().code, "draft.not_validated");
}

#[test]
fn draft_with_a_capability_gap_is_not_acceptable() {
    let workflow = Workflow::new("wf-gap", "能力缺口").with_node(Node::capability(
        "missing",
        CapabilityRef::new("kitx.image.style-transfer", 1),
    ));
    let mut draft = WorkflowDraft::new("d2", workflow, DraftOrigin::manual());
    let report = draft.validate(&small_catalog());
    assert!(!report.is_valid());
    assert!(report.has_code("capability.unknown"));
    assert!(!draft.is_acceptable());
    assert_eq!(draft.accept().unwrap_err().code, "draft.not_valid");
    assert_eq!(
        report.requirements.unresolved,
        vec!["kitx.image.style-transfer@1".to_string()]
    );
}

#[test]
fn accepting_freezes_pinned_bindings() {
    let workflow = greet_workflow().with_binding(BindingDecl::pinned(CapabilityRef::new(
        "kitx.example.greet",
        1,
    )));
    let mut draft = WorkflowDraft::new("d3", workflow, DraftOrigin::manual());
    let report = draft.validate(&catalog());
    assert!(report.is_valid(), "issues: {:?}", report.issues);
    // pinned 但缺 providerId / contractDigest：只是警告
    assert!(report.has_code("binding.pinned_incomplete"));

    let accepted = draft.accept().expect("接受");
    assert!(accepted.bindings[0].frozen);
    assert_eq!(accepted.revision, 1);
}

#[test]
fn preview_inputs_survive_serialization() {
    let mut draft = WorkflowDraft::new("d4", greet_workflow(), DraftOrigin::manual())
        .with_preview_input("name", text("Alice"));
    draft.validate(&catalog());
    let parsed = WorkflowDraft::from_json_text(&draft.to_json_text()).expect("解析");
    assert_eq!(parsed.preview_inputs.len(), 1);
    assert_eq!(parsed.preview_inputs[0].0, "name");
}

#[test]
fn draft_validation_sees_duplicate_edges_before_normalize() {
    // 同一输入端口两条冲突边：草稿校验必须在 normalize 之前就报错，
    // 否则 normalize "先到先得"会把它静默去重，author/AI 的矛盾接线就此消失。
    let workflow = Workflow::new("wf-dup", "重复数据边")
        .with_input(InputDecl::new("name", PortType::string()))
        .with_node(Node::capability(
            "info",
            CapabilityRef::new("kitx.system.info", 1),
        ))
        .with_node(
            Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::input("name")),
        )
        .with_edge(Edge::new("e1", "info", "os", "greet", "name"))
        .with_edge(Edge::new("e2", "info", "os", "greet", "name"));

    let mut draft = WorkflowDraft::new("d-dup", workflow, DraftOrigin::manual());
    let report = draft.validate(&catalog());

    assert!(
        report.has_code("edge.duplicate_input"),
        "issues: {:?}",
        report.issues
    );
    assert!(!draft.is_acceptable());
    assert_eq!(draft.accept().unwrap_err().code, "draft.not_valid");
}
