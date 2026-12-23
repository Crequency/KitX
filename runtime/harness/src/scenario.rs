//! M4 验收句的最小 Harness 场景。
//!
//! 验收句：「把手机最新照片用电脑本地模型处理成水彩画，设为电脑壁纸」
//!
//! 场景顺序（对应 roadmap M4 验收与 06 §6）：
//! ① Agent 用能力索引检索三段能力（不是关键词搜插件名）
//! ② 解析绑定：手机取照片 / 电脑本地模型风格化 / 电脑设壁纸；指出缺失实现，云端候选被隐私约束排除
//! ③ 按 AutonomyLevel 申请安装与授权（Ask），本地模型调用交给 ModelDecides 自动放行（留痕）
//! ④ 执行并写 Trace
//! ⑤ 从 Trace 提炼 Workflow 草稿（敏感/非确定性标注 + 脱敏）
//! ⑥ 宿主签发一次性凭证 → 校验通过后提升为 Workflow（锁定绑定 + approval 事实）；伪造/重放被拒
//! ⑦ 换一张照片实例化重跑：核对模型位置、权限复用、真实绑定与「确认仍指向原草稿」

use crate::autonomy::{ActionClass, ApprovalDecision, AutonomyPolicySet};
use crate::capability::{BindingPolicy, PackageOffer};
use crate::draft::{
    ConfirmRequest, DiagnosticCode, ExtractionOptions, NodeRole, ReviewKind, Selector, Sensitivity,
    WorkflowDraft,
};
use crate::fakes::FakeWorld;
use crate::harness::{Harness, Intent, KeywordAgent, Plan, PlanExecution};
use crate::json::Json;
use crate::model::ModelLocation;
use crate::trace::Trace;
use crate::traits::{Clock, Registry, Session};
use crate::value::{ResourceRef, Value};
use crate::workflow::{RunContext, RunInputs, RunOutcome, Workflow};

pub const DEFAULT_INTENT: &str = "把手机最新照片用电脑本地模型处理成水彩画，设为电脑壁纸";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

