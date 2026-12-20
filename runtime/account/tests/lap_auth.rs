//! LAP 认证协调器（R18P1-02 方案 B）负例 / 正向单元测试。
//! 这里只写码（Lead 统一编译轮再跑）。覆盖：成员证书、签名投票绑定、重复/改票、quorum cert、
//! signed lease、low-term/old lease replay、持久 high-water、旧 unsigned state。

use std::collections::{BTreeMap, BTreeSet};

use kitx_account::{
    lap_state_from_json, lap_state_to_json, AccountScope, CandidateProfile, ElectionConfig,
    LapAuthState, LapCache, LapMember, LapMemberBook, LapSecurityModel, LapState, LapVote,
    SignedLapVote, LAP_VOTE_CLOCK_SKEW_MS, LAP_VOTE_DOMAIN, LAP_VOTE_MAX_AGE_MS,
};
use kitx_identity::{
    AccountId, CertId, DeviceCertificate, DeviceCertificateDraft, DeviceKeyMaterial,
    DeviceSecretKeys, IssuerId, IssuerSigningKey,
};
use kitx_standard::json::JsonValue;

fn scope() -> AccountScope {
    AccountScope::new("issuer.lap.auth.test", "acct-lap-auth")
}

fn issuer_id() -> IssuerId {
    IssuerId::parse("issuer.lap.auth.test").unwrap()
}

fn account_id() -> AccountId {
    AccountId::parse("acct-lap-auth").unwrap()
}

fn issuer_key() -> IssuerSigningKey {
    let seed = [0x77u8; 32];
    IssuerSigningKey::from_seed(issuer_id(), &seed)
}

fn device_keys(seed: u8) -> DeviceSecretKeys {
    DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([seed; 64]))
}

fn issue_cert(
    keys: &DeviceSecretKeys,
    cert_id: &str,
    issued_at_ms: i64,
    expires_at_ms: i64,
) -> DeviceCertificate {
    DeviceCertificateDraft::new(
        CertId::parse(cert_id).unwrap(),
        issuer_id(),
        account_id(),
        &keys.public_keys(),
        issued_at_ms,
        expires_at_ms,
    )
    .sign(&issuer_key())
    .unwrap()
}

fn book_and_keys(now: i64) -> (LapMemberBook, Vec<DeviceSecretKeys>) {
    let keys = vec![device_keys(0xA1), device_keys(0xB2), device_keys(0xC3)];
    let mut members: BTreeMap<String, LapMember> = BTreeMap::new();
    for (index, key) in keys.iter().enumerate() {
        let certificate = issue_cert(key, &format!("cert-{index}"), now - 1_000, now + 3_600_000);
        let node_id = certificate.node_id.as_str().to_string();
        let cert_id = certificate.cert_id.as_str().to_string();
        members.insert(
            node_id.clone(),
            LapMember {
                node_id,
                cert_id,
                certificate,
            },
        );
    }
    let book = LapMemberBook {
        scope: scope(),
        issuer_root_public_key: issuer_key().public_key(),
        membership_revision: 1,
        members,
    };
    (book, keys)
}

fn node(keys: &DeviceSecretKeys) -> String {
    keys.node_id().as_str().to_string()
}

fn make_vote(
    book: &LapMemberBook,
    keys: &DeviceSecretKeys,
    voter: &str,
    election_id: &str,
    term: u64,
    candidate: &str,
    issued_at_ms: i64,
    nonce: &str,
) -> SignedLapVote {
    let member = book.members.get(voter).expect("voter member");
    LapVote {
        scope: book.scope.clone(),
        election_id: election_id.to_string(),
        term,
        voter_node_id: voter.to_string(),
        voter_cert_id: member.cert_id.clone(),
        candidate_node_id: candidate.to_string(),
        candidate_revision: 0,
        membership_revision: book.membership_revision,
        issued_at_ms,
        nonce: nonce.to_string(),
    }
    .sign(keys)
    .unwrap()
}

