mod common;

use common::{
    catalog, int, odd_effect_catalog, resource_ref, small_catalog, strict_catalog, text,
    undeclared_effect_catalog,
};
use kitx_workflow::{
    validate, CapabilityRef, CompareOp, Edge, InputDecl, JsonValue, Node, NodeKind, NodeSignature,
    OutputDecl, PortType, RecordField, Source, Workflow, WHEN_PORT,
};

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
fn valid_pipeline_passes_and_orders_by_dependency_not_declaration() {
    let report = validate(&pipeline(), &catalog());
    assert!(report.is_valid(), "issues: {:?}", report.issues);
    // 顺序由依赖决定，不是声明顺序：先取证、再审批、再处理、最后设壁纸
    let position = |id: &str| {
        report
            .order
            .iter()
            .position(|existing| existing == id)
            .unwrap_or_else(|| panic!("{} 不在拓扑序里", id))
    };
    assert!(position("gallery") < position("style"));
    assert!(position("style") < position("wallpaper"));
    assert!(position("approve") < position("wallpaper"));
    // 作者没有写任何 edge：两条数据边 + 一条审批控制边全部由绑定/when 派生
    assert_eq!(report.normalized_edges, 3);
}

#[test]
fn requirements_list_what_the_run_needs() {
    let report = validate(&pipeline(), &catalog());
    assert!(report
        .requirements
        .capabilities
        .contains(&"kitx.desktop.set-wallpaper@1".to_string()));
    assert!(report
        .requirements
        .permissions
        .contains(&"desktop.wallpaper".to_string()));
    assert!(report.requirements.resources.contains(&"image".to_string()));
    // set-wallpaper 有 writes 副作用，必须由 approval 节点门禁
    assert!(report.requirements.needs_approval());
    assert!(report
        .requirements
        .approvals
        .contains(&"approve".to_string()));
}

#[test]
fn cycle_is_rejected_and_order_is_empty() {
    let workflow = Workflow::new("wf-cycle", "环")
        .with_node(
            Node::capability("a", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::reference("b", "message")),
        )
        .with_node(
            Node::capability("b", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::reference("a", "message")),
        );
    let report = validate(&workflow, &catalog());
    assert!(!report.is_valid());
    assert!(report.has_code("edge.cycle"));
    assert!(report.order.is_empty());
}

#[test]
fn missing_required_input_is_reported() {
    let workflow = Workflow::new("wf-missing", "缺参数").with_node(Node::capability(
        "n1",
        CapabilityRef::new("kitx.example.greet", 1),
    ));
    let report = validate(&workflow, &catalog());
    assert!(report.has_code("node.missing_input"));
    assert!(!report.is_valid());
}

#[test]
fn unknown_capability_is_a_gap_not_a_guess() {
    let workflow = Workflow::new("wf-gap", "能力缺口").with_node(Node::capability(
        "gallery",
        CapabilityRef::new("kitx.gallery.latest-image", 1),
    ));
    let report = validate(&workflow, &small_catalog());
    assert!(report.has_code("capability.unknown"));
    assert_eq!(
        report.requirements.unresolved,
        vec!["kitx.gallery.latest-image@1".to_string()]
    );
    assert!(!report.is_valid());
}

#[test]
fn author_declared_signature_is_enough_for_offline_drafts() {
    let response = PortType::record(vec![RecordField::new(
        "image",
        PortType::resource_ref(Some("image/*")),
    )])
    .expect("response");
    let workflow = Workflow::new("wf-draft", "离线草稿").with_node(
        Node::capability(
            "gallery",
            CapabilityRef::new("kitx.gallery.latest-image", 1),
        )
        .with_signature(NodeSignature::new(PortType::json(), response)),
    );
    let report = validate(&workflow, &small_catalog());
    // 目录里没有该契约，但作者声明了签名：只报警告，不阻塞试运行
    assert!(report.has_code("capability.unresolved"));
    assert!(report.is_valid(), "issues: {:?}", report.issues);
    assert_eq!(
        report.requirements.unresolved,
        vec!["kitx.gallery.latest-image@1".to_string()]
    );
}

#[test]
fn type_mismatch_between_ports_is_rejected() {
    let workflow = Workflow::new("wf-type", "类型不匹配")
        .with_node(Node::capability(
            "info",
            CapabilityRef::new("kitx.system.info", 1),
        ))
        .with_node(
            Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::reference("info", "cpuCount")),
        );
    let report = validate(&workflow, &catalog());
    assert!(report.has_code("type.mismatch"));
}

