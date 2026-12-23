//! 可审计确认（一次性凭证）端到端测试（本轮未运行 cargo；设计说明见仓库外的 relaunch 记录）。
//!
//! 覆盖 P1-5 的负向矩阵：伪造布尔 / 伪造 token / 过期 / 错 principal / 错 draft / 错 scope /
//! 签发后改草稿 / 重放 / 吊销，全部必须被拒绝；正常路径必须把
//! principal + 时间 + confirmationId 写进长期记忆，且 token 明文绝不落盘。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_agent_session::{
    Clock, ConfirmationCredential, ConfirmationEvidence, ConfirmationState, DraftStatus,
    ManualClock, MemorySource, MemoryStore, MemoryStoreConfig, NewConfirmation, NewDraft,
    SessionError, CONFIRM_DRAFT_SCOPE, REASON_DRAFT, REASON_DRAFT_CHANGED, REASON_EXPIRED,
    REASON_FORGED, REASON_PRINCIPAL, REASON_REPLAYED, REASON_REVOKED, REASON_SCOPE, REASON_UNKNOWN,
};
use kitx_standard::json::{parse_json, JsonValue};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "kitx-agent-session-confirm-it-{tag}-{}-{nanos}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn open_store(dir: &TempDir, clock: Arc<ManualClock>) -> MemoryStore {
    let clock: Arc<dyn Clock> = clock;
    let config = MemoryStoreConfig::default().with_clock(clock);
    MemoryStore::open_with_config(dir.path().join("memory"), config).expect("open memory store")
}

fn json(text: &str) -> JsonValue {
    parse_json(text).expect("valid json fixture")
}

fn draft(store: &MemoryStore, title: &str) -> String {
    store
        .create_draft(NewDraft::new(
            title,
            json(r#"{"nodes":[{"capability":"image.styleTransfer@1"}]}"#),
            MemorySource::new("trace")
                .with_session("sess_confirm")
                .with_trace("trace-confirm"),
        ))
        .expect("create draft")
        .draft
        .draft_id
}

/// 断言错误是 session.confirmation_rejected 且子码匹配。
fn rejection(error: SessionError) -> &'static str {
    assert_eq!(
        error.code(),
        "session.confirmation_rejected",
        "unexpected error: {error}"
    );
    error.confirmation_reason().expect("rejection reason")
}

#[test]
fn begin_then_confirm_writes_auditable_fact() {
    let dir = TempDir::new("happy");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock.clone());
    let draft_id = draft(&store, "水彩壁纸");

    let challenge = store
        .begin_confirmation(
            NewConfirmation::new(draft_id.clone(), "user:local")
                .with_ttl_ms(60_000)
                .with_acknowledge_review(true),
        )
        .expect("begin confirmation");
    assert_eq!(challenge.token.len(), 64);
    assert!(challenge.token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(challenge.draft_id, draft_id);
    assert_eq!(challenge.scope, CONFIRM_DRAFT_SCOPE);
    assert_eq!(challenge.expires_at_unix_ms, 61_000);

    clock.advance(10);
    let confirmed = store
        .confirm_draft(&challenge.credential(), Some("approved"))
        .expect("confirm with credential");
    assert!(confirmed.changed);
    assert_eq!(confirmed.draft.status(), DraftStatus::Confirmed);
    assert_eq!(
        confirmed.draft.confirmation.decided_by(),
        Some("user:local")
    );
    assert_eq!(
        confirmed.draft.confirmation.decided_at_unix_ms(),
        Some(1_010)
    );
    assert!(confirmed.draft.confirmation.is_audited());
    match confirmed.draft.confirmation.evidence() {
        Some(ConfirmationEvidence::Credential {
            confirmation_id,
            scope,
            issued_at_unix_ms,
            expires_at_unix_ms,
        }) => {
            assert_eq!(confirmation_id.as_str(), challenge.confirmation_id.as_str());
            assert_eq!(scope.as_str(), CONFIRM_DRAFT_SCOPE);
            assert_eq!(*issued_at_unix_ms, 1_000);
            assert_eq!(*expires_at_unix_ms, 61_000);
        }
        other => panic!("期望 Credential 证据，得到 {other:?}"),
    }

    let record = store
        .confirmation(&challenge.confirmation_id)
        .expect("read confirmation")
        .expect("confirmation record exists");
    assert_eq!(
        record.state,
        ConfirmationState::Consumed { at_unix_ms: 1_010 }
    );
    assert!(record
        .draft_digest
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit()));
}

