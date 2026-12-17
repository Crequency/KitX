//! M3 验收场景：离线改名 → LAP 关闭 → 接替者恢复待同步操作 → 重联网双向同步 → 重复同步幂等。

use kitx_account::payload;
use kitx_account::{
    snapshot_reasons, AccountAuthority, AccountReplica, AccountScope, AccountSnapshot,
    ApplyOutcome, CandidateProfile, DeviceRecord, Election, ElectionConfig, InMemoryCap,
    IngestOutcome, LapCache, LapPreference, LeaseMonitor, LeaseState, NoticeOutcome,
    OperationEnvelope, OperationStatus, ReceiptStatus,
};
use kitx_standard::json::JsonValue;

const INITIAL_REVISION: u64 = 10;

fn scope() -> AccountScope {
    AccountScope::new("kitx.test.issuer", "account-001")
}

fn device(id: &str, name: &str) -> DeviceRecord {
    let mut record = DeviceRecord::new(id);
    record.display_name = name.to_string();
    record
}

fn initial_snapshot() -> AccountSnapshot {
    let mut snapshot = AccountSnapshot::default();
    for (id, name) in [
        ("node-a", "Home Server"),
        ("node-b", "Living Room PC"),
        ("node-c", "Office Laptop"),
        ("node-d", "Kitchen Tablet"),
    ] {
        snapshot.devices.insert(id.to_string(), device(id, name));
    }
    snapshot
}

/// 测试用「签名」：真实签名由 m3-identity 完成；内存 CAP 不验签，只要求非空。
fn test_signer(operation: &OperationEnvelope) -> String {
    format!(
        "test-signature:{}:{}",
        operation.actor_node_id, operation.sequence
    )
}

fn bootstrapped(
    scope: &AccountScope,
    node_id: &str,
    cap: &mut InMemoryCap,
    now: i64,
) -> AccountReplica {
    let mut replica = AccountReplica::new(scope.clone(), node_id);
    let report = replica.sync_with(cap, now).expect("bootstrap sync");
    assert!(report.resynced, "first sync must fetch the snapshot");
    assert_eq!(replica.position().revision, INITIAL_REVISION);
    replica
}

