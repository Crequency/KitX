//! Agent Runtime 的 fake model / fake capability 测试（本轮未运行，交由集成 owner 排期）。

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use kitx_kernel::{Effects, Principal};
use kitx_standard::json::JsonValue;

use super::*;
use crate::approval::ApprovalScope;
use crate::autonomy::{AutonomyAdvice, AutonomyJudgment};
use crate::capability::{
    CapabilitySchema, GrantOutcome, InstallOutcome, ToolFailure, ToolOutcome, ToolStatus,
};
use crate::model::{LocationEvidence, LocationEvidenceSource, ModelLocality};

// ---------------------------------------------------------------------------
// 测试替身
// ---------------------------------------------------------------------------

struct FakeClock {
    now: Rc<Cell<u64>>,
}

impl Clock for FakeClock {
    fn now_unix_ms(&self) -> u64 {
        self.now.get()
    }
}

struct FakeModel {
    turns: Rc<RefCell<VecDeque<ModelTurn>>>,
    autonomy: Rc<RefCell<VecDeque<AutonomyJudgment>>>,
    prompts: Rc<RefCell<Vec<(ModelPurpose, usize, usize)>>>,
    clock: Rc<Cell<u64>>,
    advance_ms: u64,
}

impl FakeModel {
    fn new(turns: Vec<ModelTurn>) -> Self {
        Self {
            turns: Rc::new(RefCell::new(VecDeque::from(turns))),
            autonomy: Rc::new(RefCell::new(VecDeque::new())),
            prompts: Rc::new(RefCell::new(Vec::new())),
            clock: Rc::new(Cell::new(1_000)),
            advance_ms: 0,
        }
    }

    fn with_autonomy(mut self, advice: AutonomyAdvice, rationale: &str) -> Self {
        self.autonomy
            .borrow_mut()
            .push_back(AutonomyJudgment::new(advice, rationale));
        self
    }

    fn advancing(mut self, clock: Rc<Cell<u64>>, advance_ms: u64) -> Self {
        self.clock = clock;
        self.advance_ms = advance_ms;
        self
    }
}

impl ModelClient for FakeModel {
    fn respond(&mut self, request: ModelRequest<'_>) -> AgentResult<ModelTurn> {
        self.prompts.borrow_mut().push((
            request.purpose,
            request.cards.len(),
            request.transcript.len(),
        ));
        if self.advance_ms > 0 {
            self.clock.set(self.clock.get() + self.advance_ms);
        }
        self.turns
            .borrow_mut()
            .pop_front()
            .ok_or_else(|| AgentError::model_failed("fake model 的脚本已用尽"))
    }

    fn decide_autonomy(&mut self, _request: AutonomyRequest<'_>) -> AgentResult<AutonomyJudgment> {
        Ok(self
            .autonomy
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(AutonomyJudgment::ask_user))
    }
}

struct FakeIndex {
    cards: Vec<CapabilityCard>,
    schemas: Vec<CapabilitySchema>,
    searches: Rc<RefCell<Vec<String>>>,
}

impl FakeIndex {
    fn new() -> Self {
        Self {
            cards: sample_cards(),
            schemas: sample_schemas(),
            searches: Rc::new(RefCell::new(Vec::new())),
        }
    }

    fn without_schema(mut self, capability: &CapabilityRef) -> Self {
        self.schemas
            .retain(|schema| schema.capability != *capability);
        self
    }
}

impl CapabilityIndex for FakeIndex {
    fn search(&mut self, query: &CapabilityQuery) -> AgentResult<Vec<CapabilityCard>> {
        self.searches.borrow_mut().push(query.text.clone());
        Ok(self.cards.clone())
    }

    fn describe(&mut self, capability: &CapabilityRef) -> AgentResult<Option<CapabilitySchema>> {
        Ok(self
            .schemas
            .iter()
            .find(|schema| schema.capability == *capability)
            .cloned())
    }
}

struct FakeTools {
    calls: Rc<RefCell<Vec<ToolCall>>>,
    outcomes: Rc<RefCell<VecDeque<ToolOutcome>>>,
}

impl FakeTools {
    fn new() -> Self {
        Self {
            calls: Rc::new(RefCell::new(Vec::new())),
            outcomes: Rc::new(RefCell::new(VecDeque::new())),
        }
    }
}

impl ToolInvoker for FakeTools {
    fn invoke(&mut self, call: &ToolCall) -> AgentResult<ToolOutcome> {
        self.calls.borrow_mut().push(call.clone());
        if let Some(outcome) = self.outcomes.borrow_mut().pop_front() {
            return Ok(outcome);
        }
        Ok(ToolOutcome::succeeded(
            format!("inv-{}", self.calls.borrow().len()),
            JsonValue::Object(vec![(
                "image".to_string(),
                JsonValue::string("blob://watercolor"),
            )]),
            Some(crate::capability::ToolBinding {
                provider_id: "example.watercolor".to_string(),
                provider_version: "1.0.0".to_string(),
                node: "pc-node".to_string(),
                contract_digest: "sha256:demo".to_string(),
            }),
            3,
        ))
    }
}

