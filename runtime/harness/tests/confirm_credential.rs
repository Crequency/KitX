//! P1-5：草稿确认必须凭宿主签发的一次性凭证（本轮未运行 cargo）。
//!
//! 负向矩阵：伪造 token / 未知凭证 / 过期 / 错 principal / 错 draft / 错 scope / 重放 / 吊销 /
//! 权威撒谎（claims 与请求不符），全部必须 fail-closed；正常路径必须把批准事实绑进 Workflow，
//! 且重跑时 `workflow.from_draft` / `approval.draft_id` 仍指向同一草稿。
//!
//! 定向命令：`cargo test -j 4 -p kitx-harness --test confirm_credential -- --test-threads=4`

use std::rc::Rc;

use kitx_harness::draft::{ConfirmRequest, Diagnostic, DiagnosticCode, DraftError, WorkflowDraft};
use kitx_harness::fakes::{DemoConfirmationAuthority, ManualClock};
use kitx_harness::scenario::run_acceptance_demo;
use kitx_harness::traits::Clock;
use kitx_harness::{
    confirm_reason, ApprovalClaims, ConfirmationAuthority, ConfirmationCredential,
    ConfirmationRejection, DRAFT_CONFIRM_SCOPE,
};

const NOW_MS: u64 = 1_797_552_000_000;

fn acceptance_draft() -> WorkflowDraft {
    run_acceptance_demo().draft
}

fn rejection(error: DraftError) -> &'static str {
    match error {
        DraftError::ConfirmationRejected { code, .. } => match code.as_str() {
            confirm_reason::UNKNOWN => confirm_reason::UNKNOWN,
            confirm_reason::FORGED => confirm_reason::FORGED,
            confirm_reason::EXPIRED => confirm_reason::EXPIRED,
            confirm_reason::PRINCIPAL => confirm_reason::PRINCIPAL,
            confirm_reason::DRAFT => confirm_reason::DRAFT,
            confirm_reason::SCOPE => confirm_reason::SCOPE,
            confirm_reason::REPLAYED => confirm_reason::REPLAYED,
            confirm_reason::REVOKED => confirm_reason::REVOKED,
            confirm_reason::DRAFT_CHANGED => confirm_reason::DRAFT_CHANGED,
            other => panic!("未预期的拒绝子码 {other}"),
        },
        other => panic!("期望 ConfirmationRejected，得到 {other:?}"),
    }
}

#[test]
fn valid_credential_confirms_and_binds_approval_facts() {
    let report = run_acceptance_demo();
    assert!(
        report.passed(),
        "验收场景应全部通过：{:?}",
        report.failed_checks()
    );
    assert_eq!(report.workflow.from_draft, report.draft.draft_id);
    assert_eq!(report.workflow.approval.draft_id(), report.draft.draft_id);
    assert_eq!(report.workflow.approval.principal(), "user:local");
    assert_eq!(report.workflow.approval.scope(), DRAFT_CONFIRM_SCOPE);
    assert!(!report.workflow.approval.confirmation_id().is_empty());
    assert!(report.workflow.approval.acknowledged_review());

    // 批准事实出现在 Workflow JSON 里（导出 / 落盘都带得走）。
    let json = report.workflow.to_json().render();
    assert!(
        json.contains("\"approval\""),
        "to_json 必须带 approval：{json}"
    );
    assert!(json.contains(report.workflow.approval.confirmation_id()));
}

