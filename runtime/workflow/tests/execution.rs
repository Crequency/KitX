mod common;

use std::sync::Mutex;

use common::{boolean, catalog, strict_catalog, text, Behaviour, FakeInvoker, ScriptedBroker};
use kitx_workflow::{
    ActorRef, ApprovalBroker, ApprovalDecision, ApprovalReport, ApprovalRequest, CapabilityRef,
    CompareOp, Engine, InputDecl, InvokeContext, JsonValue, Node, NodeStatus, OnError, OutputDecl,
    PortType, RunOptions, RunStatus, Source, SystemClock, TraceEventKind, Workflow,
};

static CLOCK: SystemClock = SystemClock;

/// 允许一次、并如实报告 scope=once 的审批者（模拟 Agent Runtime 的 once 语义）。
struct OnceBroker {
    calls: Mutex<usize>,
}

impl ApprovalBroker for OnceBroker {
    fn decide(&self, _request: &ApprovalRequest, _ctx: &InvokeContext<'_>) -> ApprovalDecision {
        let mut calls = self.calls.lock().expect("calls");
        *calls += 1;
        ApprovalDecision::Approved
    }

    fn report(
        &self,
        _request: &ApprovalRequest,
        _ctx: &InvokeContext<'_>,
        decision: ApprovalDecision,
    ) -> ApprovalReport {
        ApprovalReport::new(decision).with_scope("once")
    }
}

fn actor() -> ActorRef {
    ActorRef::local_user("tester")
}

/// M4 验收场景的最小图：副作用节点（set-wallpaper）由 approve 门禁。
fn pipeline() -> Workflow {
    Workflow::new("wf-photo", "手机照片 → 水彩 → 壁纸")
        .with_node(
            Node::capability(
                "wallpaper",
                CapabilityRef::new("kitx.desktop.set-wallpaper", 1),
            )
            .with_binding("image", Source::reference("style", "image"))
            .with_when(Source::reference("approve", "approved")),
        )
        .with_node(Node::approval(
            "approve",
            "允许把生成的水彩画设为桌面壁纸？",
        ))
        .with_node(
            Node::capability("style", CapabilityRef::new("kitx.image.style-transfer", 1))
                .with_binding("image", Source::reference("gallery", "image"))
                .with_binding("style", Source::literal(text("watercolor"))),
        )
        .with_node(Node::capability(
            "gallery",
            CapabilityRef::new("kitx.gallery.latest-image", 1),
        ))
        .with_output(OutputDecl::new(
            "image",
            PortType::resource_ref(Some("image/*")),
            "style",
            "image",
        ))
}

#[test]
fn runs_pipeline_in_dependency_order_and_records_each_node() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let broker = ScriptedBroker::approved();
    let engine = Engine::new(&invoker, &registry, &broker, &CLOCK);

    let run = engine.run(&pipeline(), &RunOptions::new(actor()));

    assert_eq!(run.status, RunStatus::Succeeded, "error: {:?}", run.error);
    assert_eq!(run.record.nodes.len(), 4);
    assert_eq!(invoker.call_count(), 3);
    assert_eq!(invoker.calls()[0].capability, "kitx.gallery.latest-image");
    assert_eq!(invoker.calls()[1].capability, "kitx.image.style-transfer");

    // 数据传递：style 拿到了 photo 的 ResourceRef
    let style = run.node("style").expect("style 记录");
    assert!(style
        .inputs
        .iter()
        .any(|(name, value)| name == "image" && value.lookup("fileId").is_some()));
    assert!(style
        .inputs
        .iter()
        .any(|(name, value)| name == "style" && value.as_str() == Some("watercolor")));

    // 输出与「实际执行的绑定」
    let output = run.output("image").expect("输出 image");
    assert!(output.lookup("fileId").is_some());
    let binding = style.binding.as_ref().expect("绑定快照");
    assert_eq!(binding.provider_id, "kitx.builtin");

    // Trace
    assert_eq!(run.trace()[0].kind, TraceEventKind::RunStarted);
    assert_eq!(
        run.trace()[run.trace().len() - 1].kind,
        TraceEventKind::RunFinished
    );
    assert_eq!(
        run.trace()
            .iter()
            .filter(|event| event.kind == TraceEventKind::NodeSucceeded)
            .count(),
        4
    );

    // 用量
    // 4 个节点都执行了（含审批），但只有 3 次能力调用
    assert_eq!(run.record.usage.nodes, 4);
    assert_eq!(run.record.usage.calls, 3);
    assert_eq!(run.record.usage.bytes, 36);
}