struct ClearBaseline;

impl BaselineGuard for ClearBaseline {
    fn check(&self, _action: &ActionRequest) -> crate::baseline::BaselineReport {
        crate::baseline::BaselineReport::clear()
    }
}

struct BrokenSignature;

impl BaselineGuard for BrokenSignature {
    fn check(&self, _action: &ActionRequest) -> crate::baseline::BaselineReport {
        use crate::baseline::BaselineCheck;
        crate::baseline::BaselineReport {
            signature: BaselineCheck::Fail,
            source_revocation: BaselineCheck::Pass,
            platform: BaselineCheck::Pass,
            permissions: BaselineCheck::Pass,
            notes: vec!["示例：签名无效".to_string()],
        }
    }
}

struct FakeHost {
    installs: Rc<RefCell<Vec<InstallRequest>>>,
    grants: Rc<RefCell<Vec<GrantRequest>>>,
    grant_approvals: Rc<RefCell<Vec<GrantApproval>>>,
}

impl FakeHost {
    fn new() -> Self {
        Self {
            installs: Rc::new(RefCell::new(Vec::new())),
            grants: Rc::new(RefCell::new(Vec::new())),
            grant_approvals: Rc::new(RefCell::new(Vec::new())),
        }
    }
}

impl HostBridge for FakeHost {
    fn install_provider(&mut self, request: &InstallRequest) -> AgentResult<InstallOutcome> {
        self.installs.borrow_mut().push(request.clone());
        Ok(InstallOutcome::installed(request.provider_id.clone()))
    }

    fn request_grant(
        &mut self,
        request: &GrantRequest,
        approval: &GrantApproval,
    ) -> AgentResult<GrantOutcome> {
        assert!(
            approval.matches(request),
            "fake host must receive a matching approval proof"
        );
        assert_eq!(approval.scope(), crate::approval::ApprovalScope::Once);
        self.grants.borrow_mut().push(request.clone());
        self.grant_approvals.borrow_mut().push(approval.clone());
        Ok(GrantOutcome::new("grant-demo-1"))
    }
}

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn gallery_capability() -> CapabilityRef {
    CapabilityRef::new("kitx.gallery.latestImage", 1)
}

fn wallpaper_capability() -> CapabilityRef {
    CapabilityRef::new("kitx.desktop.setWallpaper", 1)
}

fn style_capability() -> CapabilityRef {
    CapabilityRef::new("kitx.image.styleTransfer", 1)
}

fn notes_capability() -> CapabilityRef {
    CapabilityRef::new("kitx.notes.append", 1)
}

fn sample_cards() -> Vec<CapabilityCard> {
    vec![
        CapabilityCard::new(gallery_capability(), "读取手机最新照片")
            .with_effects(vec!["reads".to_string()])
            .with_node("phone-node"),
        CapabilityCard::new(style_capability(), "图片风格转换（本地模型）")
            .with_effects(vec!["pure".to_string()])
            .with_node("pc-node"),
        CapabilityCard::new(wallpaper_capability(), "设置桌面壁纸")
            .with_effects(vec!["writes".to_string()])
            .with_node("pc-node")
            .with_requires_approval(true),
        CapabilityCard::new(notes_capability(), "追加一条便签")
            .with_effects(vec!["writes".to_string()])
            .with_node("pc-node"),
    ]
}

fn sample_schemas() -> Vec<CapabilitySchema> {
    vec![
        CapabilitySchema::new(
            gallery_capability(),
            Effects::Reads,
            JsonValue::Null,
            JsonValue::Null,
        ),
        CapabilitySchema::new(
            style_capability(),
            Effects::Pure,
            JsonValue::Null,
            JsonValue::Null,
        ),
        CapabilitySchema::new(
            wallpaper_capability(),
            Effects::Writes,
            JsonValue::Null,
            JsonValue::Null,
        )
        .with_requires_approval(true),
        CapabilitySchema::new(
            notes_capability(),
            Effects::Writes,
            JsonValue::Null,
            JsonValue::Null,
        ),
    ]
}

fn agent_principal() -> Principal {
    Principal::agent_session("as-1").with_on_behalf_of(Principal::local_user("u-1"))
}

fn goal() -> Goal {
    Goal::new(
        "goal-1",
        "把手机最新照片用电脑本地模型处理成水彩画，设为电脑壁纸",
        agent_principal(),
    )
}

fn local_turn(decision: ModelDecision) -> ModelTurn {
    ModelTurn::new(
        decision,
        ModelLocation::new("gw-local", "pc-node", "qwen3-8b-local", true),
    )
    .with_evidence(local_evidence())
}