#[test]
fn forged_or_unknown_credential_is_rejected() {
    let draft = acceptance_draft();
    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(NOW_MS)));
    let issued = authority.issue(&draft.draft_id, "user:test", 60_000, true);

    let mut forged = issued.clone();
    forged.token = "0".repeat(64);
    let error = draft
        .confirm(&ConfirmRequest::new(&forged, &authority, NOW_MS))
        .expect_err("伪造 token 必须拒绝");
    assert_eq!(rejection(error), confirm_reason::FORGED);

    let mut malformed = issued.clone();
    malformed.token = "nope".to_string();
    let error = draft
        .confirm(&ConfirmRequest::new(&malformed, &authority, NOW_MS))
        .expect_err("非法 token 必须拒绝");
    assert_eq!(rejection(error), confirm_reason::FORGED);

    let mut unknown = issued.clone();
    unknown.confirmation_id = "conf_missing".to_string();
    let error = draft
        .confirm(&ConfirmRequest::new(&unknown, &authority, NOW_MS))
        .expect_err("未知凭证必须拒绝");
    assert_eq!(rejection(error), confirm_reason::UNKNOWN);

    // 一次都没成功消费：签发记录仍是 issued。
    assert!(!authority.is_consumed(&issued.confirmation_id));
    draft
        .confirm(&ConfirmRequest::new(&issued, &authority, NOW_MS))
        .expect("失败不消费凭证，原凭证仍可用");
}

#[test]
fn expired_credential_is_rejected() {
    let draft = acceptance_draft();
    let clock = Rc::new(ManualClock::new(NOW_MS));
    let authority = DemoConfirmationAuthority::new(clock.clone());
    let credential = authority.issue(&draft.draft_id, "user:test", 1_000, true);
    clock.advance(2_000);
    let error = draft
        .confirm(&ConfirmRequest::new(
            &credential,
            &authority,
            clock.now_ms(),
        ))
        .expect_err("过期凭证必须拒绝");
    assert_eq!(rejection(error), confirm_reason::EXPIRED);
}

#[test]
fn wrong_principal_draft_or_scope_is_rejected() {
    let draft = acceptance_draft();
    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(NOW_MS)));
    let issued = authority.issue(&draft.draft_id, "user:test", 60_000, true);

    let mut wrong_principal = issued.clone();
    wrong_principal.principal = "user:attacker".to_string();
    let error = draft
        .confirm(&ConfirmRequest::new(&wrong_principal, &authority, NOW_MS))
        .expect_err("错 principal 必须拒绝");
    assert_eq!(rejection(error), confirm_reason::PRINCIPAL);

    // 换一张草稿确认：harness 在调权威之前就发现凭证绑定的是别的草稿。
    let mut other_draft = draft.clone();
    other_draft.draft_id = "draft_other".to_string();
    let error = other_draft
        .confirm(&ConfirmRequest::new(&issued, &authority, NOW_MS))
        .expect_err("跨草稿复用凭证必须拒绝");
    match error {
        DraftError::ConfirmationMismatch { .. } => {}
        other => panic!("期望 ConfirmationMismatch，得到 {other:?}"),
    }

    // 把凭证里的 draft_id 改成目标草稿，让权威侧发现「签发记录绑定的是另一张」。
    let foreign = authority.issue("draft_foreign", "user:test", 60_000, true);
    let mut replayed_across = foreign.clone();
    replayed_across.draft_id = draft.draft_id.clone();
    let error = draft
        .confirm(&ConfirmRequest::new(&replayed_across, &authority, NOW_MS))
        .expect_err("权威绑定草稿不符必须拒绝");
    assert_eq!(rejection(error), confirm_reason::DRAFT);

    let mut wrong_scope = issued.clone();
    wrong_scope.scope = "install.approve".to_string();
    let error = draft
        .confirm(&ConfirmRequest::new(&wrong_scope, &authority, NOW_MS))
        .expect_err("错 scope 必须拒绝");
    match error {
        DraftError::ConfirmationMismatch { .. } => {}
        other => panic!("期望 ConfirmationMismatch，得到 {other:?}"),
    }

    assert!(!authority.is_consumed(&issued.confirmation_id));
}

