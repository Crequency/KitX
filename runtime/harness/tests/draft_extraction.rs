//! Trace → WorkflowDraft 提取测试。
//!
//! 本轮（轻量写码阶段）未运行；定向命令见 README §8：
//! `cargo test -j 4 -p kitx-harness --test draft_extraction -- --test-threads=4`

use std::rc::Rc;

use kitx_harness::capability::{
    BindingInfo, CapabilityCard, CapabilityTraits, DeviceRole, PinSpec,
};
use kitx_harness::draft::{
    ConfirmRequest, DiagnosticCode, ExtractionOptions, NodeRole, ReviewKind, Selector, Sensitivity,
    WorkflowDraft,
};
use kitx_harness::fakes::{
    contract_revision, DemoConfirmationAuthority, InMemoryIndex, ManualClock,
};
use kitx_harness::model::{ModelLocation, ModelPlacement};
use kitx_harness::trace::{
    CapabilityRef, InputSource, Origin, Span, SpanKind, Trace, TraceInput, TraceOutput,
};
use kitx_harness::value::{digest_text, Value};

/// 宿主侧动作：签发一张一次性凭证并确认草稿（测试里的「用户点了确认」）。
fn confirm_with(
    draft: &WorkflowDraft,
    acknowledge_review: bool,
    workflow_id: Option<&str>,
) -> Result<kitx_harness::workflow::Workflow, kitx_harness::DraftError> {
    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(1_000)));
    let credential = authority.issue(&draft.draft_id, "user:test", 60_000, acknowledge_review);
    let mut request = ConfirmRequest::new(&credential, &authority, 1_000);
    if let Some(workflow_id) = workflow_id {
        request = request.with_workflow_id(workflow_id);
    }
    draft.confirm(&request)
}

const PHOTO_DIGEST_SEED: &str = "photo-bytes-0001";

fn photo_value() -> Value {
    let digest = digest_text(PHOTO_DIGEST_SEED);
    Value::Resource(
        kitx_harness::ResourceRef::new(digest, 4096, "image/jpeg").with_origin("phone-1"),
    )
}

fn binding(
    capability: &str,
    major: u32,
    device_id: &str,
    label: &str,
    role: DeviceRole,
    model: Option<ModelPlacement>,
) -> BindingInfo {
    BindingInfo {
        capability: capability.to_string(),
        major,
        revision: contract_revision(capability, major),
        provider_id: format!("provider.{capability}"),
        provider_version: "1.0.0".to_string(),
        device_id: device_id.to_string(),
        device_label: label.to_string(),
        device_role: role,
        model,
    }
}

fn capability_ref(capability: &str, major: u32) -> CapabilityRef {
    CapabilityRef {
        capability: capability.to_string(),
        major,
        revision: contract_revision(capability, major),
    }
}

fn photo_span() -> Span {
    Span::capability(
        "s1",
        Origin::AgentPlanned,
        capability_ref("kitx.gallery.latest-image", 1),
        1_000,
    )
    .with_binding(binding(
        "kitx.gallery.latest-image",
        1,
        "phone-1",
        "Pixel 9（手机）",
        DeviceRole::Phone,
        None,
    ))
    .with_end(1_120)
    .with_cost(1)
    .with_inputs(vec![TraceInput::literal(
        "mode",
        Value::text("latest"),
        InputSource::UtteranceDerived,
    )])
    .with_outputs(vec![TraceOutput::new("image", photo_value())])
}

fn style_span() -> Span {
    Span::capability(
        "s2",
        Origin::AgentPlanned,
        capability_ref("kitx.image.style-transfer", 1),
        1_150,
    )
    .with_binding(binding(
        "kitx.image.style-transfer",
        1,
        "pc-1",
        "工作站（Windows 11）",
        DeviceRole::Computer,
        Some(ModelPlacement::local("watercolor-diffusion-v1", "pc-1")),
    ))
    .with_end(3_400)
    .with_cost(5)
    .with_inputs(vec![
        TraceInput::upstream("image", "s1", "image", photo_value()),
        TraceInput::literal(
            "style",
            Value::text("watercolor"),
            InputSource::UtteranceDerived,
        ),
        TraceInput::literal("strength", Value::Float(0.85), InputSource::Constant),
    ])
    .with_outputs(vec![TraceOutput::new(
        "image",
        Value::Resource(
            kitx_harness::ResourceRef::new(digest_text("watercolor-output"), 5_000, "image/png")
                .with_origin("pc-1"),
        ),
    )])
}

