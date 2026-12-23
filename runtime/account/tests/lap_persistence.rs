//! LAP 状态持久化：term / election / lease / pending / sequence 水位 roundtrip；
//! 以及从持久化来源 `recover_from` 合并最新 confirmed 快照与全部 pending。

use kitx_account::payload;
use kitx_account::{
    lap_state_from_json, lap_state_to_json, AccountReplica, AccountScope, AccountSnapshot,
    CandidateProfile, Election, ElectionConfig, LapCache, LapPreference, LapState, LeaseMonitor,
    OperationEnvelope, QuorumRule, SyncPosition,
};

fn scope() -> AccountScope {
    AccountScope::new("kitx.test.issuer", "account-lap-state")
}

fn test_signer(operation: &OperationEnvelope) -> String {
    format!(
        "test-signature:{}:{}",
        operation.actor_node_id, operation.sequence
    )
}

fn config() -> ElectionConfig {
    ElectionConfig {
        quorum_rule: QuorumRule::Majority,
        lease_ttl_ms: 30_000,
        heartbeat_interval_ms: 10_000,
        cooldown_ms: 5_000,
    }
}

#[test]
fn lap_state_roundtrip_preserves_term_pending_election_lease_and_sequence() {
    let scope = scope();
    let mut cache = LapCache::new(scope.clone(), "node-a", 3);
    let local = cache
        .replica_mut()
        .submit_local(
            "Device.Rename",
            "node-a",
            payload::device_rename("Desk A"),
            100,
            test_signer,
        )
        .unwrap();
    let mut origin = AccountReplica::new(scope.clone(), "node-b");
    let remote = origin
        .submit_local(
            "Device.Rename",
            "node-b",
            payload::device_rename("Bedroom PC"),
            100,
            test_signer,
        )
        .unwrap();
    assert!(cache.receive(&remote, 200).unwrap().cached);
    assert_eq!(cache.pending_operations().len(), 2);
    assert_eq!(cache.replica().local_sequence(), 1);

    let config = config();
    let mut election = Election::new(
        scope.clone(),
        3,
        config.clone(),
        ["node-a", "node-b", "node-c"].map(str::to_string),
    );
    election
        .nominate(CandidateProfile::new("node-a").with_preference(LapPreference::Preferred))
        .unwrap();
    election.nominate(CandidateProfile::new("node-b")).unwrap();
    election.cast_vote("node-a", "node-a", 1_000).unwrap();
    election.cast_vote("node-b", "node-a", 1_000).unwrap();
    let tally = election.tally();
    assert_eq!(tally.winner.as_deref(), Some("node-a"));
    let lease = election.grant_lease(1_000).unwrap();
    let mut monitor = LeaseMonitor::new(scope.clone(), config.lease_ttl_ms, config.cooldown_ms);
    monitor.install(lease.clone()).unwrap();
    assert!(monitor.heartbeat("node-a", 3, 1_500).is_ok());
    let renewed = monitor.current().unwrap().clone();

    let mut state = LapState::new(cache, config, 1_500);
    state.lap_id = "lap-a".to_string();
    state.election = Some(election);
    state.monitor = monitor;

    let json = lap_state_to_json(&state);
    let restored = lap_state_from_json(&json).expect("lap state roundtrip");
    assert_eq!(restored.node_id, "node-a");
    assert_eq!(restored.lap_id, "lap-a");
    assert_eq!(restored.cache.term(), 3);
    assert_eq!(restored.cache.holder(), "node-a");
    assert_eq!(restored.cache.pending_count(), 2);
    let pending_ids: Vec<String> = restored
        .cache
        .pending_operations()
        .iter()
        .map(|operation| operation.operation_id.clone())
        .collect();
    assert!(pending_ids.contains(&local.operation_id));
    assert!(pending_ids.contains(&remote.operation_id));
    assert_eq!(restored.cache.replica().local_sequence(), 1);
    assert!(restored.cache.replica().next_log_seq() >= 2);

    let restored_tally = restored.election.as_ref().unwrap().tally();
    assert_eq!(restored_tally.winner.as_deref(), Some("node-a"));
    assert_eq!(restored_tally.quorum, 2);
    assert_eq!(restored_tally.member_count, 3);
    assert_eq!(restored_tally.standings[0].node_id, "node-a");
    let restored_lease = restored.monitor.current().expect("lease restored");
    assert_eq!(restored_lease.holder, "node-a");
    assert_eq!(restored_lease.term, 3);
    assert_eq!(restored_lease.expires_at_ms, renewed.expires_at_ms);
    assert!(restored_lease.is_valid(2_000));
}