impl Check {
    fn new(name: &str, passed: bool, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_string(),
            passed,
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AcceptanceReport {
    pub intent: String,
    pub plan: Plan,
    pub first: PlanExecution,
    pub draft: WorkflowDraft,
    pub confirm_guard: String,
    pub workflow: Workflow,
    pub first_photo: Option<ResourceRef>,
    pub second_photo: Option<ResourceRef>,
    pub second: RunOutcome,
    /// 重跑结束时桌面壁纸的实际内容（核对「真的设成了这张」）。
    pub wallpaper_after_second: Option<ResourceRef>,
    pub trace1: Trace,
    pub trace2: Trace,
    pub draft2: WorkflowDraft,
    pub autonomy: AutonomyPolicySet,
    pub checks: Vec<Check>,
}

impl AcceptanceReport {
    pub fn passed(&self) -> bool {
        self.checks.iter().all(|check| check.passed)
    }

    pub fn failed_checks(&self) -> Vec<&Check> {
        self.checks.iter().filter(|check| !check.passed).collect()
    }

    /// 重跑后桌面壁纸的摘要（None 表示没设置成功）。
    pub fn desktop_wallpaper_digest(&self) -> Option<String> {
        self.wallpaper_after_second
            .as_ref()
            .map(|wallpaper| wallpaper.digest.clone())
    }

    pub fn render_text(&self) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        lines.push("=== M4 验收场景：手机照片 → 电脑本地模型水彩画 → 电脑壁纸 ===".to_string());
        lines.push(format!("用户意图：{}", self.intent));
        lines.push(String::new());

        lines.push("① 能力检索与计划".to_string());
        lines.extend(self.plan.render_text());
        lines.push(String::new());

        lines.push("② 设备选择、缺失实现与审批".to_string());
        lines.extend(self.first.render_text());
        lines.push(String::new());

        lines.push("③ 执行 Trace".to_string());
        lines.extend(self.trace1.render_lines());
        lines.push(String::new());

        lines.push("④ 从 Trace 提炼的 Workflow 草稿".to_string());
        lines.extend(self.draft.render_text());
        lines.push(format!("  伪造凭证直接保存的守卫：{}", self.confirm_guard));
        lines.push(String::new());

        lines.push("⑤ 用户确认后的 Workflow".to_string());
        lines.extend(self.workflow.render_text());
        lines.push(String::new());

        lines.push("⑥ 换一张照片重跑（显式输入，不硬编码同一张）".to_string());
        lines.push(format!(
            "  第一次照片：{}",
            self.first_photo
                .as_ref()
                .map(ResourceRef::describe)
                .unwrap_or_else(|| "未取到".to_string())
        ));
        lines.push(format!(
            "  第二次照片：{}",
            self.second_photo
                .as_ref()
                .map(ResourceRef::describe)
                .unwrap_or_else(|| "未取到".to_string())
        ));
        lines.extend(self.second.render_text());
        lines.push(format!(
            "  重跑 Trace：{} 个 span（select.if_true {} 个）",
            self.trace2.spans.len(),
            self.second.not_executed.len()
        ));
        lines.push(format!(
            "  从重跑 Trace 再提炼：{} 个节点（{}）",
            self.draft2.nodes.len(),
            self.draft2
                .nodes
                .iter()
                .map(|node| node.capability.clone())
                .collect::<Vec<_>>()
                .join(" → ")
        ));
        lines.push(String::new());

        lines.push("⑦ 自主性档位".to_string());
        for class in [
            ActionClass::InstallPackage,
            ActionClass::GrantPermission,
            ActionClass::SideEffectCall,
            ActionClass::ModelInvocation,
        ] {
            lines.push(format!(
                "  {} = {}",
                class.as_str(),
                self.autonomy.level(class).as_str()
            ));
        }
        lines.push(String::new());

        let passed = self.checks.iter().filter(|check| check.passed).count();
        lines.push(format!("⑧ 验收检查（{passed}/{}）", self.checks.len()));
        for check in &self.checks {
            lines.push(format!(
                "  [{}] {} —— {}",
                if check.passed { "通过" } else { "失败" },
                check.name,
                check.detail
            ));
        }
        lines
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("intent", Json::str(self.intent.clone())),
            ("plan", crate::harness::plan_to_json(&self.plan)),
            ("draft", self.draft.to_json()),
            ("workflow", self.workflow.to_json()),
            (
                "trace1",
                Json::obj(vec![
                    ("spans", Json::int(self.trace1.spans.len() as i64)),
                    (
                        "capabilities",
                        Json::int(self.trace1.capability_spans().len() as i64),
                    ),
                ]),
            ),
            (
                "secondRun",
                Json::obj(vec![
                    ("runId", Json::str(self.second.run_id.clone())),
                    (
                        "selectBranches",
                        Json::int(self.second.selected.len() as i64),
                    ),
                    (
                        "notExecuted",
                        Json::int(self.second.not_executed.len() as i64),
                    ),
                    (
                        "manualApprovals",
                        Json::int(self.second.checks.manual_approvals.len() as i64),
                    ),
                    (
                        "modelLocation",
                        Json::str(
                            self.second
                                .checks
                                .model
                                .as_ref()
                                .map(|model| model.location.as_str())
                                .unwrap_or("unknown"),
                        ),
                    ),
                    (
                        "bindingVerified",
                        Json::bool(self.second.checks.bindings_verified),
                    ),
                ]),
            ),
            (
                "checks",
                Json::arr(
                    self.checks
                        .iter()
                        .map(|check| {
                            Json::obj(vec![
                                ("name", Json::str(check.name.clone())),
                                ("passed", Json::bool(check.passed)),
                                ("detail", Json::str(check.detail.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    }
}

/// 跑完整验收场景（内存假实现，无网络、无真实模型）。
pub fn run_acceptance(intent_text: &str) -> AcceptanceReport {
    let mut world = FakeWorld::demo(1_797_552_000_000);
    let intent = Intent::new(intent_text, world.clock.now_ms());

    let mut trace1 = Trace::new(
        "trace-m4-1",
        world.session.id(),
        intent.text.clone(),
        intent.at_ms,
    );

    let plan;
    let first: PlanExecution;
    {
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
            &mut trace1,
            &*world.clock,
            "agent-session:m4",
        );
        plan = harness.plan(&KeywordAgent, &intent);
        first = harness
            .execute_plan(&plan)
            .expect("验收场景的计划应当可以执行");
    }

    let draft = WorkflowDraft::extract(&trace1, &world.index, &ExtractionOptions::default());

    // ⑥ 确认：凭证只能由宿主签发（这里是 FakeWorld 的演示权威）。
    // 先用伪造 token 证明「调用方自说自话」不再成立，再用真凭证确认，最后证明重放会失败。
    let credential = world
        .confirmations
        .issue(&draft.draft_id, "user:local", 5 * 60 * 1_000, true);
    let mut forged = credential.clone();
    forged.token = "0".repeat(64);
    let confirm_guard = draft
        .confirm(&ConfirmRequest::new(
            &forged,
            &world.confirmations,
            world.clock.now_ms(),
        ))
        .err()
        .map(|error| error.message())
        .unwrap_or_else(|| "（未拦截，伪造凭证也能保存——异常）".to_string());
    let workflow = draft
        .confirm(&ConfirmRequest::new(
            &credential,
            &world.confirmations,
            world.clock.now_ms(),
        ))
        .expect("确认后应生成 Workflow");
    let replay_guard = draft
        .confirm(&ConfirmRequest::new(
            &credential,
            &world.confirmations,
            world.clock.now_ms(),
        ))
        .err()
        .map(|error| error.message())
        .unwrap_or_else(|| "（未拦截，同一凭证可重复确认——异常）".to_string());

    let first_photo = first
        .output_of("s1", "image")
        .and_then(Value::as_resource)
        .cloned();
    // 换一张：用相册里最早的一张（与「最新」不同），证明运行不依赖硬编码照片。
    let second_photo = world.phone.get(0);
    let mut trace2 = Trace::new(
        "trace-m4-2",
        world.session.id(),
        format!("{intent_text}（用户换了一张照片）"),
        world.clock.now_ms(),
    );
    let second = {
        let inputs = RunInputs::new().set(
            "image",
            Value::Resource(second_photo.clone().expect("相册里应有照片")),
        );
        let instance = workflow
            .instantiate("run-m4-2", inputs)
            .expect("显式输入应通过校验");
        let mut ctx = RunContext {
            session_id: world.session.id().to_string(),
            principal: "workflow-instance:m4".to_string(),
            now_ms: world.clock.now_ms(),
            grants: &world.grants,
            autonomy: &world.autonomy,
            approver: &mut world.approver,
            executor: &world.executor,
            trace: &mut trace2,
        };
        instance.run(&mut ctx).expect("重跑应成功")
    };
    let draft2 = WorkflowDraft::extract(&trace2, &world.index, &ExtractionOptions::default());
    let wallpaper_after_second = world.desktop.wallpaper();

    let checks = evaluate_checks(
        &world,
        &plan,
        &first,
        &draft,
        &workflow,
        &second,
        &trace1,
        &trace2,
        &draft2,
        &confirm_guard,
        &replay_guard,
    );

    AcceptanceReport {
        intent: intent_text.to_string(),
        plan,
        first,
        draft,
        confirm_guard,
        workflow,
        first_photo,
        second_photo,
        second,
        wallpaper_after_second,
        trace1,
        trace2,
        draft2,
        autonomy: world.autonomy.levels().clone(),
        checks,
    }
}

pub fn run_acceptance_demo() -> AcceptanceReport {
    run_acceptance(DEFAULT_INTENT)
}

#[allow(clippy::too_many_arguments)]
fn evaluate_checks(
    world: &FakeWorld,
    plan: &Plan,
    first: &PlanExecution,
    draft: &WorkflowDraft,
    workflow: &Workflow,
    second: &RunOutcome,
    trace1: &Trace,
    trace2: &Trace,
    draft2: &WorkflowDraft,
    confirm_guard: &str,
    replay_guard: &str,
) -> Vec<Check> {
    let mut checks: Vec<Check> = Vec::new();

    // ① 能力检索：三段能力都来自索引，且计划顺序与意图一致。
    let capabilities = plan.capabilities();
    checks.push(Check::new(
        "能力检索命中三段能力",
        capabilities
            == vec![
                "kitx.gallery.latest-image@1".to_string(),
                "kitx.image.style-transfer@1".to_string(),
                "kitx.desktop.set-wallpaper@1".to_string(),
            ],
        format!("计划：{}", capabilities.join(" → ")),
    ));
    checks.push(Check::new(
        "检索查询有命中记录",
        plan.searches.iter().all(|(_, hits)| !hits.is_empty()),
        plan.searches
            .iter()
            .map(|(query, hits)| format!("{query}={}", hits.len()))
            .collect::<Vec<_>>()
            .join(", "),
    ));

    // ② 缺失实现：指出缺口并按审批安装到电脑。
    let installed = first.installs.iter().any(|package| {
        package.package_id == "kitx.styles.watercolor" && package.device_id == "pc-1"
    });
    checks.push(Check::new(
        "指出缺失实现并安装到电脑",
        installed,
        first
            .installs
            .iter()
            .map(|package| {
                format!(
                    "{}@{}@{}",
                    package.package_id, package.version, package.device_id
                )
            })
            .collect::<Vec<_>>()
            .join(", "),
    ));
    checks.push(Check::new(
        "缺失诊断列出被排除的候选",
        first.resolutions.iter().any(|(capability, summary)| {
            capability == "kitx.image.style-transfer@1" && summary.contains("缺失")
        }),
        first
            .resolutions
            .iter()
            .map(|(capability, summary)| format!("{capability}：{summary}"))
            .collect::<Vec<_>>()
            .join(" | "),
    ));

    // ③ 设备选择：模型必须落在电脑本地。
    let model_step = first
        .steps
        .iter()
        .find(|step| step.capability == "kitx.image.style-transfer@1");
    let model_local = model_step
        .and_then(|step| step.binding.model.as_ref())
        .map(|model| model.location == ModelLocation::Local && model.node_id == "pc-1")
        .unwrap_or(false);
    checks.push(Check::new(
        "选择设备：模型在电脑本地运行",
        model_local,
        model_step
            .and_then(|step| step.binding.model.as_ref())
            .map(|model| model.describe())
            .unwrap_or_else(|| "未绑定模型".to_string()),
    ));
    checks.push(Check::new(
        "手机只负责取照片、电脑负责模型与壁纸",
        first.steps.len() == 3
            && first.steps[0].binding.device_id == "phone-1"
            && first.steps[1].binding.device_id == "pc-1"
            && first.steps[2].binding.device_id == "pc-1",
        first
            .steps
            .iter()
            .map(|step| format!("{}@{}", step.capability, step.binding.device_id))
            .collect::<Vec<_>>()
            .join(", "),
    ));

    // ④ 审批：安装 + 读照片 + 写壁纸人工批准；本地模型调用自动放行并留痕。
    let manual = first.manual_approval_ids();
    let auto = first
        .approvals
        .iter()
        .filter(|decision| decision.auto)
        .count();
    checks.push(Check::new(
        "按策略申请安装与授权（人工审批 ≥3）",
        manual.len() >= 3,
        format!("人工审批 {} 次、自动决定 {} 次", manual.len(), auto),
    ));
    checks.push(Check::new(
        "ModelDecides 自动放行留有审计记录",
        auto >= 1
            && first
                .approvals
                .iter()
                .filter(|decision| decision.auto)
                .all(|decision| !decision.reason.is_empty()),
        first
            .approvals
            .iter()
            .filter(|decision| decision.auto)
            .map(|decision| decision.reason.clone())
            .collect::<Vec<_>>()
            .join("；"),
    ));

    // ⑤ Trace 覆盖。
    let approval_spans = trace1
        .spans
        .iter()
        .filter(|span| span.kind == crate::trace::SpanKind::Approval)
        .count();
    checks.push(Check::new(
        "Trace 记录三段能力与审批",
        trace1.capability_spans().len() == 3 && approval_spans > 0,
        format!(
            "{} 个 span / {} 个能力调用 / {} 个审批",
            trace1.spans.len(),
            trace1.capability_spans().len(),
            approval_spans
        ),
    ));

    // 首次运行是 Harness 的 PlanExecution，尚无 Workflow 的 select 节点可执行；
    // select 决策在草稿提炼阶段落地（NodeRole::Select + LatestMedia 默认选择器 + 守卫）。
    // 检查目标仍是“首跑没有跳过节点”：Trace 无 Skipped，且草稿明确记录选择器。
    let draft_select_nodes = draft
        .nodes
        .iter()
        .filter(|node| matches!(node.role, NodeRole::Select { .. }))
        .count();
    let draft_latest_photo = draft.inputs.iter().any(|input| {
        input.name == "image" && matches!(input.default_selector, Selector::LatestMedia { .. })
    });
    checks.push(Check::new(
        "Trace 记录 select 决策而非「跳过节点」",
        draft_select_nodes >= 1
            && draft_latest_photo
            && trace1
                .spans
                .iter()
                .all(|span| span.status != crate::trace::SpanStatus::Skipped),
        format!(
            "草稿 select 节点 {} 个 / photo 默认选择器 {}；Skipped span {} 个",
            draft_select_nodes,
            draft_latest_photo,
            trace1
                .spans
                .iter()
                .filter(|span| span.status == crate::trace::SpanStatus::Skipped)
                .count()
        ),
    ));

    // ⑥ 草稿结构。
    let selector_input = draft
        .inputs
        .iter()
        .find(|input| input.name == "image" && input.produced_by.is_some());
    let named_selector = selector_input
        .map(|input| &input.default_selector)
        .map(|selector| matches!(selector, Selector::LatestMedia { .. }))
        .unwrap_or(false);
    checks.push(Check::new(
        "草稿把「最新照片」提炼为输入与默认选择器",
        draft.nodes.len() == 3
            && named_selector
            && draft
                .nodes
                .iter()
                .any(|node| matches!(node.role, NodeRole::Select { .. })),
        format!(
            "节点 {}，输入 {}",
            draft.nodes.len(),
            draft
                .inputs
                .iter()
                .map(|input| format!("{}:{}", input.name, input.ty))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    ));
    checks.push(Check::new(
        "敏感 / 非确定性 / 副作用被显式标注",
        draft
            .review
            .iter()
            .any(|item| item.kind == ReviewKind::SensitiveInput)
            && draft
                .review
                .iter()
                .any(|item| item.kind == ReviewKind::NondeterministicStep)
            && draft
                .review
                .iter()
                .any(|item| item.kind == ReviewKind::SideEffect),
        draft
            .review
            .iter()
            .map(|item| item.kind.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    ));
    checks.push(Check::new(
        "草稿没有阻塞诊断",
        !draft.is_blocking(),
        format!("诊断 {} 条", draft.diagnostics.len()),
    ));
    checks.push(Check::new(
        "照片输入标记为个人数据",
        draft
            .inputs
            .iter()
            .filter(|input| input.name == "image")
            .all(|input| input.sensitivity == Sensitivity::PersonalData)
            && !draft
                .inputs
                .iter()
                .filter(|input| input.name == "image")
                .collect::<Vec<_>>()
                .is_empty(),
        format!("脱敏 {} 处", draft.stats.redactions),
    ));

    // ⑦ 确认守卫（可审计确认）与锁定。
    checks.push(Check::new(
        "伪造确认凭证不能保存为 Workflow",
        confirm_guard.contains("确认凭证被拒绝"),
        format!("伪造 token 被拒绝：{confirm_guard}"),
    ));
    checks.push(Check::new(
        "同一确认凭证不能重放",
        replay_guard.contains("确认凭证被拒绝"),
        format!("重放被拒绝：{replay_guard}"),
    ));
    checks.push(Check::new(
        "确认事实可审计（确认人 / 时间 / 凭证 id / 草稿）",
        workflow.approval.principal() == "user:local"
            && workflow.approval.draft_id() == draft.draft_id
            && !workflow.approval.confirmation_id().is_empty()
            && workflow.approval.approved_at_ms() > 0,
        format!(
            "{} by {}（草稿 {}，scope {}，确认时间 {}）",
            workflow.approval.confirmation_id(),
            workflow.approval.principal(),
            workflow.approval.draft_id(),
            workflow.approval.scope(),
            workflow.approval.approved_at_ms()
        ),
    ));
    checks.push(Check::new(
        "只签发了一张确认凭证",
        world.confirmations.issued_count() == 1,
        format!("已签发 {} 张", world.confirmations.issued_count()),
    ));
    checks.push(Check::new(
        "确认后工作流锁定绑定（Pinned）",
        workflow.policy == BindingPolicy::Pinned
            && workflow
                .nodes
                .iter()
                .all(|node| node.binding.capability == node.capability),
        format!(
            "策略 {}，节点 {}",
            workflow.policy.as_str(),
            workflow.nodes.len()
        ),
    ));

    // ⑧ 重跑：换照片、select 走 if_true、核对模型位置与权限复用。
    let first_photo_digest = first
        .output_of("s1", "image")
        .and_then(Value::as_resource)
        .map(|resource| resource.digest.clone());
    let second_input_digest = world.phone.get(0).map(|photo| photo.digest);
    checks.push(Check::new(
        "换一张照片（不复用同一张）",
        first_photo_digest.is_some()
            && second_input_digest.is_some()
            && first_photo_digest != second_input_digest,
        format!(
            "首次 {} / 重跑 {}",
            first_photo_digest.clone().unwrap_or_default(),
            second_input_digest.clone().unwrap_or_default()
        ),
    ));
    checks.push(Check::new(
        "重跑走 select.if_true 且守卫跳过取数节点",
        second.selected == vec![("n1".to_string(), "if_true".to_string())]
            && second.not_executed == vec!["n1".to_string()],
        format!(
            "select：{:?}；未执行（skip 事实）：{:?}",
            second.selected, second.not_executed
        ),
    ));
    checks.push(Check::new(
        "重跑核对模型位置",
        second
            .checks
            .model
            .as_ref()
            .map(|model| model.matched && model.location == ModelLocation::Local)
            .unwrap_or(false),
        second
            .checks
            .model
            .as_ref()
            .map(|model| {
                format!(
                    "{} @ {}（{}）",
                    model.model_id,
                    model.device_id,
                    model.location.as_str()
                )
            })
            .unwrap_or_else(|| "未执行模型步骤".to_string()),
    ));
    checks.push(Check::new(
        "重跑权限复用、无重复人工审批",
        second.checks.manual_approvals.is_empty()
            && !second.checks.permissions.is_empty()
            && second
                .checks
                .permissions
                .iter()
                .all(|permission| matches!(permission.status, crate::traits::GrantStatus::Granted)),
        format!(
            "权限检查 {} 条，人工审批 {}",
            second.checks.permissions.len(),
            second.checks.manual_approvals.len()
        ),
    ));
    let bindings_match = second.checks.bindings_verified
        && workflow.nodes.iter().all(|node| {
            first
                .steps
                .iter()
                .find(|step| step.capability == format!("{}@{}", node.capability, node.major))
                .map(|step| step.binding.same_implementation(&node.binding))
                .unwrap_or(false)
        });
    checks.push(Check::new(
        "重跑核对实际绑定与首次一致",
        bindings_match,
        second.checks.binding_notes.join("；"),
    ));

    // ⑨ 重跑输出确实落到桌面，且来自新的照片。
    // 正式合约的 set-wallpaper 响应只有 applied: Bool；最终图取自重跑 Trace 的 style-transfer 输出。
    let styled_image = trace2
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
        .cloned();
    let wallpaper_matches_output = styled_image
        .as_ref()
        .map(|image| {
            world
                .desktop
                .wallpaper()
                .map(|wallpaper| wallpaper.digest == image.digest)
                .unwrap_or(false)
        })
        .unwrap_or(false);
    let applied_output = second.output("applied") == Some(&Value::Bool(true));
    checks.push(Check::new(
        "重跑输出设为桌面壁纸（实际落盘状态一致）",
        wallpaper_matches_output && applied_output,
        "壁纸已更新为重跑样式图；applied=true",
    ));

    // ⑩ 经验沉淀闭环：重跑 Trace 还能再提炼。
    let expected_chain: Vec<String> = workflow
        .nodes
        .iter()
        .filter(|node| !matches!(node.role, NodeRole::Select { .. }))
        .map(|node| node.capability.clone())
        .collect();
    let actual_chain: Vec<String> = draft2
        .nodes
        .iter()
        .map(|node| node.capability.clone())
        .collect();
    checks.push(Check::new(
        "重跑 Trace 可再次提炼出同样的能力链",
        !expected_chain.is_empty() && expected_chain == actual_chain,
        format!("期望 {:?}，实际 {:?}", expected_chain, actual_chain),
    ));
    checks.push(Check::new(
        "重跑 Trace 不含阻塞诊断",
        !draft2.is_blocking()
            && !draft2
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == DiagnosticCode::EmptyDraft),
        format!("诊断 {} 条", draft2.diagnostics.len()),
    ));

    checks
}

/// 供测试引用：演示世界里的水彩安装包（用于断言安装目标设备）。
pub fn watercolor_offer(world: &FakeWorld) -> Option<PackageOffer> {
    world
        .registry
        .offers("kitx.image.style-transfer", 1)
        .into_iter()
        .next()
}

/// 供测试引用：审批决策列表。
pub fn approval_ids(decisions: &[ApprovalDecision]) -> Vec<String> {
    decisions
        .iter()
        .map(|decision| decision.approval_id.clone())
        .collect()
}