#[test]
fn offline_rename_survives_lap_failure_bidirectional_sync_and_idempotent_replay() {
    let scope = scope();
    let mut cap = InMemoryCap::new(scope.clone(), initial_snapshot(), INITIAL_REVISION)
        .with_server_time(1_000);

    // 三个副本 + 第一任 LAP（node-a, term 1）。
    let mut b = bootstrapped(&scope, "node-b", &mut cap, 1_000);
    let mut c = bootstrapped(&scope, "node-c", &mut cap, 1_000);
    let mut d = bootstrapped(&scope, "node-d", &mut cap, 1_000);
    let mut lap1 = LapCache::new(scope.clone(), "node-a", 1);
    lap1.sync_with(&mut cap, 1_000).unwrap();
    assert_eq!(lap1.position().revision, INITIAL_REVISION);

    // ── 1. 断外网（保留局域网）：node-b 离线改名，立即在乐观视图生效 ──
    let rename = b
        .submit_local(
            "Device.Rename",
            "node-b",
            payload::device_rename("Bedroom PC"),
            2_000,
            test_signer,
        )
        .unwrap();
    assert_eq!(rename.actor_node_id, "node-b");
    assert_eq!(rename.sequence, 1);
    assert_eq!(rename.base_revision, INITIAL_REVISION);
    assert!(rename.signature.starts_with("test-signature"));
    assert_eq!(
        b.confirmed_snapshot()
            .device_display_name("node-b")
            .as_deref(),
        Some("Living Room PC")
    );
    assert_eq!(
        b.projected_snapshot()
            .device_display_name("node-b")
            .as_deref(),
        Some("Bedroom PC")
    );
    assert_eq!(b.pending_count(), 1);
    assert_eq!(
        b.position().revision,
        INITIAL_REVISION,
        "pending 不能推进已确认修订"
    );

    // LAP1 接收回执只代表已缓存，不能替代云端确认。
    let receipt = lap1.receive(&rename, 2_000).unwrap();
    assert!(receipt.cached);
    assert!(!receipt.duplicate);
    assert_eq!(lap1.pending_operations().len(), 1);
    assert_eq!(
        b.record(&rename.operation_id).unwrap().status,
        OperationStatus::Pending
    );

    // LAP1 按可见范围分发给同账户副本：node-c 也看到乐观改名。
    assert_eq!(
        c.ingest_pending(&rename, 2_000).unwrap(),
        IngestOutcome::Added
    );
    assert_eq!(
        c.projected_snapshot()
            .device_display_name("node-b")
            .as_deref(),
        Some("Bedroom PC")
    );

    // ── 2. 关闭 LAP1；在 term 2 选举 node-c 接替。 ──
    drop(lap1);
    let config = ElectionConfig::default();
    let mut election = Election::new(
        scope.clone(),
        2,
        config.clone(),
        vec!["node-b".to_string(), "node-c".to_string()],
    );
    election
        .nominate(CandidateProfile::new("node-b").with_preference(LapPreference::Auto))
        .unwrap();
    election
        .nominate(CandidateProfile::new("node-c").with_preference(LapPreference::Preferred))
        .unwrap();
    election.cast_vote("node-b", "node-c", 3_000).unwrap();
    election.cast_vote("node-c", "node-c", 3_000).unwrap();
    let tally = election.tally();
    assert_eq!(tally.winner.as_deref(), Some("node-c"));
    let lease = election
        .grant_lease(3_000)
        .expect("winner gets the role lease");
    let mut monitor = LeaseMonitor::new(scope.clone(), config.lease_ttl_ms, config.cooldown_ms);
    monitor.install(lease).unwrap();
    assert!(matches!(monitor.observe(3_000), LeaseState::Valid { .. }));

    // 接替者从可用副本恢复：取最新 confirmed 快照 + 收集所有 pending。
    let mut lap2 = LapCache::recover_from(&scope, "node-c", 2, &[&b, &c], 3_000).unwrap();
    assert_eq!(lap2.pending_operations().len(), 1);
    assert_eq!(
        lap2.pending_operations()[0].operation_id,
        rename.operation_id
    );
    assert_eq!(lap2.position().revision, INITIAL_REVISION);
    // 旧 LAP / 旧副本的重复提交只缓存一次。
    let duplicate_receipt = lap2.receive(&rename, 3_000).unwrap();
    assert!(duplicate_receipt.duplicate);
    assert_eq!(lap2.pending_operations().len(), 1);

    // ── 3. 离线期间云端也有更新：node-d 在线改名 node-c + 设置账户偏好。 ──
    let cloud_rename = d
        .submit_local(
            "Device.Rename",
            "node-c",
            payload::device_rename("Studio Laptop"),
            4_000,
            test_signer,
        )
        .unwrap();
    let cloud_pref = d
        .submit_local(
            "Account.Preference.Set",
            "account-001",
            payload::account_preference_set("theme", JsonValue::string("dark")),
            4_000,
            test_signer,
        )
        .unwrap();
    let _ = (&cloud_rename, &cloud_pref);
    let d_report = d.sync_with(&mut cap, 4_000).unwrap();
    assert_eq!(d_report.accepted, 2);
    assert_eq!(d_report.pending_after, 0);
    assert_eq!(cap.head_revision(), 12);

    // ── 4. 重联网：接替 LAP 先拉云端更新（rev 11,12），再补交本地改名（rev 13）。 ──
    let report = lap2.sync_with(&mut cap, 5_000).unwrap();
    assert_eq!(report.pending_before, 1);
    assert_eq!(report.accepted, 1);
    assert_eq!(report.rejected, 0);
    assert_eq!(report.conflict, 0);
    assert_eq!(report.pending_after, 0);
    assert_eq!(report.changes_applied, 3);
    assert_eq!(report.revision_after, 13);
    assert_eq!(cap.head_revision(), 13);

    let lap_view = lap2.confirmed_snapshot();
    assert_eq!(
        lap_view.device_display_name("node-b").as_deref(),
        Some("Bedroom PC")
    );
    assert_eq!(
        lap_view.device_display_name("node-c").as_deref(),
        Some("Studio Laptop")
    );
    assert_eq!(
        lap_view
            .account_preferences
            .get("theme")
            .map(|pref| pref.value.clone()),
        Some(JsonValue::string("dark"))
    );
    assert_eq!(lap2.pending_operations().len(), 0);

    // node-b 重联网：拉到云端更新（含自己已被接受的改名）= change 13，再被 duplicate 回执确认。
    let b_report = b.sync_with(&mut cap, 6_000).unwrap();
    assert_eq!(b_report.accepted, 0);
    assert_eq!(b_report.duplicate, 1);
    assert_eq!(b_report.changes_applied, 3);
    assert_eq!(b_report.pending_after, 0);
    assert_eq!(b_report.revision_after, 13);
    assert_eq!(
        b.record(&rename.operation_id).unwrap().status,
        OperationStatus::Confirmed { revision: 13 }
    );
    assert_eq!(
        b.confirmed_snapshot()
            .device_display_name("node-b")
            .as_deref(),
        Some("Bedroom PC")
    );

    // node-c 的本地副本（曾通过 LAP 收到 pending）也收敛：重发同 op → duplicate。
    let c_report = c.sync_with(&mut cap, 6_000).unwrap();
    assert_eq!(c_report.duplicate, 1);
    assert_eq!(c_report.pending_after, 0);
    assert_eq!(c_report.revision_after, 13);
    assert_eq!(
        c.confirmed_snapshot()
            .device_display_name("node-b")
            .as_deref(),
        Some("Bedroom PC")
    );

    // ── 5. 重复同步幂等：无新变更、无新回执、修订不变、快照不变。 ──
    let head = cap.head_revision();
    let snapshot_before = b.confirmed_snapshot().clone();
    let repeat_b = b.sync_with(&mut cap, 7_000).unwrap();
    assert_eq!(repeat_b.changes_received, 0);
    assert_eq!(repeat_b.changes_applied, 0);
    assert_eq!(repeat_b.accepted, 0);
    assert_eq!(repeat_b.duplicate, 0);
    assert_eq!(repeat_b.pushed_operations, 0);
    assert_eq!(repeat_b.revision_before, repeat_b.revision_after);
    assert_eq!(repeat_b.revision_after, 13);
    assert_eq!(cap.head_revision(), head);
    assert_eq!(&snapshot_before, b.confirmed_snapshot());
    assert_eq!(repeat_b.pending_after, 0);

    let repeat_lap = lap2.sync_with(&mut cap, 7_000).unwrap();
    assert_eq!(repeat_lap.changes_received, 0);
    assert_eq!(repeat_lap.accepted, 0);
    assert_eq!(repeat_lap.pushed_operations, 0);
    assert_eq!(repeat_lap.revision_after, 13);
    assert_eq!(cap.head_revision(), 13);

    // 直接重放同 op：CAP 幂等回 duplicate（首次生效修订），不改状态、不推进 revision。
    let replay = cap.accept_online(&rename);
    assert_eq!(replay.status, ReceiptStatus::Duplicate);
    assert_eq!(replay.revision, Some(13));
    assert_eq!(cap.head_revision(), 13);

    // 同 ID 异内容：idempotency_conflict，不覆盖、不静默接受。
    let mut altered = rename.clone();
    altered.payload = payload::device_rename("Attacker Name");
    let conflict = cap.accept_online(&altered);
    assert_eq!(conflict.status, ReceiptStatus::Rejected);
    assert_eq!(conflict.reason.as_deref(), Some("idempotency_conflict"));
    assert_eq!(cap.head_revision(), 13);
    assert_eq!(
        cap.snapshot().device_display_name("node-b").as_deref(),
        Some("Bedroom PC")
    );

    // 直接把已应用过的 change（rev 13）再喂给副本：按 revision 去重 → NoChange。
    let stale_change = cap.changes().last().unwrap().clone();
    assert_eq!(stale_change.revision, 13);
    let before = b.confirmed_snapshot().clone();
    assert_eq!(
        b.ingest_cloud_change(stale_change).unwrap(),
        ApplyOutcome::NoChange
    );
    assert_eq!(&before, b.confirmed_snapshot());

    // 重联网后再提交一个新本地变更：baseRevision=13 的偏好 → 接受为 rev 14。
    let preference = b
        .submit_local(
            "Device.Preference.Set",
            "node-b",
            payload::device_preference_set("wallpaper", JsonValue::string("mountain")),
            6_500,
            test_signer,
        )
        .unwrap();
    assert_eq!(preference.sequence, 2);
    assert_eq!(preference.base_revision, 13);
    let b_report2 = b.sync_with(&mut cap, 6_600).unwrap();
    assert_eq!(b_report2.accepted, 1);
    assert_eq!(b_report2.revision_after, 14);
    assert_eq!(cap.head_revision(), 14);
    assert_eq!(
        b.confirmed_snapshot()
            .devices
            .get("node-b")
            .and_then(|device| device.preferences.get("wallpaper"))
            .map(|pref| pref.value.clone()),
        Some(JsonValue::string("mountain"))
    );
}