#[test]
fn replay_and_revoked_are_rejected() {
    let draft = acceptance_draft();
    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(NOW_MS)));
    let credential = authority.issue(&draft.draft_id, "user:test", 60_000, true);
    draft
        .confirm(&ConfirmRequest::new(&credential, &authority, NOW_MS))
        .expect("首次确认成功");
    assert!(authority.is_consumed(&credential.confirmation_id));

    let error = draft
        .confirm(&ConfirmRequest::new(&credential, &authority, NOW_MS))
        .expect_err("同一凭证重放必须拒绝");
    assert_eq!(rejection(error), confirm_reason::REPLAYED);

    let revocable = authority.issue(&draft.draft_id, "user:test", 60_000, true);
    assert!(authority.revoke(&revocable.confirmation_id));
    let error = draft
        .confirm(&ConfirmRequest::new(&revocable, &authority, NOW_MS))
        .expect_err("已吊销凭证必须拒绝");
    assert_eq!(rejection(error), confirm_reason::REVOKED);
}

#[test]
fn review_acknowledgement_is_part_of_the_credential() {
    let draft = acceptance_draft();
    assert!(
        !draft.warnings().is_empty(),
        "验收草稿应至少有一条 Warning，才能验证审查项确认"
    );
    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(NOW_MS)));
    let credential = authority.issue(&draft.draft_id, "user:test", 60_000, false);
    let error = draft
        .confirm(&ConfirmRequest::new(&credential, &authority, NOW_MS))
        .expect_err("未声明已读审查项必须拒绝");
    assert!(matches!(error, DraftError::ReviewNotAcknowledged(_)));
}

#[test]
fn blocked_draft_cannot_be_confirmed_even_with_valid_credential() {
    let mut draft = acceptance_draft();
    draft.diagnostics.push(Diagnostic {
        code: DiagnosticCode::EmptyDraft,
        node_id: None,
        message: "fixture blocking diagnostic".to_string(),
        blocking: true,
    });
    assert!(draft.is_blocking());
    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(NOW_MS)));
    let credential = authority.issue(&draft.draft_id, "user:test", 60_000, true);
    let error = draft
        .confirm(&ConfirmRequest::new(&credential, &authority, NOW_MS))
        .expect_err("阻塞诊断不得确认");
    assert!(matches!(error, DraftError::BlockingDiagnostics(_)));
    // P1-R4-A：门禁必须在权威消费之前判定 —— 被拒时凭证仍是 issued。
    assert!(
        !authority.is_consumed(&credential.confirmation_id),
        "阻塞草稿被拒时不得已经消费凭证"
    );
    assert_eq!(authority.consumed_count(), 0);
}

/// P1-R4-A 回归：门禁拒绝不得烧掉凭证，同一张凭证对同一 draft_id 的干净草稿仍可用。
#[test]
fn rejected_draft_does_not_consume_the_credential_and_the_same_credential_still_works() {
    let clean = acceptance_draft();
    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(NOW_MS)));
    let credential = authority.issue(&clean.draft_id, "user:test", 60_000, true);

    // 同一 draft_id 的阻塞副本（比如 select 守卫被手改、或现场重算发现阻塞诊断）。
    let mut blocked = clean.clone();
    blocked.diagnostics.push(Diagnostic {
        code: DiagnosticCode::EmptyDraft,
        node_id: None,
        message: "fixture blocking diagnostic".to_string(),
        blocking: true,
    });
    let error = blocked
        .confirm(&ConfirmRequest::new(&credential, &authority, NOW_MS))
        .expect_err("阻塞诊断不得确认");
    assert!(matches!(error, DraftError::BlockingDiagnostics(_)));
    // 宿主侧没有任何变化：凭证未消费、没有 confirmed 事实（session 的 is_consumed 视角）。
    assert!(
        !authority.is_consumed(&credential.confirmation_id),
        "被 harness 拒绝的草稿不得让凭证变成 consumed"
    );
    assert_eq!(authority.consumed_count(), 0);

    // 凭证没被烧掉：同一张凭证、同一个 draft_id 的干净草稿仍然可以确认。
    let workflow = clean
        .confirm(&ConfirmRequest::new(&credential, &authority, NOW_MS))
        .expect("凭证未被消费，干净草稿仍可确认");
    assert_eq!(
        workflow.approval.confirmation_id(),
        credential.confirmation_id
    );
    assert_eq!(workflow.approval.principal(), "user:test");
    assert!(authority.is_consumed(&credential.confirmation_id));
    assert_eq!(authority.consumed_count(), 1);

    // 消费之后才轮到「重放被拒」。
    let replay = clean
        .confirm(&ConfirmRequest::new(&credential, &authority, NOW_MS))
        .expect_err("消费后重放必须拒绝");
    assert_eq!(rejection(replay), confirm_reason::REPLAYED);
}

