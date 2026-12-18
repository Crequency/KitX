//! P1-6：`NodeRole::Select` 的四件套导出、when 守卫与引擎对拍。
//!
//! 本轮按约束未运行；定向命令（由集成 owner 限流执行）：
//! `cargo test -j 4 -p kitx-harness --test select_guard -- --test-threads=4`

use std::cell::Cell;

use kitx_harness::autonomy::ApprovalScope;
use kitx_harness::capability::{BindingInfo, BindingPolicy, DeviceRole};
use kitx_harness::draft::{
    ConfirmRequest, DiagnosticCode, DraftError, ExtractionOptions, NodeGuard, NodeRole,
    WorkflowDraft,
};
use kitx_harness::fakes::{contract_revision, FakeWorld, InMemoryIndex};
use kitx_harness::scenario::run_acceptance_demo;
use kitx_harness::trace::{
    CapabilityRef, Origin, Span, SpanKind, SpanStatus, Trace, TraceInput, TraceOutput,
};
use kitx_harness::traits::{
    BindingStatus, Clock, ExecuteError, ExecuteRequest, ExecuteResponse, Executor, GrantRecord,
    GrantStore, Session,
};
use kitx_harness::value::{digest_text, ResourceRef, Value};
use kitx_harness::workflow::{RunContext, RunInputs, RunOutcome, Workflow};
use kitx_harness::ExportError;

use kitx_workflow as engine;
use kitx_workflow::{
    ActorRef, CapabilityInvoker, CapabilitySignature, Engine, InvokeContext, InvokeError,
    InvokeOutcome, JsonValue, NodeStatus, PortType, RecordField, RunOptions, StaticCatalog,
    Workflow as EngineWorkflow,
};

const GALLERY_FILE_ID: &str = "22222222-2222-4222-8222-222222222222";
const EXPLICIT_FILE_ID: &str = "11111111-1111-4111-8111-111111111111";

// ---------------------------------------------------------------------------
// harness 侧：从一张最小 Trace 提炼出「默认取最新照片」的 Select 节点
// ---------------------------------------------------------------------------

fn photo_resource() -> ResourceRef {
    ResourceRef::new(digest_text("photo-latest"), 4096, "image/jpeg").with_origin("phone-1")
}

fn gallery_binding() -> BindingInfo {
    BindingInfo {
        capability: "media.latestPhoto".to_string(),
        major: 1,
        revision: contract_revision("media.latestPhoto", 1),
        provider_id: "kitx.builtin.media".to_string(),
        provider_version: "0.1.0".to_string(),
        device_id: "phone-1".to_string(),
        device_label: "Pixel 9（手机）".to_string(),
        device_role: DeviceRole::Phone,
        model: None,
    }
}

fn style_binding() -> BindingInfo {
    BindingInfo {
        capability: "image.styleTransfer".to_string(),
        major: 1,
        revision: contract_revision("image.styleTransfer", 1),
        provider_id: "kitx.styles.mobile".to_string(),
        provider_version: "0.9.0".to_string(),
        device_id: "phone-1".to_string(),
        device_label: "Pixel 9（手机）".to_string(),
        device_role: DeviceRole::Phone,
        model: None,
    }
}

fn gallery_span() -> Span {
    Span::capability(
        "s1",
        Origin::AgentPlanned,
        CapabilityRef {
            capability: "media.latestPhoto".to_string(),
            major: 1,
            revision: contract_revision("media.latestPhoto", 1),
        },
        1_000,
    )
    .with_binding(gallery_binding())
    .with_end(1_120)
    .with_cost(1)
    .with_outputs(vec![TraceOutput::new(
        "photo",
        Value::Resource(photo_resource()),
    )])
}

/// 只为让 gallery 的输出「被下游消费」；之后会把 n2 prune 掉，只留下 Select 节点。
fn style_span() -> Span {
    let styled = ResourceRef::new(digest_text("styled"), 5_000, "image/png").with_origin("phone-1");
    Span::capability(
        "s2",
        Origin::AgentPlanned,
        CapabilityRef {
            capability: "image.styleTransfer".to_string(),
            major: 1,
            revision: contract_revision("image.styleTransfer", 1),
        },
        1_150,
    )
    .with_binding(style_binding())
    .with_end(1_300)
    .with_inputs(vec![TraceInput::upstream(
        "image",
        "s1",
        "photo",
        Value::Resource(photo_resource()),
    )])
    .with_outputs(vec![TraceOutput::new("image", Value::Resource(styled))])
}