#[test]
fn templates_render_inputs_and_upstream_ports() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-greet", "模板问候")
        .with_input(InputDecl::new("who", PortType::string()))
        .with_node(Node::capability(
            "info",
            CapabilityRef::new("kitx.system.info", 1),
        ))
        .with_node(
            Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::template("{{input.who}}@{{info.os}}")),
        )
        .with_output(OutputDecl::new(
            "message",
            PortType::string(),
            "greet",
            "message",
        ));

    let run = engine.run(
        &workflow,
        &RunOptions::new(actor()).with_input("who", text("dynesshely")),
    );

    assert!(run.succeeded(), "error: {:?}", run.error);
    assert_eq!(
        invoker.inputs()[1]
            .lookup("name")
            .and_then(|value| value.as_str()),
        Some("dynesshely@windows")
    );
    assert_eq!(
        run.output("message").and_then(|value| value.as_str()),
        Some("Hello, dynesshely@windows!")
    );
}

#[test]
fn branch_gates_downstream_nodes_without_an_expression_language() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-branch", "条件分支")
        .with_input(InputDecl::new("target", PortType::string()))
        .with_node(Node::compare(
            "cmp",
            CompareOp::Equals,
            Source::input("target"),
            Some(Source::literal(text("desktop"))),
        ))
        .with_node(Node::branch("gate", Source::reference("cmp", "result")))
        .with_node(
            Node::capability("yes", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::literal(text("desktop")))
                .with_when(Source::reference("gate", "then")),
        )
        .with_node(
            Node::capability("no", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::literal(text("phone")))
                .with_when(Source::reference("gate", "else")),
        );

    let run = engine.run(
        &workflow,
        &RunOptions::new(actor()).with_input("target", text("desktop")),
    );

    assert!(run.succeeded(), "error: {:?}", run.error);
    assert_eq!(run.node("yes").expect("yes").status, NodeStatus::Succeeded);
    assert_eq!(run.node("no").expect("no").status, NodeStatus::Skipped);
    assert_eq!(
        run.node("no").expect("no").skipped_reason.as_deref(),
        Some("condition_false")
    );
    assert_eq!(invoker.call_count(), 1);
    assert_eq!(invoker.calls()[0].node_id, "yes");
}

#[test]
fn map_runs_the_body_once_per_item() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-map", "批量问候")
        .with_input(InputDecl::new("names", PortType::list(PortType::string())))
        .with_node(Node::map(
            "each",
            Source::input("names"),
            "name",
            CapabilityRef::new("kitx.example.greet", 1),
        ))
        .with_output(OutputDecl::new(
            "items",
            PortType::list(PortType::json()),
            "each",
            "items",
        ));

    let names = JsonValue::Array(vec![text("a"), text("b"), text("c")]);
    let run = engine.run(
        &workflow,
        &RunOptions::new(actor()).with_input("names", names),
    );

    assert!(run.succeeded(), "error: {:?}", run.error);
    assert_eq!(invoker.call_count(), 3);
    let record = run.node("each").expect("each 记录");
    let output = record.output.as_ref().expect("map 输出");
    assert_eq!(
        output.lookup("count").and_then(|value| value.as_integer()),
        Some(3)
    );
    assert_eq!(
        output
            .lookup("items")
            .and_then(|value| value.as_array())
            .map(|items| items.len()),
        Some(3)
    );
}