fn style_output() -> Value {
    Value::Resource(
        kitx_harness::ResourceRef::new(digest_text("watercolor-output"), 5_000, "image/png")
            .with_origin("pc-1"),
    )
}

fn wallpaper_span() -> Span {
    Span::capability(
        "s3",
        Origin::AgentPlanned,
        capability_ref("kitx.desktop.set-wallpaper", 1),
        3_450,
    )
    .with_binding(binding(
        "kitx.desktop.set-wallpaper",
        1,
        "pc-1",
        "工作站（Windows 11）",
        DeviceRole::Computer,
        None,
    ))
    .with_end(3_520)
    .with_cost(1)
    .with_inputs(vec![TraceInput::upstream(
        "image",
        "s2",
        "image",
        style_output(),
    )])
    .with_outputs(vec![TraceOutput::new("applied", Value::Bool(true))])
}

fn trace_with(spans: Vec<Span>) -> Trace {
    let mut trace = Trace::new(
        "trace-unit",
        "sess-unit",
        "把手机最新照片处理成水彩画",
        1_000,
    );
    for span in spans {
        trace.record(span);
    }
    trace
}

fn demo_index() -> InMemoryIndex {
    InMemoryIndex::demo()
}

#[test]
fn extracts_capability_chain_with_wiring_and_selector() {
    let trace = trace_with(vec![photo_span(), style_span(), wallpaper_span()]);
    let draft = WorkflowDraft::extract(&trace, &demo_index(), &ExtractionOptions::default());

    assert!(
        !draft.is_blocking(),
        "不应有阻塞诊断：{:?}",
        draft.diagnostics
    );
    assert_eq!(draft.nodes.len(), 3);
    assert_eq!(draft.edges.len(), 2);

    let n1 = draft.node("n1").expect("n1 存在");
    assert!(matches!(n1.role, NodeRole::Select { ref input } if input == "image"));
    assert!(n1.flags.reads_personal_data, "取照片应标记个人数据");

    let photo_input = draft
        .inputs
        .iter()
        .find(|input| input.name == "image")
        .expect("photo 输入应被提炼");
    assert!(matches!(
        photo_input.default_selector,
        Selector::LatestMedia { .. }
    ));
    assert_eq!(photo_input.produced_by.as_deref(), Some("n1"));
    assert_eq!(photo_input.sensitivity, Sensitivity::PersonalData);

    let n2 = draft.node("n2").expect("n2 存在");
    assert!(n2.flags.nondeterministic, "模型步骤应标记非确定性");
    let style = n2
        .params
        .iter()
        .find(|param| param.name == "style")
        .expect("style 常量");
    assert!(style.derived_from_utterance, "style 应标记来自用户原话");
    let strength = n2
        .params
        .iter()
        .find(|param| param.name == "strength")
        .expect("strength 常量");
    assert!(!strength.derived_from_utterance);

    let n3 = draft.node("n3").expect("n3 存在");
    assert!(n3.flags.writes_side_effects, "设置壁纸应标记副作用");

    assert_eq!(
        draft.policy.as_str(),
        "pinned",
        "含模型与副作用时应钉死绑定"
    );
    assert!(draft
        .review
        .iter()
        .any(|item| item.kind == ReviewKind::NondeterministicStep));
    assert!(draft
        .review
        .iter()
        .any(|item| item.kind == ReviewKind::ModelLocation));
}