fn extracted_select_draft() -> WorkflowDraft {
    let mut trace = Trace::new(
        "trace-select-guard",
        "sess-select-guard",
        "换一张照片重跑",
        1_000,
    );
    trace.record(gallery_span());
    trace.record(style_span());
    let mut draft = WorkflowDraft::extract(
        &trace,
        &InMemoryIndex::demo(),
        &ExtractionOptions::default(),
    );
    assert!(
        !draft.is_blocking(),
        "提取不应阻塞：{:?}",
        draft.diagnostics
    );
    let n1 = draft.node("n1").expect("n1");
    assert!(matches!(n1.role, NodeRole::Select { ref input } if input == "photo"));
    assert_eq!(
        n1.guard,
        Some(NodeGuard::SelectElse {
            select_node: "n1".to_string()
        }),
        "Select 的缺省取数节点必须带自己的 when 守卫"
    );
    draft
}

/// 只留 n1（gallery + Select），去掉 n2 与数据边：输入 photo 成为唯一的终端输出。
fn confirmed_select_workflow() -> Workflow {
    let mut draft = extracted_select_draft();
    draft.nodes.retain(|node| node.node_id == "n1");
    draft.edges.clear();
    // Trace 夹具没有携带 effects；补上真实 media.latestPhoto 的只读 effect，避免引擎
    // 把“未声明 effects”按 fail-closed 当作副作用节点要求审批。
    if let Some(n1) = draft.nodes.iter_mut().find(|node| node.node_id == "n1") {
        n1.effects = vec!["read:personal-media".to_string()];
    }
    draft
        .confirm(&ConfirmRequest {
            user_confirmed: true,
            acknowledge_review: true,
            workflow_id: Some("wf-select-guard".to_string()),
            policy_override: None,
        })
        .expect("带守卫的 select 草稿可以确认")
}

struct CountingExecutor<'a> {
    inner: &'a dyn Executor,
    calls: Cell<usize>,
}

impl Executor for CountingExecutor<'_> {
    fn binding_status(&self, binding: &BindingInfo) -> BindingStatus {
        self.inner.binding_status(binding)
    }

    fn execute(&self, request: ExecuteRequest) -> Result<ExecuteResponse, ExecuteError> {
        self.calls.set(self.calls.get() + 1);
        self.inner.execute(request)
    }
}

struct HarnessRun {
    outcome: RunOutcome,
    trace: Trace,
    invoker_calls: usize,
}

fn run_harness(
    workflow: &Workflow,
    world: &mut FakeWorld,
    explicit: Option<ResourceRef>,
) -> HarnessRun {
    world.grants.record(GrantRecord {
        device_id: "phone-1".to_string(),
        permission: "media.read".to_string(),
        scope: ApprovalScope::Session,
        session_id: Some(world.session.id().to_string()),
        approval_id: "grant-select-guard-test".to_string(),
        granted_at_ms: world.clock.now_ms(),
    });
    let mut trace = Trace::new(
        "trace-select-run",
        world.session.id(),
        "select guard 测试",
        world.clock.now_ms(),
    );
    let counting = CountingExecutor {
        inner: &world.executor,
        calls: Cell::new(0),
    };
    let inputs = match explicit {
        Some(photo) => RunInputs::new().set("photo", Value::Resource(photo)),
        None => RunInputs::new(),
    };
    let instance = workflow
        .instantiate("run-select-guard", inputs)
        .expect("输入合法");
    let mut ctx = RunContext {
        session_id: world.session.id().to_string(),
        principal: "test:select-guard".to_string(),
        now_ms: world.clock.now_ms(),
        grants: &world.grants,
        autonomy: &world.autonomy,
        approver: &mut world.approver,
        executor: &counting,
        trace: &mut trace,
    };
    let outcome = instance.run(&mut ctx).expect("运行应成功");
    HarnessRun {
        outcome,
        trace,
        invoker_calls: counting.calls.get(),
    }
}

fn explicit_photo() -> ResourceRef {
    ResourceRef::new(digest_text("photo-explicit"), 4_096, "image/png").with_origin("phone-1")
}

