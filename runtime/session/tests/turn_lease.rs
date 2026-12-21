//! ActiveTurnLease（活动回合租约）端到端测试：获取 / 续租 / 释放、冲突 fail-closed、
//! 过期接管与 turn_seq 递增、带租约追加校验、普通追加受活动租约约束、单宿主所有权、
//! 零 TTL / 时钟回拨 / 溢出拒绝与旧版 session.json 向后兼容。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_agent_session::{
    kinds, AppendRequest, Clock, CreateSessionRequest, ManualClock, NewEntry, SessionError,
    SessionStore, SessionStoreConfig, SESSION_META_FILE, TRANSCRIPT_FILE,
};
use kitx_standard::json::{parse_json, to_json_string, JsonValue};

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
            "kitx-agent-session-lease-{tag}-{}-{nanos}-{unique}",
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

fn new_entry(n: u64) -> NewEntry {
    AppendRequest::new(kinds::USER, json(&format!(r#"{{"text":"msg-{n}"}}"#)))
}

fn transcript_bytes(store: &SessionStore, id: &kitx_agent_session::SessionId) -> Vec<u8> {
    fs::read(store.session_dir(id).join(TRANSCRIPT_FILE)).expect("read transcript")
}

#[test]
fn lease_acquire_renew_release_roundtrip_persists_and_clears() {
    let dir = TempDir::new("roundtrip");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = store(&dir, clock.clone());
    let mut handle = store
        .create_session(CreateSessionRequest::new().with_host_node_id("node-a"))
        .expect("create");
    let id = handle.id().clone();

    assert!(handle.active_turn_lease().is_none());

    let lease = handle
        .acquire_turn_lease("node-a", Some("run-1"), 500, Some(0))
        .expect("acquire lease");
    assert!(lease.lease_id.starts_with("lease_"));
    assert_eq!(lease.turn_seq, 1);
    assert_eq!(lease.owner_host_node_id, "node-a");
    assert_eq!(lease.acquired_at_unix_ms, 1_000);
    assert_eq!(lease.expires_at_unix_ms, 1_500);
    assert_eq!(lease.run_id.as_deref(), Some("run-1"));
    assert_eq!(handle.active_turn_lease(), Some(&lease));

    // session.json 里确实持久化了 activeTurnLease。
    let meta_text = fs::read_to_string(store.session_dir(&id).join(SESSION_META_FILE))
        .expect("read session.json");
    assert!(meta_text.contains("activeTurnLease"));
    assert!(meta_text.contains(&lease.lease_id));

    // 续租：仅匹配 lease_id 且未过期时刷新 expires_at。
    clock.advance(200);
    let renewed = handle
        .renew_turn_lease(&lease.lease_id, 800)
        .expect("renew lease");
    assert_eq!(renewed.lease_id, lease.lease_id);
    assert_eq!(renewed.turn_seq, 1);
    assert_eq!(renewed.acquired_at_unix_ms, 1_000);
    assert_eq!(renewed.expires_at_unix_ms, 2_000);

    // 错误 lease_id 续租 / 释放均 fail-closed。
    let bad_renew = handle
        .renew_turn_lease("lease_other", 800)
        .expect_err("wrong lease id renew");
    assert!(matches!(bad_renew, SessionError::TurnLeaseConflict { .. }));
    assert_eq!(bad_renew.code(), "session.turn_lease_conflict");
    let bad_release = handle
        .release_turn_lease("lease_other")
        .expect_err("wrong lease id release");
    assert!(matches!(
        bad_release,
        SessionError::TurnLeaseConflict { .. }
    ));

    // 释放：匹配 lease_id 才清除。
    handle
        .release_turn_lease(&lease.lease_id)
        .expect("release lease");
    assert!(handle.active_turn_lease().is_none());
    drop(handle);

    let meta_after = fs::read_to_string(store.session_dir(&id).join(SESSION_META_FILE))
        .expect("read session.json after release");
    assert!(!meta_after.contains("activeTurnLease"));
    let reopened = store.open_session(&id).expect("reopen");
    assert!(reopened.active_turn_lease().is_none());
}

#[test]
fn active_unexpired_lease_rejects_second_acquire_fail_closed() {
    let dir = TempDir::new("conflict");
    let clock = Arc::new(ManualClock::new(2_000));
    let store = store(&dir, clock.clone());
    let mut handle = store
        .create_session(CreateSessionRequest::new().with_host_node_id("node-a"))
        .expect("create");
    let first = handle
        .acquire_turn_lease("node-a", None, 1_000, None)
        .expect("first lease");

    let error = handle
        .acquire_turn_lease("node-b", Some("run-2"), 1_000, None)
        .expect_err("active lease must block second acquire");
    assert!(matches!(error, SessionError::TurnLeaseConflict { .. }));
    assert_eq!(error.code(), "session.turn_lease_conflict");
    // 租约未被覆盖。
    assert_eq!(handle.active_turn_lease(), Some(&first));

    // expected_revision 不匹配（即使 lease 已过期）也要报 revision_conflict。
    clock.advance(2_000);
    let revision_error = handle
        .acquire_turn_lease("node-a", None, 1_000, Some(999))
        .expect_err("revision mismatch");
    match revision_error {
        SessionError::RevisionConflict { expected, actual } => {
            assert_eq!(expected, 999);
            assert_eq!(actual, 0);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(handle.active_turn_lease(), Some(&first));
}

#[test]
fn expired_lease_is_recovered_or_taken_over_with_incremented_turn_seq() {
    let dir = TempDir::new("expire");
    let clock = Arc::new(ManualClock::new(5_000));
    let store = store(&dir, clock.clone());
    let mut handle = store
        .create_session(CreateSessionRequest::new().with_host_node_id("node-a"))
        .expect("create");
    let id = handle.id().clone();

    let first = handle
        .acquire_turn_lease("node-a", Some("run-1"), 100, None)
        .expect("first lease");
    assert_eq!(first.turn_seq, 1);

    // 未过期：recover 不清理。
    assert!(handle
        .recover_expired_lease()
        .expect("recover while valid")
        .is_none());

    // 到达 expires_at（now >= expires）：过期；续租与带租约追加都拒绝。
    clock.advance(100);
    let renew_error = handle
        .renew_turn_lease(&first.lease_id, 100)
        .expect_err("expired lease cannot renew");
    assert_eq!(renew_error.code(), "session.turn_lease_conflict");
    let append_error = handle
        .append_with_lease(&first.lease_id, 0, new_entry(1))
        .expect_err("expired lease cannot append");
    assert_eq!(append_error.code(), "session.turn_lease_conflict");
    assert!(transcript_bytes(&store, &id).is_empty());

    // 重启（重新打开）后 recover_expired_lease 清理并返回被清理租约。
    drop(handle);
    let mut reopened = store.open_session(&id).expect("reopen");
    assert_eq!(reopened.active_turn_lease(), Some(&first));
    let recovered = reopened
        .recover_expired_lease()
        .expect("recover expired")
        .expect("expired lease returned");
    assert_eq!(recovered.lease_id, first.lease_id);
    assert!(reopened.active_turn_lease().is_none());

    // 再次获取：同一 host 接管，turn_seq 继续递增（不因 recover 重置）。
    let second = reopened
        .acquire_turn_lease("node-a", Some("run-2"), 100, Some(0))
        .expect("acquire after recover");
    assert_eq!(second.turn_seq, 2);

    // 另一种情况：不调用 recover，直接由同一 host 接管过期租约并递增 turn_seq。
    clock.advance(100);
    let third = reopened
        .acquire_turn_lease("node-a", None, 100, Some(0))
        .expect("takeover expired lease");
    assert_eq!(third.turn_seq, 3);
    assert_ne!(third.lease_id, second.lease_id);
    assert_eq!(third.owner_host_node_id, "node-a");
}

#[test]
fn cross_host_takeover_is_rejected_even_after_lease_expiry() {
    let dir = TempDir::new("cross-host");
    let clock = Arc::new(ManualClock::new(8_000));
    let store = store(&dir, clock.clone());
    let mut handle = store
        .create_session(CreateSessionRequest::new().with_host_node_id("node-a"))
        .expect("create");
    let first = handle
        .acquire_turn_lease("node-a", Some("run-1"), 100, None)
        .expect("first lease");

    // 租约过期后，跨 host 接管仍必须 fail-closed，旧租约不被覆盖。
    clock.advance(200);
    let error = handle
        .acquire_turn_lease("node-b", Some("run-2"), 100, None)
        .expect_err("cross-host takeover must be rejected");
    match &error {
        SessionError::TurnLeaseConflict { detail } => {
            assert!(detail.contains("host"), "unexpected detail: {detail}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(error.code(), "session.turn_lease_conflict");
    assert_eq!(handle.active_turn_lease(), Some(&first));

    // 即使旧租约已被清理，非 host Node 仍不能获取租约。
    handle
        .recover_expired_lease()
        .expect("recover expired lease");
    assert!(handle.active_turn_lease().is_none());
    let rejected_after_recover = handle
        .acquire_turn_lease("node-b", Some("run-3"), 100, None)
        .expect_err("cross-host acquire after recover must fail");
    assert_eq!(rejected_after_recover.code(), "session.turn_lease_conflict");
    assert!(handle.active_turn_lease().is_none());

    // 同一 host 可以正常获取。
    let second = handle
        .acquire_turn_lease("node-a", Some("run-4"), 100, None)
        .expect("same-host acquire");
    assert_eq!(second.turn_seq, 2);
}

#[test]
fn session_without_host_node_rejects_lease_acquire_fail_closed() {
    let dir = TempDir::new("no-host");
    let clock = Arc::new(ManualClock::new(9_000));
    let store = store(&dir, clock);
    let mut handle = store
        .create_session(CreateSessionRequest::new())
        .expect("create");
    let error = handle
        .acquire_turn_lease("node-a", None, 100, None)
        .expect_err("missing hostNodeId must reject lease");
    assert_eq!(error.code(), "session.turn_lease_conflict");
    assert!(handle.active_turn_lease().is_none());
}

#[test]
fn append_with_lease_rejects_bad_lease_revision_and_expiry_without_writing() {
    let dir = TempDir::new("append-lease");
    let clock = Arc::new(ManualClock::new(10_000));
    let store = store(&dir, clock.clone());
    let mut handle = store
        .create_session(CreateSessionRequest::new().with_host_node_id("node-a"))
        .expect("create");
    let id = handle.id().clone();

    // 尚未获取租约：拒绝。
    let no_lease = handle
        .append_with_lease("lease_any", 0, new_entry(1))
        .expect_err("no lease");
    assert_eq!(no_lease.code(), "session.turn_lease_conflict");
    assert!(transcript_bytes(&store, &id).is_empty());

    let lease = handle
        .acquire_turn_lease("node-a", Some("run-1"), 500, Some(0))
        .expect("acquire");

    // 错误 lease_id：拒绝且不写盘。
    let wrong_lease = handle
        .append_with_lease("lease_wrong", 0, new_entry(1))
        .expect_err("wrong lease id");
    assert_eq!(wrong_lease.code(), "session.turn_lease_conflict");
    assert!(transcript_bytes(&store, &id).is_empty());

    // 错误 expected_revision：拒绝且不写盘。
    let wrong_revision = handle
        .append_with_lease(&lease.lease_id, 5, new_entry(1))
        .expect_err("wrong revision");
    assert!(matches!(
        wrong_revision,
        SessionError::RevisionConflict {
            expected: 5,
            actual: 0
        }
    ));
    assert_eq!(wrong_revision.code(), "session.revision_conflict");
    assert!(transcript_bytes(&store, &id).is_empty());

    // 正确租约 + revision：写入成功，revision 前进。
    let entry = handle
        .append_with_lease(&lease.lease_id, 0, new_entry(1))
        .expect("append with lease");
    assert_eq!(entry.seq, 1);
    assert_eq!(handle.revision(), 1);
    assert!(!transcript_bytes(&store, &id).is_empty());

    // 过期租约：拒绝且不写盘（磁盘仍只有第一条）。
    clock.advance(500);
    let expired = handle
        .append_with_lease(&lease.lease_id, 1, new_entry(2))
        .expect_err("expired lease");
    assert_eq!(expired.code(), "session.turn_lease_conflict");
    let snapshot = store.load_snapshot(&id).expect("snapshot");
    assert_eq!(snapshot.entries.len(), 1);
    assert_eq!(snapshot.latest_seq(), Some(1));
}

#[test]
fn plain_append_and_append_checked_cannot_bypass_active_lease() {
    let dir = TempDir::new("plain-append-blocked");
    let clock = Arc::new(ManualClock::new(12_000));
    let store = store(&dir, clock);
    let mut handle = store
        .create_session(CreateSessionRequest::new().with_host_node_id("node-a"))
        .expect("create");
    let id = handle.id().clone();
    let lease = handle
        .acquire_turn_lease("node-a", Some("run-1"), 1_000, Some(0))
        .expect("acquire");

    let append_error = handle
        .append(new_entry(1))
        .expect_err("plain append must not bypass active lease");
    assert!(matches!(
        append_error,
        SessionError::TurnLeaseConflict { .. }
    ));
    assert_eq!(append_error.code(), "session.turn_lease_conflict");

    let checked_error = handle
        .append_checked(0, new_entry(2))
        .expect_err("append_checked must not bypass active lease");
    assert!(matches!(
        checked_error,
        SessionError::TurnLeaseConflict { .. }
    ));
    assert_eq!(checked_error.code(), "session.turn_lease_conflict");

    assert_eq!(handle.revision(), 0);
    assert!(transcript_bytes(&store, &id).is_empty());

    // 正确持租约写入仍然可用。
    handle
        .append_with_lease(&lease.lease_id, 0, new_entry(3))
        .expect("append_with_lease works");
    assert_eq!(handle.revision(), 1);

    // 释放租约后普通 append 恢复可用。
    handle
        .release_turn_lease(&lease.lease_id)
        .expect("release lease");
    handle
        .append(new_entry(4))
        .expect("plain append after release");
    assert_eq!(handle.revision(), 2);
}

#[test]
fn zero_ttl_overflow_and_clock_rollback_are_rejected_fail_closed() {
    let dir = TempDir::new("clock-bounds");
    let clock = Arc::new(ManualClock::new(20_000));
    let store = store(&dir, clock.clone());
    let mut handle = store
        .create_session(CreateSessionRequest::new().with_host_node_id("node-a"))
        .expect("create");

    // 零 TTL：acquire 与 renew 都拒绝。
    let zero_acquire = handle
        .acquire_turn_lease("node-a", None, 0, Some(0))
        .expect_err("zero ttl acquire");
    assert_eq!(zero_acquire.code(), "session.invalid_argument");
    assert!(handle.active_turn_lease().is_none());

    // u64 溢出：拒绝且不落租约。
    let overflow = handle
        .acquire_turn_lease("node-a", None, u64::MAX, Some(0))
        .expect_err("u64 overflow ttl");
    assert_eq!(overflow.code(), "session.invalid_argument");
    assert!(handle.active_turn_lease().is_none());

    let lease = handle
        .acquire_turn_lease("node-a", Some("run-1"), 1_000, Some(0))
        .expect("acquire");
    let zero_renew = handle
        .renew_turn_lease(&lease.lease_id, 0)
        .expect_err("zero ttl renew");
    assert_eq!(zero_renew.code(), "session.invalid_argument");
    assert_eq!(handle.active_turn_lease(), Some(&lease));

    // 时钟回拨到 acquiredAt 之前：renew fail-closed 且不覆盖租约。
    clock.set(19_999);
    let rollback = handle
        .renew_turn_lease(&lease.lease_id, 500)
        .expect_err("clock rollback renew");
    assert_eq!(rollback.code(), "session.turn_lease_conflict");
    assert_eq!(handle.active_turn_lease(), Some(&lease));

    // session.json 仍可重新解析（未写出非法租约）。
    let meta_text = fs::read_to_string(store.session_dir(handle.id()).join(SESSION_META_FILE))
        .expect("read session.json");
    let meta_json = parse_json(&meta_text).expect("session.json remains valid JSON");
    assert!(meta_json.lookup("activeTurnLease").is_some());
}

#[test]
fn clock_ceiling_on_acquire_and_renew_is_rejected() {
    let dir = TempDir::new("clock-ceiling");
    let clock = Arc::new(ManualClock::new(i64::MAX - 1_000));
    let store = store(&dir, clock.clone());
    let mut handle = store
        .create_session(CreateSessionRequest::new().with_host_node_id("node-a"))
        .expect("create");
    let error = handle
        .acquire_turn_lease("node-a", None, 1_001, Some(0))
        .expect_err("expiry beyond i64::MAX must fail");
    assert_eq!(error.code(), "session.invalid_argument");
    assert!(handle.active_turn_lease().is_none());

    let lease = handle
        .acquire_turn_lease("node-a", None, 1_000, Some(0))
        .expect("expiry exactly at i64::MAX is allowed");
    assert_eq!(lease.expires_at_unix_ms, i64::MAX as u64);

    clock.set(i64::MAX - 500);
    let renew_error = handle
        .renew_turn_lease(&lease.lease_id, 1_000)
        .expect_err("renewal beyond i64::MAX must fail");
    assert_eq!(renew_error.code(), "session.invalid_argument");
    assert_eq!(handle.active_turn_lease(), Some(&lease));
}

#[test]
fn turn_seq_overflow_is_rejected_fail_closed() {
    let dir = TempDir::new("turn-seq-overflow");
    let clock = Arc::new(ManualClock::new(30_000));
    let store = store(&dir, clock);
    let handle = store
        .create_session(CreateSessionRequest::new().with_host_node_id("node-a"))
        .expect("create");
    let id = handle.id().clone();
    drop(handle);

    // 手工写入已用尽 turn_seq 的 session.json。
    let meta = json(&format!(
        r#"{{"schemaVersion":1,"id":"{}","title":null,"hostNodeId":"node-a","createdAtUnixMs":30000,"lastTurnSeq":{}}}"#,
        id.as_str(),
        u64::MAX
    ));
    fs::write(
        store.session_dir(&id).join(SESSION_META_FILE),
        to_json_string(&meta),
    )
    .expect("write saturated meta");

    let mut reopened = store.open_session(&id).expect("reopen saturated session");
    let error = reopened
        .acquire_turn_lease("node-a", None, 100, Some(0))
        .expect_err("turn_seq overflow must fail");
    assert_eq!(error.code(), "session.turn_lease_conflict");
    assert!(reopened.active_turn_lease().is_none());
}

#[test]
fn legacy_session_json_without_active_turn_lease_loads_as_none() {
    let dir = TempDir::new("legacy");
    let clock = Arc::new(ManualClock::new(42));
    let store = store(&dir, clock);
    let handle = store
        .create_session(
            CreateSessionRequest::new()
                .with_title("legacy-title")
                .with_host_node_id("node-legacy"),
        )
        .expect("create");
    let id = handle.id().clone();
    drop(handle);

    // 手工写一份不含 activeTurnLease 的旧版 session.json。
    let legacy = json(
        r#"{
            "schemaVersion": 1,
            "id": "__ID__",
            "title": "legacy-title",
            "hostNodeId": "node-legacy",
            "createdAtUnixMs": 42
        }"#
        .replace("__ID__", id.as_str())
        .as_str(),
    );
    let legacy_text = to_json_string(&legacy);
    fs::write(store.session_dir(&id).join(SESSION_META_FILE), legacy_text)
        .expect("write legacy meta");

    let snapshot = store.load_snapshot(&id).expect("legacy snapshot loads");
    assert!(snapshot.meta.active_turn_lease.is_none());
    assert_eq!(snapshot.meta.title.as_deref(), Some("legacy-title"));
    assert_eq!(snapshot.meta.schema_version, 1);

    let mut reopened = store.open_session(&id).expect("legacy session opens");
    assert!(reopened.active_turn_lease().is_none());
    let lease = reopened
        .acquire_turn_lease("node-legacy", None, 100, Some(0))
        .expect("acquire on legacy session");
    assert_eq!(lease.turn_seq, 1);
}