#[test]
fn drops_chat_spans_and_failed_calls() {
    let mut chat = Span::new("turn-1", SpanKind::AgentTurn, Origin::AgentPlanned, 900);
    chat.ended_ms = 990;
    let failed = Span::capability(
        "s9",
        Origin::AgentPlanned,
        capability_ref("kitx.image.style-transfer", 1),
        980,
    )
    .with_status(kitx_harness::SpanStatus::Failed)
    .with_end(1_010);

    let trace = trace_with(vec![
        chat,
        photo_span(),
        style_span(),
        failed,
        wallpaper_span(),
    ]);
    let draft = WorkflowDraft::extract(&trace, &demo_index(), &ExtractionOptions::default());

    assert_eq!(draft.nodes.len(), 3);
    assert_eq!(draft.stats.dropped_chat_spans, 1);
    assert_eq!(draft.stats.dropped_failed_spans, 1);
    assert_eq!(draft.stats.kept_nodes, 3);
}

#[test]
fn type_mismatch_is_blocking_and_cannot_be_confirmed() {
    let caption_card = CapabilityCard {
        capability: "media.latestCaption".to_string(),
        major: 1,
        title: "读取最新照片的说明".to_string(),
        summary: "返回一句文本说明".to_string(),
        tags: vec!["caption".to_string()],
        inputs: Vec::new(),
        outputs: vec![PinSpec::new("caption", "Text")],
        effects: Vec::new(),
        permissions: Vec::new(),
        traits: CapabilityTraits::pure(),
        revision: contract_revision("media.latestCaption", 1),
    };
    let index = demo_index().with_card(caption_card);

    let mut caption = Span::capability(
        "c1",
        Origin::AgentPlanned,
        capability_ref("media.latestCaption", 1),
        900,
    )
    .with_binding(binding(
        "media.latestCaption",
        1,
        "phone-1",
        "Pixel 9（手机）",
        DeviceRole::Phone,
        None,
    ))
    .with_end(920)
    .with_outputs(vec![TraceOutput::new(
        "caption",
        Value::text("今天 12:58 拍的照片"),
    )]);
    caption = caption.with_inputs(Vec::new());

    let mut style = style_span();
    style.inputs = vec![
        TraceInput::upstream("image", "c1", "caption", Value::text("一段文本")),
        TraceInput::literal(
            "style",
            Value::text("watercolor"),
            InputSource::UtteranceDerived,
        ),
    ];

    let trace = trace_with(vec![caption, style]);
    let draft = WorkflowDraft::extract(&trace, &index, &ExtractionOptions::default());

    assert!(draft.is_blocking(), "文本接到图像输入应阻塞");
    assert!(draft
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == DiagnosticCode::TypeMismatch));
    let error = confirm_with(&draft, true, None).expect_err("阻塞诊断不得确认");
    assert!(matches!(
        error,
        kitx_harness::DraftError::BlockingDiagnostics(_)
    ));
}

#[test]
fn unresolved_upstream_is_blocking() {
    let mut style = style_span();
    style.inputs = vec![
        TraceInput::upstream("image", "s-missing", "image", photo_value()),
        TraceInput::literal(
            "style",
            Value::text("watercolor"),
            InputSource::UtteranceDerived,
        ),
    ];
    let trace = trace_with(vec![style]);
    let draft = WorkflowDraft::extract(&trace, &demo_index(), &ExtractionOptions::default());
    assert!(draft.diagnostics.iter().any(|diagnostic| diagnostic.code
        == DiagnosticCode::UnresolvedInput
        && diagnostic.blocking));
}