fn skipped_gallery(trace: &Trace) -> &Span {
    trace
        .spans
        .iter()
        .find(|span| {
            span.kind == SpanKind::Capability
                && span.status == SpanStatus::Skipped
                && span
                    .capability
                    .as_ref()
                    .map(|capability| capability.capability == "media.latestPhoto")
                    .unwrap_or(false)
        })
        .expect("应有被跳过的 gallery capability span")
}

// ---------------------------------------------------------------------------
// harness 运行时
// ---------------------------------------------------------------------------

#[test]
fn explicit_photo_skips_guarded_gallery_and_invoker_stays_at_zero() {
    let mut world = FakeWorld::demo(1_797_552_000_000);
    let workflow = confirmed_select_workflow();
    let photo = explicit_photo();
    let run = run_harness(&workflow, &mut world, Some(photo.clone()));

    assert_eq!(
        run.outcome.selected,
        vec![("n1".to_string(), "if_true".to_string())]
    );
    assert_eq!(run.outcome.not_executed, vec!["n1".to_string()]);
    assert_eq!(run.invoker_calls, 0, "有守卫时显式照片不得调用取数执行器");
    assert_eq!(run.outcome.output("photo"), Some(&Value::Resource(photo)));

    let gallery = skipped_gallery(&run.trace);
    assert_eq!(gallery.skip_reason.as_deref(), Some("condition_false"));
    assert!(run.trace.spans.iter().any(|span| {
        span.kind == SpanKind::Control
            && span
                .control
                .as_ref()
                .map(|control| control.selected == "if_true")
                .unwrap_or(false)
    }));
}

#[test]
fn missing_photo_runs_guarded_gallery_and_invoker_called_once() {
    let mut world = FakeWorld::demo(1_797_552_000_000);
    let workflow = confirmed_select_workflow();
    let run = run_harness(&workflow, &mut world, None);

    assert_eq!(
        run.outcome.selected,
        vec![("n1".to_string(), "if_false".to_string())]
    );
    assert!(
        run.outcome.not_executed.is_empty(),
        "未给照片时取数节点应执行"
    );
    assert_eq!(run.invoker_calls, 1);
    assert!(
        run.trace
            .spans
            .iter()
            .all(|span| span.status != SpanStatus::Skipped),
        "未给照片时不应有 skipped span"
    );
    let photo = match run.outcome.output("photo") {
        Some(Value::Resource(photo)) => photo,
        other => panic!("输出应为默认取到的照片，实际 {other:?}"),
    };
    let expected = world
        .phone
        .latest()
        .expect("fake gallery should have photos");
    assert_eq!(photo.digest, expected.digest);
}

#[test]
fn missing_guard_is_blocking_and_does_not_skip_the_fetcher() {
    let mut draft = extracted_select_draft();
    draft
        .nodes
        .iter_mut()
        .find(|node| node.node_id == "n1")
        .expect("n1")
        .guard = None;
    let diagnostics = draft.select_guard_diagnostics();
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic.code == DiagnosticCode::SelectMissingGuard && diagnostic.blocking
    }));
    assert!(diagnostics
        .iter()
        .any(|diagnostic| diagnostic.message.contains("select.unselected_branch_runs")));
    let error = draft
        .confirm(&ConfirmRequest {
            user_confirmed: true,
            acknowledge_review: true,
            workflow_id: None,
            policy_override: None,
        })
        .expect_err("缺守卫的草稿必须被阻塞，不能确认");
    match error {
        DraftError::BlockingDiagnostics(messages) => assert!(messages
            .iter()
            .any(|message| message.contains("select.unselected_branch_runs"))),
        other => panic!("期望 BlockingDiagnostics，得到 {other:?}"),
    }

    // 即使绕过了确认，导出的 IR 也拒绝缺守卫的 Select。
    let mut workflow = confirmed_select_workflow();
    workflow
        .nodes
        .iter_mut()
        .find(|node| node.node_id == "n1")
        .expect("n1")
        .guard = None;
    match workflow.to_engine_workflow() {
        Err(ExportError::MissingGuard { node_id }) => assert_eq!(node_id, "n1"),
        other => panic!("期望 ExportError::MissingGuard，得到 {other:?}"),
    }

    // 没有守卫时 if_true 不再假定取数节点未执行：它真的会执行，且 not_executed 为空。
    let mut world = FakeWorld::demo(1_797_552_000_000);
    let photo = explicit_photo();
    let run = run_harness(&workflow, &mut world, Some(photo.clone()));
    assert_eq!(run.invoker_calls, 1, "无守卫时显式照片仍会调用取数执行器");
    assert_eq!(
        run.outcome.selected,
        vec![("n1".to_string(), "if_true".to_string())]
    );
    assert!(
        run.outcome.not_executed.is_empty(),
        "not_executed 只能来自 skip 事实"
    );
    assert_eq!(run.outcome.output("photo"), Some(&Value::Resource(photo)));
    assert!(run
        .trace
        .spans
        .iter()
        .all(|span| span.status != SpanStatus::Skipped));
}