fn local_evidence() -> LocationEvidence {
    LocationEvidence {
        source: LocationEvidenceSource::Execution,
        gateway: Some("gw-local".to_string()),
        node: Some("pc-node".to_string()),
        provider: Some("p-local".to_string()),
        model: Some("qwen3-8b-local".to_string()),
        locality: Some(ModelLocality::Local),
        binding_source: None,
        binding_digest: Some("sha256:demo".to_string()),
        call_id: Some("call-demo-1".to_string()),
    }
}

fn finish() -> ModelTurn {
    local_turn(ModelDecision::Finish {
        summary: "水彩画已生成并设为壁纸".to_string(),
        result: JsonValue::Object(vec![(
            "wallpaper".to_string(),
            JsonValue::string("blob://watercolor"),
        )]),
    })
}

fn call(capability: CapabilityRef) -> ModelTurn {
    call_with_input(capability, JsonValue::Null)
}

fn call_with_input(capability: CapabilityRef, input: JsonValue) -> ModelTurn {
    local_turn(ModelDecision::CallTool {
        capability: capability.id.clone(),
        major: capability.major,
        input,
        reason: "按计划执行该步骤".to_string(),
    })
}

fn grant_request() -> GrantRequest {
    GrantRequest::new(
        agent_principal(),
        vec!["kitx.gallery.latestImage@1".to_string()],
        "读取手机最新照片",
    )
    .with_resources(vec!["kitx-fs://phone/photos/**".to_string()])
}

fn grant_turn() -> ModelTurn {
    local_turn(ModelDecision::RequestGrant {
        request: grant_request(),
        reason: "需要读取手机照片".to_string(),
    })
}

fn install_turn() -> ModelTurn {
    local_turn(ModelDecision::RequestInstall {
        request: InstallRequest::new("example.watercolor", "缺失水彩风格能力"),
        gap: None,
        reason: "需要安装本地水彩 Provider".to_string(),
    })
}

struct Harness {
    runtime: AgentRuntime,
    remaining_turns: Rc<RefCell<VecDeque<ModelTurn>>>,
    index_searches: Rc<RefCell<Vec<String>>>,
    tool_calls: Rc<RefCell<Vec<ToolCall>>>,
    installs: Rc<RefCell<Vec<InstallRequest>>>,
    grants: Rc<RefCell<Vec<GrantRequest>>>,
    grant_approvals: Rc<RefCell<Vec<GrantApproval>>>,
}

fn harness(
    policy: AutonomyPolicy,
    limits: RunLimits,
    mut model: FakeModel,
    index: FakeIndex,
    tools: FakeTools,
    host: FakeHost,
    clock: Rc<Cell<u64>>,
) -> Harness {
    model.clock = clock.clone();
    let remaining_turns = model.turns.clone();
    let index_searches = index.searches.clone();
    let tool_calls = tools.calls.clone();
    let installs = host.installs.clone();
    let grants = host.grants.clone();
    let grant_approvals = host.grant_approvals.clone();
    let config = AgentRuntimeConfig::new(
        "tr-01JB8Q0000000000000000000",
        Box::new(model),
        Box::new(index),
        Box::new(tools),
        Box::new(ClearBaseline),
        Box::new(host),
    )
    .with_policy(policy)
    .with_limits(limits)
    .with_clock(Box::new(FakeClock { now: clock }));
    let runtime = AgentRuntime::new(config);
    Harness {
        runtime,
        remaining_turns,
        index_searches,
        tool_calls,
        installs,
        grants,
        grant_approvals,
    }
}

fn events_of(runtime: &AgentRuntime, kind: &str) -> usize {
    runtime
        .trace()
        .events()
        .iter()
        .filter(|event| event.kind.kind_str() == kind)
        .count()
}

fn has_event(runtime: &AgentRuntime, kind: &str) -> bool {
    events_of(runtime, kind) > 0
}

// ---------------------------------------------------------------------------
// 场景
// ---------------------------------------------------------------------------

#[test]
fn read_only_call_runs_to_completion_and_records_the_model_location() {
    let policy =
        AutonomyPolicy::new().with_level(ActionClass::ReadOnlyTool, AutonomyLevel::ModelDecides);
    let model = FakeModel::new(vec![call(gallery_capability()), finish()])
        .with_autonomy(AutonomyAdvice::Proceed, "只读照片，无副作用");
    let mut h = harness(
        policy,
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::Completed);
    let result = outcome.result.expect("result");
    let location = result.model_location.expect("model location");
    assert_eq!(location.node, "pc-node");
    assert!(location.local);
    assert_eq!(location.effective_locality(), "local");
    assert_eq!(
        location.evidence.as_ref().map(|evidence| evidence.source),
        Some(LocationEvidenceSource::Execution)
    );
    assert!(has_event(&h.runtime, "policy_evaluated"));
    assert!(has_event(&h.runtime, "tool_call_started"));
    assert!(has_event(&h.runtime, "tool_call_finished"));
    assert!(has_event(&h.runtime, "run_finished"));
}