#[test]
fn forged_token_is_rejected() {
    let dir = TempDir::new("forged");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock);
    let draft_id = draft(&store, "水彩壁纸");
    let challenge = store
        .begin_confirmation(NewConfirmation::new(draft_id, "user:local"))
        .expect("begin confirmation");

    let forged = ConfirmationCredential::new(
        challenge.confirmation_id.clone(),
        "0".repeat(64),
        "user:local",
        challenge.draft_id.clone(),
        CONFIRM_DRAFT_SCOPE,
    );
    let failure = store
        .confirm_draft(&forged, None)
        .expect_err("伪造 token 必须拒绝");
    assert_eq!(rejection(failure), REASON_FORGED);

    let mut malformed = forged.clone();
    malformed.token = "not-a-token".to_string();
    let failure = store
        .confirm_draft(&malformed, None)
        .expect_err("非法 token 必须拒绝");
    assert_eq!(rejection(failure), REASON_FORGED);

    let mut unknown = challenge.credential();
    unknown.confirmation_id = "conf_does_not_exist".to_string();
    let failure = store
        .confirm_draft(&unknown, None)
        .expect_err("未知凭证必须拒绝");
    assert_eq!(rejection(failure), REASON_UNKNOWN);

    // 三次失败都没有动草稿：仍然 pending，且原凭证还能用（失败不消费）。
    let still_pending = store
        .get_draft(&challenge.draft_id)
        .expect("get")
        .expect("draft");
    assert_eq!(still_pending.status(), DraftStatus::Pending);
    store
        .confirm_draft(&challenge.credential(), None)
        .expect("原凭证仍可用");
}

#[test]
fn expired_credential_is_rejected() {
    let dir = TempDir::new("expired");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock.clone());
    let draft_id = draft(&store, "水彩壁纸");
    let challenge = store
        .begin_confirmation(NewConfirmation::new(draft_id, "user:local").with_ttl_ms(1_000))
        .expect("begin confirmation");

    clock.advance(1_001);
    let failure = store
        .confirm_draft(&challenge.credential(), None)
        .expect_err("过期凭证必须拒绝");
    assert_eq!(rejection(failure), REASON_EXPIRED);
    let draft_after = store
        .get_draft(&challenge.draft_id)
        .expect("get")
        .expect("draft");
    assert_eq!(draft_after.status(), DraftStatus::Pending);
}

#[test]
fn wrong_principal_or_draft_or_scope_is_rejected() {
    let dir = TempDir::new("mismatch");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock);
    let draft_id = draft(&store, "水彩壁纸");
    let other_draft_id = draft(&store, "周报");
    let challenge = store
        .begin_confirmation(NewConfirmation::new(draft_id.clone(), "user:local"))
        .expect("begin confirmation");

    let mut wrong_principal = challenge.credential();
    wrong_principal.principal = "user:someone-else".to_string();
    let failure = store
        .confirm_draft(&wrong_principal, None)
        .expect_err("错 principal 必须拒绝");
    assert_eq!(rejection(failure), REASON_PRINCIPAL);

    let mut wrong_draft = challenge.credential();
    wrong_draft.draft_id = other_draft_id.clone();
    let failure = store
        .confirm_draft(&wrong_draft, None)
        .expect_err("错 draft 必须拒绝");
    assert_eq!(rejection(failure), REASON_DRAFT);

    let mut wrong_scope = challenge.credential();
    wrong_scope.scope = "install.approve".to_string();
    let failure = store
        .confirm_draft(&wrong_scope, None)
        .expect_err("错 scope 必须拒绝");
    assert_eq!(rejection(failure), REASON_SCOPE);

    assert_eq!(
        store
            .get_draft(&draft_id)
            .expect("get")
            .expect("draft")
            .status(),
        DraftStatus::Pending
    );
    assert_eq!(
        store
            .get_draft(&other_draft_id)
            .expect("get")
            .expect("draft")
            .status(),
        DraftStatus::Pending
    );
}