#[test]
fn concurrent_rename_first_applied_wins_and_conflict_reason_is_visible() {
    let scope = scope();
    let mut cap = InMemoryCap::new(scope.clone(), initial_snapshot(), INITIAL_REVISION);
    let mut b = bootstrapped(&scope, "node-b", &mut cap, 1_000);
    let mut d = bootstrapped(&scope, "node-d", &mut cap, 1_000);

    // 两个分区各自把 node-b 改名，都基于 revision 10。
    let b_op = b
        .submit_local(
            "Device.Rename",
            "node-b",
            payload::device_rename("Bedroom PC"),
            2_000,
            test_signer,
        )
        .unwrap();
    let d_op = d
        .submit_local(
            "Device.Rename",
            "node-b",
            payload::device_rename("Playroom PC"),
            2_000,
            test_signer,
        )
        .unwrap();
    let _ = &d_op;

    // node-d 先联网 → 先应用者赢（revision 11）。
    let d_report = d.sync_with(&mut cap, 3_000).unwrap();
    assert_eq!(d_report.accepted, 1);
    assert_eq!(
        cap.snapshot().device_display_name("node-b").as_deref(),
        Some("Playroom PC")
    );
    let revision_after_winner = cap.head_revision();
    assert_eq!(revision_after_winner, 11);

    // node-b 重联网提交自己的旧 baseRevision 改名 → conflict/concurrent_update。
    let b_report = b.sync_with(&mut cap, 4_000).unwrap();
    assert_eq!(b_report.conflict, 1);
    assert_eq!(b_report.accepted, 0);
    assert_eq!(b_report.pending_after, 0);
    assert_eq!(b_report.revision_after, revision_after_winner);
    assert_eq!(
        b.confirmed_snapshot()
            .device_display_name("node-b")
            .as_deref(),
        Some("Playroom PC")
    );
    // 乐观改名被回退（pending 已从投影移除）。
    assert_eq!(
        b.projected_snapshot()
            .device_display_name("node-b")
            .as_deref(),
        Some("Playroom PC")
    );
    match &b.record(&b_op.operation_id).unwrap().status {
        OperationStatus::Conflict {
            reason,
            authority_revision,
        } => {
            assert_eq!(reason, "concurrent_update");
            assert_eq!(*authority_revision, revision_after_winner);
        }
        other => panic!("expected Conflict, got {other:?}"),
    }
    let notice = b
        .notices()
        .iter()
        .find(|notice| notice.operation_id == b_op.operation_id)
        .expect("conflict notice is visible");
    assert_eq!(notice.outcome, NoticeOutcome::Conflict);
    assert_eq!(notice.reason, "concurrent_update");
    let details = notice.details.as_ref().expect("details.current");
    assert_eq!(
        details
            .lookup("current")
            .and_then(|current| current.lookup("name"))
            .and_then(JsonValue::as_str),
        Some("Playroom PC")
    );
    assert_eq!(
        details
            .lookup("currentRevision")
            .and_then(JsonValue::as_str),
        Some("11")
    );

    // CAP 保留冲突历史，权威状态仍是先应用者。
    assert_eq!(cap.conflicts().len(), 1);
    assert_eq!(cap.conflicts()[0].operation_id, b_op.operation_id);
    assert_eq!(cap.conflicts()[0].reason, "concurrent_update");
    assert_eq!(cap.head_revision(), revision_after_winner);
    assert_eq!(
        cap.snapshot().device_display_name("node-b").as_deref(),
        Some("Playroom PC")
    );
}

