//! LAP 选举提议：资格、确定性排序、投票 / 阈值、租约 / 心跳 / 过期冷却、分区双 LAP 正常现象。

use kitx_account::{
    rank_candidates, AccountScope, CandidateProfile, Election, ElectionConfig, ElectionError,
    LapPreference, LeaseMonitor, LeaseState, QuorumRule,
};

fn scope() -> AccountScope {
    AccountScope::new("kitx.test.issuer", "account-001")
}

fn members(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| id.to_string()).collect()
}

fn config() -> ElectionConfig {
    ElectionConfig {
        quorum_rule: QuorumRule::Majority,
        lease_ttl_ms: 1_000,
        heartbeat_interval_ms: 200,
        cooldown_ms: 500,
    }
}

fn two_member_election(term: u64, winner: &str) -> Election {
    let mut election = Election::new(scope(), term, config(), members(&["node-a", "node-b"]));
    election
        .nominate(CandidateProfile::new("node-a").with_preference(LapPreference::Preferred))
        .unwrap();
    election.nominate(CandidateProfile::new("node-b")).unwrap();
    election.cast_vote("node-a", winner, 100).unwrap();
    election.cast_vote("node-b", winner, 100).unwrap();
    election
}

#[test]
fn eligibility_comes_before_preference_and_ties_fall_back_to_node_id() {
    // 偏好不能越过资格检查：Preferred 但没有持久存储 → 不合格，不参与排序。
    let ineligible_preferred = CandidateProfile::new("node-b")
        .with_preference(LapPreference::Preferred)
        .with_persistent_storage(false);
    let plain_auto = CandidateProfile::new("node-c").with_preference(LapPreference::Auto);
    let profiles = vec![ineligible_preferred, plain_auto];
    let refs: Vec<&CandidateProfile> = profiles.iter().collect();
    let ranked = rank_candidates(&refs);
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0].node_id, "node-c");
    assert!(!profiles[0].is_eligible());
    assert!(profiles[1].is_eligible());

    // Preferred > Auto；供电 > 电池；负载低 > 高；同条件时 NodeId 升序。
    let auto = CandidateProfile::new("node-a");
    let preferred = CandidateProfile::new("node-b").with_preference(LapPreference::Preferred);
    let on_battery = CandidateProfile::new("node-c")
        .with_preference(LapPreference::Preferred)
        .with_ac_power(false)
        .with_battery_pct(90);
    let busy = CandidateProfile::new("node-d")
        .with_preference(LapPreference::Preferred)
        .with_load_percent(10);
    let refs = vec![&auto, &preferred, &on_battery, &busy];
    let ranked = rank_candidates(&refs);
    let order: Vec<&str> = ranked
        .iter()
        .map(|profile| profile.node_id.as_str())
        .collect();
    assert_eq!(order, vec!["node-b", "node-d", "node-c", "node-a"]);

    let z = CandidateProfile::new("node-z");
    let y = CandidateProfile::new("node-y");
    let refs = vec![&z, &y];
    let ranked = rank_candidates(&refs);
    assert_eq!(ranked[0].node_id, "node-y");
    assert_eq!(ranked[1].node_id, "node-z");

    // 未验证成员 / 不合格候选不能进入选举。
    let mut election = Election::new(scope(), 1, config(), members(&["node-a", "node-b"]));
    assert!(matches!(
        election.nominate(CandidateProfile::new("node-x")),
        Err(ElectionError::NotVerifiedMember { .. })
    ));
    assert!(matches!(
        election.nominate(CandidateProfile::new("node-a").with_preference(LapPreference::Disabled)),
        Err(ElectionError::IneligibleCandidate { .. })
    ));
}

#[test]
fn majority_threshold_beats_ranking_and_each_member_votes_once_per_term() {
    let mut election = Election::new(
        scope(),
        1,
        config(),
        members(&["node-a", "node-b", "node-c"]),
    );
    election
        .nominate(CandidateProfile::new("node-a").with_preference(LapPreference::Preferred))
        .unwrap();
    election.nominate(CandidateProfile::new("node-b")).unwrap();

    assert!(matches!(
        election.cast_vote("node-x", "node-b", 10),
        Err(ElectionError::NotVerifiedMember { .. })
    ));
    assert!(matches!(
        election.cast_vote("node-a", "node-x", 10),
        Err(ElectionError::UnknownCandidate { .. })
    ));
    let first_vote = election.cast_vote("node-a", "node-a", 10).unwrap();
    assert_eq!(first_vote.candidate_node_id, "node-a");
    // 同 term 同 voter 重复投同一候选 → 幂等；改投他人 → 拒绝。
    assert_eq!(
        election.cast_vote("node-a", "node-a", 11).unwrap(),
        first_vote
    );
    assert!(matches!(
        election.cast_vote("node-a", "node-b", 12),
        Err(ElectionError::VoteAlreadyCast { .. })
    ));

    let tally = election.tally();
    assert_eq!(tally.member_count, 3);
    assert_eq!(tally.quorum, 2);
    assert_eq!(tally.winner, None, "只有 1 票，不足多数");
    assert_eq!(tally.standings[0].node_id, "node-a");
    assert_eq!(tally.standings[0].votes, 1);
    assert_eq!(tally.standings[1].node_id, "node-b");
    assert_eq!(tally.standings[1].votes, 0);
    assert!(election.grant_lease(20).is_none());

    // node-b 得到 2 票（node-b + node-c）达到阈值 → 即使排序在 node-a 之后也当选。
    election.cast_vote("node-b", "node-b", 13).unwrap();
    election.cast_vote("node-c", "node-b", 13).unwrap();
    let tally = election.tally();
    assert_eq!(tally.winner.as_deref(), Some("node-b"));
    let lease = election.grant_lease(20).unwrap();
    assert_eq!(lease.holder, "node-b");
    assert_eq!(lease.term, 1);
    assert_eq!(lease.expires_at_ms, 1_020);
    assert_eq!(lease.scope, scope());

    assert_eq!(QuorumRule::Majority.required(1), 1);
    assert_eq!(QuorumRule::Majority.required(2), 2);
    assert_eq!(QuorumRule::Majority.required(3), 2);
    assert_eq!(QuorumRule::Majority.required(4), 3);
    assert_eq!(QuorumRule::All.required(3), 3);
}