#[test]
fn draft_changed_after_issue_is_rejected() {
    let dir = TempDir::new("changed");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock.clone());
    let draft_id = draft(&store, "水彩壁纸");
    let challenge = store
        .begin_confirmation(NewConfirmation::new(draft_id.clone(), "user:local"))
        .expect("begin confirmation");

    clock.advance(5);
    store
        .update_pending_draft(&draft_id, Some("水彩壁纸（改）".to_string()), None)
        .expect("update pending draft");

    let failure = store
        .confirm_draft(&challenge.credential(), None)
        .expect_err("签发后改草稿必须拒绝");
    assert_eq!(rejection(failure), REASON_DRAFT_CHANGED);

    let fresh = store
        .begin_confirmation(NewConfirmation::new(draft_id.clone(), "user:local"))
        .expect("re-issue confirmation");
    let confirmed = store
        .confirm_draft(&fresh.credential(), None)
        .expect("新凭证可以确认");
    assert_eq!(confirmed.draft.title, "水彩壁纸（改）");
}

#[test]
fn replay_and_revoked_are_rejected() {
    let dir = TempDir::new("replay");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock);
    let draft_id = draft(&store, "水彩壁纸");
    let challenge = store
        .begin_confirmation(NewConfirmation::new(draft_id.clone(), "user:local"))
        .expect("begin confirmation");
    let credential = challenge.credential();

    store
        .confirm_draft(&credential, None)
        .expect("首次确认成功");
    let failure = store
        .confirm_draft(&credential, None)
        .expect_err("重放必须拒绝");
    assert_eq!(rejection(failure), REASON_REPLAYED);

    let draft_after = store.get_draft(&draft_id).expect("get").expect("draft");
    assert_eq!(draft_after.confirmation.decided_by(), Some("user:local"));
    assert_eq!(draft_after.confirmation.decided_at_unix_ms(), Some(1_000));

    let second_draft = draft(&store, "周报");
    let revoked = store
        .begin_confirmation(NewConfirmation::new(second_draft, "user:local"))
        .expect("begin second confirmation");
    assert!(store
        .revoke_confirmation(&revoked.confirmation_id)
        .expect("revoke"));
    let failure = store
        .confirm_draft(&revoked.credential(), None)
        .expect_err("已吊销凭证必须拒绝");
    assert_eq!(rejection(failure), REASON_REVOKED);
}

#[test]
fn token_is_never_persisted_in_plaintext() {
    let dir = TempDir::new("persist");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock.clone());
    let draft_id = draft(&store, "水彩壁纸");
    let challenge = store
        .begin_confirmation(NewConfirmation::new(draft_id, "user:local"))
        .expect("begin confirmation");

    let snapshot = fs::read_to_string(store.snapshot_path()).expect("read memory.json");
    assert!(
        snapshot.contains(&challenge.confirmation_id),
        "审计记录必须落盘"
    );
    assert!(snapshot.contains("tokenSha256"), "只允许落 token 摘要");
    assert!(
        !snapshot.contains(&challenge.token),
        "明文 token 不得进入 memory.json"
    );

    // 重开（新进程语义）后仍可确认：摘要比对不依赖内存态，只依赖磁盘上的记录。
    // 注意仍用同一只手动时钟：否则真实 SystemClock 已远超 5 分钟有效期，只会得到 expired。
    let reopened = open_store(&dir, clock);
    reopened
        .confirm_draft(&challenge.credential(), None)
        .expect("重开后凭证仍可确认");
}