#[test]
fn pending_from_revoked_device_is_rejected_on_revalidation() {
    let scope = scope();
    let mut cap = InMemoryCap::new(scope.clone(), initial_snapshot(), INITIAL_REVISION);
    let mut b = bootstrapped(&scope, "node-b", &mut cap, 1_000);

    let b_op = b
        .submit_local(
            "Device.Rename",
            "node-b",
            payload::device_rename("Bedroom PC"),
            2_000,
            test_signer,
        )
        .unwrap();

    // 离线期间云端吊销 node-b（管理面；进入快照 / change 流）。
    let revoked_revision = cap.admin_revoke_device("node-b").unwrap();
    assert_eq!(revoked_revision, 11);

    let report = b.sync_with(&mut cap, 3_000).unwrap();
    // 拉到的吊销先于补交生效：pending 被本地重验拒绝，不会上云。
    assert_eq!(report.revalidated_rejections, 1);
    assert_eq!(report.rejected, 0);
    assert_eq!(report.accepted, 0);
    assert_eq!(report.pending_after, 0);
    assert_eq!(
        b.record(&b_op.operation_id).unwrap().status,
        OperationStatus::Rejected {
            reason: "actor_revoked".to_string()
        }
    );
    assert!(b.confirmed_snapshot().is_device_revoked("node-b"));
    assert_eq!(
        b.confirmed_snapshot()
            .device_display_name("node-b")
            .as_deref(),
        Some("Living Room PC")
    );
    assert_eq!(
        b.projected_snapshot()
            .device_display_name("node-b")
            .as_deref(),
        Some("Living Room PC")
    );
    let notice = b
        .notices()
        .iter()
        .find(|notice| notice.operation_id == b_op.operation_id)
        .expect("rejection notice");
    assert_eq!(notice.outcome, NoticeOutcome::Rejected);
    assert_eq!(notice.reason, "actor_revoked");
    assert_eq!(cap.head_revision(), 11);
    assert!(cap
        .changes()
        .iter()
        .all(|change| change.kind != "Device.Rename"));
}