#[test]
fn failure_stops_downstream_nodes() {
    let invoker = FakeInvoker::new(Behaviour::AlwaysDeny);
    let registry = catalog();
    let broker = ScriptedBroker::approved();
    let engine = Engine::new(&invoker, &registry, &broker, &CLOCK);

    let run = engine.run(&pipeline(), &RunOptions::new(actor()));

    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(
        run.error.as_ref().map(|error| error.code.clone()),
        Some("permission.denied".to_string())
    );
    assert_eq!(
        run.node("gallery").expect("gallery").status,
        NodeStatus::Failed
    );
    assert_eq!(
        run.node("style").expect("style").status,
        NodeStatus::NotExecuted
    );
    assert_eq!(
        run.node("wallpaper").expect("wallpaper").status,
        NodeStatus::NotExecuted
    );
    assert_eq!(invoker.call_count(), 1);
}

#[test]
fn on_error_continue_marks_partial_failure() {
    let invoker = FakeInvoker::new(Behaviour::AlwaysDeny);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-continue", "末端节点允许失败").with_node(
        Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
            .with_binding("name", Source::literal(text("a")))
            .with_on_error(OnError::Continue),
    );

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert_eq!(run.status, RunStatus::PartialFailure);
    assert_eq!(run.node("greet").expect("greet").status, NodeStatus::Failed);
    assert!(run.outputs.is_empty());
}

#[test]
fn missing_output_is_a_failure_not_a_null() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-skip", "输出被跳过")
        .with_node(
            Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::literal(text("a")))
                .with_when(Source::literal(boolean(false))),
        )
        .with_output(OutputDecl::new(
            "message",
            PortType::string(),
            "greet",
            "message",
        ));

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert_eq!(
        run.node("greet").expect("greet").status,
        NodeStatus::Skipped
    );
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(
        run.error.as_ref().map(|error| error.code.clone()),
        Some("workflow.output_missing".to_string())
    );
}

#[test]
fn output_that_does_not_match_the_contract_is_rejected() {
    let invoker = FakeInvoker::new(Behaviour::WrongShape);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-shape", "输出形状不对").with_node(
        Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
            .with_binding("name", Source::literal(text("a"))),
    );

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(
        run.node("greet")
            .and_then(|record| record.error.as_ref())
            .map(|error| error.code.clone()),
        Some("workflow.output_type_mismatch".to_string())
    );
}

#[test]
fn invalid_graph_never_reaches_the_invoker() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    // 缺少必填输入 name
    let workflow = Workflow::new("wf-invalid", "未通过校验").with_node(Node::capability(
        "greet",
        CapabilityRef::new("kitx.example.greet", 1),
    ));

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert_eq!(run.status, RunStatus::Invalid);
    assert!(run.validation.has_code("node.missing_input"));
    assert_eq!(invoker.call_count(), 0);
    assert!(run
        .record
        .nodes
        .iter()
        .all(|record| record.status == NodeStatus::NotExecuted));
}

#[test]
fn missing_workflow_input_is_invalid_and_reports_the_name() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-input", "缺输入")
        .with_input(InputDecl::new("name", PortType::string()))
        .with_node(
            Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::input("name")),
        );

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert_eq!(run.status, RunStatus::Invalid);
    let message = run.error.expect("error").message;
    assert!(message.contains("name"), "message: {}", message);
    assert_eq!(invoker.call_count(), 0);
}

#[test]
fn defaults_fill_missing_inputs() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-default", "默认输入")
        .with_input(
            InputDecl::new("name", PortType::string())
                .with_default(text("World"))
                .into_optional(),
        )
        .with_node(
            Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::input("name")),
        );

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert!(run.succeeded(), "error: {:?}", run.error);
    assert_eq!(
        invoker.inputs()[0]
            .lookup("name")
            .and_then(|value| value.as_str()),
        Some("World")
    );
}