#[test]
fn signed_vote_binds_scope_term_candidate_voter_and_clock_window() {
    let now = 1_700_000_000_000i64;
    let (book, keys) = book_and_keys(now);
    let a = node(&keys[0]);
    let b = node(&keys[1]);
    let signed = make_vote(&book, &keys[0], &a, "el-1", 1, &a, now, "nonce-a");
    assert!(signed.verify_cryptographic(&book).is_ok());
    assert!(signed.verify_fresh(&book, now).is_ok());
    // membershipRevision 变更加入后，旧 revision 的成员票失效。
    let mut next_revision = book.clone();
    next_revision.membership_revision += 1;
    assert!(next_revision.validate(now, &BTreeSet::new()).is_ok());
    assert!(signed.verify_cryptographic(&next_revision).is_err());

    // 篡改 candidate / term / voter / membershipRevision / scope → 签名必须失效。
    let mut tampered = signed.clone();
    tampered.vote.candidate_node_id = b.clone();
    assert!(tampered.verify_cryptographic(&book).is_err());
    let mut tampered = signed.clone();
    tampered.vote.term = 2;
    assert!(tampered.verify_cryptographic(&book).is_err());
    let mut tampered = signed.clone();
    tampered.vote.voter_node_id = b.clone();
    assert!(tampered.verify_cryptographic(&book).is_err());
    let mut tampered = signed.clone();
    tampered.vote.membership_revision += 1;
    assert!(tampered.verify_cryptographic(&book).is_err());
    let mut tampered = signed.clone();
    tampered.vote.scope = AccountScope::new("issuer.lap.auth.test", "other-account");
    assert!(tampered.verify_cryptographic(&book).is_err());

    // 用另一把设备 key 伪造 voter=A 的签名 → 验签必须失败。
    let mut forged = signed.clone();
    forged.signature = keys[1]
        .sign(LAP_VOTE_DOMAIN, &forged.vote.signing_payload())
        .unwrap();
    assert!(forged.verify_cryptographic(&book).is_err());

    // 未来过远 / 过期（相对校验 now）拒。
    assert!(signed
        .verify_fresh(&book, now - LAP_VOTE_CLOCK_SKEW_MS - 1)
        .is_err());
    assert!(signed
        .verify_fresh(&book, now + LAP_VOTE_MAX_AGE_MS + 1)
        .is_err());

    // nonmember（用不存在节点）→ 拒。
    let mut ghost = signed.clone();
    ghost.vote.voter_node_id = "ghost-node".to_string();
    assert!(ghost.verify_cryptographic(&book).is_err());

    // 具体证书签名无效：替换 issuerRootPublicKey pin → 成员校验拒。
    let mut wrong_pin = book.clone();
    wrong_pin.issuer_root_public_key = issuer_key().public_key();
    let other_issuer_seed = [0x11u8; 32];
    wrong_pin.issuer_root_public_key =
        IssuerSigningKey::from_seed(issuer_id(), &other_issuer_seed).public_key();
    assert!(wrong_pin.validate(now, &BTreeSet::new()).is_err());
}

#[test]
fn member_book_validation_rejects_expired_revoked_account_mismatch_and_nonmember() {
    let now = 1_700_000_000_000i64;
    let (book, keys) = book_and_keys(now);
    let a = node(&keys[0]);
    let empty = BTreeSet::new();
    assert!(book.validate(now, &empty).is_ok());

    // expired cert
    assert!(book.validate(now + 3_600_001, &empty).is_err());

    // revoked snapshot 墓碑
    let mut revoked = BTreeSet::new();
    revoked.insert(a.clone());
    assert!(book.validate(now, &revoked).is_err());

    // account mismatch
    let mut wrong_account = book.clone();
    wrong_account.scope.account_id = "another-account".to_string();
    assert!(wrong_account.validate(now, &empty).is_err());

    // nonmember
    assert!(book.validate_member("ghost-node", now, &empty).is_err());
    assert!(book.validate_member(&a, now, &revoked).is_err());
}

