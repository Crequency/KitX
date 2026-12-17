//! 按领域合并规则（07 §5.3）的纯状态 / 乐观投影测试。

use kitx_account::payload;
use kitx_account::{
    domain_for_kind, AccountReplica, AccountScope, AccountSnapshot, ApplyOutcome, CloudChange,
    DeviceRecord, FavoriteRecord, GrantStatus, IngestOutcome, OperationEnvelope, OperationStatus,
    SyncPosition,
};
use kitx_standard::json::JsonValue;

fn scope() -> AccountScope {
    AccountScope::new("kitx.test.issuer", "account-001")
}

fn change(revision: u64, kind: &str, target: &str, payload: JsonValue) -> CloudChange {
    CloudChange {
        revision,
        domain: domain_for_kind(kind).to_string(),
        kind: kind.to_string(),
        target_id: target.to_string(),
        actor_node_id: "node-a".to_string(),
        at_ms: 0,
        payload,
    }
}

fn op(
    actor: &str,
    sequence: u64,
    kind: &str,
    target: &str,
    payload: JsonValue,
    base_revision: u64,
) -> OperationEnvelope {
    OperationEnvelope::new(
        &scope(),
        format!("{actor}:{sequence}"),
        actor,
        sequence,
        kind,
        target,
        payload,
        base_revision,
        format!("test-signature:{actor}:{sequence}"),
    )
}