#[test]
fn node_records_keep_where_each_input_came_from() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-sources", "输入来源")
        .with_input(InputDecl::new("who", PortType::string()))
        .with_node(Node::capability(
            "info",
            CapabilityRef::new("kitx.system.info", 1),
        ))
        .with_node(
            Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::template("{{input.who}}@{{info.os}}")),
        );

    let run = engine.run(
        &workflow,
        &RunOptions::new(actor()).with_input("who", text("dynesshely")),
    );
    assert!(run.succeeded(), "error: {:?}", run.error);

    let greet = run.node("greet").expect("greet");
    assert!(matches!(
        greet.source_of("name"),
        Some(Source::Template { .. })
    ));
    let info = run.node("info").expect("info");
    assert!(info.sources.is_empty());

    // Trace 维度也能看到来源（序列化后带 source）
    let started = run
        .trace()
        .iter()
        .find(|event| {
            event.kind == TraceEventKind::NodeStarted && event.node_id.as_deref() == Some("info")
        })
        .expect("info 的 node.started");
    assert!(started.detail.lookup("permissions").is_some());
    assert!(started
        .detail
        .lookup("effects")
        .and_then(|value| value.as_array())
        .map(|items| items.iter().any(|item| item.as_str() == Some("pure")))
        .unwrap_or(false));
}

#[test]
fn approval_denial_is_terminal_and_carries_audit_fields() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let broker = ScriptedBroker::denied("测试：用户拒绝设壁纸");

    let engine = Engine::new(&invoker, &registry, &broker, &CLOCK);
    let workflow = Workflow::new("wf-approve-deny", "审批被拒")
        .with_node(Node::capability(
            "info",
            CapabilityRef::new("kitx.system.info", 1),
        ))
        .with_node(
            Node::approval("a1", "允许把生成的水彩画设为桌面壁纸？")
                .with_when(Source::literal(boolean(true))),
        );

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert_eq!(run.status, RunStatus::Failed);
    let a1 = run.node("a1").expect("a1 记录");
    assert_eq!(a1.status, NodeStatus::Failed);
    assert_eq!(
        a1.error.as_ref().map(|error| error.code.clone()),
        Some("workflow.approval_denied".to_string())
    );
    // 拒绝是终止信号：不会重试，也不会有第二次 approval.requested
    assert_eq!(
        run.trace()
            .iter()
            .filter(|event| event.kind == TraceEventKind::ApprovalRequested)
            .count(),
        1
    );

    let decided = run
        .trace()
        .iter()
        .find(|event| event.kind == TraceEventKind::ApprovalDecided)
        .expect("approval.decided");
    assert_eq!(
        decided
            .detail
            .lookup("decision")
            .and_then(|value| value.as_str()),
        Some("denied")
    );
    assert_eq!(
        decided
            .detail
            .lookup("reason")
            .and_then(|value| value.as_str()),
        Some("测试：用户拒绝设壁纸")
    );
    assert_eq!(
        decided
            .detail
            .lookup("automatic")
            .and_then(|value| value.as_bool()),
        Some(false)
    );
}

#[test]
fn approval_scope_is_recorded_for_audit() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let broker = OnceBroker {
        calls: Mutex::new(0),
    };

    let engine = Engine::new(&invoker, &registry, &broker, &CLOCK);
    let workflow =
        Workflow::new("wf-approve-once", "审批一次").with_node(Node::approval("a1", "允许？"));

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert!(run.succeeded(), "error: {:?}", run.error);
    let decided = run
        .trace()
        .iter()
        .find(|event| event.kind == TraceEventKind::ApprovalDecided)
        .expect("approval.decided");
    assert_eq!(
        decided
            .detail
            .lookup("scope")
            .and_then(|value| value.as_str()),
        Some("once")
    );
    assert_eq!(
        decided
            .detail
            .lookup("approved")
            .and_then(|value| value.as_bool()),
        Some(true)
    );
}