#[test]
fn literal_that_does_not_fit_the_port_is_rejected() {
    let workflow = Workflow::new("wf-literal", "字面量类型").with_node(
        Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
            .with_binding("name", Source::literal(int(42))),
    );
    let report = validate(&workflow, &catalog());
    assert!(report.has_code("type.literal_mismatch"));
}

#[test]
fn template_placeholders_must_resolve() {
    let workflow = Workflow::new("wf-template", "模板")
        .with_input(InputDecl::new("name", PortType::string()))
        .with_node(
            Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1)).with_binding(
                "name",
                Source::template("Hi {{input.name}} {{var.missing}}"),
            ),
        );
    let report = validate(&workflow, &catalog());
    assert!(report.has_code("template.unknown_variable"));
}

#[test]
fn stray_control_dependency_edge_is_rejected() {
    let workflow = Workflow::new("wf-when", "多余的控制依赖")
        .with_node(
            Node::capability("cmp", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::literal(text("a"))),
        )
        .with_node(
            Node::capability("n1", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::literal(text("b"))),
        )
        .with_edge(Edge::new("e1", "cmp", "message", "n1", WHEN_PORT));

    let report = validate(&workflow, &catalog());
    assert!(report.has_code("edge.stray_when"));
}

#[test]
fn when_reference_creates_a_control_dependency_edge() {
    let workflow = Workflow::new("wf-when-ok", "控制依赖成立")
        .with_node(Node::compare(
            "cmp",
            CompareOp::Equals,
            Source::literal(text("a")),
            Some(Source::literal(text("a"))),
        ))
        .with_node(
            Node::capability("n1", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::literal(text("b")))
                .with_when(Source::reference("cmp", "result")),
        );
    let report = validate(&workflow, &catalog());
    assert!(report.is_valid(), "issues: {:?}", report.issues);
    assert_eq!(report.order, vec!["cmp".to_string(), "n1".to_string()]);
    assert_eq!(report.normalized_edges, 1);
}

#[test]
fn when_that_is_not_boolean_is_rejected() {
    let workflow = Workflow::new("wf-when-bad", "when 不是布尔")
        .with_node(Node::capability(
            "info",
            CapabilityRef::new("kitx.system.info", 1),
        ))
        .with_node(
            Node::capability("n1", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::literal(text("b")))
                .with_when(Source::reference("info", "os")),
        );
    let report = validate(&workflow, &catalog());
    assert!(report.has_code("node.when_not_bool"));
}

#[test]
fn unsupported_schema_is_rejected() {
    let mut workflow = pipeline();
    workflow.schema = "kitx.workflow/99".to_string();
    let report = validate(&workflow, &catalog());
    assert!(report.has_code("workflow.schema"));
}

#[test]
fn continue_with_dependents_is_rejected() {
    let workflow = Workflow::new("wf-continue", "continue 但有下游")
        .with_node(
            Node::capability("info", CapabilityRef::new("kitx.system.info", 1))
                .with_on_error(kitx_workflow::OnError::Continue),
        )
        .with_node(
            Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::reference("info", "os")),
        );
    let report = validate(&workflow, &catalog());
    assert!(report.has_code("node.continue_with_dependents"));
}

#[test]
fn without_on_error_continue_is_allowed_for_terminal_nodes() {
    let workflow = Workflow::new("wf-continue-ok", "末端节点 continue").with_node(
        Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
            .with_binding("name", Source::literal(text("a")))
            .with_on_error(kitx_workflow::OnError::Continue),
    );
    let report = validate(&workflow, &catalog());
    assert!(report.is_valid(), "issues: {:?}", report.issues);
}

#[test]
fn fixture_loads_validates_and_round_trips() {
    let source = include_str!("fixtures/photo-to-wallpaper.json");
    let mut loaded = Workflow::load(source).expect("fixture 必须能解析");
    let report = validate(&loaded, &catalog());
    assert!(report.is_valid(), "issues: {:?}", report.issues);
    assert!(report.requirements.needs_approval());
    assert!(report
        .requirements
        .capabilities
        .contains(&"kitx.image.style-transfer@1".to_string()));

    loaded.normalize();
    let round_trip = Workflow::from_json_text(&loaded.to_json_text()).expect("重新解析");
    assert_eq!(round_trip, loaded);

    let approval = loaded.node("approve").expect("approve 存在");
    assert!(matches!(approval.kind, NodeKind::Approval { .. }));
    // when 引用的 branch 必须排到 approval 之前
    let approve_position = loaded
        .edges
        .iter()
        .position(|edge| edge.to_node == "approve" && edge.to_port == WHEN_PORT)
        .expect("approve 有控制依赖边");
    assert_eq!(loaded.edges[approve_position].from_node, "gate");
}