#[test]
fn snapshot_resync_preserves_pending_and_compacted_history_is_refetched() {
    let scope = scope();
    let mut cap = InMemoryCap::new(scope.clone(), initial_snapshot(), INITIAL_REVISION);
    let mut b = bootstrapped(&scope, "node-b", &mut cap, 1_000);
    let mut d = bootstrapped(&scope, "node-d", &mut cap, 1_000);

    // 云端在 b 离线期间前进了一个修订（rev 11）。
    let _cloud_op = d
        .submit_local(
            "Device.Rename",
            "node-d",
            payload::device_rename("Kitchen Tablet"),
            2_000,
            test_signer,
        )
        .unwrap();
    let d_report = d.sync_with(&mut cap, 2_000).unwrap();
    assert_eq!(d_report.accepted, 1);
    assert_eq!(cap.head_revision(), 11);

    // b 离线产生 pending（基于 revision 10）。
    let b_op = b
        .submit_local(
            "Device.Rename",
            "node-b",
            payload::device_rename("Bedroom PC"),
            3_000,
            test_signer,
        )
        .unwrap();

    // CAP 压缩历史：b 的 cursor (s1.10) 过旧 → snapshotRequired/history_compacted。
    cap.compact_before(11);
    let report = b.sync_with(&mut cap, 4_000).unwrap();
    assert!(report.resynced);
    assert_eq!(
        report.snapshot_reason.as_deref(),
        Some(snapshot_reasons::HISTORY_COMPACTED)
    );
    assert_eq!(report.snapshots_fetched, 1);
    assert_eq!(report.revalidated_rejections, 0);
    assert_eq!(report.accepted, 1);
    assert_eq!(report.pending_after, 0);
    assert_eq!(report.revision_after, 12);
    assert_eq!(
        b.record(&b_op.operation_id).unwrap().status,
        OperationStatus::Confirmed { revision: 12 }
    );
    assert_eq!(
        b.confirmed_snapshot()
            .device_display_name("node-d")
            .as_deref(),
        Some("Kitchen Tablet")
    );
    assert_eq!(
        b.confirmed_snapshot()
            .device_display_name("node-b")
            .as_deref(),
        Some("Bedroom PC")
    );
    assert_eq!(b.position().revision, 12);

    // 未知游标 → snapshotRequired/unknown_cursor。
    let mut probe = kitx_account::SyncRequest::new(
        scope.issuer_id.clone(),
        scope.account_id.clone(),
        "node-c".to_string(),
        Some("s1.not-a-cursor".to_string()),
        0,
    );
    probe.limit = 10;
    let response = cap.sync(probe).unwrap();
    let required = response.snapshot_required.expect("snapshot required");
    assert_eq!(required.reason, snapshot_reasons::UNKNOWN_CURSOR);
    assert_eq!(required.snapshot_revision, 12);
}

