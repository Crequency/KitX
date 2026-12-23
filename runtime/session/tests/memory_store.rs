//! MemoryStore 端到端测试（未在本轮运行）。
//!
//! 可审计确认（一次性凭证）的测试在 `tests/confirm_credentials.rs`；
//! 本文件只覆盖旧的 `confirm_draft_unverified` 生命周期与持久化语义。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_agent_session::{
    Clock, DraftStatus, FileLockBackend, LockBackend, LockMode, ManualClock, MemoryItem,
    MemoryKind, MemoryQuery, MemorySource, MemoryStore, MemoryStoreConfig, NewDraft, SessionId,
    REDACTED,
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
            "kitx-agent-session-mem-it-{tag}-{}-{nanos}-{unique}",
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

fn store(dir: &TempDir, clock: Arc<ManualClock>) -> MemoryStore {
    let clock: Arc<dyn Clock> = clock;
    let config = MemoryStoreConfig::default().with_clock(clock);
    MemoryStore::open_with_config(dir.path().join("memory"), config).expect("open memory store")
}

fn json(text: &str) -> JsonValue {
    parse_json(text).expect("valid json fixture")
}

fn source(kind: &str, session: &str) -> MemorySource {
    MemorySource::new(kind)
        .with_session(session)
        .with_entry("e-1")
        .with_trace("trace-1")
        .with_detail("fixture")
}

#[test]
fn preference_roundtrip_and_idempotent_replay() {
    let dir = TempDir::new("pref");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = store(&dir, clock.clone());
    let source = source("user", "sess_alpha");

    let first = store
        .set_preference(
            "image.style",
            JsonValue::String("watercolor".to_string()),
            source.clone(),
        )
        .expect("set preference");
    assert!(first.created);
    assert!(first.changed);
    assert_eq!(first.preference.created_at_unix_ms, 1_000);
    assert_eq!(first.preference.updated_at_unix_ms, 1_000);
    assert_eq!(store.revision().expect("revision"), 1);

    // 相同 value/source 的重放：幂等，不增 revision。
    let replay = store
        .set_preference(
            "image.style",
            JsonValue::String("watercolor".to_string()),
            source.clone(),
        )
        .expect("replay preference");
    assert!(!replay.created);
    assert!(!replay.changed);
    assert_eq!(store.revision().expect("revision"), 1);

    clock.advance(5);
    let updated = store
        .set_preference(
            "image.style",
            JsonValue::String("ink".to_string()),
            source.clone(),
        )
        .expect("update preference");
    assert!(!updated.created);
    assert!(updated.changed);
    assert_eq!(updated.preference.created_at_unix_ms, 1_000);
    assert_eq!(updated.preference.updated_at_unix_ms, 1_005);
    assert_eq!(store.revision().expect("revision"), 2);

    let reopened = MemoryStore::open(dir.path().join("memory")).expect("reopen");
    let loaded = reopened
        .get_preference("image.style")
        .expect("get preference")
        .expect("preference exists");
    assert_eq!(loaded.value.as_str(), Some("ink"));
    assert_eq!(loaded.source.session_id.as_deref(), Some("sess_alpha"));
    assert_eq!(loaded.source.entry_id.as_deref(), Some("e-1"));
    assert_eq!(reopened.list_preferences().expect("list").len(), 1);
}