#[test]
fn side_effect_call_suspends_for_approval_then_resumes() {
    let model = FakeModel::new(vec![call(wallpaper_capability()), finish()]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::AwaitingApproval);
    let approval = outcome.approval.expect("approval request");
    assert_eq!(approval.action.class, ActionClass::SideEffectTool);
    let outcome = h
        .runtime
        .resolve_approval(&approval.approval_id, ApprovalResolution::approved_once())
        .expect("resume");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert_eq!(events_of(&h.runtime, "approval_requested"), 1);
    assert_eq!(events_of(&h.runtime, "approval_resolved"), 1);
}

#[test]
fn wrong_approval_id_is_rejected_and_keeps_the_pending_request() {
    let model = FakeModel::new(vec![call(wallpaper_capability()), finish()]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    let approval = outcome.approval.expect("approval request");
    let error = h
        .runtime
        .resolve_approval("apr-9999", ApprovalResolution::approved_once())
        .expect_err("unknown approval must be rejected");
    assert_eq!(error.code, crate::error::AgentErrorCode::UnknownApproval);
    assert_eq!(
        h.runtime
            .pending_approval()
            .map(|pending| pending.approval_id.as_str()),
        Some(approval.approval_id.as_str())
    );
    let outcome = h
        .runtime
        .resolve_approval(&approval.approval_id, ApprovalResolution::approved_once())
        .expect("resume with the real id");
    assert_eq!(outcome.status, RunStatus::Completed);
}

#[test]
fn denial_returns_to_planning_and_the_model_can_finish_gracefully() {
    let model = FakeModel::new(vec![call(wallpaper_capability()), finish()]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    let approval = outcome.approval.expect("approval request");
    let outcome = h
        .runtime
        .resolve_approval(
            &approval.approval_id,
            ApprovalResolution::denied("这次不要改壁纸"),
        )
        .expect("resume");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert!(h.tool_calls.borrow().is_empty());
    assert!(has_event(&h.runtime, "approval_resolved"));
}

#[test]
fn session_scope_approval_is_reused_for_the_same_action() {
    let model = FakeModel::new(vec![
        call(wallpaper_capability()),
        call(wallpaper_capability()),
        finish(),
    ]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    let approval = outcome.approval.expect("approval request");
    let approved_key = approval.action.key();
    let outcome = h
        .runtime
        .resolve_approval(
            &approval.approval_id,
            ApprovalResolution::approved_for_session(),
        )
        .expect("resume");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert_eq!(events_of(&h.runtime, "approval_requested"), 1);
    assert_eq!(h.tool_calls.borrow().len(), 2);
    assert_eq!(
        h.runtime.approval_memory().allows(&approved_key),
        Some(ApprovalScope::Session)
    );
}

#[test]
fn changed_input_does_not_reuse_the_previous_approval() {
    let model = FakeModel::new(vec![
        call_with_input(wallpaper_capability(), JsonValue::string("blob://a")),
        call_with_input(wallpaper_capability(), JsonValue::string("blob://b")),
        finish(),
    ]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    let approval = outcome.approval.expect("approval request");
    let outcome = h
        .runtime
        .resolve_approval(
            &approval.approval_id,
            ApprovalResolution::approved_for_session(),
        )
        .expect("resume");
    // 输入不同 → 审批键不同 → 必须重新问，不得沿用上一次的 Session 批准。
    assert_eq!(outcome.status, RunStatus::AwaitingApproval);
    assert_eq!(events_of(&h.runtime, "approval_requested"), 2);
    assert_eq!(h.tool_calls.borrow().len(), 1);
    let second = outcome.approval.expect("second approval");
    let outcome = h
        .runtime
        .resolve_approval(&second.approval_id, ApprovalResolution::approved_once())
        .expect("resume second");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert_eq!(h.tool_calls.borrow().len(), 2);
}

#[test]
fn grant_with_a_spoofed_on_behalf_of_subject_is_rejected() {
    let mut subject = agent_principal();
    subject.on_behalf_of = Some(Box::new(Principal::local_user("admin")));
    let request = GrantRequest::new(
        subject,
        vec!["kitx.gallery.latestImage@1".to_string()],
        "越权申请",
    );
    let model = FakeModel::new(vec![local_turn(ModelDecision::RequestGrant {
        request,
        reason: "越权".to_string(),
    })]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::Failed);
    assert!(h.grants.borrow().is_empty());
}

#[test]
fn slow_model_finish_is_still_timed_out() {
    let clock = Rc::new(Cell::new(1_000));
    let model = FakeModel::new(vec![finish()]).advancing(clock.clone(), 5_000);
    let limits = RunLimits {
        max_wall_ms: 1_000,
        ..RunLimits::default()
    };
    let mut h = harness(
        AutonomyPolicy::new(),
        limits,
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        clock,
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::TimedOut);
    assert_eq!(outcome.limit, Some(LimitKind::WallClock));
}

#[test]
fn installing_a_missing_provider_goes_through_host_after_approval() {
    let decision = ModelDecision::RequestInstall {
        request: InstallRequest::new("example.watercolor", "缺失水彩风格能力"),
        gap: Some(CapabilityGap::new(
            "kitx.image.styleTransfer@1",
            "本机没有水彩模型 Provider",
        )),
        reason: "需要安装本地水彩风格 Provider".to_string(),
    };
    let model = FakeModel::new(vec![local_turn(decision), finish()]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::AwaitingApproval);
    assert!(has_event(&h.runtime, "capability_gap"));
    let approval = outcome.approval.expect("approval request");
    let outcome = h
        .runtime
        .resolve_approval(&approval.approval_id, ApprovalResolution::approved_once())
        .expect("resume");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert_eq!(h.installs.borrow().len(), 1);
    assert!(has_event(&h.runtime, "host_action_requested"));
    assert!(has_event(&h.runtime, "host_action_result"));
}

#[test]
fn grant_requests_are_issued_by_the_host_not_the_agent() {
    let request = GrantRequest::new(
        agent_principal(),
        vec!["kitx.gallery.latestImage@1".to_string()],
        "读取手机最新照片",
    )
    .with_resources(vec!["kitx-fs://phone/photos/**".to_string()]);
    let decision = ModelDecision::RequestGrant {
        request: request.clone(),
        reason: "需要读取手机照片".to_string(),
    };
    let model = FakeModel::new(vec![local_turn(decision), finish()]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    let approval = outcome.approval.expect("approval request");
    let outcome = h
        .runtime
        .resolve_approval(&approval.approval_id, ApprovalResolution::approved_once())
        .expect("resume");
    assert_eq!(outcome.status, RunStatus::Completed);
    let grants = h.grants.borrow();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].subject, agent_principal());
    assert!(grants[0].to_json().lookup("issuer").is_none());
    let approvals = h.grant_approvals.borrow();
    assert_eq!(approvals.len(), 1);
    assert!(approvals[0].matches(&request));
    assert_eq!(approvals[0].approved_for(), &agent_principal());
    assert_eq!(approvals[0].scope(), ApprovalScope::Once);
    assert!(h.runtime.approval_memory().is_empty());
}

#[test]
fn grant_is_always_asked_even_when_policy_is_model_decides() {
    let policy =
        AutonomyPolicy::new().with_level(ActionClass::GrantRequest, AutonomyLevel::ModelDecides);
    let model = FakeModel::new(vec![grant_turn(), finish()])
        .with_autonomy(AutonomyAdvice::Proceed, "模型认为可以授权");
    let autonomy = model.autonomy.clone();
    let mut h = harness(
        policy,
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::AwaitingApproval);
    let approval = outcome.approval.expect("approval request");
    assert_eq!(approval.action.class, ActionClass::GrantRequest);
    assert!(!approval.action.requires_approval);
    assert!(approval.reason.contains("逐次"));
    assert!(h.grants.borrow().is_empty());
    // ModelDecides 不应被调用：autonomy 队列未被消费。
    assert_eq!(autonomy.borrow().len(), 1);
}

#[test]
fn grant_approval_scope_is_forced_once_and_not_remembered() {
    let model = FakeModel::new(vec![grant_turn(), finish()]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    let approval = outcome.approval.expect("approval request");
    let outcome = h
        .runtime
        .resolve_approval(&approval.approval_id, ApprovalResolution::approved_always())
        .expect("resume");
    assert_eq!(outcome.status, RunStatus::Completed);
    let approvals = h.grant_approvals.borrow();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].scope(), ApprovalScope::Once);
    assert!(approvals[0].matches(&grant_request()));
    drop(approvals);
    assert!(h.runtime.approval_memory().is_empty());
}

#[test]
fn a_second_grant_is_asked_again_despite_a_session_approval() {
    let model = FakeModel::new(vec![grant_turn(), grant_turn(), finish()]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    let first = outcome.approval.expect("first approval request");
    let outcome = h
        .runtime
        .resolve_approval(
            &first.approval_id,
            ApprovalResolution::approved_for_session(),
        )
        .expect("resume first");
    assert_eq!(outcome.status, RunStatus::AwaitingApproval);
    assert_eq!(events_of(&h.runtime, "approval_requested"), 2);
    assert_eq!(h.grants.borrow().len(), 1);
    assert!(h.runtime.approval_memory().is_empty());
    let second = outcome.approval.expect("second approval request");
    let outcome = h
        .runtime
        .resolve_approval(&second.approval_id, ApprovalResolution::approved_once())
        .expect("resume second");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert_eq!(h.grants.borrow().len(), 2);
    assert_eq!(h.grant_approvals.borrow().len(), 2);
}

#[test]
fn denied_grant_never_reaches_the_host_and_terminates() {
    let model = FakeModel::new(vec![grant_turn(), finish()]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    let approval = outcome.approval.expect("approval request");
    let outcome = h
        .runtime
        .resolve_approval(
            &approval.approval_id,
            ApprovalResolution::denied("不给授权"),
        )
        .expect("resume");
    assert_eq!(outcome.status, RunStatus::BlockedByPolicy);
    assert_eq!(
        outcome.blocked.expect("blocked").source,
        PolicySource::UserDenial
    );
    assert!(h.grants.borrow().is_empty());
    assert!(h.grant_approvals.borrow().is_empty());
    assert!(!has_event(&h.runtime, "host_action_requested"));
}

#[test]
fn forbidden_grant_is_blocked_before_an_approval_card() {
    let policy =
        AutonomyPolicy::new().with_level(ActionClass::GrantRequest, AutonomyLevel::Forbidden);
    let model = FakeModel::new(vec![grant_turn()]);
    let mut h = harness(
        policy,
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::BlockedByPolicy);
    assert_eq!(events_of(&h.runtime, "approval_requested"), 0);
    assert!(h.grants.borrow().is_empty());
}

#[test]
fn provider_install_model_decides_still_proceeds_without_grant_gate() {
    let policy =
        AutonomyPolicy::new().with_level(ActionClass::ProviderInstall, AutonomyLevel::ModelDecides);
    let model = FakeModel::new(vec![install_turn(), finish()])
        .with_autonomy(AutonomyAdvice::Proceed, "官方来源，允许安装");
    let mut h = harness(
        policy,
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert_eq!(h.installs.borrow().len(), 1);
    assert_eq!(events_of(&h.runtime, "approval_requested"), 0);
}

#[test]
fn forbidden_install_is_blocked_before_any_host_action() {
    let policy =
        AutonomyPolicy::new().with_level(ActionClass::ProviderInstall, AutonomyLevel::Forbidden);
    let decision = ModelDecision::RequestInstall {
        request: InstallRequest::new("example.watercolor", "缺失水彩风格能力"),
        gap: None,
        reason: "尝试安装".to_string(),
    };
    let model = FakeModel::new(vec![local_turn(decision)]);
    let mut h = harness(
        policy,
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::BlockedByPolicy);
    assert_eq!(
        outcome.blocked.expect("blocked info").source,
        PolicySource::Policy
    );
    assert!(h.installs.borrow().is_empty());
}

#[test]
fn signature_failures_are_blocked_by_the_system_baseline() {
    let decision = ModelDecision::RequestInstall {
        request: InstallRequest::new("example.watercolor", "缺失水彩风格能力"),
        gap: None,
        reason: "尝试安装".to_string(),
    };
    let model = FakeModel::new(vec![local_turn(decision)]);
    let index = FakeIndex::new();
    let tools = FakeTools::new();
    let host = FakeHost::new();
    let installs = host.installs.clone();
    let config = AgentRuntimeConfig::new(
        "tr-01JB8Q0000000000000000000",
        Box::new(model),
        Box::new(index),
        Box::new(tools),
        Box::new(BrokenSignature),
        Box::new(host),
    )
    .with_clock(Box::new(FakeClock {
        now: Rc::new(Cell::new(1_000)),
    }));
    let mut runtime = AgentRuntime::new(config);
    let outcome = runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::BlockedByPolicy);
    assert_eq!(
        outcome.blocked.expect("blocked").source,
        PolicySource::Baseline
    );
    assert!(installs.borrow().is_empty());
}

#[test]
fn baseline_is_rechecked_after_the_approval_wait() {
    struct FlipBaseline {
        calls: Cell<u32>,
    }
    impl BaselineGuard for FlipBaseline {
        fn check(&self, _action: &ActionRequest) -> crate::baseline::BaselineReport {
            use crate::baseline::BaselineCheck;
            let calls = self.calls.get();
            self.calls.set(calls + 1);
            if calls == 0 {
                crate::baseline::BaselineReport::clear()
            } else {
                crate::baseline::BaselineReport {
                    signature: BaselineCheck::Fail,
                    source_revocation: BaselineCheck::Pass,
                    platform: BaselineCheck::Pass,
                    permissions: BaselineCheck::Pass,
                    notes: vec!["审批等待期间签名被吊销".to_string()],
                }
            }
        }
    }

    let model = FakeModel::new(vec![call(wallpaper_capability()), finish()]);
    let index = FakeIndex::new();
    let tools = FakeTools::new();
    let calls = tools.calls.clone();
    let host = FakeHost::new();
    let config = AgentRuntimeConfig::new(
        "tr-01JB8Q0000000000000000000",
        Box::new(model),
        Box::new(index),
        Box::new(tools),
        Box::new(FlipBaseline {
            calls: Cell::new(0),
        }),
        Box::new(host),
    )
    .with_clock(Box::new(FakeClock {
        now: Rc::new(Cell::new(1_000)),
    }));
    let mut runtime = AgentRuntime::new(config);
    let outcome = runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::AwaitingApproval);
    let approval = outcome.approval.expect("approval request");
    let outcome = runtime
        .resolve_approval(&approval.approval_id, ApprovalResolution::approved_once())
        .expect("resume");
    assert_eq!(outcome.status, RunStatus::BlockedByPolicy);
    assert_eq!(
        outcome.blocked.expect("blocked").source,
        PolicySource::Baseline
    );
    assert!(calls.borrow().is_empty());
}

#[test]
fn model_decides_can_ask_the_user_and_records_the_reason() {
    let policy =
        AutonomyPolicy::new().with_level(ActionClass::SideEffectTool, AutonomyLevel::ModelDecides);
    let model = FakeModel::new(vec![call(notes_capability()), finish()])
        .with_autonomy(AutonomyAdvice::AskUser, "不确定用户是否想写便签");
    let mut h = harness(
        policy,
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::AwaitingApproval);
    let approval = outcome.approval.expect("approval");
    assert_eq!(approval.reason, "不确定用户是否想写便签");
    assert!(has_event(&h.runtime, "policy_evaluated"));
}

#[test]
fn budget_exhaustion_is_reported_as_a_terminal_limit() {
    let policy =
        AutonomyPolicy::new().with_level(ActionClass::ReadOnlyTool, AutonomyLevel::ModelDecides);
    let model = FakeModel::new(vec![call(gallery_capability()), finish()])
        .with_autonomy(AutonomyAdvice::Proceed, "只读");
    let limits = RunLimits {
        max_steps: 1,
        ..RunLimits::default()
    };
    let mut h = harness(
        policy,
        limits,
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::BudgetExhausted);
    assert_eq!(outcome.limit, Some(LimitKind::Steps));
}

#[test]
fn wall_clock_overrun_is_a_timeout_not_a_failure() {
    let clock = Rc::new(Cell::new(1_000));
    let policy =
        AutonomyPolicy::new().with_level(ActionClass::ReadOnlyTool, AutonomyLevel::ModelDecides);
    let model = FakeModel::new(vec![call(gallery_capability()), finish()])
        .with_autonomy(AutonomyAdvice::Proceed, "只读")
        .advancing(clock.clone(), 5_000);
    let limits = RunLimits {
        max_wall_ms: 1_000,
        ..RunLimits::default()
    };
    let mut h = harness(
        policy,
        limits,
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        clock,
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::TimedOut);
    assert_eq!(outcome.limit, Some(LimitKind::WallClock));
}

#[test]
fn missing_schema_is_reported_as_a_capability_gap_not_a_success() {
    let model = FakeModel::new(vec![call(style_capability()), finish()]);
    let mut h = harness(
        AutonomyPolicy::new().with_level(ActionClass::ReadOnlyTool, AutonomyLevel::ModelDecides),
        RunLimits::default(),
        model,
        FakeIndex::new().without_schema(&style_capability()),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert!(has_event(&h.runtime, "capability_gap"));
    assert!(!has_event(&h.runtime, "tool_call_started"));
}

#[test]
fn capability_unavailable_tool_failure_is_traced_as_a_gap() {
    let policy =
        AutonomyPolicy::new().with_level(ActionClass::ReadOnlyTool, AutonomyLevel::ModelDecides);
    let tools = FakeTools::new();
    tools.outcomes.borrow_mut().push_back(ToolOutcome::failed(
        "inv-gap",
        ToolStatus::Failed,
        ToolFailure::new("capability_unavailable", "没有可用的水彩 Provider"),
        2,
    ));
    let model = FakeModel::new(vec![call(style_capability()), finish()])
        .with_autonomy(AutonomyAdvice::Proceed, "纯计算");
    let mut h = harness(
        policy,
        RunLimits::default(),
        model,
        FakeIndex::new(),
        tools,
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert_eq!(h.tool_calls.borrow().len(), 1);
    assert!(has_event(&h.runtime, "capability_gap"));
}

#[test]
fn explicit_capability_gap_is_reported_without_pretending_success() {
    let decision = ModelDecision::ReportGap {
        gap: CapabilityGap::new(
            "kitx.phone.gallery.latestPhoto@1",
            "本机没有可读取手机相册的能力实现",
        ),
        reason: "需要先安装手机相册 Provider".to_string(),
    };
    let model = FakeModel::new(vec![local_turn(decision), finish()]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert!(has_event(&h.runtime, "capability_gap"));
    assert!(!has_event(&h.runtime, "tool_call_started"));
}

#[test]
fn model_driven_capability_search_updates_the_working_set() {
    let decision = ModelDecision::SearchCapabilities {
        query: "水彩 风格".to_string(),
        reason: "需要找风格转换能力".to_string(),
    };
    let model = FakeModel::new(vec![local_turn(decision), finish()]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert!(h
        .index_searches
        .borrow()
        .iter()
        .any(|query| query == "水彩 风格"));
    assert_eq!(events_of(&h.runtime, "capability_search"), 2);
}

#[test]
fn invalid_major_is_rejected_without_calling_tools() {
    let decision = ModelDecision::CallTool {
        capability: "kitx.gallery.latestImage".to_string(),
        major: 0,
        input: JsonValue::Null,
        reason: "错误的主版本".to_string(),
    };
    let model = FakeModel::new(vec![local_turn(decision)]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::Failed);
    assert_eq!(
        outcome.error.expect("error").code,
        crate::error::AgentErrorCode::InvalidDecision
    );
}

#[test]
fn asking_the_user_suspends_and_resumes_with_the_answer() {
    let model = FakeModel::new(vec![
        local_turn(ModelDecision::AskUser {
            question: "要保留原图吗？".to_string(),
        }),
        finish(),
    ]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::AwaitingUserInput);
    let question = outcome.question.expect("question");
    let outcome = h
        .runtime
        .answer_question(&question.question_id, "保留")
        .expect("resume");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert!(has_event(&h.runtime, "question_answered"));
}

#[test]
fn cancellation_stops_an_awaiting_run_and_is_recorded() {
    let model = FakeModel::new(vec![call(wallpaper_capability()), finish()]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::AwaitingApproval);
    let outcome = h.runtime.cancel().expect("cancel");
    assert_eq!(outcome.status, RunStatus::Cancelled);
    assert!(has_event(&h.runtime, "cancellation_requested"));
    assert_eq!(h.remaining_turns.borrow().len(), 1);
}

#[test]
fn grant_for_another_subject_is_rejected() {
    let request = GrantRequest::new(
        Principal::agent_session("other-session"),
        vec!["kitx.gallery.latestImage@1".to_string()],
        "越权申请",
    );
    let model = FakeModel::new(vec![local_turn(ModelDecision::RequestGrant {
        request,
        reason: "越权".to_string(),
    })]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::Failed);
    assert!(h.grants.borrow().is_empty());
}

#[test]
fn run_outcomes_are_serializable_for_the_host() {
    let model = FakeModel::new(vec![finish()]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    let json = outcome.to_json();
    assert_eq!(
        json.lookup("status").and_then(|value| value.as_str()),
        Some("completed")
    );
    assert!(json.lookup("result").is_some());
}

#[test]
fn model_location_without_evidence_is_unknown_not_local() {
    let turn = ModelTurn::new(
        ModelDecision::Finish {
            summary: "完成".to_string(),
            result: JsonValue::Null,
        },
        ModelLocation::new("gw-local", "pc-node", "qwen3-8b-local", true),
    );
    let model = FakeModel::new(vec![turn]);
    let mut h = harness(
        AutonomyPolicy::new(),
        RunLimits::default(),
        model,
        FakeIndex::new(),
        FakeTools::new(),
        FakeHost::new(),
        Rc::new(Cell::new(1_000)),
    );
    let outcome = h.runtime.start(goal()).expect("start");
    assert_eq!(outcome.status, RunStatus::Completed);
    let result = outcome.result.expect("result");
    let location = result.model_location.as_ref().expect("model location");
    // 适配器自报的 local 仍保留在兼容字段里，但判定只看证据 → unknown。
    assert!(location.local);
    assert_eq!(location.effective_locality(), "unknown");
    let result_json = result.to_json();
    assert_eq!(
        result_json
            .lookup("modelLocation")
            .and_then(|value| value.lookup("locality"))
            .and_then(|value| value.as_str()),
        Some("unknown")
    );
    let trace = h.runtime.trace().to_json();
    let events = trace
        .lookup("events")
        .and_then(|value| value.as_array())
        .expect("events");
    let model_turn = events
        .iter()
        .find(|event| event.lookup("kind").and_then(|value| value.as_str()) == Some("model_turn"))
        .expect("model_turn event");
    assert_eq!(
        model_turn
            .lookup("location")
            .and_then(|value| value.lookup("locality"))
            .and_then(|value| value.as_str()),
        Some("unknown")
    );
    // 脱敏兼容视图仍可产出（无敏感值，但 locality=unknown 保留）。
    let sanitized = h
        .runtime
        .sanitized_trace_json()
        .expect("sanitized trace view");
    assert!(sanitized.lookup("redaction").is_some());
}