#[test]
fn is_provided_ignores_engine_filled_defaults() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-provided", "是否显式提供")
        .with_input(
            InputDecl::new("photo", PortType::string())
                .with_default(text("default.jpg"))
                .into_optional(),
        )
        .with_node(Node::compare(
            "provided",
            CompareOp::IsProvided,
            Source::input("photo"),
            None,
        ));

    let without = engine.run(&workflow, &RunOptions::new(actor()));
    assert!(without.succeeded(), "error: {:?}", without.error);
    // 引擎补了默认值，但"是否显式提供"必须是 false
    assert!(without
        .node("provided")
        .expect("provided")
        .ports
        .iter()
        .any(|(name, value)| name == "result" && value.as_bool() == Some(false)));

    let with = engine.run(
        &workflow,
        &RunOptions::new(actor()).with_input("photo", text("explicit.jpg")),
    );
    assert!(with.succeeded(), "error: {:?}", with.error);
    assert!(with
        .node("provided")
        .expect("provided")
        .ports
        .iter()
        .any(|(name, value)| name == "result" && value.as_bool() == Some(true)));
}

#[test]
fn select_merges_an_explicit_input_with_a_default_source() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-select", "显式照片或取最新")
        .with_input(InputDecl::new("photo", PortType::string()).into_optional())
        .with_node(Node::compare(
            "provided",
            CompareOp::IsProvided,
            Source::input("photo"),
            None,
        ))
        .with_node(
            Node::select(
                "pick",
                Source::reference("provided", "result"),
                Source::input("photo"),
                Source::literal(text("latest")),
            )
            .with_select_type(PortType::string()),
        )
        .with_output(OutputDecl::new(
            "photo",
            PortType::string(),
            "pick",
            "value",
        ));

    let without = engine.run(&workflow, &RunOptions::new(actor()));
    assert!(without.succeeded(), "error: {:?}", without.error);
    assert_eq!(
        without.output("photo").and_then(|value| value.as_str()),
        Some("latest")
    );

    let with = engine.run(
        &workflow,
        &RunOptions::new(actor()).with_input("photo", text("IMG_0042.jpg")),
    );
    assert!(with.succeeded(), "error: {:?}", with.error);
    assert_eq!(
        with.output("photo").and_then(|value| value.as_str()),
        Some("IMG_0042.jpg")
    );

    // Trace 记录选中了哪一支（供 Trace→Workflow 提取）
    let selected = with
        .trace()
        .iter()
        .find(|event| {
            event.kind == TraceEventKind::NodeSucceeded && event.node_id.as_deref() == Some("pick")
        })
        .expect("pick 的 node.succeeded");
    assert_eq!(
        selected
            .detail
            .lookup("selected")
            .and_then(|value| value.as_str()),
        Some("if_true")
    );
    // 只解析被选中的分支：两个 run 都没有调用任何能力
    assert_eq!(invoker.call_count(), 0);
}

#[test]
fn approval_denial_prevents_the_side_effect() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let broker = ScriptedBroker::denied("测试：用户拒绝设壁纸");
    let engine = Engine::new(&invoker, &registry, &broker, &CLOCK);

    let run = engine.run(&pipeline(), &RunOptions::new(actor()));

    assert!(!run.succeeded());
    assert_eq!(
        run.error.as_ref().map(|error| error.code.clone()),
        Some("workflow.approval_denied".to_string())
    );
    // P0 回归：拒绝审批时副作用节点绝不能执行
    assert_ne!(
        run.node("wallpaper").expect("wallpaper").status,
        NodeStatus::Succeeded
    );
    assert!(!invoker
        .calls()
        .iter()
        .any(|call| call.capability == "kitx.desktop.set-wallpaper"));
}