#[test]
fn draft_lifecycle_confirmation_and_persistence() {
    let dir = TempDir::new("draft");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = store(&dir, clock.clone());

    let created = store
        .create_draft(NewDraft::new(
            "水彩壁纸",
            json(r#"{"nodes":[{"capability":"image.styleTransfer@1"}]}"#),
            source("trace", "sess_alpha"),
        ))
        .expect("create draft");
    assert!(created.changed);
    assert_eq!(created.draft.status(), DraftStatus::Pending);
    assert_eq!(
        created.draft.confirmation,
        kitx_agent_session::DraftConfirmation::Pending
    );
    let draft_id = created.draft.draft_id.clone();

    clock.advance(10);
    let confirmed = store
        .confirm_draft_unverified(&draft_id, "user:local", Some("approved"))
        .expect("confirm draft");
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
    let revision_after_confirm = store.revision().expect("revision");

    // 重复确认是幂等的：不覆盖首次确认时间/确认人，也不增 revision。
    clock.advance(10);
    let repeated = store
        .confirm_draft_unverified(&draft_id, "someone-else", Some("duplicate"))
        .expect("idempotent confirm");
    assert!(!repeated.changed);
    assert_eq!(repeated.draft.confirmation.decided_by(), Some("user:local"));
    assert_eq!(
        repeated.draft.confirmation.decided_at_unix_ms(),
        Some(1_010)
    );
    assert_eq!(store.revision().expect("revision"), revision_after_confirm);

    assert!(matches!(
        store.reject_draft(&draft_id, "user:local", Some("late")),
        Err(kitx_agent_session::SessionError::InvalidTransition { .. })
    ));
    assert!(matches!(
        store.update_pending_draft(&draft_id, Some("new title".to_string()), None),
        Err(kitx_agent_session::SessionError::InvalidTransition { .. })
    ));

    let second = store
        .create_draft(NewDraft::new(
            "周报",
            json(r#"{"nodes":[]}"#),
            source("trace", "sess_beta"),
        ))
        .expect("create second draft");
    let second_id = second.draft.draft_id.clone();
    clock.advance(5);
    let rejected = store
        .reject_draft(&second_id, "user:local", Some("not useful"))
        .expect("reject draft");
    assert!(rejected.changed);
    assert_eq!(rejected.draft.status(), DraftStatus::Rejected);
    let revision_after_reject = store.revision().expect("revision");
    let repeated_reject = store
        .reject_draft(&second_id, "user:local", None)
        .expect("idempotent reject");
    assert!(!repeated_reject.changed);
    assert_eq!(store.revision().expect("revision"), revision_after_reject);
    assert!(matches!(
        store.confirm_draft_unverified(&second_id, "user:local", None),
        Err(kitx_agent_session::SessionError::InvalidTransition { .. })
    ));

    let reopened = MemoryStore::open(dir.path().join("memory")).expect("reopen");
    let draft = reopened
        .get_draft(&draft_id)
        .expect("get draft")
        .expect("draft exists");
    assert_eq!(draft.status(), DraftStatus::Confirmed);
    assert_eq!(draft.confirmation.decided_by(), Some("user:local"));
    assert_eq!(
        reopened
            .list_drafts(Some(DraftStatus::Rejected))
            .expect("list")
            .len(),
        1
    );
    assert_eq!(
        reopened
            .list_drafts(Some(DraftStatus::Pending))
            .expect("list")
            .len(),
        0
    );
}

#[test]
fn memory_query_by_text_kind_source_and_status() {
    let dir = TempDir::new("query");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = store(&dir, clock);

    store
        .set_preference(
            "image.style",
            JsonValue::String("watercolor".to_string()),
            source("user", "sess_alpha"),
        )
        .expect("pref 1");
    store
        .set_preference(
            "theme",
            JsonValue::String("dark".to_string()),
            source("user", "sess_beta"),
        )
        .expect("pref 2");
    let draft_alpha = store
        .create_draft(NewDraft::new(
            "水彩壁纸",
            json(r#"{"style":"watercolor"}"#),
            source("trace", "sess_alpha"),
        ))
        .expect("draft alpha");
    store
        .create_draft(NewDraft::new(
            "周报",
            json(r#"{"kind":"summary"}"#),
            source("trace", "sess_beta"),
        ))
        .expect("draft beta");

    let text_hits = store
        .query_memories(&MemoryQuery::new().with_text("watercolor"))
        .expect("text query");
    assert_eq!(text_hits.len(), 2);
    assert!(text_hits
        .iter()
        .any(|item| matches!(item, MemoryItem::Preference(preference) if preference.key.as_str() == "image.style")));

    let alpha_hits = store
        .query_memories(&MemoryQuery::new().with_source_session("sess_alpha"))
        .expect("source query");
    assert_eq!(alpha_hits.len(), 2);

    let preferences_only = store
        .query_memories(&MemoryQuery::new().with_kind(MemoryKind::Preference))
        .expect("kind query");
    assert_eq!(preferences_only.len(), 2);
    assert!(preferences_only
        .iter()
        .all(|item| item.kind() == MemoryKind::Preference));

    let pending = store
        .query_memories(&MemoryQuery::new().with_draft_status(DraftStatus::Pending))
        .expect("status query");
    assert_eq!(pending.len(), 2);
    store
        .confirm_draft_unverified(&draft_alpha.draft.draft_id, "user:local", None)
        .expect("confirm alpha");
    let pending_after = store
        .query_memories(&MemoryQuery::new().with_draft_status(DraftStatus::Pending))
        .expect("status query 2");
    assert_eq!(pending_after.len(), 1);
    let confirmed_hits = store
        .query_memories(&MemoryQuery::new().with_draft_status(DraftStatus::Confirmed))
        .expect("status query 3");
    assert_eq!(confirmed_hits.len(), 1);

    let chinese_hits = store.search("水彩").expect("search");
    assert_eq!(chinese_hits.len(), 1);
    assert_eq!(chinese_hits[0].kind(), MemoryKind::WorkflowDraft);
}

#[test]
fn clear_by_session_and_clear_all() {
    let dir = TempDir::new("clear");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = store(&dir, clock);

    store
        .set_preference(
            "image.style",
            JsonValue::String("watercolor".to_string()),
            source("user", "sess_alpha"),
        )
        .expect("pref alpha");
    store
        .set_preference(
            "theme",
            JsonValue::String("dark".to_string()),
            source("user", "sess_beta"),
        )
        .expect("pref beta");
    store
        .create_draft(NewDraft::new(
            "水彩壁纸",
            json(r#"{}"#),
            source("trace", "sess_alpha"),
        ))
        .expect("draft alpha");
    let beta_draft = store
        .create_draft(NewDraft::new(
            "周报",
            json(r#"{}"#),
            source("trace", "sess_beta"),
        ))
        .expect("draft beta");

    let alpha = SessionId::parse("sess_alpha").expect("session id");
    let cleared = store.clear_by_session(&alpha).expect("clear by session");
    assert_eq!(cleared.preferences_removed, 1);
    assert_eq!(cleared.drafts_removed, 1);
    assert_eq!(store.list_preferences().expect("prefs").len(), 1);
    let drafts = store.list_drafts(None).expect("drafts");
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].draft_id, beta_draft.draft.draft_id);

    let revision_before = store.revision().expect("revision");
    let all = store.clear_all().expect("clear all");
    assert_eq!(all.preferences_removed, 1);
    assert_eq!(all.drafts_removed, 1);
    assert_eq!(store.list_preferences().expect("prefs").len(), 0);
    assert_eq!(store.list_drafts(None).expect("drafts").len(), 0);
    assert!(store.revision().expect("revision") > revision_before);

    let reopened = MemoryStore::open(dir.path().join("memory")).expect("reopen");
    assert_eq!(reopened.list_preferences().expect("prefs").len(), 0);
    assert_eq!(reopened.list_drafts(None).expect("drafts").len(), 0);
}

#[test]
fn redaction_covers_sensitive_preference_key_and_draft_workflow() {
    let dir = TempDir::new("redact");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = store(&dir, clock);

    let preference = store
        .set_preference(
            "openai.apiKey",
            JsonValue::String("sk-live-secret".to_string()),
            source("user", "sess_alpha"),
        )
        .expect("set secret preference");
    assert_eq!(preference.preference.value.as_str(), Some(REDACTED));
    assert!(preference
        .redacted_fields
        .contains(&"/openai.apiKey".to_string()));

    let draft = store
        .create_draft(NewDraft::new(
            "带凭据的草稿",
            json(r#"{"headers":{"Authorization":"Bearer DRAFT-SECRET"},"style":"watercolor"}"#),
            source("trace", "sess_alpha"),
        ))
        .expect("create draft with secret");
    assert_eq!(
        draft
            .draft
            .workflow
            .lookup("headers")
            .and_then(|headers| headers.lookup("Authorization"))
            .and_then(|value| value.as_str()),
        Some(REDACTED)
    );
    assert!(draft
        .redacted_fields
        .contains(&"/workflow/headers/Authorization".to_string()));

    let text = fs::read_to_string(store.snapshot_path()).expect("read memory.json");
    assert!(!text.contains("sk-live-secret"));
    assert!(!text.contains("DRAFT-SECRET"));
    assert!(text.contains(REDACTED));
}

#[test]
fn memory_lock_rejects_and_queue_times_out() {
    let dir = TempDir::new("lock");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = store(&dir, clock);
    let held = FileLockBackend
        .try_acquire(&store.lock_path())
        .expect("try_acquire io")
        .expect("hold memory lock");
    let error = store
        .set_preference(
            "theme",
            JsonValue::String("dark".to_string()),
            source("user", "sess_alpha"),
        )
        .expect_err("second writer must be rejected");
    assert!(matches!(
        error,
        kitx_agent_session::SessionError::Locked { .. }
    ));
    drop(held);
    store
        .set_preference(
            "theme",
            JsonValue::String("dark".to_string()),
            source("user", "sess_alpha"),
        )
        .expect("after release");

    let queue_dir = TempDir::new("lock-queue");
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(1_000));
    let config = MemoryStoreConfig::default()
        .with_clock(clock)
        .with_lock_mode(LockMode::Queue { timeout_ms: 30 });
    let queue_store = MemoryStore::open_with_config(queue_dir.path().join("memory"), config)
        .expect("open queue store");
    let held = FileLockBackend
        .try_acquire(&queue_store.lock_path())
        .expect("try_acquire io")
        .expect("hold memory lock");
    let error = queue_store
        .set_preference(
            "theme",
            JsonValue::String("dark".to_string()),
            source("user", "sess_alpha"),
        )
        .expect_err("queue should time out");
    match error {
        kitx_agent_session::SessionError::LockTimeout { timeout_ms, .. } => {
            assert_eq!(timeout_ms, 30)
        }
        other => panic!("unexpected error: {other:?}"),
    }
    drop(held);
}

#[test]
fn corrupt_memory_snapshot_fails_closed() {
    let dir = TempDir::new("corrupt");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = store(&dir, clock);
    store
        .set_preference(
            "theme",
            JsonValue::String("dark".to_string()),
            source("user", "sess_alpha"),
        )
        .expect("seed preference");

    fs::write(store.snapshot_path(), b"{ this is not json").expect("corrupt snapshot");
    let error = store.snapshot().expect_err("snapshot must fail closed");
    assert!(matches!(
        error,
        kitx_agent_session::SessionError::Corrupt { .. }
    ));
    // 不自动清空用户记忆：文件仍在，交由操作员隔离 / 修复。
    assert!(
        fs::metadata(store.snapshot_path())
            .expect("file remains")
            .len()
            > 0
    );
}