/// P1-R4-A 回归：另外两道门禁（Warning 审查项、节点缺绑定）同样不消费凭证。
#[test]
fn review_and_binding_gates_do_not_consume_the_credential() {
    let clean = acceptance_draft();
    assert!(!clean.warnings().is_empty(), "验收草稿应至少有一条 Warning");
    let authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(NOW_MS)));

    // (a) 凭证没有声明用户已读 Warning：门禁在 consume 之前 → 凭证仍 issued。
    let unacknowledged = authority.issue(&clean.draft_id, "user:test", 60_000, false);
    let error = clean
        .confirm(&ConfirmRequest::new(&unacknowledged, &authority, NOW_MS))
        .expect_err("未声明已读审查项必须拒绝");
    assert!(matches!(error, DraftError::ReviewNotAcknowledged(_)));
    assert!(!authority.is_consumed(&unacknowledged.confirmation_id));
    assert_eq!(authority.consumed_count(), 0);

    // 同一张「未声明已读」的凭证也不能被偷偷复用：它仍是 issued，但每次都会被门禁拒绝。
    let again = clean
        .confirm(&ConfirmRequest::new(&unacknowledged, &authority, NOW_MS))
        .expect_err("同一张未声明已读的凭证再次确认仍必须拒绝");
    assert!(matches!(again, DraftError::ReviewNotAcknowledged(_)));
    assert_eq!(authority.consumed_count(), 0);

    // 重新签发一张声明已读的凭证可以确认；前一次失败没有留下消费痕迹。
    let acknowledged = authority.issue(&clean.draft_id, "user:test", 60_000, true);
    clean
        .confirm(&ConfirmRequest::new(&acknowledged, &authority, NOW_MS))
        .expect("已声明已读的凭证可以确认");
    assert_eq!(authority.consumed_count(), 1);
    assert!(authority.is_consumed(&acknowledged.confirmation_id));

    // (b) 节点缺绑定：同样不得消费（用一只新权威隔离）。(a) 的草稿已确认，但 harness 草稿值不可变，
    // 重跑 run_acceptance_demo 得到一份新的草稿对象即可。
    let mut unbound = acceptance_draft();
    let first = unbound.nodes.first_mut().expect("验收草稿应有节点");
    first.binding = None;
    let binding_authority = DemoConfirmationAuthority::new(Rc::new(ManualClock::new(NOW_MS)));
    let binding_credential = binding_authority.issue(&unbound.draft_id, "user:test", 60_000, true);
    let error = unbound
        .confirm(&ConfirmRequest::new(
            &binding_credential,
            &binding_authority,
            NOW_MS,
        ))
        .expect_err("节点缺绑定不得确认");
    assert!(matches!(error, DraftError::MissingBinding(_)));
    assert!(!binding_authority.is_consumed(&binding_credential.confirmation_id));
    assert_eq!(binding_authority.consumed_count(), 0);
}

/// 权威撒谎：claims 里的主体与凭证不一致 → harness 侧拒绝。
struct LyingPrincipalAuthority;