#[test]
fn select_guard_skips_the_fetcher_when_the_input_is_provided() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-guard", "显式照片或取最新")
        .with_input(InputDecl::new("photo", PortType::string()).into_optional())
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
                CapabilityRef::new("kitx.gallery.latest-image", 1),
            )
            .with_when(Source::reference("gate", "else")),
        )
        .with_node(Node::select(
            "pick",
            Source::reference("gate", "then"),
            Source::input("photo"),
            Source::reference("gallery", "image"),
        ))
        .with_output(OutputDecl::new("photo", PortType::json(), "pick", "value"));

    // 显式给了照片：取数节点被 when 守卫跳过，Select 取 if_true
    let provided = engine.run(
        &workflow,
        &RunOptions::new(actor()).with_input("photo", text("IMG_0042.jpg")),
    );
    assert!(provided.succeeded(), "error: {:?}", provided.error);
    assert_eq!(
        provided.node("gallery").expect("gallery").status,
        NodeStatus::Skipped
    );
    assert_eq!(
        provided.output("photo").and_then(|value| value.as_str()),
        Some("IMG_0042.jpg")
    );
    assert_eq!(invoker.call_count(), 0);

    // 没给照片：取数节点执行，Select 取 if_false
    let latest = engine.run(&workflow, &RunOptions::new(actor()));
    assert!(latest.succeeded(), "error: {:?}", latest.error);
    assert_eq!(
        latest.node("gallery").expect("gallery").status,
        NodeStatus::Succeeded
    );
    assert_eq!(invoker.call_count(), 1);
    assert!(latest
        .output("photo")
        .and_then(|value| value.lookup("fileId"))
        .is_some());
}

#[test]
fn select_does_not_prune_the_unselected_branch_without_a_guard() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-noprune", "未加守卫")
        .with_input(InputDecl::new("photo", PortType::string()).into_optional())
        .with_node(Node::compare(
            "provided",
            CompareOp::IsProvided,
            Source::input("photo"),
            None,
        ))
        .with_node(Node::capability(
            "gallery",
            CapabilityRef::new("kitx.gallery.latest-image", 1),
        ))
        .with_node(Node::select(
            "pick",
            Source::reference("provided", "result"),
            Source::input("photo"),
            Source::reference("gallery", "image"),
        ))
        .with_output(OutputDecl::new("photo", PortType::json(), "pick", "value"));

    let run = engine.run(
        &workflow,
        &RunOptions::new(actor()).with_input("photo", text("IMG_0042.jpg")),
    );
    assert!(run.succeeded(), "error: {:?}", run.error);
    // 没有守卫时取数节点仍会执行（Select 只做值汇合，不裁决执行）
    assert_eq!(
        run.node("gallery").expect("gallery").status,
        NodeStatus::Succeeded
    );
    assert_eq!(invoker.call_count(), 1);
    // 校验侧给出告警，提醒作者加 when 守卫
    let report = kitx_workflow::validate(&workflow, &registry);
    assert!(report.has_code("select.unselected_branch_runs"));
}

// ---------------------------------------------------------------------------
// 审批卡材料（R3-P2-2 / R7-P2 审批上下文）
// ---------------------------------------------------------------------------