// ---------------------------------------------------------------------------
// 引擎对拍：同一份导出的 IR/JSON
// ---------------------------------------------------------------------------

fn std_resource(file_id: &str) -> JsonValue {
    let text = format!(
        concat!(
            "{{\"owner\":{{\"account\":\"acct-demo\",\"device\":\"dev-demo\"}},",
            "\"fileId\":\"{}\",\"revision\":\"1\",",
            "\"digest\":\"sha256:6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b\",",
            "\"size\":\"20480\",\"mediaType\":\"image/png\",\"immutable\":true,",
            "\"uploadedAt\":\"2026-12-18T00:00:00Z\"}}"
        ),
        file_id
    );
    kitx_workflow::kitx_standard::json::parse_json(&text).expect("合法 ResourceRef JSON")
}

fn engine_catalog() -> StaticCatalog {
    let response = PortType::record(vec![RecordField::new(
        "photo",
        PortType::resource_ref(Some("image/*")),
    )])
    .expect("gallery response record");
    StaticCatalog::new().with(
        CapabilitySignature::new("media.latestPhoto", 1, PortType::json(), response)
            .with_effects(&["reads"]),
    )
}

struct GalleryInvoker {
    calls: Cell<usize>,
}

impl CapabilityInvoker for GalleryInvoker {
    fn invoke_capability(
        &self,
        _ctx: &InvokeContext<'_>,
        _capability: &str,
        _major: u32,
        _input: &JsonValue,
    ) -> Result<InvokeOutcome, InvokeError> {
        self.calls.set(self.calls.get() + 1);
        Ok(InvokeOutcome::new(JsonValue::Object(vec![(
            "photo".to_string(),
            std_resource(GALLERY_FILE_ID),
        )])))
    }
}

fn output_file_id(run: &kitx_workflow::RunResult) -> Option<&str> {
    run.output("photo")
        .and_then(|value| value.lookup("fileId"))
        .and_then(|value| value.as_str())
}