#[test]
fn is_provided_requires_an_input_left_operand() {
    let workflow = Workflow::new("wf-provided-bad", "is_provided 用错").with_node(Node::compare(
        "c1",
        CompareOp::IsProvided,
        Source::literal(text("x")),
        None,
    ));
    let report = validate(&workflow, &catalog());
    assert!(report.has_code("compare.is_provided_requires_input"));
    assert!(!report.is_valid());
}

#[test]
fn is_provided_rejects_a_right_operand() {
    let workflow = Workflow::new("wf-provided-right", "is_provided 带 right")
        .with_input(InputDecl::new("photo", PortType::string()))
        .with_node(Node::compare(
            "c1",
            CompareOp::IsProvided,
            Source::input("photo"),
            Some(Source::literal(text("x"))),
        ));
    let report = validate(&workflow, &catalog());
    assert!(report.has_code("compare.is_provided_takes_no_right"));
}

#[test]
fn select_branch_type_mismatch_is_rejected() {
    let workflow = Workflow::new("wf-select-bad", "汇合类型不符")
        .with_input(InputDecl::new("flag", PortType::bool_()))
        .with_node(
            Node::select(
                "pick",
                Source::input("flag"),
                Source::literal(text("photo")),
                Source::literal(int(42)),
            )
            .with_select_type(PortType::string()),
        );
    let report = validate(&workflow, &catalog());
    assert!(report.has_code("select.branch_type_mismatch"));
}

#[test]
fn select_without_declared_type_is_only_an_info() {
    let workflow = Workflow::new("wf-select-untyped", "未声明汇合类型")
        .with_input(InputDecl::new("flag", PortType::bool_()))
        .with_node(Node::select(
            "pick",
            Source::input("flag"),
            Source::literal(text("a")),
            Source::literal(text("b")),
        ));
    let report = validate(&workflow, &catalog());
    assert!(report.has_code("select.untyped_output"));
    assert!(report.is_valid(), "issues: {:?}", report.issues);
}

#[test]
fn effectful_node_without_approval_gate_is_rejected() {
    let workflow = Workflow::new("wf-ungated", "副作用没有审批").with_node(
        Node::capability(
            "wallpaper",
            CapabilityRef::new("kitx.desktop.set-wallpaper", 1),
        )
        .with_binding(
            "image",
            Source::literal(resource_ref("9f1c2d3e-4b5a-4dc6-8e7f-001122334455")),
        ),
    );
    let report = validate(&workflow, &catalog());
    assert!(report.has_code("node.missing_approval_gate"));
    assert!(!report.is_valid());
}

#[test]
fn unapproved_effect_exemption_is_not_honoured() {
    let node = Node::capability(
        "wallpaper",
        CapabilityRef::new("kitx.desktop.set-wallpaper", 1),
    )
    .with_binding(
        "image",
        Source::literal(resource_ref("9f1c2d3e-4b5a-4dc6-8e7f-001122334455")),
    );
    let workflow = Workflow::new("wf-exempt", "试图自我豁免").with_node(node.clone());

    // 序列化里不允许出现任何豁免字段
    assert!(!workflow.to_json_text().contains("allowUnapprovedEffect"));

    // 即使手工（模拟 AI 越权）在 IR 里塞 allowUnapprovedEffect: true 也照样拒绝
    let node_json = node.to_json();
    let mut pairs = match &node_json {
        JsonValue::Object(pairs) => pairs.clone(),
        _ => panic!("node JSON 必须是对象"),
    };
    pairs.push(("allowUnapprovedEffect".to_string(), JsonValue::Bool(true)));
    let tampered = Node::from_json(&JsonValue::Object(pairs)).expect("未知键被忽略，仍可解析");

    let tampered_workflow = Workflow::new("wf-exempt-2", "篡改过").with_node(tampered);
    let report = validate(&tampered_workflow, &catalog());
    assert!(report.has_code("node.missing_approval_gate"));
    assert!(!report.is_valid());
}

#[test]
fn unknown_effect_word_requires_approval() {
    let workflow = Workflow::new("wf-unknown-effect", "未知 effects").with_node(Node::capability(
        "teleport",
        CapabilityRef::new("kitx.experimental.teleport", 1),
    ));
    let report = validate(&workflow, &odd_effect_catalog());
    assert!(report.has_code("node.missing_approval_gate"));
    assert!(!report.is_valid());
}

#[test]
fn undeclared_effects_require_approval() {
    let workflow = Workflow::new("wf-no-effects", "未声明 effects").with_node(Node::capability(
        "silent",
        CapabilityRef::new("kitx.experimental.silent", 1),
    ));
    let report = validate(&workflow, &undeclared_effect_catalog());
    assert!(report.has_code("node.missing_approval_gate"));
    assert!(!report.is_valid());
}