#[test]
fn quorum_term_certificate_duplicate_change_vote_nonce_replay_and_signed_lease() {
    let now = 1_700_000_000_000i64;
    let (book, keys) = book_and_keys(now);
    let a = node(&keys[0]);
    let b = node(&keys[1]);
    let c = node(&keys[2]);
    let empty = BTreeSet::new();
    let config = ElectionConfig::default();

    let mut auth = LapAuthState::new(book.clone());
    assert!(auth.begin_or_resume_election("el-1", 1, now).unwrap());
    for candidate in [&a, &b, &c] {
        auth.nominate(CandidateProfile::new(candidate.clone()))
            .unwrap();
    }
    let vote_a = make_vote(&book, &keys[0], &a, "el-1", 1, &a, now, "nonce-a");
    // revoked snapshot 墓碑内的成员投票必须被拒（不留票）。
    let mut revoked = empty.clone();
    revoked.insert(a.clone());
    assert!(auth.cast_vote(&vote_a, now, &revoked).is_err());
    assert!(auth.election.as_ref().unwrap().votes.is_empty());
    // 早于 election.openedAtMs 的票（即使签名合法）必须被拒。
    let early = make_vote(&book, &keys[0], &a, "el-1", 1, &a, now - 1, "nonce-early");
    assert!(auth.cast_vote(&early, now, &empty).is_err());
    assert!(auth.election.as_ref().unwrap().votes.is_empty());
    auth.cast_vote(&vote_a, now, &empty).unwrap();

    // 不足 quorum → 无 TermCertificate，不能签 lease。
    assert!(auth
        .ensure_term_certificate(&config, now)
        .unwrap()
        .is_none());
    assert!(auth.issue_lease(&keys[0], &config, now, &empty).is_err());

    // 重复同票 / 改票（第二张候选不同）都拒绝，已计票不被覆盖。
    assert!(auth.cast_vote(&vote_a, now, &empty).is_err());
    let changed = make_vote(&book, &keys[0], &a, "el-1", 1, &b, now, "nonce-a2");
    assert!(auth.cast_vote(&changed, now, &empty).is_err());
    assert_eq!(auth.election.as_ref().unwrap().votes.len(), 1);

    // B 投 A → quorum (2/3) → TermCertificate。
    let vote_b = make_vote(&book, &keys[1], &b, "el-1", 1, &a, now, "nonce-b");
    auth.cast_vote(&vote_b, now, &empty).unwrap();
    // C 用 A 的 nonce（虽签名合法）→ nonce replay 拒绝（在 cert 固化前验证）。
    let replay_nonce = make_vote(&book, &keys[2], &c, "el-1", 1, &a, now, "nonce-a");
    assert!(auth.cast_vote(&replay_nonce, now, &empty).is_err());
    let cert = auth.ensure_term_certificate(&config, now).unwrap().unwrap();
    assert_eq!(cert.winner, a);
    assert_eq!(cert.term, 1);
    assert_eq!(cert.quorum, 2);
    assert_eq!(cert.member_count, 3);
    let mut expected_voters = vec![a.clone(), b.clone()];
    expected_voters.sort();
    assert_eq!(cert.voters, expected_voters);
    assert_eq!(cert.digest_hex(), cert.clone().digest_hex());
    assert!(cert.votes_digest.len() == 64);

    // cert 固化后不能再追加任何票（保持 votes_digest 与 cert 一致）。
    let extra = make_vote(&book, &keys[2], &c, "el-1", 1, &a, now, "nonce-c-late");
    assert!(auth.cast_vote(&extra, now, &empty).is_err());

    // 只有 winner 的 key 可签 lease；holder 自签绑定证书 digest/election/term/fencing。
    assert!(auth.issue_lease(&keys[1], &config, now, &empty).is_err());
    let mut revoked_winner = empty.clone();
    revoked_winner.insert(a.clone());
    assert!(auth
        .issue_lease(&keys[0], &config, now, &revoked_winner)
        .is_err());
    let lease = auth.issue_lease(&keys[0], &config, now, &empty).unwrap();
    assert!(lease.verify_against(&cert, &scope(), &book).is_ok());
    assert_eq!(lease.holder, a);
    assert_eq!(lease.term, 1);
    assert_eq!(lease.term_certificate_digest, cert.digest_hex());
    assert_eq!(lease.fencing_token, format!("1:{}", lease.lease_id));
    assert_eq!(lease.fencing_token_term(), Some(1));
    assert!(auth.install_lease(&lease, now, &revoked_winner).is_err());
    auth.install_lease(&lease, now, &empty).unwrap();

    // 旧 leaseId / 同 term replay 拒绝。
    assert!(auth.install_lease(&lease, now, &empty).is_err());

    // 篡改 lease holder 或签名 → 验证失败。
    let mut bad = lease.clone();
    bad.holder = b.clone();
    assert!(bad.verify_against(&cert, &scope(), &book).is_err());
    let mut bad_sig = lease.clone();
    bad_sig.signature = keys[1]
        .sign(kitx_account::LAP_LEASE_DOMAIN, &bad_sig.signing_payload())
        .unwrap();
    assert!(bad_sig.verify_against(&cert, &scope(), &book).is_err());

    // lease TTL 外的 now：心跳 / 续租拒绝；不产生新 lease。
    assert!(auth
        .renew_lease(&keys[0], &config, lease.expires_at_ms, &empty)
        .is_err());
}