#[test]
fn legacy_unverified_path_is_marked_and_not_auditable() {
    let dir = TempDir::new("legacy");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock);
    let draft_id = draft(&store, "水彩壁纸");

    let confirmed = store
        .confirm_draft_unverified(&draft_id, "user:local", None)
        .expect("legacy confirm");
    assert_eq!(confirmed.draft.status(), DraftStatus::Confirmed);
    assert!(!confirmed.draft.confirmation.is_audited());
    assert_eq!(
        confirmed.draft.confirmation.evidence(),
        Some(&ConfirmationEvidence::LegacyUnverified)
    );

    // 旧快照（没有 evidence 字段）也必须按 legacy 读入，而不是被当成凭证确认。
    let legacy_json = json(r#"{"state":"confirmed","atUnixMs":1000,"by":"user:local"}"#);
    let parsed = kitx_agent_session::DraftConfirmation::from_json(&legacy_json)
        .expect("legacy confirmation parses");
    assert!(!parsed.is_audited());
}

#[test]
fn begin_confirmation_requires_pending_draft_and_known_scope() {
    let dir = TempDir::new("guards");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock);
    let draft_id = draft(&store, "水彩壁纸");

    assert!(matches!(
        store.begin_confirmation(NewConfirmation::new("draft_missing", "user:local")),
        Err(SessionError::NotFound { .. })
    ));

    assert!(matches!(
        store.begin_confirmation(NewConfirmation::new(draft_id.clone(), "  ")),
        Err(SessionError::InvalidArgument(_))
    ));

    let mut out_of_scope = NewConfirmation::new(draft_id.clone(), "user:local");
    out_of_scope.scope = "install.approve".to_string();
    assert!(matches!(
        store.begin_confirmation(out_of_scope),
        Err(SessionError::InvalidArgument(_))
    ));

    assert!(matches!(
        store.begin_confirmation(
            NewConfirmation::new(draft_id.clone(), "user:local").with_ttl_ms(0)
        ),
        Err(SessionError::InvalidArgument(_))
    ));

    let challenge = store
        .begin_confirmation(NewConfirmation::new(draft_id.clone(), "user:local"))
        .expect("begin");
    store
        .confirm_draft(&challenge.credential(), None)
        .expect("confirm");
    assert!(matches!(
        store.begin_confirmation(NewConfirmation::new(draft_id, "user:local")),
        Err(SessionError::InvalidTransition { .. })
    ));
}

#[test]
fn confirmations_are_listed_and_cleared_with_their_draft() {
    let dir = TempDir::new("list");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock.clone());
    let draft_id = draft(&store, "水彩壁纸");
    let first = store
        .begin_confirmation(NewConfirmation::new(draft_id.clone(), "user:local"))
        .expect("begin 1");
    clock.advance(10);
    let second = store
        .begin_confirmation(NewConfirmation::new(draft_id.clone(), "user:local"))
        .expect("begin 2");

    let listed = store
        .list_confirmations(Some(&draft_id))
        .expect("list confirmations");
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].confirmation_id, first.confirmation_id);
    assert_eq!(listed[1].confirmation_id, second.confirmation_id);
    assert!(listed
        .iter()
        .all(|record| record.state == ConfirmationState::Issued));

    // 删除草稿后，针对它的凭证一起消失，避免残留可被重放的凭证。
    assert!(store.delete_draft(&draft_id).expect("delete draft"));
    assert!(store
        .list_confirmations(Some(&draft_id))
        .expect("list after delete")
        .is_empty());
    let failure = store
        .confirm_draft(&first.credential(), None)
        .expect_err("草稿没了，凭证不能再用");
    assert_eq!(rejection(failure), REASON_UNKNOWN);
}

