//! SessionStore 端到端测试（未在本轮运行）。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kitx_agent_session::{
    kinds, AppendRequest, Clock, ContextWindowPolicy, CreateSessionRequest, LockMode, ManualClock,
    RecoveryStrategy, RedactionHook, RedactionReport, RedactionSurface, SessionError, SessionStore,
    SessionStoreConfig, TRANSCRIPT_FILE,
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
            "kitx-agent-session-it-{tag}-{}-{nanos}-{unique}",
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

fn store(dir: &TempDir, clock: Arc<ManualClock>) -> SessionStore {
    let clock: Arc<dyn Clock> = clock;
    let config = SessionStoreConfig::default().with_clock(clock);
    SessionStore::open_with_config(dir.path().join("sessions"), config).expect("open store")
}

fn json(text: &str) -> JsonValue {
    parse_json(text).expect("valid json fixture")
}

#[test]
fn append_reload_and_idempotent_replay() {
    let dir = TempDir::new("append-reload");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = store(&dir, clock.clone());

    let mut handle = store
        .create_session(
            CreateSessionRequest::new()
                .with_title("水彩壁纸")
                .with_host_node_id("node-a"),
        )
        .expect("create session");
    assert!(handle.is_empty());

    let user = handle
        .append(
            AppendRequest::new(kinds::USER, json(r#"{"text":"把照片做成水彩画"}"#))
                .with_entry_id("e-1"),
        )
        .expect("append user");
    assert!(user.appended);
    assert_eq!(user.seq(), 1);
    assert_eq!(user.entry.at_unix_ms, 1_000);

    clock.advance(5);
    let assistant = handle
        .append(
            AppendRequest::new(kinds::ASSISTANT, json(r#"{"text":"好的"}"#))
                .with_entry_id("e-2")
                .with_group("turn-1"),
        )
        .expect("append assistant");
    assert!(assistant.appended);
    assert_eq!(assistant.seq(), 2);
    assert_eq!(assistant.entry.at_unix_ms, 1_005);

    let window = handle.context_window(&ContextWindowPolicy::new(1_000));
    assert_eq!(window.included_seqs(), vec![1, 2]);
    assert_eq!(window.omitted_count, 0);

    // 同一 entryId + 相同内容：幂等重放，不落盘、seq 不变。
    let replay = handle
        .append(
            AppendRequest::new(kinds::USER, json(r#"{"text":"把照片做成水彩画"}"#))
                .with_entry_id("e-1"),
        )
        .expect("idempotent replay");
    assert!(!replay.appended);
    assert_eq!(replay.seq(), 1);
    assert_eq!(handle.len(), 2);

    // 同一 entryId + 不同内容：明确冲突。
    let conflict = handle
        .append(AppendRequest::new(kinds::USER, json(r#"{"text":"changed"}"#)).with_entry_id("e-1"))
        .expect_err("content conflict");
    assert!(matches!(conflict, SessionError::IdempotencyConflict { .. }));

    let id = handle.id().clone();
    drop(handle);

    let snapshot = store.load_snapshot(&id).expect("load snapshot");
    assert_eq!(snapshot.revision(), 2);
    assert_eq!(snapshot.meta.title.as_deref(), Some("水彩壁纸"));
    assert_eq!(snapshot.meta.host_node_id.as_deref(), Some("node-a"));
    assert_eq!(snapshot.latest_seq(), Some(2));
    assert_eq!(snapshot.entries[1].group.as_deref(), Some("turn-1"));

    // 读取幂等：重复 load 结果完全相同，不会追加记录。
    let snapshot_again = store.load_snapshot(&id).expect("load snapshot again");
    assert_eq!(snapshot, snapshot_again);

    let mut reopened = store.open_session(&id).expect("reopen writer");
    assert_eq!(reopened.revision(), 2);
    assert!(reopened.entry_by_id("e-1").is_some());
    reopened
        .set_title(Some("重命名".to_string()))
        .expect("set title");
    drop(reopened);
    assert_eq!(
        store
            .load_snapshot(&id)
            .expect("load after rename")
            .meta
            .title
            .as_deref(),
        Some("重命名")
    );

    let summaries = store.list_sessions().expect("list sessions");
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].entry_count, 2);
}

#[test]
fn append_checked_reports_revision_conflict() {
    let dir = TempDir::new("append-checked");
    let clock = Arc::new(ManualClock::new(10));
    let store = store(&dir, clock);
    let mut handle = store
        .create_session(CreateSessionRequest::new())
        .expect("create");

    handle
        .append_checked(0, AppendRequest::new("note", json(r#"{"n":1}"#)))
        .expect("append at revision 0");
    let error = handle
        .append_checked(0, AppendRequest::new("note", json(r#"{"n":2}"#)))
        .expect_err("stale revision");
    match error {
        SessionError::RevisionConflict { expected, actual } => {
            assert_eq!(expected, 0);
            assert_eq!(actual, 1);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    handle
        .append_checked(1, AppendRequest::new("note", json(r#"{"n":2}"#)))
        .expect("append at revision 1");
    assert_eq!(handle.revision(), 2);
}

#[test]
fn second_writer_is_rejected_and_lock_released_on_drop() {
    let dir = TempDir::new("lock-reject");
    let clock = Arc::new(ManualClock::new(10));
    let store = store(&dir, clock);
    let first = store
        .create_session(CreateSessionRequest::new())
        .expect("create");
    let id = first.id().clone();

    let error = match store.open_session(&id) {
        Ok(_) => panic!("second writer must not acquire the session"),
        Err(error) => error,
    };
    assert!(matches!(&error, SessionError::Locked { .. }));
    assert_eq!(error.code(), "session.locked");
    assert!(error.is_lock_contention());

    drop(first);
    let reopened = store.open_session(&id).expect("lock released after drop");
    drop(reopened);
}

#[test]
fn queue_mode_waits_for_previous_writer() {
    let dir = TempDir::new("lock-queue");
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(10));
    let config = SessionStoreConfig::default()
        .with_clock(clock)
        .with_lock_mode(LockMode::Queue { timeout_ms: 5_000 });
    let store =
        SessionStore::open_with_config(dir.path().join("sessions"), config).expect("open store");
    let first = store
        .create_session(CreateSessionRequest::new())
        .expect("create");
    let id = first.id().clone();

    let background = store.clone();
    let background_id = id.clone();
    let waiter = std::thread::spawn(move || background.open_session(&background_id));
    std::thread::sleep(Duration::from_millis(120));
    drop(first);

    match waiter.join().expect("waiter thread") {
        Ok(handle) => drop(handle),
        Err(error) => panic!("queue mode failed to acquire after release: {error}"),
    }
}

#[test]
fn partial_tail_is_ignored_then_truncated_on_writer_open() {
    let dir = TempDir::new("tail");
    let clock = Arc::new(ManualClock::new(10));
    let store = store(&dir, clock);
    let mut handle = store
        .create_session(CreateSessionRequest::new())
        .expect("create");
    handle
        .append(AppendRequest::new("user", json(r#"{"text":"one"}"#)))
        .expect("append 1");
    handle
        .append(AppendRequest::new("assistant", json(r#"{"text":"two"}"#)))
        .expect("append 2");
    let id = handle.id().clone();
    let transcript = store.session_dir(&id).join(TRANSCRIPT_FILE);
    drop(handle);

    let mut bytes = fs::read(&transcript).expect("read transcript");
    let partial_tail = b"{\"seq\":3,\"entry";
    bytes.extend_from_slice(partial_tail);
    fs::write(&transcript, &bytes).expect("append partial bytes");

    let snapshot = store.load_snapshot(&id).expect("lenient snapshot");
    assert_eq!(snapshot.entries.len(), 2);
    assert_eq!(snapshot.tail_discarded_bytes, partial_tail.len() as u64);

    let mut reopened = store.open_session(&id).expect("open writer");
    assert_eq!(
        reopened.load_report().tail_discarded_bytes,
        partial_tail.len() as u64
    );
    assert_eq!(reopened.len(), 2);
    let appended = reopened
        .append(AppendRequest::new("note", json(r#"{"text":"three"}"#)))
        .expect("append after recovery");
    assert_eq!(appended.seq(), 3);
    drop(reopened);

    let after = store.load_snapshot(&id).expect("load after append");
    assert_eq!(after.entries.len(), 3);
    assert_eq!(after.tail_discarded_bytes, 0);
}

#[test]
fn corrupt_line_fails_closed_and_recovery_quarantines_suffix() {
    let dir = TempDir::new("corrupt");
    let clock = Arc::new(ManualClock::new(10));
    let store = store(&dir, clock);
    let mut handle = store
        .create_session(CreateSessionRequest::new())
        .expect("create");
    for index in 1..=3 {
        handle
            .append(AppendRequest::new(
                "note",
                json(&format!(r#"{{"n":{index}}}"#)),
            ))
            .expect("append");
    }
    let id = handle.id().clone();
    let transcript = store.session_dir(&id).join(TRANSCRIPT_FILE);
    drop(handle);

    let original = fs::read_to_string(&transcript).expect("read transcript text");
    let lines: Vec<&str> = original.lines().collect();
    assert_eq!(lines.len(), 3);
    let corrupted = format!("{}\n{{not-json}}\n{}\n", lines[0], lines[2]);
    fs::write(&transcript, corrupted.as_bytes()).expect("write corrupt transcript");

    let load_error = store.load_snapshot(&id).expect_err("corrupt snapshot");
    match load_error {
        SessionError::Corrupt { line, .. } => assert_eq!(line, Some(2)),
        other => panic!("unexpected error: {other:?}"),
    }
    let open_error = match store.open_session(&id) {
        Ok(_) => panic!("corrupt session must not open for writing"),
        Err(error) => error,
    };
    assert_eq!(open_error.code(), "session.corrupt");

    let report = store
        .recover_session(&id, RecoveryStrategy::QuarantineUnreadableSuffix)
        .expect("recover");
    assert_eq!(report.kept_entries, 1);
    assert!(report.quarantined_bytes > 0);
    assert_eq!(report.quarantined_paths.len(), 1);
    assert!(!report.meta_rebuilt);
    let quarantined =
        fs::read_to_string(&report.quarantined_paths[0]).expect("read quarantine file");
    assert!(quarantined.contains("{not-json}"));
    assert!(quarantined.contains(r#"{"n":3}"#));

    let snapshot = store.load_snapshot(&id).expect("snapshot after recovery");
    assert_eq!(snapshot.entries.len(), 1);
    let mut reopened = store.open_session(&id).expect("open after recovery");
    let appended = reopened
        .append(AppendRequest::new("note", json(r#"{"n":2}"#)))
        .expect("append after recovery");
    assert_eq!(appended.seq(), 2);
}

#[test]
fn corrupt_metadata_is_rebuilt_from_transcript_by_recovery() {
    let dir = TempDir::new("meta-corrupt");
    let clock = Arc::new(ManualClock::new(10));
    let store = store(&dir, clock);
    let mut handle = store
        .create_session(CreateSessionRequest::new().with_title("draft-title"))
        .expect("create");
    handle
        .append(AppendRequest::new("user", json(r#"{"text":"hello"}"#)))
        .expect("append 1");
    handle
        .append(AppendRequest::new("assistant", json(r#"{"text":"hi"}"#)))
        .expect("append 2");
    let id = handle.id().clone();
    let meta_path = store.session_dir(&id).join("session.json");
    drop(handle);

    fs::write(&meta_path, b"{ not json").expect("corrupt metadata");
    assert!(matches!(
        store.load_snapshot(&id),
        Err(SessionError::Corrupt { .. })
    ));

    let report = store
        .recover_session(&id, RecoveryStrategy::QuarantineUnreadableSuffix)
        .expect("recover");
    assert!(report.meta_rebuilt);
    assert_eq!(report.kept_entries, 2);
    assert!(report
        .quarantined_paths
        .iter()
        .any(|path| path.ends_with("session.json") || path.to_string_lossy().contains("session-")));

    let snapshot = store.load_snapshot(&id).expect("load after meta rebuild");
    assert_eq!(snapshot.entries.len(), 2);
    assert_eq!(snapshot.meta.title, None);
}

#[test]
fn default_redaction_removes_secret_before_persisting() {
    let dir = TempDir::new("redact");
    let clock = Arc::new(ManualClock::new(10));
    let store = store(&dir, clock);
    let mut handle = store
        .create_session(CreateSessionRequest::new())
        .expect("create");
    let outcome = handle
        .append(AppendRequest::new(
            "tool_call",
            json(
                r#"{"capability":"kitx.ai.chat@1","headers":{"Authorization":"Bearer SECRET-TOKEN"},"prompt":"hi"}"#,
            ),
        ))
        .expect("append");
    assert!(outcome
        .redacted_fields
        .contains(&"/headers/Authorization".to_string()));
    assert_eq!(
        outcome
            .entry
            .payload
            .lookup("headers")
            .and_then(|headers| headers.lookup("Authorization"))
            .and_then(|value| value.as_str()),
        Some("[REDACTED]")
    );
    let id = handle.id().clone();
    let transcript = store.session_dir(&id).join(TRANSCRIPT_FILE);
    drop(handle);

    let text = fs::read_to_string(&transcript).expect("read transcript");
    assert!(!text.contains("SECRET-TOKEN"));
    assert!(text.contains("[REDACTED]"));
    assert!(text.contains("kitx.ai.chat@1"));
}

struct FailingRedactor;

impl RedactionHook for FailingRedactor {
    fn redact(
        &self,
        _surface: RedactionSurface,
        _value: &mut JsonValue,
    ) -> Result<RedactionReport, String> {
        Err("policy unavailable".to_string())
    }
}

#[test]
fn redaction_failure_blocks_write() {
    let dir = TempDir::new("redact-fail");
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(10));
    let redactor: Arc<dyn RedactionHook> = Arc::new(FailingRedactor);
    let config = SessionStoreConfig::default()
        .with_clock(clock)
        .with_redactor(redactor);
    let store =
        SessionStore::open_with_config(dir.path().join("sessions"), config).expect("open store");
    let mut handle = store
        .create_session(CreateSessionRequest::new())
        .expect("create");
    let error = handle
        .append(AppendRequest::new("user", json(r#"{"text":"blocked"}"#)))
        .expect_err("redaction must fail closed");
    assert!(matches!(error, SessionError::RedactionRejected { .. }));
    assert_eq!(handle.len(), 0);
    let id = handle.id().clone();
    let transcript = store.session_dir(&id).join(TRANSCRIPT_FILE);
    drop(handle);

    let bytes = fs::read(&transcript).expect("read transcript");
    assert!(bytes.is_empty());
    assert_eq!(store.load_snapshot(&id).expect("snapshot").entries.len(), 0);
}

#[test]
fn context_window_through_handle_respects_groups() {
    let dir = TempDir::new("context");
    let clock = Arc::new(ManualClock::new(10));
    let store = store(&dir, clock);
    let mut handle = store
        .create_session(CreateSessionRequest::new())
        .expect("create");
    for index in 1..=4 {
        let mut request = AppendRequest::new("note", json(&format!(r#"{{"text":"{index}"}}"#)))
            .with_token_estimate(if index == 1 { 10 } else { 20 });
        if index == 2 || index == 3 {
            request = request.with_group("turn-1");
        }
        handle.append(request).expect("append");
    }
    let window = handle.context_window(&ContextWindowPolicy::new(45).with_reserve(0));
    // 最新 20 可留；turn-1 整组 40 放不下 -> 停止；最旧 10 也省略。
    assert_eq!(window.included_seqs(), vec![4]);
    assert_eq!(window.omitted_seqs, vec![1, 2, 3]);
    assert_eq!(window.used_tokens, 20);
    assert_eq!(window.budget_tokens, 45);
}
