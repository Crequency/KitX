//! Node 侧 SessionConfirmationAuthority 的适配测试（harness trait ↔ session 一次性凭证）。
//! 未运行 cargo（轻量写码轮）。P1-R4-A 后 trait 为两阶段 verify / consume。

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_agent_session::{
    ConfirmationState, DraftStatus, MemorySource, MemoryStore, NewConfirmation, NewDraft,
};
use kitx_harness::{confirm_reason, ConfirmationAuthority, ConfirmationCredential};
use kitx_node::confirmation::SessionConfirmationAuthority;
use kitx_standard::json::parse_json;

fn temp_memory(tag: &str) -> (PathBuf, Arc<MemoryStore>) {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "kitx-node-confirmation-{}-{}-{}",
        std::process::id(),
        tag,
        stamp
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    let store = MemoryStore::open(dir.join("memory")).expect("open memory store");
    (dir, Arc::new(store))
}

fn new_draft(store: &MemoryStore, title: &str) -> String {
    let workflow = parse_json(r#"{"id":"wf-confirm","nodes":[]}"#).expect("workflow json");
    let source = MemorySource::new("trace").with_trace("trace-confirm");
    let written = store
        .create_draft(NewDraft::new(title, workflow, source))
        .expect("create draft");
    written.draft.draft_id
}

fn begin_challenge(
    store: &MemoryStore,
    draft_id: &str,
) -> kitx_agent_session::ConfirmationChallenge {
    store
        .begin_confirmation(
            NewConfirmation::new(draft_id, "user:tester")
                .with_ttl_ms(60_000)
                .with_acknowledge_review(true)
                .with_display_digest("draft preview digest"),
        )
        .expect("begin confirmation")
}

fn assert_issued_and_pending(store: &MemoryStore, confirmation_id: &str, draft_id: &str) {
    let record = store
        .confirmation(confirmation_id)
        .expect("confirmation record")
        .expect("record exists");
    assert_eq!(record.state, ConfirmationState::Issued);
    let draft = store
        .get_draft(draft_id)
        .expect("get draft")
        .expect("draft");
    assert_eq!(draft.status(), DraftStatus::Pending);
}

#[test]
fn session_authority_consumes_once_and_returns_auditable_claims() {
    let (dir, store) = temp_memory("happy");
    let draft_id = new_draft(&store, "水彩壁纸草稿");
    let challenge = begin_challenge(&store, &draft_id);
    let authority = SessionConfirmationAuthority::new(Arc::clone(&store));
    let credential = ConfirmationCredential::new(
        challenge.confirmation_id.clone(),
        challenge.token.clone(),
        challenge.principal.clone(),
        challenge.draft_id.clone(),
        challenge.scope.clone(),
    );

    // 第一阶段 verify：只读，返回 claims，不消费。
    let claims = authority
        .verify(&draft_id, &credential)
        .expect("verify with the issued credential");
    assert_eq!(claims.confirmation_id, challenge.confirmation_id);
    assert_eq!(claims.draft_id, draft_id);
    assert_eq!(claims.principal, "user:tester");
    assert_eq!(claims.scope, "draft.confirm");
    assert!(claims.acknowledge_review);
    assert_eq!(
        claims.display_digest.as_deref(),
        Some("draft preview digest")
    );
    assert!(claims.issued_at_ms > 0);
    assert!(claims.expires_at_ms >= claims.issued_at_ms);

    // verify 可重复且绝不消费：凭证仍 Issued、草稿仍 Pending。
    let again = authority
        .verify(&draft_id, &credential)
        .expect("verify is repeatable");
    assert_eq!(again.confirmation_id, claims.confirmation_id);
    assert_issued_and_pending(&store, &challenge.confirmation_id, &draft_id);

    // 第二阶段 consume：原子重校验 + 消费 + 落盘审计事实。
    authority
        .consume(&draft_id, &credential)
        .expect("consume the verified credential");
    let stored = store
        .get_draft(&draft_id)
        .expect("get draft")
        .expect("draft");
    assert_eq!(stored.status(), DraftStatus::Confirmed);
    assert!(stored.confirmation.is_audited());
    let record = store
        .confirmation(&challenge.confirmation_id)
        .expect("confirmation record")
        .expect("record exists");
    assert!(matches!(record.state, ConfirmationState::Consumed { .. }));

    // consume 后重放：consume 与 verify 都应返回 replayed。
    let replay = authority
        .consume(&draft_id, &credential)
        .expect_err("replay consume must fail");
    assert_eq!(replay.code, confirm_reason::REPLAYED);
    let replay_verify = authority
        .verify(&draft_id, &credential)
        .expect_err("verify after consumption must fail");
    assert_eq!(replay_verify.code, confirm_reason::REPLAYED);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn session_authority_propagates_forged_and_mismatch_without_consuming() {
    let (dir, store) = temp_memory("negative");
    let draft_id = new_draft(&store, "草稿 A");
    let other_draft = new_draft(&store, "草稿 B");
    let challenge = begin_challenge(&store, &draft_id);
    let authority = SessionConfirmationAuthority::new(Arc::clone(&store));

    let forged = ConfirmationCredential::new(
        challenge.confirmation_id.clone(),
        "0".repeat(64),
        challenge.principal.clone(),
        challenge.draft_id.clone(),
        challenge.scope.clone(),
    );
    let rejection = authority
        .verify(&draft_id, &forged)
        .expect_err("forged token");
    assert_eq!(rejection.code, confirm_reason::FORGED);
    let rejection = authority
        .consume(&draft_id, &forged)
        .expect_err("forged token at consume");
    assert_eq!(rejection.code, confirm_reason::FORGED);
    assert_issued_and_pending(&store, &challenge.confirmation_id, &draft_id);

    // 伪造失败不能消费凭证：真凭证仍可成功确认。
    let valid = ConfirmationCredential::new(
        challenge.confirmation_id.clone(),
        challenge.token.clone(),
        challenge.principal.clone(),
        challenge.draft_id.clone(),
        challenge.scope.clone(),
    );
    let wrong_draft = authority
        .verify(&other_draft, &valid)
        .expect_err("harness draft assertion must come from the caller, not only the credential");
    assert_eq!(wrong_draft.code, confirm_reason::DRAFT);
    assert_issued_and_pending(&store, &challenge.confirmation_id, &draft_id);

    // verify 成功但还没 consume：仍 Issued。
    let claims = authority
        .verify(&draft_id, &valid)
        .expect("valid credential still works");
    assert_eq!(claims.draft_id, draft_id);
    assert_issued_and_pending(&store, &challenge.confirmation_id, &draft_id);
    authority
        .consume(&draft_id, &valid)
        .expect("consume after a successful verify");

    // session 子码直通：未知 confirmationId → unknown。
    let unknown = ConfirmationCredential::new(
        "conf_000000000000000000000000",
        "0".repeat(64),
        challenge.principal.clone(),
        challenge.draft_id.clone(),
        challenge.scope.clone(),
    );
    let rejection = authority
        .verify(&draft_id, &unknown)
        .expect_err("unknown id");
    assert_eq!(rejection.code, confirm_reason::UNKNOWN);
    let rejection = authority
        .consume(&draft_id, &unknown)
        .expect_err("unknown id at consume");
    assert_eq!(rejection.code, confirm_reason::UNKNOWN);

    // 未确认的另一张草稿不受影响（仍 Pending）。
    let untouched = store
        .get_draft(&other_draft)
        .expect("get draft")
        .expect("draft");
    assert_eq!(untouched.status(), DraftStatus::Pending);
    let _ = fs::remove_dir_all(dir);
}