#[test]
fn verify_confirmation_is_read_only_and_can_be_repeated() {
    let dir = TempDir::new("verify-ok");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock);
    let draft_id = draft(&store, "水彩壁纸");
    let challenge = store
        .begin_confirmation(NewConfirmation::new(draft_id.clone(), "user:local"))
        .expect("begin confirmation");
    let credential = challenge.credential();

    // 只读校验：返回 Issued 记录，不改草稿、不改凭证状态。
    let record = store
        .verify_confirmation(&draft_id, &credential)
        .expect("verify confirmation");
    assert_eq!(record.state, ConfirmationState::Issued);
    assert_eq!(record.confirmation_id, challenge.confirmation_id);
    let after_verify = store
        .get_draft(&draft_id)
        .expect("get draft")
        .expect("draft exists");
    assert_eq!(after_verify.status(), DraftStatus::Pending);
    assert_eq!(
        store
            .confirmation(&challenge.confirmation_id)
            .expect("read")
            .expect("record")
            .state,
        ConfirmationState::Issued
    );

    // verify 可重复（不是消费）：两次都成功、凭证仍 issued。
    store
        .verify_confirmation(&draft_id, &credential)
        .expect("verify again");
    assert_eq!(
        store
            .confirmation(&challenge.confirmation_id)
            .expect("read")
            .expect("record")
            .state,
        ConfirmationState::Issued
    );

    // 既然没被消费，真正的确认仍然成功。
    let confirmed = store
        .confirm_draft(&credential, None)
        .expect("confirm after verify");
    assert_eq!(confirmed.draft.status(), DraftStatus::Confirmed);

    // 消费之后：verify 与 confirm 同样报 replayed。
    let failure = store
        .verify_confirmation(&draft_id, &credential)
        .expect_err("verify after consumed must fail");
    assert_eq!(rejection(failure), REASON_REPLAYED);
}

#[test]
fn verify_confirmation_rejects_without_consuming() {
    let dir = TempDir::new("verify-neg");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock.clone());
    let draft_id = draft(&store, "水彩壁纸");
    let other_draft_id = draft(&store, "周报");
    let challenge = store
        .begin_confirmation(NewConfirmation::new(draft_id.clone(), "user:local"))
        .expect("begin confirmation");
    let credential = challenge.credential();

    // 未知凭证 / 伪造 token / 错 principal / 错 scope。
    let mut unknown = credential.clone();
    unknown.confirmation_id = "conf_missing".to_string();
    let failure = store
        .verify_confirmation(&draft_id, &unknown)
        .expect_err("unknown must fail");
    assert_eq!(rejection(failure), REASON_UNKNOWN);

    let mut forged = credential.clone();
    forged.token = "0".repeat(64);
    let failure = store
        .verify_confirmation(&draft_id, &forged)
        .expect_err("forged must fail");
    assert_eq!(rejection(failure), REASON_FORGED);

    let mut wrong_principal = credential.clone();
    wrong_principal.principal = "user:someone-else".to_string();
    let failure = store
        .verify_confirmation(&draft_id, &wrong_principal)
        .expect_err("wrong principal must fail");
    assert_eq!(rejection(failure), REASON_PRINCIPAL);

    let mut wrong_scope = credential.clone();
    wrong_scope.scope = "install.approve".to_string();
    let failure = store
        .verify_confirmation(&draft_id, &wrong_scope)
        .expect_err("wrong scope must fail");
    assert_eq!(rejection(failure), REASON_SCOPE);

    // `draft_id` 参数与签发记录不符。
    let failure = store
        .verify_confirmation(&other_draft_id, &credential)
        .expect_err("wrong draft id must fail");
    assert_eq!(rejection(failure), REASON_DRAFT);

    // 签发后改草稿。
    store
        .update_pending_draft(&draft_id, Some("水彩壁纸（改）".to_string()), None)
        .expect("update pending draft");
    let failure = store
        .verify_confirmation(&draft_id, &credential)
        .expect_err("draft changed must fail");
    assert_eq!(rejection(failure), REASON_DRAFT_CHANGED);

    // 过期。
    clock.advance(300_001);
    let failure = store
        .verify_confirmation(&draft_id, &credential)
        .expect_err("expired must fail");
    assert_eq!(rejection(failure), REASON_EXPIRED);

    // 全程只读：凭证仍 issued、草稿仍 pending。
    assert_eq!(
        store
            .confirmation(&challenge.confirmation_id)
            .expect("read")
            .expect("record")
            .state,
        ConfirmationState::Issued
    );
    assert_eq!(
        store
            .get_draft(&draft_id)
            .expect("get")
            .expect("draft")
            .status(),
        DraftStatus::Pending
    );
}