#[test]
fn redacts_paths_and_personal_text() {
    let mut photo = photo_span();
    photo.inputs = vec![
        TraceInput::literal(
            "sourcePath",
            Value::text("C:\\Users\\demo\\Pictures\\IMG_0001.jpg"),
            InputSource::Environment,
        ),
        TraceInput::literal("hint", Value::text("相册里的截图"), InputSource::Constant),
    ];
    let trace = trace_with(vec![photo, style_span(), wallpaper_span()]);
    let draft = WorkflowDraft::extract(&trace, &demo_index(), &ExtractionOptions::default());

    let n1 = draft.node("n1").expect("n1 存在");
    let path = n1
        .params
        .iter()
        .find(|param| param.name == "sourcePath")
        .expect("sourcePath 参数");
    assert!(path.redacted, "绝对路径必须脱敏");
    assert!(path.value.is_redacted());
    let hint = n1
        .params
        .iter()
        .find(|param| param.name == "hint")
        .expect("hint 参数");
    assert!(hint.redacted, "读个人数据的步骤，其文本参数应脱敏");
    assert_eq!(draft.stats.redactions, 2);

    // 关闭路径脱敏后不应再改值。
    let options = ExtractionOptions {
        redact_paths: false,
        redact_personal: false,
        ..ExtractionOptions::default()
    };
    let relaxed = WorkflowDraft::extract(&trace, &demo_index(), &options);
    let n1_relaxed = relaxed.node("n1").expect("n1 存在");
    assert!(
        n1_relaxed.params.iter().all(|param| !param.redacted),
        "显式关闭脱敏后不应脱敏"
    );
}

#[test]
fn confirm_requires_verified_credential_and_acknowledgement() {
    let trace = trace_with(vec![photo_span(), style_span(), wallpaper_span()]);
    let draft = WorkflowDraft::extract(&trace, &demo_index(), &ExtractionOptions::default());

    // 不再有 user_confirmed 布尔：伪造凭证（token 不是签发的那一把）必须被拒绝。
    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(1_000)));
    let mut forged = authority.issue(&draft.draft_id, "user:test", 60_000, true);
    forged.token = "0".repeat(64);
    let denied = draft
        .confirm(&ConfirmRequest::new(&forged, &authority, 1_000))
        .expect_err("伪造凭证必须拒绝");
    match denied {
        kitx_harness::DraftError::ConfirmationRejected { code, .. } => {
            assert_eq!(code, kitx_harness::confirm_reason::FORGED)
        }
        other => panic!("期望 ConfirmationRejected，得到 {other:?}"),
    }

    let unacknowledged =
        confirm_with(&draft, false, None).expect_err("Warning 审查项未确认必须拒绝");
    assert!(matches!(
        unacknowledged,
        kitx_harness::DraftError::ReviewNotAcknowledged(_)
    ));

    let workflow = confirm_with(&draft, true, Some("wf-unit")).expect("确认后应生成工作流");
    // 确认事实被绑进 Workflow：审计时能看到「谁在什么时候用哪张凭证确认了哪个草稿」。
    assert_eq!(workflow.approval.principal(), "user:test");
    assert_eq!(workflow.approval.draft_id(), draft.draft_id);
    assert_eq!(workflow.approval.scope(), kitx_harness::DRAFT_CONFIRM_SCOPE);
    assert_eq!(workflow.approval.approved_at_ms(), 1_000);
    assert_eq!(workflow.workflow_id, "wf-unit");
    assert_eq!(workflow.nodes.len(), 3);
    assert_eq!(workflow.inputs.len(), 1);
    assert!(workflow.nodes.iter().any(|node| node
        .binding
        .model
        .as_ref()
        .map(|model| model.location == ModelLocation::Local)
        == Some(true)));
}

#[test]
fn empty_trace_is_blocking() {
    let trace = trace_with(Vec::new());
    let draft = WorkflowDraft::extract(&trace, &demo_index(), &ExtractionOptions::default());
    assert!(draft
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == DiagnosticCode::EmptyDraft && diagnostic.blocking));
    assert!(draft.nodes.is_empty());
}

#[test]
fn truncation_reports_blocking_diagnostic() {
    let trace = trace_with(vec![photo_span(), style_span(), wallpaper_span()]);
    let options = ExtractionOptions {
        max_nodes: 2,
        ..ExtractionOptions::default()
    };
    let draft = WorkflowDraft::extract(&trace, &demo_index(), &options);
    assert_eq!(draft.nodes.len(), 2);
    assert!(draft
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == DiagnosticCode::TooManyNodes && diagnostic.blocking));
}