#[test]
fn lease_heartbeat_expiry_cooldown_and_reelection() {
    let election = two_member_election(1, "node-a");
    assert_eq!(election.tally().winner.as_deref(), Some("node-a"));
    let lease = election.grant_lease(10_000).unwrap();
    assert_eq!(lease.expires_at_ms, 11_000);
    assert!(lease.is_valid(10_999));
    assert!(!lease.is_valid(11_000));
    assert!(lease.renewed(11_000, 1_000).is_none());

    let mut monitor = LeaseMonitor::new(scope(), 1_000, 500);
    monitor.install(lease).unwrap();
    assert!(!monitor.may_start_election(10_000));
    assert!(matches!(monitor.observe(10_500), LeaseState::Valid { .. }));

    // 非 holder / 旧 term 心跳被拒；holder 心跳延长租约。
    assert!(matches!(
        monitor.heartbeat("node-b", 1, 10_500),
        Err(ElectionError::NotLeaseHolder { .. })
    ));
    assert!(matches!(
        monitor.heartbeat("node-a", 0, 10_500),
        Err(ElectionError::StaleTerm { .. })
    ));
    let renewed = monitor.heartbeat("node-a", 1, 10_500).unwrap();
    assert_eq!(renewed.holder, "node-a");
    assert_eq!(renewed.expires_at_ms, 11_500);
    assert!(matches!(monitor.observe(11_400), LeaseState::Valid { .. }));

    // 租约到期 → Expired，并进入冷却期。
    match monitor.observe(12_000) {
        LeaseState::Expired { holder, term } => {
            assert_eq!(holder, "node-a");
            assert_eq!(term, 1);
        }
        other => panic!("expected Expired, got {other:?}"),
    }
    assert_eq!(monitor.cooldown_until_ms(), 12_500);
    assert!(!monitor.may_start_election(12_100));
    assert!(!monitor.may_start_election(12_499));
    assert!(monitor.may_start_election(12_500));
    // 租约清除后旧 holder 心跳失败。
    assert!(matches!(
        monitor.heartbeat("node-a", 1, 12_000),
        Err(ElectionError::NoLease)
    ));

    // 冷却结束 → term 2 重新选举；换一个 holder。
    let mut next = Election::new(scope(), 2, config(), members(&["node-a", "node-b"]));
    next.nominate(CandidateProfile::new("node-a")).unwrap();
    next.nominate(CandidateProfile::new("node-b")).unwrap();
    next.cast_vote("node-a", "node-b", 12_500).unwrap();
    next.cast_vote("node-b", "node-b", 12_500).unwrap();
    let lease2 = next.grant_lease(12_500).unwrap();
    assert_eq!(lease2.holder, "node-b");
    assert_eq!(lease2.term, 2);
    monitor.install(lease2).unwrap();
    assert!(matches!(monitor.observe(12_600), LeaseState::Valid { .. }));
    // term 不能回退。
    assert!(matches!(
        monitor.install(election.grant_lease(12_600).unwrap()),
        Err(ElectionError::StaleTerm { current: 2, got: 1 })
    ));
}

#[test]
fn partitioned_views_may_produce_two_valid_laps_this_is_documented_not_a_bug() {
    // 网络分区后 A—B 与 C—D 各自选举：两个 LAP 同时有效是 07 §3.3 的正常情况。
    let mut left = Election::new(scope(), 1, config(), members(&["node-a", "node-b"]));
    left.nominate(CandidateProfile::new("node-a").with_preference(LapPreference::Preferred))
        .unwrap();
    left.nominate(CandidateProfile::new("node-b")).unwrap();
    left.cast_vote("node-a", "node-a", 100).unwrap();
    left.cast_vote("node-b", "node-a", 100).unwrap();
    let lease_left = left.grant_lease(100).unwrap();
    assert_eq!(lease_left.holder, "node-a");
    assert_eq!(left.tally().quorum, 2);

    let mut right = Election::new(scope(), 1, config(), members(&["node-c", "node-d"]));
    right
        .nominate(CandidateProfile::new("node-c").with_preference(LapPreference::Preferred))
        .unwrap();
    right.nominate(CandidateProfile::new("node-d")).unwrap();
    right.cast_vote("node-c", "node-c", 100).unwrap();
    right.cast_vote("node-d", "node-c", 100).unwrap();
    let lease_right = right.grant_lease(100).unwrap();
    assert_eq!(lease_right.holder, "node-c");

    assert_ne!(lease_left.holder, lease_right.holder);
    // 两者在租约期内都有效：租约只是协调者选择，不是 fencing token，不保证唯一 Leader。
    assert!(lease_left.is_valid(150));
    assert!(lease_right.is_valid(150));
    // 落选 / 另一边成员无法投票给不在自己成员视图里的候选。
    let mut cross = Election::new(scope(), 2, config(), members(&["node-a", "node-b"]));
    cross.nominate(CandidateProfile::new("node-a")).unwrap();
    assert!(matches!(
        cross.cast_vote("node-a", "node-c", 150),
        Err(ElectionError::UnknownCandidate { .. })
    ));
}