#[test]
fn lap_recovery_collects_pending_from_all_replicas_and_rejects_foreign_scope() {
    let scope = scope();
    let other_scope = AccountScope::new("kitx.test.issuer", "account-999");
    let mut cap = InMemoryCap::new(scope.clone(), initial_snapshot(), INITIAL_REVISION);
    let mut b = bootstrapped(&scope, "node-b", &mut cap, 1_000);
    let mut c = bootstrapped(&scope, "node-c", &mut cap, 1_000);

    let op_b = b
        .submit_local(
            "Device.Rename",
            "node-b",
            payload::device_rename("Bedroom PC"),
            2_000,
            test_signer,
        )
        .unwrap();
    let op_c = c
        .submit_local(
            "Device.Rename",
            "node-c",
            payload::device_rename("Studio Laptop"),
            2_000,
            test_signer,
        )
        .unwrap();
    c.ingest_pending(&op_b, 2_000).unwrap();
    b.ingest_pending(&op_c, 2_000).unwrap();

    let recovered = LapCache::recover_from(&scope, "node-a", 5, &[&b, &c], 3_000).unwrap();
    let pending = recovered.pending_operations();
    assert_eq!(pending.len(), 2);
    assert!(pending
        .iter()
        .any(|op| op.operation_id == op_b.operation_id));
    assert!(pending
        .iter()
        .any(|op| op.operation_id == op_c.operation_id));
    assert_eq!(recovered.position().revision, INITIAL_REVISION);

    // 没有任何副本 → NoRecoverySource；范围不一致 → ScopeMismatch。
    let empty: &[&AccountReplica] = &[];
    assert!(matches!(
        LapCache::recover_from(&scope, "node-a", 5, empty, 0),
        Err(kitx_account::ReplicaError::NoRecoverySource)
    ));
    let mut foreign = AccountReplica::new(other_scope.clone(), "node-x");
    assert!(matches!(
        LapCache::recover_from(&scope, "node-a", 5, &[&foreign], 0),
        Err(kitx_account::ReplicaError::ScopeMismatch { .. })
    ));
    let _ = &mut foreign;
}

#[test]
fn device_registered_has_revision_zero_and_first_rename_from_base_zero_is_accepted() {
    let scope = scope();
    let mut cap = InMemoryCap::new(scope.clone(), initial_snapshot(), INITIAL_REVISION);
    let mut b = bootstrapped(&scope, "node-b", &mut cap, 1_000);

    // 云端管理面登记新设备：Device.Registered 是 non-operation change。
    let registered = cap
        .admin_apply_change(
            "Device.Registered",
            "node-e",
            payload::device_registered("New Phone"),
        )
        .unwrap();
    assert_eq!(registered, 11);
    assert_eq!(cap.snapshot().devices["node-e"].name_revision, 0);

    // 副本拉取后设备存在、字段修订仍为 0（0 = 登记时的初始名字）。
    let report = b.sync_with(&mut cap, 2_000).unwrap();
    assert_eq!(report.changes_applied, 1);
    assert_eq!(b.confirmed_snapshot().devices["node-e"].name_revision, 0);
    assert_eq!(
        b.confirmed_snapshot()
            .device_display_name("node-e")
            .as_deref(),
        Some("New Phone")
    );

    // 首次改名：baseRevision = 0 → CAP 接受（不再被判 concurrent_update）。
    let first_rename = OperationEnvelope::new(
        &scope,
        "node-b:first-rename",
        "node-b",
        2,
        "Device.Rename",
        "node-e",
        payload::device_rename("My Phone"),
        0,
        "test-signature",
    );
    let receipt = cap.accept_online(&first_rename);
    assert_eq!(receipt.status, ReceiptStatus::Accepted);
    assert_eq!(receipt.revision, Some(12));
    assert_eq!(cap.head_revision(), 12);
    assert_eq!(cap.snapshot().devices["node-e"].name_revision, 12);
    assert_eq!(
        cap.snapshot().device_display_name("node-e").as_deref(),
        Some("My Phone")
    );

    // 副本拉到 rev 12 后改名可见（字段修订=12）。
    let report2 = b.sync_with(&mut cap, 2_500).unwrap();
    assert_eq!(report2.accepted, 0);
    assert_eq!(report2.changes_applied, 1);
    assert_eq!(b.confirmed_snapshot().devices["node-e"].name_revision, 12);
    assert_eq!(
        b.confirmed_snapshot()
            .device_display_name("node-e")
            .as_deref(),
        Some("My Phone")
    );
}