#[test]
fn same_exported_json_has_engine_skip_and_select_semantics() {
    let workflow = confirmed_select_workflow();
    let exported = workflow
        .to_engine_workflow()
        .expect("带守卫的 Select 应可导出");

    // 四件套：compare(IsProvided) → branch → gallery.when=gate.else → select。
    assert!(exported.nodes.iter().any(|node| {
        matches!(&node.kind, engine::NodeKind::Compare { op, .. } if *op == engine::CompareOp::IsProvided)
    }));
    assert!(exported
        .nodes
        .iter()
        .any(|node| matches!(&node.kind, engine::NodeKind::Branch { .. })));
    let gallery = exported.node("n1").expect("gallery node");
    assert!(gallery.capability_ref().is_some());
    assert!(
        gallery
            .when_
            .as_ref()
            .map(|source| {
                matches!(source, engine::Source::Ref { port, .. } if port.as_str() == "else")
            })
            .unwrap_or(false),
        "gallery 必须带 gate.else 守卫"
    );
    let pick = exported
        .nodes
        .iter()
        .find(|node| matches!(&node.kind, engine::NodeKind::Select { .. }))
        .expect("select merge node");
    match &pick.kind {
        engine::NodeKind::Select {
            if_true, if_false, ..
        } => {
            assert!(matches!(if_true, engine::Source::Input { name } if name.as_str() == "photo"));
            assert!(
                matches!(if_false, engine::Source::Ref { node, port } if node.as_str() == "n1" && port.as_str() == "photo")
            );
        }
        other => panic!("期望 Select，得到 {other:?}"),
    }

    // 同一份导出 JSON 往返后，用真实 Engine 执行两个分支。
    let json = exported.to_json_text();
    let parsed = EngineWorkflow::from_json_text(&json).expect("导出 JSON 应可由引擎读回");
    assert_eq!(parsed, exported, "导出 JSON 往返必须保持同一图");
    let catalog = engine_catalog();
    let report = kitx_workflow::validate(&parsed, &catalog);
    assert!(
        report.is_valid(),
        "导出图应通过引擎校验：{:?}",
        report.errors()
    );
    assert!(
        !report.has_code("select.unselected_branch_runs"),
        "带 when 守卫的图不应有 select.unselected_branch_runs 告警"
    );

    let invoker = GalleryInvoker {
        calls: Cell::new(0),
    };
    let runtime = Engine::with_defaults(&invoker, &catalog);
    let explicit = std_resource(EXPLICIT_FILE_ID);

    let with_photo = runtime.run(
        &parsed,
        &RunOptions::new(ActorRef::local_user("test")).with_input("photo", explicit),
    );
    assert!(
        with_photo.succeeded(),
        "显式照片应成功：{:?}",
        with_photo.failure_summary()
    );
    let skipped = with_photo.node("n1").expect("gallery node");
    assert_eq!(skipped.status, NodeStatus::Skipped);
    assert_eq!(skipped.skipped_reason.as_deref(), Some("condition_false"));
    assert_eq!(
        invoker.calls.get(),
        0,
        "引擎有守卫时 gallery invoker 应为 0 次"
    );
    assert_eq!(output_file_id(&with_photo), Some(EXPLICIT_FILE_ID));
    assert!(with_photo.trace().iter().any(|event| {
        event.kind == kitx_workflow::TraceEventKind::NodeSucceeded
            && event.node_id.as_deref() == Some("n1__pick")
            && event
                .detail
                .lookup("selected")
                .and_then(|value| value.as_str())
                == Some("if_true")
    }));

    let without_photo = runtime.run(&parsed, &RunOptions::new(ActorRef::local_user("test")));
    assert!(
        without_photo.succeeded(),
        "未给照片应成功：{:?}",
        without_photo.failure_summary()
    );
    assert_eq!(
        without_photo.node("n1").expect("gallery node").status,
        NodeStatus::Succeeded
    );
    assert_eq!(
        invoker.calls.get(),
        1,
        "未给照片时引擎应调用 gallery invoker 1 次"
    );
    assert_eq!(output_file_id(&without_photo), Some(GALLERY_FILE_ID));

    // 与 harness 预览对照：同一图的 branch/selected/skip/调用次数语义一致。
    let mut world = FakeWorld::demo(1_797_552_000_000);
    let harness_explicit = run_harness(&workflow, &mut world, Some(explicit_photo()));
    assert_eq!(harness_explicit.invoker_calls, 0);
    assert_eq!(
        harness_explicit.outcome.selected,
        vec![("n1".to_string(), "if_true".to_string())]
    );
    assert_eq!(
        harness_explicit.outcome.not_executed,
        vec!["n1".to_string()]
    );
    assert_eq!(
        skipped_gallery(&harness_explicit.trace)
            .skip_reason
            .as_deref(),
        Some("condition_false")
    );

    let harness_default = run_harness(&workflow, &mut world, None);
    assert_eq!(harness_default.invoker_calls, 1);
    assert_eq!(
        harness_default.outcome.selected,
        vec![("n1".to_string(), "if_false".to_string())]
    );
    assert!(harness_default.outcome.not_executed.is_empty());
}

// 保持 BindingPolicy 的导入用于确认未被改动（显式确认后为 Pinned）。
#[test]
fn confirm_locks_the_policy_after_adding_the_guard() {
    let workflow = confirmed_select_workflow();
    assert_eq!(workflow.policy, BindingPolicy::Pinned);
    assert!(matches!(
        workflow.nodes[0].role,
        NodeRole::Select { ref input } if input == "photo"
    ));
    assert_eq!(
        workflow.nodes[0].guard,
        Some(NodeGuard::SelectElse {
            select_node: "n1".to_string()
        })
    );
}

// ---------------------------------------------------------------------------
// P1-R2-C：验收图（含 setWallpaper 写副作用）导出必须带 Approval 祖先
// ---------------------------------------------------------------------------