#[test]
fn auth_state_roundtrip_preserves_all_and_rejects_old_lease_term_and_election_replay() {
    let now = 1_700_000_000_000i64;
    let (book, keys) = book_and_keys(now);
    let a = node(&keys[0]);
    let b = node(&keys[1]);
    let c = node(&keys[2]);
    let empty = BTreeSet::new();
    let config = ElectionConfig::default();

    let mut auth = LapAuthState::new(book.clone());
    assert!(auth.begin_or_resume_election("el-1", 1, now).unwrap());
    for candidate in [&a, &b, &c] {
        auth.nominate(CandidateProfile::new(candidate.clone()))
            .unwrap();
    }
    let vote_a = make_vote(&book, &keys[0], &a, "el-1", 1, &a, now, "n-a");
    let vote_b = make_vote(&book, &keys[1], &b, "el-1", 1, &a, now, "n-b");
    let vote_c = make_vote(&book, &keys[2], &c, "el-1", 1, &a, now, "n-c");
    auth.cast_vote(&vote_a, now, &empty).unwrap();
    auth.cast_vote(&vote_b, now, &empty).unwrap();
    auth.cast_vote(&vote_c, now, &empty).unwrap();
    let _cert = auth.ensure_term_certificate(&config, now).unwrap().unwrap();
    let old_lease = auth.issue_lease(&keys[0], &config, now, &empty).unwrap();
    auth.install_lease(&old_lease, now, &empty).unwrap();
    let old_vote = vote_a.clone();
    let old_state_json = auth.to_json();
    let mut restored = LapAuthState::from_json(&old_state_json).unwrap();
    assert_eq!(restored, auth);
    restored.validate(&scope(), &config, now, &empty).unwrap();
    assert_eq!(restored.last_seen_term, 1);
    assert_eq!(restored.high_water_fencing_token, 1);
    assert_eq!(restored.last_seen_election_id.as_deref(), Some("el-1"));
    assert_eq!(
        restored.last_seen_lease_id.as_deref(),
        Some(old_lease.lease_id.as_str())
    );

    // 同 id 同 term 可继续（幂等 false）；同 term 不同 id 冲突；旧 electionId 不可再用。
    assert!(!restored.begin_or_resume_election("el-1", 1, now).unwrap());
    assert!(restored.begin_or_resume_election("el-2", 1, now).is_err());
    assert!(restored.begin_or_resume_election("el-1", 2, now).is_err());

    // 新 term 2：清旧 cert/lease，但持久 high-water / seen sets 仍在。
    assert!(restored.begin_or_resume_election("el-2", 2, now).unwrap());
    assert_eq!(restored.last_seen_term, 2);
    assert_eq!(restored.high_water_fencing_token, 2);
    assert!(restored.term_certificate.is_none());
    assert!(restored.lease.is_none());
    // 旧 term 的签名 lease 不能安装到 term 2（无 cert 且 term 低）。
    assert!(restored.install_lease(&old_lease, now, &empty).is_err());
    // 旧 term 的票被 stale term / electionId 拒。
    assert!(restored.cast_vote(&old_vote, now, &empty).is_err());

    // 新 term 的旧 electionId、仍被 seen_election_ids 拒；新 election id 可用。
    assert!(restored.begin_or_resume_election("el-1", 3, now).is_err());
    // 重启后（再次 JSON roundtrip）high-water 仍拒低 term / 旧 id。
    let mut restored2 = LapAuthState::from_json(&restored.to_json()).unwrap();
    assert_eq!(restored2.last_seen_term, 2);
    assert_eq!(restored2.high_water_fencing_token, 2);
    assert!(restored2.begin_or_resume_election("el-3", 1, now).is_err());
    assert!(restored2.begin_or_resume_election("el-1", 2, now).is_err());
    // 错误 term 的 leaseId replay（旧 lease 的 lease id 已在 seen）仍拒。
    assert!(restored2.install_lease(&old_lease, now, &empty).is_err());

    // 被篡改的 TermCertificate digest 不能通过 validate。
    let mut tampered = auth.clone();
    if let Some(cert_mut) = &mut tampered.term_certificate {
        cert_mut.winner.push_str("-tampered");
    }
    assert!(tampered.validate(&scope(), &config, now, &empty).is_err());
}

