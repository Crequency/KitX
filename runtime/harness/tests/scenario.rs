//! 验收场景与工作流重跑测试。
//!
//! 本轮未运行；定向命令：
//! `cargo test -j 4 -p kitx-harness --test scenario -- --test-threads=4`

use std::rc::Rc;

use kitx_harness::capability::BindingPolicy;
use kitx_harness::draft::{ConfirmRequest, ExtractionOptions, WorkflowDraft};
use kitx_harness::fakes::{DemoConfirmationAuthority, FakeWorld, ManualClock};
use kitx_harness::harness::{Harness, Intent, KeywordAgent};
use kitx_harness::model::ModelLocation;
use kitx_harness::scenario::{run_acceptance_demo, DEFAULT_INTENT};
use kitx_harness::trace::Trace;
use kitx_harness::traits::{Clock, Session};
use kitx_harness::value::Value;
use kitx_harness::workflow::{RunContext, RunError, RunInputs};

/// 宿主侧动作：签发一张一次性凭证并确认草稿（测试里的「用户点了确认」）。
fn confirm_draft(draft: &WorkflowDraft) -> kitx_harness::workflow::Workflow {
    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(1_797_552_000_000)));
    let credential = authority.issue(&draft.draft_id, "user:test", 60_000, true);
    draft
        .confirm(&ConfirmRequest::new(
            &credential,
            &authority,
            1_797_552_000_000,
        ))
        .expect("确认后生成工作流")
}

fn styled_image_digest(trace: &Trace) -> Option<String> {
    trace
        .spans
        .iter()
        .find(|span| {
            span.capability
                .as_ref()
                .map(|capability| capability.capability == "kitx.image.style-transfer")
                .unwrap_or(false)
        })
        .and_then(|span| span.output("image"))
        .and_then(Value::as_resource)
        .map(|resource| resource.digest.clone())
}

#[test]
fn acceptance_scenario_passes_all_checks() {
    let report = run_acceptance_demo();
    let failures: Vec<String> = report
        .failed_checks()
        .iter()
        .map(|check| format!("{}：{}", check.name, check.detail))
        .collect();
    assert!(
        failures.is_empty(),
        "验收检查失败：{failures:?}\n{}",
        report.render_text().join("\n")
    );
    assert!(report.passed());
    assert!(report.checks.len() >= 15, "检查项应覆盖完整链路");
}

#[test]
fn rerun_uses_a_different_photo_and_keeps_local_model() {
    let report = run_acceptance_demo();
    assert!(report.passed(), "{}", report.render_text().join("\n"));

    let first = report.first_photo.clone().expect("首次应取到照片");
    let second = report.second_photo.clone().expect("重跑应指定照片");
    assert_ne!(first.digest, second.digest, "重跑必须用另一张照片");

    assert_eq!(
        report.second.selected,
        vec![("n1".to_string(), "if_true".to_string())]
    );
    assert_eq!(report.second.not_executed, vec!["n1".to_string()]);
    let model = report
        .second
        .checks
        .model
        .as_ref()
        .expect("重跑应记录模型位置");
    assert_eq!(model.location, ModelLocation::Local);
    assert_eq!(model.device_id, "pc-1");
    assert!(model.matched, "实际模型落点应与绑定的 pin 一致");

    assert!(
        report.second.checks.manual_approvals.is_empty(),
        "第二次运行应复用 Grant，不再弹审批"
    );
    assert!(!report.second.checks.permissions.is_empty());
    assert!(report
        .second
        .checks
        .permissions
        .iter()
        .all(|permission| matches!(
            permission.status,
            kitx_harness::traits::GrantStatus::Granted
        )));

    assert_eq!(report.workflow.policy, BindingPolicy::Pinned);
    let style_node = report
        .workflow
        .nodes
        .iter()
        .find(|node| node.capability == "kitx.image.style-transfer")
        .expect("工作流里应有风格化节点");
    let model = style_node
        .binding
        .model
        .as_ref()
        .expect("风格化节点应绑定模型");
    assert_eq!(model.location, ModelLocation::Local);
    assert_eq!(model.node_id, "pc-1");

    // 两次的结果图必须不同（来自不同照片）。
    // 正式 set-wallpaper 响应只有 applied: Bool；结果图分别来自首跑 style 步骤与重跑 Trace。
    let first_result = report
        .first
        .output_of("s2", "image")
        .and_then(Value::as_resource)
        .map(|resource| resource.digest.clone());
    let second_result = styled_image_digest(&report.trace2);
    assert!(first_result.is_some() && second_result.is_some());
    assert_ne!(first_result, second_result, "换照片后结果图应不同");
    assert_eq!(
        report.second.output("applied"),
        Some(&Value::Bool(true)),
        "重跑输出 applied=true"
    );
    assert_eq!(
        report.desktop_wallpaper_digest(),
        second_result,
        "桌面壁纸应是重跑结果"
    );
}