#[test]
fn approval_request_carries_input_material_digest_and_resource_summary() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let broker = ScriptedBroker::approved();
    let engine = Engine::new(&invoker, &registry, &broker, &CLOCK);

    // 用 M4 样例图：order = gallery → target_check → style → gate → approve → wallpaper，
    // 所以审批时 style.image 已经求出（material 有 digest 与资源摘要）。
    let workflow =
        Workflow::load(include_str!("fixtures/photo-to-wallpaper.json")).expect("fixture 解析");
    let run = engine.run(
        &workflow,
        &RunOptions::new(actor()).with_input("target", text("desktop")),
    );
    assert!(run.succeeded(), "error: {:?}", run.error);

    let requested = run
        .trace()
        .iter()
        .find(|event| event.kind == TraceEventKind::ApprovalRequested)
        .expect("approval.requested");
    let detail = &requested.detail;

    // approval id：approval.requested 与 approval.decided 同一个 id，可逐卡关联。
    let expected_id = kitx_workflow::approval_id_for(&run.run_id, "approve");
    assert_eq!(
        detail.lookup("approvalId").and_then(|value| value.as_str()),
        Some(expected_id.as_str())
    );
    let decided = run
        .trace()
        .iter()
        .find(|event| event.kind == TraceEventKind::ApprovalDecided)
        .expect("approval.decided");
    assert_eq!(
        decided
            .detail
            .lookup("approvalId")
            .and_then(|value| value.as_str()),
        Some(expected_id.as_str())
    );

    // 被门禁的节点
    let gates = detail
        .lookup("gates")
        .and_then(|value| value.as_array())
        .expect("gates");
    assert_eq!(gates.len(), 1);
    assert_eq!(gates[0].as_str(), Some("wallpaper"));

    // 输入摘要：wallpaper.image ← style.image，审批时已求出（style 已成功）
    let inputs = detail
        .lookup("inputs")
        .and_then(|value| value.as_array())
        .expect("inputs");
    let image = inputs
        .iter()
        .find(|item| item.lookup("port").and_then(|value| value.as_str()) == Some("image"))
        .expect("wallpaper.image 摘要");
    assert_eq!(
        image.lookup("node").and_then(|value| value.as_str()),
        Some("wallpaper")
    );
    assert_eq!(
        image.lookup("type").and_then(|value| value.as_str()),
        Some("resourceRef")
    );
    assert_eq!(
        image.lookup("source").and_then(|value| value.as_str()),
        Some("style.image")
    );
    assert_eq!(
        image.lookup("resolved").and_then(|value| value.as_bool()),
        Some(true)
    );
    let digest = image
        .lookup("digest")
        .and_then(|value| value.as_str())
        .expect("digest");
    assert!(digest.starts_with("sha256:"), "digest = {digest}");
    let description = image
        .lookup("description")
        .and_then(|value| value.as_str())
        .expect("description");
    assert!(description.contains("resourceRef"), "{description}");
    assert!(description.contains("image/png"), "{description}");
    assert!(description.contains("20480"), "{description}");

    // 资源摘要：fileId / mediaType / size / revision / digest（内容摘要）
    let resources = detail
        .lookup("resources")
        .and_then(|value| value.as_array())
        .expect("resources");
    assert_eq!(resources.len(), 1);
    assert_eq!(
        resources[0]
            .lookup("mediaType")
            .and_then(|value| value.as_str()),
        Some("image/png")
    );
    assert_eq!(
        resources[0].lookup("size").and_then(|value| value.as_str()),
        Some("20480")
    );
    assert_eq!(
        resources[0]
            .lookup("revision")
            .and_then(|value| value.as_str()),
        Some("1")
    );
    assert!(resources[0]
        .lookup("fileId")
        .and_then(|value| value.as_str())
        .is_some());
    assert!(resources[0]
        .lookup("digest")
        .and_then(|value| value.as_str())
        .map(|digest| digest.starts_with("sha256:"))
        .unwrap_or(false));

    // 材料整体摘要 + approval.decided 上的同一摘要
    let material_digest = detail
        .lookup("materialDigest")
        .and_then(|value| value.as_str())
        .expect("materialDigest");
    assert!(material_digest.starts_with("sha256:"), "{material_digest}");
    assert_eq!(
        decided
            .detail
            .lookup("materialDigest")
            .and_then(|value| value.as_str()),
        Some(material_digest)
    );
}