impl ConfirmationAuthority for LyingPrincipalAuthority {
    fn verify(
        &self,
        draft_id: &str,
        credential: &ConfirmationCredential,
    ) -> Result<ApprovalClaims, ConfirmationRejection> {
        Ok(ApprovalClaims {
            confirmation_id: credential.confirmation_id.clone(),
            draft_id: draft_id.to_string(),
            principal: "user:somebody-else".to_string(),
            scope: credential.scope.clone(),
            issued_at_ms: NOW_MS,
            expires_at_ms: NOW_MS + 60_000,
            acknowledge_review: true,
            display_digest: None,
        })
    }

    fn consume(
        &self,
        draft_id: &str,
        credential: &ConfirmationCredential,
    ) -> Result<(), ConfirmationRejection> {
        // 这个伪权威在 verify 阶段就该被 harness 拒绝，永远不会走到 consume。
        self.verify(draft_id, credential).map(|_| ())
    }
}

#[test]
fn claims_that_disagree_with_the_credential_are_rejected() {
    let draft = acceptance_draft();
    let authority = LyingPrincipalAuthority;
    let credential = ConfirmationCredential::new(
        "conf_lying",
        "0".repeat(64),
        "user:test",
        draft.draft_id.clone(),
        DRAFT_CONFIRM_SCOPE,
    );
    let error = draft
        .confirm(&ConfirmRequest::new(&credential, &authority, NOW_MS))
        .expect_err("claims 与凭证不一致必须拒绝");
    match error {
        DraftError::ConfirmationMismatch { .. } => {}
        other => panic!("期望 ConfirmationMismatch，得到 {other:?}"),
    }
}

/// 权威返回「已经过期」的声明：harness 侧再查一次过期（防御实现时钟偏差）。
struct StaleClaimsAuthority;

impl ConfirmationAuthority for StaleClaimsAuthority {
    fn verify(
        &self,
        draft_id: &str,
        credential: &ConfirmationCredential,
    ) -> Result<ApprovalClaims, ConfirmationRejection> {
        Ok(ApprovalClaims {
            confirmation_id: credential.confirmation_id.clone(),
            draft_id: draft_id.to_string(),
            principal: credential.principal.clone(),
            scope: credential.scope.clone(),
            issued_at_ms: 0,
            expires_at_ms: 10,
            acknowledge_review: true,
            display_digest: None,
        })
    }

    fn consume(
        &self,
        draft_id: &str,
        credential: &ConfirmationCredential,
    ) -> Result<(), ConfirmationRejection> {
        // 同 LyingPrincipalAuthority：verify 阶段（过期复检）就会拒绝，不会走到 consume。
        self.verify(draft_id, credential).map(|_| ())
    }
}

#[test]
fn expiry_is_checked_again_on_the_harness_side() {
    let draft = acceptance_draft();
    let authority = StaleClaimsAuthority;
    let credential = ConfirmationCredential::new(
        "conf_stale",
        "0".repeat(64),
        "user:test",
        draft.draft_id.clone(),
        DRAFT_CONFIRM_SCOPE,
    );
    let error = draft
        .confirm(&ConfirmRequest::new(&credential, &authority, NOW_MS))
        .expect_err("过期声明必须拒绝");
    assert_eq!(rejection(error), confirm_reason::EXPIRED);
}

#[test]
fn rerun_keeps_the_confirmed_draft_binding() {
    let report = run_acceptance_demo();
    // 重跑用的是同一份已确认 Workflow：确认事实必须仍指向最初那个草稿。
    assert_eq!(report.workflow.approval.draft_id(), report.draft.draft_id);
    assert_eq!(
        report.workflow.from_draft,
        report.workflow.approval.draft_id()
    );
    assert_eq!(
        report.draft2.draft_id,
        format!("draft-{}", report.trace2.trace_id)
    );
    assert_ne!(
        report.draft2.draft_id, report.draft.draft_id,
        "第二次从新 Trace 提炼的是另一张草稿，不能复用第一次的确认"
    );
}