#[test]
fn extraction_is_deterministic_for_the_same_trace() {
    let report = run_acceptance_demo();
    let world = FakeWorld::demo(1_797_552_000_000);
    let again = WorkflowDraft::extract(&report.trace1, &world.index, &ExtractionOptions::default());
    assert_eq!(again, report.draft, "同一 Trace + 同一索引必须得到同一草稿");
}

#[test]
fn selector_runs_when_no_explicit_photo_is_given() {
    let mut world = FakeWorld::demo(1_797_552_000_000);
    let intent = Intent::new(DEFAULT_INTENT, world.clock.now_ms());
    let mut trace = Trace::new(
        "trace-sel",
        world.session.id(),
        intent.text.clone(),
        intent.at_ms,
    );
    let first = {
        let mut harness = Harness::new(
            &world.index,
            &*world.registry,
            &world.devices,
            &world.resolver,
            &*world.gateway,
            &*world.installer,
            &world.grants,
            &world.autonomy,
            &mut world.approver,
            &world.executor,
            &mut world.session,
            &mut trace,
            &*world.clock,
            "agent-session:test",
        );
        let plan = harness.plan(&KeywordAgent, &intent);
        harness.execute_plan(&plan).expect("计划应可执行")
    };
    let draft = WorkflowDraft::extract(&trace, &world.index, &ExtractionOptions::default());
    let workflow = confirm_draft(&draft);

    let mut trace2 = Trace::new(
        "trace-sel-2",
        world.session.id(),
        intent.text.clone(),
        world.clock.now_ms(),
    );
    let instance = workflow
        .instantiate("run-sel", RunInputs::new())
        .expect("选择器输入可以不显式提供");
    let mut ctx = RunContext {
        session_id: world.session.id().to_string(),
        principal: "workflow-instance:test".to_string(),
        now_ms: world.clock.now_ms(),
        grants: &world.grants,
        autonomy: &world.autonomy,
        approver: &mut world.approver,
        executor: &world.executor,
        trace: &mut trace2,
    };
    let second = instance.run(&mut ctx).expect("无显式输入时应执行选择器");
    assert_eq!(
        second.selected,
        vec![("n1".to_string(), "if_false".to_string())]
    );
    assert!(
        second.not_executed.is_empty(),
        "没有显式输入时取数节点应执行"
    );
    assert!(second.checks.bindings_verified);
    let _ = first;
}

#[test]
fn pinned_binding_detects_provider_upgrade() {
    let mut world = FakeWorld::demo(1_797_552_000_000);
    let intent = Intent::new(DEFAULT_INTENT, world.clock.now_ms());
    let mut trace = Trace::new(
        "trace-pin",
        world.session.id(),
        intent.text.clone(),
        intent.at_ms,
    );
    let first = {
        let mut harness = Harness::new(
            &world.index,
            &*world.registry,
            &world.devices,
            &world.resolver,
            &*world.gateway,
            &*world.installer,
            &world.grants,
            &world.autonomy,
            &mut world.approver,
            &world.executor,
            &mut world.session,
            &mut trace,
            &*world.clock,
            "agent-session:pin",
        );
        let plan = harness.plan(&KeywordAgent, &intent);
        harness.execute_plan(&plan).expect("计划应可执行")
    };
    let draft = WorkflowDraft::extract(&trace, &world.index, &ExtractionOptions::default());
    let workflow = confirm_draft(&draft);

    // 模拟 Provider 升级：pin 的策略必须要求显式重绑，不能静默换实现。
    world
        .registry
        .set_provider_version("pc-1", "kitx.image.style-transfer", "1.0.1");

    let photo = first
        .output_of("s1", "image")
        .cloned()
        .expect("首次应取到照片");
    let inputs = RunInputs::new().set("image", photo);
    let instance = workflow
        .instantiate("run-pin", inputs)
        .expect("显式输入合法");
    let mut trace2 = Trace::new(
        "trace-pin-2",
        world.session.id(),
        intent.text.clone(),
        world.clock.now_ms(),
    );
    let mut ctx = RunContext {
        session_id: world.session.id().to_string(),
        principal: "workflow-instance:pin".to_string(),
        now_ms: world.clock.now_ms(),
        grants: &world.grants,
        autonomy: &world.autonomy,
        approver: &mut world.approver,
        executor: &world.executor,
        trace: &mut trace2,
    };
    let error = instance
        .run(&mut ctx)
        .expect_err("Provider 升级后必须拒绝静默替换");
    match error {
        RunError::NeedsRebind { node_id, .. } => assert_eq!(node_id, "n2"),
        other => panic!("期望 NeedsRebind，得到 {other:?}"),
    }
}

#[test]
fn instantiate_rejects_unknown_input() {
    let report = run_acceptance_demo();
    let error = report
        .workflow
        .instantiate(
            "run-bad",
            RunInputs::new().set("nope", Value::text("unexpected")),
        )
        .expect_err("未知输入应被拒绝");
    assert!(matches!(error, RunError::UnknownInput(_)));
}