#[test]
fn lease_monitor_cooldown_and_expiry_survive_roundtrip() {
    let scope = scope();
    let config = config();
    let mut laps = LapCache::new(scope.clone(), "node-a", 4);
    let election = Election::new(
        scope.clone(),
        4,
        config.clone(),
        ["node-a", "node-b"].map(str::to_string),
    );
    let _ = &mut laps;
    let lease = kitx_account::LapLease {
        scope: scope.clone(),
        holder: "node-a".to_string(),
        term: 4,
        issued_at_ms: 100,
        expires_at_ms: 200,
    };
    let mut monitor = LeaseMonitor::new(scope.clone(), config.lease_ttl_ms, config.cooldown_ms);
    monitor.install(lease).unwrap();
    let observed = monitor.observe(250);
    assert!(matches!(observed, kitx_account::LeaseState::Expired { .. }));
    assert_eq!(monitor.cooldown_until_ms(), 5_250);
    let mut state = LapState::new(laps, config, 250);
    state.election = Some(election);
    state.monitor = monitor;
    let restored = lap_state_from_json(&lap_state_to_json(&state)).unwrap();
    assert!(restored.monitor.current().is_none());
    assert_eq!(restored.monitor.cooldown_until_ms(), 5_250);
    assert!(!restored.monitor.may_start_election(5_249));
    assert!(restored.monitor.may_start_election(5_250));
}

#[test]
fn recovery_from_persisted_sources_merges_best_snapshot_and_all_pending() {
    let scope = scope();
    let mut b = AccountReplica::from_snapshot(
        scope.clone(),
        "node-b",
        AccountSnapshot::default(),
        SyncPosition {
            revision: 7,
            cursor: Some("s7".to_string()),
        },
    );
    let mut c = AccountReplica::from_snapshot(
        scope.clone(),
        "node-c",
        AccountSnapshot::default(),
        SyncPosition {
            revision: 5,
            cursor: Some("s5".to_string()),
        },
    );
    let op_b = b
        .submit_local(
            "Device.Rename",
            "node-b",
            payload::device_rename("B-new"),
            1_000,
            test_signer,
        )
        .unwrap();
    let op_c = c
        .submit_local(
            "Device.Rename",
            "node-c",
            payload::device_rename("C-new"),
            1_000,
            test_signer,
        )
        .unwrap();
    let config = config();
    let state_b = LapState::new(
        LapCache::from_replica(scope.clone(), "node-b", 2, b).unwrap(),
        config.clone(),
        1_000,
    );
    let state_c = LapState::new(
        LapCache::from_replica(scope.clone(), "node-c", 2, c).unwrap(),
        config,
        1_000,
    );
    let restored_b = lap_state_from_json(&lap_state_to_json(&state_b)).unwrap();
    let restored_c = lap_state_from_json(&lap_state_to_json(&state_c)).unwrap();
    let recovered = LapCache::recover_from(
        &scope,
        "node-d",
        3,
        &[restored_b.cache.replica(), restored_c.cache.replica()],
        2_000,
    )
    .unwrap();
    assert_eq!(recovered.term(), 3);
    assert_eq!(recovered.holder(), "node-d");
    assert_eq!(recovered.position().revision, 7);
    assert_eq!(recovered.position().cursor.as_deref(), Some("s7"));
    let pending: Vec<String> = recovered
        .pending_operations()
        .iter()
        .map(|operation| operation.operation_id.clone())
        .collect();
    assert_eq!(pending.len(), 2);
    assert!(pending.contains(&op_b.operation_id));
    assert!(pending.contains(&op_c.operation_id));
}