/// 验收三节点的最小引擎 catalog：gallery/style 只读，setWallpaper 声明 `writes`。
fn acceptance_engine_catalog() -> StaticCatalog {
    let gallery_response = PortType::record(vec![RecordField::new(
        "photo",
        PortType::resource_ref(Some("image/*")),
    )])
    .expect("gallery response record");
    let style_request = PortType::record(vec![
        RecordField::new("image", PortType::resource_ref(Some("image/*"))),
        RecordField::new("style", PortType::string()),
        RecordField::new("strength", PortType::f64_()),
    ])
    .expect("style request record");
    let style_response = PortType::record(vec![RecordField::new(
        "image",
        PortType::resource_ref(Some("image/*")),
    )])
    .expect("style response record");
    let wallpaper_request = PortType::record(vec![RecordField::new(
        "image",
        PortType::resource_ref(Some("image/*")),
    )])
    .expect("wallpaper request record");
    let wallpaper_response = PortType::record(vec![RecordField::new("result", PortType::json())])
        .expect("wallpaper response record");
    StaticCatalog::new()
        .with(
            CapabilitySignature::new("media.latestPhoto", 1, PortType::json(), gallery_response)
                .with_effects(&["reads"]),
        )
        .with(
            CapabilitySignature::new("image.styleTransfer", 1, style_request, style_response)
                .with_effects(&["reads"]),
        )
        .with(
            CapabilitySignature::new(
                "desktop.setWallpaper",
                1,
                wallpaper_request,
                wallpaper_response,
            )
            .with_effects(&["writes"]),
        )
}

struct AcceptanceInvoker {
    gallery_calls: Cell<usize>,
    style_calls: Cell<usize>,
    wallpaper_calls: Cell<usize>,
}

impl AcceptanceInvoker {
    fn new() -> Self {
        Self {
            gallery_calls: Cell::new(0),
            style_calls: Cell::new(0),
            wallpaper_calls: Cell::new(0),
        }
    }
}

impl CapabilityInvoker for AcceptanceInvoker {
    fn invoke_capability(
        &self,
        _ctx: &InvokeContext<'_>,
        capability: &str,
        _major: u32,
        _input: &JsonValue,
    ) -> Result<InvokeOutcome, InvokeError> {
        match capability {
            "media.latestPhoto" => {
                self.gallery_calls.set(self.gallery_calls.get() + 1);
                Ok(InvokeOutcome::new(JsonValue::Object(vec![(
                    "photo".to_string(),
                    std_resource("33333333-3333-4333-8333-333333333333"),
                )])))
            }
            "image.styleTransfer" => {
                self.style_calls.set(self.style_calls.get() + 1);
                Ok(InvokeOutcome::new(JsonValue::Object(vec![(
                    "image".to_string(),
                    std_resource("44444444-4444-4444-8444-444444444444"),
                )])))
            }
            "desktop.setWallpaper" => {
                self.wallpaper_calls.set(self.wallpaper_calls.get() + 1);
                Ok(InvokeOutcome::new(JsonValue::Object(vec![(
                    "result".to_string(),
                    JsonValue::Object(vec![("applied".to_string(), JsonValue::Bool(true))]),
                )])))
            }
            other => Err(InvokeError::failed(
                "test.unsupported",
                format!("unexpected capability {other}"),
            )),
        }
    }
}

fn acceptance_wallpaper_id(workflow: &Workflow) -> String {
    workflow
        .nodes
        .iter()
        .find(|node| node.capability == "desktop.setWallpaper")
        .expect("验收工作流应有 setWallpaper 节点")
        .node_id
        .clone()
}