#[test]
fn old_unsigned_lap_state_is_coordination_only_and_rejected_by_auth_require() {
    let scope = scope();
    let cache = LapCache::new(scope.clone(), "node-a", 1);
    let state = LapState::new(cache, ElectionConfig::default(), 0);
    let full = lap_state_to_json(&state);
    // 模拟旧 kitx.lap-state/1（没有 securityModel/auth 字段）的 JSON。
    let old_json = match full {
        JsonValue::Object(pairs) => JsonValue::Object(
            pairs
                .into_iter()
                .filter(|(key, _)| key.as_str() != "securityModel" && key.as_str() != "auth")
                .collect(),
        ),
        other => other,
    };
    let parsed = lap_state_from_json(&old_json).unwrap();
    assert_eq!(parsed.security_model, LapSecurityModel::CoordinationOnly);
    assert!(parsed.auth.is_none());
    let error = parsed.require_authenticated().unwrap_err();
    assert!(error.contains("insecure_state"), "error={error}");

    // authenticated 序列化 roundtrip 后 security model 保持。
    let now = 1_700_000_000_000i64;
    let (book, _keys) = book_and_keys(now);
    let auth = LapAuthState::new(book);
    let mut state = LapState::new(
        LapCache::new(scope.clone(), "node-a", 1),
        ElectionConfig::default(),
        0,
    );
    state.security_model = LapSecurityModel::Authenticated;
    state.auth = Some(auth);
    let json = lap_state_to_json(&state);
    let parsed = lap_state_from_json(&json).unwrap();
    assert_eq!(parsed.security_model, LapSecurityModel::Authenticated);
    assert!(parsed.auth.is_some());
    assert!(parsed.require_authenticated().is_ok());
}