#[test]
fn contract_approval_is_reported_and_required() {
    // 副作用 + 契约要求审批，但图里没有 Approval 节点
    let workflow = Workflow::new("wf-contract", "契约要求审批").with_node(
        Node::capability("write", CapabilityRef::new("kitx.fs.write", 1))
            .with_binding("path", Source::literal(text("kitx-fs://tmp/a.txt")))
            .with_binding("text", Source::literal(text("hello"))),
    );
    let report = validate(&workflow, &strict_catalog());
    assert!(report.has_code("contract.approval_required"));
    assert_eq!(
        report.requirements.contract_approval,
        vec!["kitx.fs.write@1".to_string()]
    );
    assert!(report.requirements.needs_approval());

    // 加了审批祖先就通过，contract_approval 仍然作为事实被列出
    let ok = Workflow::new("wf-contract-ok", "契约要求审批")
        .with_node(Node::approval("approve", "允许写文件？"))
        .with_node(
            Node::capability("write", CapabilityRef::new("kitx.fs.write", 1))
                .with_binding("path", Source::literal(text("kitx-fs://tmp/a.txt")))
                .with_binding("text", Source::literal(text("hello")))
                .with_when(Source::reference("approve", "approved")),
        );
    let report = validate(&ok, &strict_catalog());
    assert!(report.is_valid(), "issues: {:?}", report.issues);
    assert!(report
        .requirements
        .contract_approval
        .contains(&"kitx.fs.write@1".to_string()));
}

#[test]
fn approval_capability_must_match_the_gated_node() {
    // 伪造：审批声明审批的是 set-wallpaper，却去门禁 fs.write
    let forged = Workflow::new("wf-forged-approval", "冒名审批")
        .with_node(
            Node::approval("approve", "允许设置壁纸？")
                .with_approval_target(CapabilityRef::new("kitx.desktop.set-wallpaper", 1)),
        )
        .with_node(
            Node::capability("write", CapabilityRef::new("kitx.fs.write", 1))
                .with_binding("path", Source::literal(text("kitx-fs://tmp/a.txt")))
                .with_binding("text", Source::literal(text("hello")))
                .with_when(Source::reference("approve", "approved")),
        );
    let report = validate(&forged, &strict_catalog());
    assert!(report.has_code("approval.capability_mismatch"));
    assert!(!report.is_valid());

    // 主版本不同也不算匹配（kitx.fs.write@2 门禁 kitx.fs.write@1）
    let wrong_major = Workflow::new("wf-wrong-major", "主版本对不上")
        .with_node(
            Node::approval("approve", "允许写文件？")
                .with_approval_target(CapabilityRef::new("kitx.fs.write", 2)),
        )
        .with_node(
            Node::capability("write", CapabilityRef::new("kitx.fs.write", 1))
                .with_binding("path", Source::literal(text("kitx-fs://tmp/a.txt")))
                .with_binding("text", Source::literal(text("hello")))
                .with_when(Source::reference("approve", "approved")),
        );
    let report = validate(&wrong_major, &strict_catalog());
    assert!(report.has_code("approval.capability_mismatch"));

    // 声明与门禁能力一致 → 通过
    let matched = Workflow::new("wf-matched-approval", "对得上的审批")
        .with_node(
            Node::approval("approve", "允许写文件？")
                .with_approval_target(CapabilityRef::new("kitx.fs.write", 1)),
        )
        .with_node(
            Node::capability("write", CapabilityRef::new("kitx.fs.write", 1))
                .with_binding("path", Source::literal(text("kitx-fs://tmp/a.txt")))
                .with_binding("text", Source::literal(text("hello")))
                .with_when(Source::reference("approve", "approved")),
        );
    let report = validate(&matched, &strict_catalog());
    assert!(report.is_valid(), "issues: {:?}", report.issues);
}

#[test]
fn generic_approval_without_capability_still_gates_any_operation() {
    // 通用审批（approvalCapability=None）维持原有语义：可门禁任意需要审批的节点
    let workflow = Workflow::new("wf-generic-approval", "通用审批")
        .with_node(Node::approval("approve", "允许写文件？"))
        .with_node(
            Node::capability("write", CapabilityRef::new("kitx.fs.write", 1))
                .with_binding("path", Source::literal(text("kitx-fs://tmp/a.txt")))
                .with_binding("text", Source::literal(text("hello")))
                .with_when(Source::reference("approve", "approved")),
        );
    let report = validate(&workflow, &strict_catalog());
    assert!(report.is_valid(), "issues: {:?}", report.issues);
}