#[test]
fn grant_revocation_wins_and_never_resurrects() {
    let mut snapshot = AccountSnapshot::new();
    let create = change(
        1,
        "Grant.Create",
        "grant-1",
        payload::grant_create("node-c", "kitx.fs.read@1", "~/photos/**"),
    );
    assert_eq!(
        snapshot.apply_change(&create).unwrap(),
        ApplyOutcome::Applied
    );
    assert!(snapshot.has_active_grant("grant-1"));

    let revoke = change(2, "Grant.Revoke", "grant-1", payload::grant_revoke());
    assert_eq!(
        snapshot.apply_change(&revoke).unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(snapshot.grants["grant-1"].status, GrantStatus::Revoked);
    assert!(!snapshot.has_active_grant("grant-1"));
    assert_eq!(
        snapshot.apply_change(&revoke).unwrap(),
        ApplyOutcome::NoChange
    );

    // 迟到的 / 重复的 Create 不能复活已撤销 Grant。
    let late_create = change(
        3,
        "Grant.Create",
        "grant-1",
        payload::grant_create("node-c", "kitx.fs.read@1", "~/photos/**"),
    );
    assert_eq!(
        snapshot.apply_change(&late_create).unwrap(),
        ApplyOutcome::IgnoredRevoked
    );
    assert!(!snapshot.has_active_grant("grant-1"));

    // 重新授权必须产生新 grantId。
    let regrant = change(
        4,
        "Grant.Create",
        "grant-2",
        payload::grant_create("node-c", "kitx.fs.read@1", "~/photos/**"),
    );
    assert_eq!(
        snapshot.apply_change(&regrant).unwrap(),
        ApplyOutcome::Applied
    );
    assert!(snapshot.has_active_grant("grant-2"));
    // 同一 change 重放幂等。
    assert_eq!(
        snapshot.apply_change(&regrant).unwrap(),
        ApplyOutcome::NoChange
    );

    // 撤销先到、Create 后到：仍然是撤销优先。
    let mut revoke_first = AccountSnapshot::new();
    let early_revoke = change(1, "Grant.Revoke", "grant-x", payload::grant_revoke());
    assert_eq!(
        revoke_first.apply_change(&early_revoke).unwrap(),
        ApplyOutcome::Applied
    );
    let late = change(
        2,
        "Grant.Create",
        "grant-x",
        payload::grant_create("node-c", "kitx.screen.capture@1", "display:*"),
    );
    assert_eq!(
        revoke_first.apply_change(&late).unwrap(),
        ApplyOutcome::IgnoredRevoked
    );
    assert!(!revoke_first.has_active_grant("grant-x"));
}

#[test]
fn favorites_merge_per_item_and_remove_wins_at_equal_base_revision() {
    let base = AccountSnapshot::new();
    let mut replica = AccountReplica::from_snapshot(
        scope(),
        "node-a",
        base.clone(),
        SyncPosition {
            revision: 5,
            cursor: None,
        },
    );
    let ops = vec![
        op(
            "node-a",
            1,
            "Favorite.Add",
            "photo-1",
            payload::favorite_add(),
            5,
        ),
        op(
            "node-a",
            2,
            "Favorite.Add",
            "photo-2",
            payload::favorite_add(),
            5,
        ),
        op(
            "node-a",
            3,
            "Favorite.Remove",
            "photo-1",
            payload::favorite_remove(),
            5,
        ),
        op(
            "node-b",
            1,
            "Favorite.Add",
            "photo-1",
            payload::favorite_add(),
            5,
        ),
    ];
    for operation in &ops {
        assert_eq!(
            replica.ingest_pending(operation, 0).unwrap(),
            IngestOutcome::Added
        );
    }
    let view = replica.projected_snapshot();
    // 同一 baseRevision 上 remove 压过 add（remove-wins）。
    assert_eq!(view.favorites["photo-1"].present, false);
    // 不同条目独立合并。
    assert_eq!(view.favorites["photo-2"].present, true);
    // 已确认快照不受 pending 影响。
    assert!(!replica
        .confirmed_snapshot()
        .favorites
        .contains_key("photo-1"));

    // 更高 revision 的 Add 可以重新收藏（re-add）。
    let readd = op(
        "node-a",
        4,
        "Favorite.Add",
        "photo-1",
        payload::favorite_add(),
        6,
    );
    assert_eq!(
        replica.ingest_pending(&readd, 0).unwrap(),
        IngestOutcome::Added
    );
    assert_eq!(
        replica.projected_snapshot().favorites["photo-1"].present,
        true
    );

    // 已确认状态 revision=7；基于 revision 5 的 Remove 是 stale：不覆盖，投影回到 confirmed。
    let mut confirmed = AccountSnapshot::new();
    let add_change = change(7, "Favorite.Add", "photo-1", payload::favorite_add());
    assert_eq!(
        confirmed.apply_change(&add_change).unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(
        confirmed.favorites["photo-1"].clone(),
        FavoriteRecord {
            item_id: "photo-1".to_string(),
            present: true,
            revision: 7,
            operation_id: None,
            actor_node_id: "node-a".to_string(),
        }
    );
    let mut stale = AccountReplica::from_snapshot(
        scope(),
        "node-b",
        confirmed.clone(),
        SyncPosition {
            revision: 7,
            cursor: None,
        },
    );
    let stale_remove = op(
        "node-b",
        2,
        "Favorite.Remove",
        "photo-1",
        payload::favorite_remove(),
        5,
    );
    stale.ingest_pending(&stale_remove, 0).unwrap();
    assert_eq!(stale.projected_snapshot(), confirmed);
    assert_eq!(
        stale.projected_snapshot().favorites["photo-1"].present,
        true
    );
}

#[test]
fn concurrent_rename_uses_deterministic_total_order_and_keeps_conflict_history() {
    let alpha = op(
        "node-a",
        1,
        "Device.Rename",
        "node-x",
        payload::device_rename("Alpha"),
        7,
    );
    let beta = op(
        "node-b",
        1,
        "Device.Rename",
        "node-x",
        payload::device_rename("Beta"),
        7,
    );

    // 两个副本以不同顺序收到同样的 pending：投影仍必须一致（按确定性全序，不用墙钟）。
    let mut first = AccountReplica::new(scope(), "node-a");
    first.ingest_pending(&alpha, 0).unwrap();
    first.ingest_pending(&beta, 0).unwrap();
    let mut second = AccountReplica::new(scope(), "node-b");
    second.ingest_pending(&beta, 0).unwrap();
    second.ingest_pending(&alpha, 0).unwrap();
    let first_view = first.projected_snapshot();
    let second_view = second.projected_snapshot();
    assert_eq!(first_view, second_view);
    // 同 baseRevision：actorNodeId 较大（node-b）的候选按排序靠后 → 胜出。
    let device = &first_view.devices["node-x"];
    assert_eq!(device.display_name, "Beta");
    assert_eq!(device.name_revision, 7);
    assert_eq!(device.name_operation_id.as_deref(), Some("node-b:1"));
    assert_eq!(device.rename_conflicts.len(), 1);
    assert_eq!(device.rename_conflicts[0].display_name, "Alpha");
    assert_eq!(
        device.rename_conflicts[0].operation_id.as_deref(),
        Some("node-a:1")
    );

    // 已确认状态更新到 revision 9 后，基于 8 的旧 pending 不覆盖（Stale）并记入冲突历史。
    let mut confirmed = AccountSnapshot::new();
    let change_9 = change(
        9,
        "Device.Rename",
        "node-x",
        payload::device_rename("Confirmed"),
    );
    assert_eq!(
        confirmed.apply_change(&change_9).unwrap(),
        ApplyOutcome::Applied
    );
    let stale_op = op(
        "node-c",
        1,
        "Device.Rename",
        "node-x",
        payload::device_rename("Stale"),
        8,
    );
    let mut view = confirmed.clone();
    assert_eq!(
        view.apply_optimistic(&stale_op, &confirmed).unwrap(),
        ApplyOutcome::Stale
    );
    assert_eq!(view.devices["node-x"].display_name, "Confirmed");
    assert_eq!(view.devices["node-x"].rename_conflicts.len(), 1);
    assert_eq!(
        view.devices["node-x"].rename_conflicts[0].display_name,
        "Stale"
    );
    // 重复应用同一 pending 不重复记冲突。
    assert_eq!(
        view.apply_optimistic(&stale_op, &confirmed).unwrap(),
        ApplyOutcome::Stale
    );
    assert_eq!(view.devices["node-x"].rename_conflicts.len(), 1);
}

#[test]
fn applying_the_same_pending_twice_is_idempotent() {
    let mut snapshot = AccountSnapshot::new();
    let rename = op(
        "node-a",
        1,
        "Device.Rename",
        "node-x",
        payload::device_rename("Alpha"),
        3,
    );
    assert_eq!(
        snapshot
            .apply_optimistic(&rename, &AccountSnapshot::new())
            .unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(
        snapshot
            .apply_optimistic(&rename, &AccountSnapshot::new())
            .unwrap(),
        ApplyOutcome::NoChange
    );
    assert_eq!(snapshot.devices["node-x"].rename_conflicts.len(), 0);

    // 权威 change 重复应用：同一 revision 幂等。
    let mut authoritative = AccountSnapshot::new();
    let rename_change = change(
        4,
        "Device.Rename",
        "node-x",
        payload::device_rename("Alpha"),
    );
    assert_eq!(
        authoritative.apply_change(&rename_change).unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(
        authoritative.apply_change(&rename_change).unwrap(),
        ApplyOutcome::NoChange
    );
    assert_eq!(
        authoritative.devices["node-x"].clone(),
        DeviceRecord {
            node_id: "node-x".to_string(),
            display_name: "Alpha".to_string(),
            name_revision: 4,
            name_actor_node_id: "node-a".to_string(),
            name_operation_id: None,
            preference_revision: 0,
            rename_conflicts: Vec::new(),
            preferences: Default::default(),
        }
    );
}

#[test]
fn device_revocation_is_a_tombstone_and_clears_pending_from_that_actor() {
    let scope = scope();
    let mut cap_snapshot = AccountSnapshot::new();
    let mut device = DeviceRecord::new("node-b");
    device.display_name = "Living Room PC".to_string();
    cap_snapshot.devices.insert("node-b".to_string(), device);
    let mut replica = AccountReplica::from_snapshot(
        scope.clone(),
        "node-a",
        cap_snapshot,
        SyncPosition {
            revision: 0,
            cursor: None,
        },
    );
    let pending = op(
        "node-b",
        1,
        "Device.Rename",
        "node-b",
        payload::device_rename("Bedroom PC"),
        0,
    );
    replica.ingest_pending(&pending, 0).unwrap();
    assert_eq!(
        replica
            .projected_snapshot()
            .device_display_name("node-b")
            .as_deref(),
        Some("Bedroom PC")
    );

    let revoke = change(1, "Device.Revoked", "node-b", payload::device_revoke());
    assert_eq!(
        replica.ingest_cloud_change(revoke.clone()).unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(replica.revalidate_pending(0), 1);
    assert_eq!(
        replica.record("node-b:1").unwrap().status,
        OperationStatus::Rejected {
            reason: "actor_revoked".to_string()
        }
    );
    assert_eq!(
        replica
            .projected_snapshot()
            .device_display_name("node-b")
            .as_deref(),
        Some("Living Room PC")
    );
    // 重复 change 幂等；吊销墓碑不在后续合并中消失。
    assert_eq!(
        replica.ingest_cloud_change(revoke).unwrap(),
        ApplyOutcome::NoChange
    );
    assert!(replica.confirmed_snapshot().is_device_revoked("node-b"));
}

#[test]
fn device_registered_keeps_name_revision_zero_so_first_rename_can_use_base_zero() {
    let mut snapshot = AccountSnapshot::new();
    let registered = change(
        5,
        "Device.Registered",
        "node-new",
        payload::device_registered("New Phone"),
    );
    assert_eq!(
        snapshot.apply_change(&registered).unwrap(),
        ApplyOutcome::Applied
    );
    let device = &snapshot.devices["node-new"];
    assert_eq!(device.display_name, "New Phone");
    // `0` = 登记时的初始名字（CAP 2026-12-18 修正语义）：登记不推进字段修订。
    assert_eq!(device.name_revision, 0);

    // 首次改名（baseRevision=0）通过，只有 Device.Rename 推进 name_revision。
    let first_rename = change(
        6,
        "Device.Rename",
        "node-new",
        payload::device_rename("My Phone"),
    );
    assert_eq!(
        snapshot.apply_change(&first_rename).unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(snapshot.devices["node-new"].name_revision, 6);
    assert_eq!(snapshot.devices["node-new"].display_name, "My Phone");

    // 迟到的 Registered（revision 更小/重复）不能把已改名的设备回退到初始名。
    let late_registered = change(
        7,
        "Device.Registered",
        "node-new",
        payload::device_registered("Old Phone"),
    );
    assert_eq!(
        snapshot.apply_change(&late_registered).unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(snapshot.devices["node-new"].display_name, "My Phone");
    assert_eq!(snapshot.devices["node-new"].name_revision, 6);

    // 乐观投影：基于 baseRevision=0 的首次改名也能叠加（confirmed.name_revision=0）。
    let mut fresh = AccountSnapshot::new();
    assert_eq!(
        fresh.apply_change(&registered).unwrap(),
        ApplyOutcome::Applied
    );
    let pending_rename = op(
        "node-new",
        1,
        "Device.Rename",
        "node-new",
        payload::device_rename("Handset"),
        0,
    );
    let confirmed_with_registration = fresh.clone();
    assert_eq!(
        fresh
            .apply_optimistic(&pending_rename, &confirmed_with_registration)
            .unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(fresh.devices["node-new"].display_name, "Handset");
}
