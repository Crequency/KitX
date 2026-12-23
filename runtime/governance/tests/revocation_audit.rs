//! governance 层：Operator revocation audit（不是 authorize 判定）的最小契约测试。

use std::sync::{Arc, Barrier};
use std::thread;

use kitx_governance::{
    AuditDecision, Authorizer, Grant, GrantStore, Principal, ResourceKind, ResourcePattern,
    RevokeOutcome,
};

fn sample_grant() -> Grant {
    Grant::new(
        "grant-revoke-audit-test",
        Principal::local_user("operator"),
        Principal::device("node-test"),
        vec![
            "kitx.system.info@1".to_string(),
            "kitx.tmpfs.read@1".to_string(),
        ],
        vec![ResourcePattern::new(ResourceKind::Resource, "acct-photo").unwrap()],
    )
}

#[test]
fn record_revocation_appends_operator_audit_record() {
    let authorizer = Authorizer::new(Arc::new(GrantStore::new()));
    let actor = Principal::local_user("local-stdio");
    let grant = sample_grant();
    let recorded = authorizer.record_revocation(&actor, &grant, 1_700_000_000_000);

    assert_eq!(recorded.decision, AuditDecision::Revoked);
    assert_eq!(recorded.decision.as_str(), "revoked");
    assert_eq!(recorded.at_ms, 1_700_000_000_000);
    assert_eq!(recorded.principal_kind, "local_user");
    assert_eq!(recorded.principal_id, "local-stdio");
    assert_eq!(recorded.capability, "grants.revoke");
    assert_eq!(recorded.major, 0);
    assert_eq!(
        recorded.grant_id.as_deref(),
        Some("grant-revoke-audit-test")
    );
    assert_eq!(
        recorded.capability_pattern.as_deref(),
        Some("kitx.system.info@1,kitx.tmpfs.read@1")
    );
    assert_eq!(recorded.matched_resources, vec!["resource:acct-photo"]);
    assert_eq!(recorded.reason, Some("operator_revoked"));
    assert_eq!(recorded.binding.as_deref(), Some("local-stdio"));
    assert!(recorded.error_code.is_none());
    assert!(recorded.input_digest.is_none());

    let records = authorizer.audit_records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0], recorded);
}

#[test]
fn record_revocation_uses_the_same_bounded_audit_ring() {
    let authorizer = Authorizer::new(Arc::new(GrantStore::new())).with_audit_capacity(2);
    let actor = Principal::local_user("local-stdio");
    let first = sample_grant();
    let mut second = sample_grant();
    second.grant_id = "grant-revoke-audit-test-2".to_string();
    authorizer.record_revocation(&actor, &first, 1);
    authorizer.record_revocation(&actor, &second, 2);
    authorizer.record_revocation(&actor, &first, 3);
    let records = authorizer.audit_records();
    assert_eq!(
        records.len(),
        2,
        "same audit ring capacity (no separate unbounded log)"
    );
    assert_eq!(records[0].at_ms, 2);
    assert_eq!(records[1].at_ms, 3);
    assert!(records
        .iter()
        .all(|record| record.decision == AuditDecision::Revoked));
}

#[test]
fn concurrent_revoke_with_outcome_has_exactly_one_winner() {
    let store = Arc::new(GrantStore::new());
    store.insert(sample_grant()).expect("insert grant");
    let workers = 8usize;
    let barrier = Arc::new(Barrier::new(workers));
    let mut handles = Vec::new();
    for _ in 0..workers {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            barrier.wait();
            store.revoke_with_outcome("grant-revoke-audit-test", 1_700_000_000_000)
        }));
    }
    let outcomes: Vec<RevokeOutcome> = handles
        .into_iter()
        .map(|handle| handle.join().expect("join revoke worker"))
        .collect();
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == RevokeOutcome::NewlyRevoked)
            .count(),
        1,
        "only the call that flips revoked_at from None to Some may win"
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == RevokeOutcome::AlreadyRevoked)
            .count(),
        workers - 1
    );
    assert!(outcomes.iter().all(|outcome| outcome.revoked()));
    assert_eq!(
        store.revoke_with_outcome("grant-does-not-exist", 42),
        RevokeOutcome::NotFound
    );
    assert!(!store.revoke("grant-does-not-exist", 42));
    // Old revoke signature/semantics preserved: true whenever the grant exists (fresh or already revoked).
    assert!(store.revoke("grant-revoke-audit-test", 999));
    assert!(store.revoke("grant-revoke-audit-test", 1000));
    let stored = store
        .get("grant-revoke-audit-test")
        .expect("grant still exists");
    assert_eq!(stored.revoked_at, Some(1_700_000_000_000));
}