#[test]
fn approval_material_does_not_copy_raw_input_values() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = strict_catalog();
    let broker = ScriptedBroker::approved();
    let engine = Engine::new(&invoker, &registry, &broker, &CLOCK);

    let secret = "TOP-SECRET-PAYLOAD-7f3c";
    let workflow = Workflow::new("wf-material-secret", "审批材料不抄原文")
        .with_node(Node::approval("approve", "允许写这个文件？"))
        .with_node(
            Node::capability("write", CapabilityRef::new("kitx.fs.write", 1))
                .with_binding(
                    "path",
                    Source::literal(text("kitx-fs://tmp/secret-name-9a1b.txt")),
                )
                .with_binding("text", Source::literal(text(secret)))
                .with_when(Source::reference("approve", "approved")),
        );

    let run = engine.run(&workflow, &RunOptions::new(actor()));
    assert!(run.succeeded(), "error: {:?}", run.error);

    let requested = run
        .trace()
        .iter()
        .find(|event| event.kind == TraceEventKind::ApprovalRequested)
        .expect("approval.requested");
    let rendered = kitx_workflow::kitx_standard::json::to_json_string(&requested.detail);
    assert!(
        !rendered.contains(secret),
        "审批材料不应包含输入原文: {rendered}"
    );
    assert!(
        !rendered.contains("secret-name-9a1b"),
        "审批材料不应包含路径原文: {rendered}"
    );

    let inputs = requested
        .detail
        .lookup("inputs")
        .and_then(|value| value.as_array())
        .expect("inputs");
    assert_eq!(inputs.len(), 2, "fs.write 的两个输入端口各一条摘要");
    let text_entry = inputs
        .iter()
        .find(|item| item.lookup("port").and_then(|value| value.as_str()) == Some("text"))
        .expect("text 摘要");
    assert_eq!(
        text_entry
            .lookup("resolved")
            .and_then(|value| value.as_bool()),
        Some(true)
    );
    assert_eq!(
        text_entry.lookup("type").and_then(|value| value.as_str()),
        Some("string")
    );
    assert_eq!(
        text_entry.lookup("source").and_then(|value| value.as_str()),
        Some("literal")
    );
    let description = text_entry
        .lookup("description")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    assert_eq!(
        description,
        format!("string · {} 字符", secret.chars().count()),
        "描述只给类型与长度"
    );
    assert!(text_entry
        .lookup("digest")
        .and_then(|value| value.as_str())
        .map(|digest| digest.starts_with("sha256:"))
        .unwrap_or(false));
    // fs.write 的两个字符串输入不是 ResourceRef → 没有资源摘要
    let resources = requested
        .detail
        .lookup("resources")
        .and_then(|value| value.as_array())
        .map(|items| items.len())
        .unwrap_or(0);
    assert_eq!(resources, 0);

    // 门禁目标是 write（契约 approval=required 的写入能力）
    let gates = requested
        .detail
        .lookup("gates")
        .and_then(|value| value.as_array())
        .expect("gates");
    assert_eq!(gates.len(), 1);
    assert_eq!(gates[0].as_str(), Some("write"));
}

#[test]
fn approval_request_without_gates_has_empty_material() {
    // 没有门禁目标（孤立审批节点）：材料为空，但 approvalId 仍然在。
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let broker = ScriptedBroker::approved();
    let engine = Engine::new(&invoker, &registry, &broker, &CLOCK);

    // 只有审批节点的图（catalog() 下 validate 允许：没有 effectful 节点）
    let workflow =
        Workflow::new("wf-approve-only", "孤立审批").with_node(Node::approval("a1", "允许？"));
    let run = engine.run(&workflow, &RunOptions::new(actor()));
    assert!(run.succeeded(), "error: {:?}", run.error);
    let requested = run
        .trace()
        .iter()
        .find(|event| event.kind == TraceEventKind::ApprovalRequested)
        .expect("approval.requested");
    assert_eq!(
        requested
            .detail
            .lookup("gates")
            .and_then(|value| value.as_array())
            .map(|items| items.len()),
        Some(0)
    );
    assert_eq!(
        requested
            .detail
            .lookup("inputs")
            .and_then(|value| value.as_array())
            .map(|items| items.len()),
        Some(0)
    );
    assert!(requested.detail.lookup("materialDigest").is_none());
    assert_eq!(
        requested
            .detail
            .lookup("approvalId")
            .and_then(|value| value.as_str()),
        Some(kitx_workflow::approval_id_for(&run.run_id, "a1").as_str())
    );
}