#[test]
fn acceptance_export_has_approval_ancestor_and_validates() {
    let report = run_acceptance_demo();
    let exported = report
        .workflow
        .to_engine_workflow()
        .expect("含 setWallpaper 的验收图应可导出");
    let wallpaper_id = acceptance_wallpaper_id(&report.workflow);
    let approval = exported
        .nodes
        .iter()
        .find(|node| {
            matches!(&node.kind, engine::NodeKind::Approval { capability: Some(target), .. } if target.key() == "desktop.setWallpaper@1")
        })
        .expect("应为 setWallpaper 生成 approvalCapability 指向它的 Approval 节点");
    match &approval.kind {
        engine::NodeKind::Approval { prompt, capability } => {
            assert!(!prompt.trim().is_empty(), "Approval prompt 不能为空");
            assert_eq!(
                capability.as_ref().map(|target| target.key()),
                Some("desktop.setWallpaper@1".to_string())
            );
        }
        other => panic!("期望 Approval，得到 {other:?}"),
    }

    let wallpaper = exported.node(&wallpaper_id).expect("导出的 wallpaper 节点");
    match &wallpaper.when_ {
        Some(engine::Source::Ref { node, port }) => {
            assert_eq!(node.as_str(), approval.id.as_str());
            assert_eq!(port.as_str(), "approved");
        }
        other => panic!("wallpaper.when 必须引用 approval.approved，得到 {other:?}"),
    }
    let mut normalized = exported.clone();
    normalized.normalize();
    assert!(
        normalized
            .incoming_edges(&wallpaper_id)
            .iter()
            .any(|edge| edge.from_node.as_str() == approval.id.as_str()),
        "Approval 必须是 wallpaper 的入边祖先"
    );

    let catalog = acceptance_engine_catalog();
    let validation = kitx_workflow::validate(&exported, &catalog);
    assert!(
        validation.is_valid(),
        "验收导出图应通过真实 validate：{:?}",
        validation.errors()
    );
    assert!(!validation.has_code("node.missing_approval_gate"));
    assert!(!validation.has_code("capability.unknown"));
}

#[test]
fn denied_wallpaper_approval_never_invokes_set_wallpaper() {
    let report = run_acceptance_demo();
    let exported = report
        .workflow
        .to_engine_workflow()
        .expect("含 setWallpaper 的验收图应可导出");
    let wallpaper_id = acceptance_wallpaper_id(&report.workflow);
    let approval = exported
        .nodes
        .iter()
        .find(|node| matches!(&node.kind, engine::NodeKind::Approval { .. }))
        .expect("导出图应含 Approval 节点");
    assert_eq!(
        exported
            .nodes
            .iter()
            .filter(|node| matches!(&node.kind, engine::NodeKind::Approval { .. }))
            .count(),
        1,
        "验收图只为写副作用 setWallpaper 生成一个 Approval（不改变 Select/gallery 语义）"
    );

    let catalog = acceptance_engine_catalog();
    let clock = kitx_workflow::SystemClock;
    let deny = kitx_workflow::DenyAllBroker;
    let invoker = AcceptanceInvoker::new();
    let runtime = Engine::new(&invoker, &catalog, &deny, &clock);
    let denied = runtime.run(&exported, &RunOptions::new(ActorRef::local_user("test")));
    assert!(!denied.succeeded(), "拒绝 setWallpaper 审批必须让运行失败");
    let summary = denied.failure_summary().unwrap_or_default();
    assert!(
        summary.contains("workflow.approval_denied"),
        "失败码应为 workflow.approval_denied，实际 {summary}"
    );
    assert_eq!(
        invoker.wallpaper_calls.get(),
        0,
        "wallpaper 的审批被拒后不得调用 setWallpaper"
    );
    assert_ne!(
        denied.node(&wallpaper_id).map(|record| record.status),
        Some(NodeStatus::Succeeded)
    );
    assert_ne!(
        denied.node(&approval.id).map(|record| record.status),
        Some(NodeStatus::Succeeded)
    );

    // 允许审批后验收图整体可执行（确认导出图不只是通过静态校验）。
    let allow = kitx_workflow::AllowAllBroker;
    let invoker_ok = AcceptanceInvoker::new();
    let runtime_ok = Engine::new(&invoker_ok, &catalog, &allow, &clock);
    let allowed = runtime_ok.run(&exported, &RunOptions::new(ActorRef::local_user("test")));
    assert!(
        allowed.succeeded(),
        "允许审批后验收图应可运行：{:?}",
        allowed.failure_summary()
    );
    assert_eq!(invoker_ok.gallery_calls.get(), 1);
    assert_eq!(invoker_ok.style_calls.get(), 1);
    assert_eq!(invoker_ok.wallpaper_calls.get(), 1);
    assert_eq!(
        allowed.node(&approval.id).map(|record| record.status),
        Some(NodeStatus::Succeeded)
    );
    assert_eq!(
        allowed.node(&wallpaper_id).map(|record| record.status),
        Some(NodeStatus::Succeeded)
    );
}
