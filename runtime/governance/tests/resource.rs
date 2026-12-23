//! ResourceRef / ResourceStore 集成测试（本轮不运行）。

use std::sync::Arc;

use kitx_governance::sha256::sha256_digest;
use kitx_governance::*;

const T0: i64 = 1_800_000_000_000;
const FILE_ID: &str = "9f1c2d3e-4b5a-4c6d-8e7f-001122334455";

fn owner() -> ResourceOwner {
    ResourceOwner::new("acct-test", "dev-test")
}

fn media(pattern: &str) -> ResourcePattern {
    ResourcePattern::new(ResourceKind::Media, pattern).unwrap()
}

fn sample_ref(rev: u64) -> ResourceRef {
    ResourceRef::new(
        owner(),
        FILE_ID,
        rev,
        sha256_digest(b"hello"),
        5,
        "image/png",
        T0,
    )
    .unwrap()
}

fn key_of(reference: &ResourceRef) -> ResourceKey {
    ResourceKey::from_ref(reference)
}

/// 构造一个覆盖 media:image/* 的 Allowed Authorization（用于 lease/pin 的读取凭证测试）。
fn media_authorization() -> (Authorizer, Authorization) {
    let alice = Principal::local_user("u-alice");
    let store = Arc::new(GrantStore::new());
    store
        .insert(
            Grant::new(
                "grant-resource-read",
                alice.clone(),
                alice.clone(),
                vec!["kitx.resource.read@1".to_string()],
                vec![media("image/*")],
            )
            .with_constraints(Constraints::default()),
        )
        .unwrap();
    let authorizer = Authorizer::new(store).with_path_case_insensitive(false);
    let request = AuthorizeRequest::new(alice, "kitx.resource.read", 1)
        .with_resources(vec![media("image/png")]);
    let authorization = match authorizer.authorize(&request, T0).unwrap() {
        AuthorizationDecision::Allowed(authorization) => authorization,
        AuthorizationDecision::ApprovalRequired(_) => panic!("not expected"),
    };
    (authorizer, authorization)
}

#[test]
fn resource_ref_validation_and_derived_uri() {
    let reference = sample_ref(1);
    reference.validate().unwrap();
    assert_eq!(
        reference.derived_uri(),
        "kitx-tmpfs://acct-test/dev-test/9f1c2d3e-4b5a-4c6d-8e7f-001122334455@1"
    );
    assert!(reference.immutable);
    assert_eq!(reference.size, 5);

    // revision 0 非法：invalid_argument / out_of_range。
    let zero = ResourceRef::new(
        owner(),
        FILE_ID,
        0,
        sha256_digest(b"hello"),
        5,
        "image/png",
        T0,
    )
    .unwrap_err();
    assert_eq!(zero.code(), ErrorCode::InvalidArgument);
    assert_eq!(zero.details().reason, Some("out_of_range"));
    assert_eq!(zero.exit_code(), 2);

    let mut bad_digest = sample_ref(1);
    bad_digest.digest = format!("sha256:{}", "A".repeat(64));
    assert!(bad_digest.validate().is_err());

    let mut bad_media = sample_ref(1);
    bad_media.media_type = "Image/PNG".to_string();
    assert!(bad_media.validate().is_err());

    let mut empty_media = sample_ref(1);
    empty_media.media_type = String::new();
    assert!(empty_media.validate().is_err());

    let bad_uuid = ResourceRef::new(
        owner(),
        "not-a-uuid",
        1,
        sha256_digest(b"hello"),
        5,
        "image/png",
        T0,
    );
    assert!(bad_uuid.is_err());

    // 带参数的小写 mediaType 合法；零字节合法。
    ResourceRef::new(
        owner(),
        FILE_ID,
        1,
        sha256_digest(b""),
        0,
        "text/plain;charset=utf-8",
        T0,
    )
    .unwrap();
}

#[test]
fn publish_lookup_and_revision_lookup() {
    let store = ResourceStore::new();
    let first = sample_ref(1);
    let key = store.publish(first.clone(), T0).unwrap();
    assert_eq!(key, key_of(&first));
    assert_eq!(store.len(), 1);
    assert!(!store.is_empty());

    let duplicate = store.publish(first.clone(), T0).unwrap_err();
    assert_eq!(duplicate.code(), ErrorCode::InvalidArgument);
    assert_eq!(duplicate.exit_code(), 2);

    let second = sample_ref(2).with_expires_at(T0 + 10_000);
    store.publish(second.clone(), T0 + 1).unwrap();
    assert_eq!(store.find_by_file(&owner(), FILE_ID).len(), 2);
    assert_eq!(
        store.latest(&owner(), FILE_ID).unwrap().reference.revision,
        2
    );
    assert_eq!(store.get(&first).unwrap().reference.revision, 1);
    assert_eq!(store.get(&second).unwrap().published_at, T0 + 1);
    assert!(store
        .get_by_key(&ResourceKey {
            file_id: FILE_ID.to_string(),
            ..key_of(&first)
        })
        .is_some());

    let unknown = ResourceRef::new(
        owner(),
        "00000000-0000-4000-8000-000000000000",
        1,
        sha256_digest(b"x"),
        1,
        "image/png",
        T0,
    )
    .unwrap();
    assert!(store.get(&unknown).is_none());
    let error = store.read_check(&unknown, T0).unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceNotFound);
    assert_eq!(error.layer(), "resource");
    assert_eq!(error.exit_code(), 9);
    assert!(!error.retryable());
}

#[test]
fn read_check_reports_expiry_and_revocation() {
    let store = ResourceStore::new();
    let reference = sample_ref(1).with_expires_at(T0 + 1000);
    store.publish(reference.clone(), T0).unwrap();

    assert!(store.read_check(&reference, T0 + 999).is_ok());
    let error = store.read_check(&reference, T0 + 1000).unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceExpired);
    assert_eq!(error.exit_code(), 9);
    let limit = error.details().limit.as_ref().unwrap();
    assert_eq!(limit.name, "expiresAt");
    assert_eq!(limit.value, LimitValue::Text((T0 + 1000).to_string()));
    assert!(store.is_expired(&reference, T0 + 1000));
    assert!(!store.is_expired(&reference, T0 + 999));

    // 版本 2 撤销后：即使还在 expiresAt 内也立即 resource.denied；过期后仍先报 denied。
    let revoked_ref = sample_ref(2).with_expires_at(T0 + 1000);
    store.publish(revoked_ref.clone(), T0).unwrap();
    assert!(store.revoke(&revoked_ref, T0 + 5));
    assert!(store.revoke(&revoked_ref, T0 + 6)); // 幂等
    assert!(store.get(&revoked_ref).unwrap().is_revoked());
    assert!(store.is_revoked(&revoked_ref));
    let error = store.read_check(&revoked_ref, T0 + 10).unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceDenied);
    let error = store.read_check(&revoked_ref, T0 + 5000).unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceDenied);

    // 无 expiresAt 表示到撤销/回收为止。
    let forever = ResourceRef::new(
        owner(),
        "11111111-1111-4111-8111-111111111111",
        1,
        sha256_digest(b"forever"),
        7,
        "text/plain",
        T0,
    )
    .unwrap();
    store.publish(forever.clone(), T0).unwrap();
    assert!(store.read_check(&forever, T0 + 1_000_000_000).is_ok());
    assert!(!store.is_expired(&forever, T0 + 1_000_000_000));

    // 未知键撤销返回 false。
    assert!(!store.revoke_by_key(
        &ResourceKey::from_ref(
            &ResourceRef::new(
                owner(),
                "22222222-2222-4222-8222-222222222222",
                1,
                sha256_digest(b"z"),
                1,
                "text/plain",
                T0,
            )
            .unwrap()
        ),
        T0
    ));
}

#[test]
fn verify_bytes_checks_size_and_sha256() {
    let store = ResourceStore::new();
    let reference = sample_ref(1);
    assert_eq!(
        sha256_digest(b"hello"),
        "sha256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
    store.verify_bytes(&reference, b"hello").unwrap();

    let wrong_content = store.verify_bytes(&reference, b"hell0").unwrap_err();
    assert_eq!(wrong_content.code(), ErrorCode::ResourceDigestMismatch);
    assert!(wrong_content.retryable());
    assert_eq!(wrong_content.exit_code(), 9);

    let wrong_size = store.verify_bytes(&reference, b"hell").unwrap_err();
    assert_eq!(wrong_size.code(), ErrorCode::ResourceDigestMismatch);
    assert!(wrong_size.retryable());
}

#[test]
fn lease_permission_expiry_extension_and_gc_protection() {
    let store = ResourceStore::new();
    let reference = sample_ref(1).with_expires_at(T0 + 1000);
    store.publish(reference.clone(), T0).unwrap();

    // 非法 owner：不能申请租约。
    let other_owner = ResourceOwner::new("acct-other", "dev-test");
    let error = store
        .lease(
            LeaseRequest::new(reference.clone(), 10_000, "wf-1"),
            ResourceAccess::Owner(&other_owner),
            T0,
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceDenied);

    // 无资源权限的 Authorization（matched_resources 为空）不能申请租约。
    let alice = Principal::local_user("u-alice");
    let no_resource_store = Arc::new(GrantStore::new());
    no_resource_store
        .insert(Grant::new(
            "grant-no-resource",
            alice.clone(),
            alice.clone(),
            vec!["kitx.resource.read@1".to_string()],
            vec![],
        ))
        .unwrap();
    let no_resource_auth = Authorizer::new(no_resource_store).with_path_case_insensitive(false);
    let no_res_request = AuthorizeRequest::new(alice.clone(), "kitx.resource.read", 1);
    let no_res_authorization = match no_resource_auth.authorize(&no_res_request, T0).unwrap() {
        AuthorizationDecision::Allowed(authorization) => authorization,
        _ => panic!("not expected"),
    };
    let error = store
        .lease(
            LeaseRequest::new(reference.clone(), 10_000, "wf-1"),
            ResourceAccess::Authorization(&no_res_authorization),
            T0,
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceDenied);
    assert!(no_res_authorization.matched_resources().is_empty());

    // 覆盖 media:image/* 的 Authorization 可以租约；租约延长可用性并阻止 GC。
    let (authorizer, authorization) = media_authorization();
    let lease = store
        .lease(
            LeaseRequest::new(reference.clone(), 10_000, "wf-1"),
            ResourceAccess::Authorization(&authorization),
            T0,
        )
        .unwrap();
    assert_eq!(lease.expires_at, Some(T0 + 10_000));
    assert!(!lease.pinned);
    assert!(lease.renewable);
    assert_eq!(lease.holder, "wf-1");
    assert_eq!(lease.resource, reference);

    // 原引用 expiresAt 已过（T0+1000），但租约让它到 T0+10_000 仍可读。
    assert!(store.read_check(&reference, T0 + 2000).is_ok());
    assert!(store.sweep_expired(T0 + 2000).is_empty());
    assert_eq!(store.len(), 1);

    // 租约过期后自动失效，引用报 resource.expired；再回收。
    let error = store.read_check(&reference, T0 + 10_001).unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceExpired);
    let collected = store.sweep_expired(T0 + 10_001);
    assert_eq!(collected, vec![key_of(&reference)]);
    assert_eq!(store.len(), 0);
    assert_eq!(store.leases(T0 + 10_001).len(), 0);

    authorizer.complete(&authorization);

    // 无租约的过期版本可回收；过期后不能再租约。
    let store2 = ResourceStore::new();
    let expired_ref = sample_ref(1).with_expires_at(T0 + 1000);
    store2.publish(expired_ref.clone(), T0).unwrap();
    assert_eq!(store2.sweep_expired(T0 + 1001), vec![key_of(&expired_ref)]);
    assert_eq!(store2.len(), 0);

    let store3 = ResourceStore::new();
    store3.publish(expired_ref.clone(), T0).unwrap();
    let error = store3
        .lease(
            LeaseRequest::new(expired_ref.clone(), 1000, "wf-1"),
            ResourceAccess::Owner(&owner()),
            T0 + 1001,
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceExpired);
}

#[test]
fn lease_ttl_renewal_limits_and_release() {
    let store = ResourceStore::new();
    let reference = sample_ref(1).with_expires_at(T0 + 1000);
    store
        .publish_with_policy(
            reference.clone(),
            LeasePolicy {
                max_lease_ttl_ms: Some(5000),
                max_lease_expires_at: Some(T0 + 8000),
            },
            T0,
        )
        .unwrap();

    // ttl 超过 owner 策略上限：失败并指明 limit。
    let error = store
        .lease(
            LeaseRequest::new(reference.clone(), 6000, "wf-1"),
            ResourceAccess::Owner(&owner()),
            T0,
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceDenied);
    let limit = error.details().limit.as_ref().unwrap();
    assert_eq!(limit.name, "maxLeaseTtlMs");
    assert_eq!(limit.value, LimitValue::Number(5000));

    // ttl=0 非法。
    let error = store
        .lease(
            LeaseRequest::new(reference.clone(), 0, "wf-1"),
            ResourceAccess::Owner(&owner()),
            T0,
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert_eq!(error.details().reason, Some("out_of_range"));

    let lease = store
        .lease(
            LeaseRequest::new(reference.clone(), 5000, "wf-1"),
            ResourceAccess::Owner(&owner()),
            T0,
        )
        .unwrap();
    assert_eq!(lease.expires_at, Some(T0 + 5000));

    // 续租成功：T0+1000 续到 T0+6000（ttl 5000、未超过绝对上限 T0+8000）。
    let renewed = store.renew(&lease.lease_id, 5000, T0 + 1000).unwrap();
    assert_eq!(renewed.expires_at, Some(T0 + 6000));
    assert!(renewed.renewable);

    // 续租使 expiresAt 超过上限：必须失败且不静默继续延长。
    let error = store.renew(&lease.lease_id, 5000, T0 + 4000).unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceDenied);
    let limit = error.details().limit.as_ref().unwrap();
    assert_eq!(limit.name, "expiresAt");
    assert_eq!(limit.value, LimitValue::Text((T0 + 8000).to_string()));
    assert_eq!(
        store.lease_by_id(&lease.lease_id).unwrap().expires_at,
        Some(T0 + 6000)
    );
    assert!(store.read_check(&reference, T0 + 5000).is_ok());

    // release 幂等；释放后回到原引用的过期时刻。
    assert!(store.release(&lease.lease_id));
    assert!(!store.release(&lease.lease_id));
    assert!(store.lease_by_id(&lease.lease_id).is_none());
    let error = store.read_check(&reference, T0 + 2000).unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceExpired);

    // 续租一个已过期租约 → resource.expired；未知租约 → resource.not_found。
    let lease2 = store
        .lease(
            LeaseRequest::new(reference.clone(), 5000, "wf-2"),
            ResourceAccess::Owner(&owner()),
            T0,
        )
        .unwrap();
    let error = store.renew(&lease2.lease_id, 1000, T0 + 5000).unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceExpired);
    let error = store.renew("lease-unknown", 1000, T0).unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceNotFound);
    let error = store.renew(&lease2.lease_id, 0, T0 + 1000).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
}

#[test]
fn pin_is_owner_only_infinite_and_protects_from_gc() {
    let store = ResourceStore::new();
    let reference = sample_ref(1).with_expires_at(T0 + 1000);
    store.publish(reference.clone(), T0).unwrap();

    // 非 owner 的 Owner 访问被拒。
    let other_owner = ResourceOwner::new("acct-other", "dev-test");
    let error = store
        .pin(
            &reference,
            "owner-holder",
            ResourceAccess::Owner(&other_owner),
            T0,
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceDenied);

    // 即使有覆盖资源的 Authorization，也只有 owner 可 Pin。
    let (authorizer, authorization) = media_authorization();
    let error = store
        .pin(
            &reference,
            "owner-holder",
            ResourceAccess::Authorization(&authorization),
            T0,
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceDenied);
    authorizer.complete(&authorization);

    let pin = store
        .pin(
            &reference,
            "owner-holder",
            ResourceAccess::Owner(&owner()),
            T0,
        )
        .unwrap();
    assert!(pin.pinned);
    assert_eq!(pin.expires_at, None);
    assert!(!pin.renewable);

    // Pin 让引用无限期可读并阻止 GC。
    assert!(store.read_check(&reference, T0 + 10_000_000).is_ok());
    assert!(store.sweep_expired(T0 + 10_000_000).is_empty());
    assert_eq!(store.len(), 1);
    assert_eq!(store.leases(T0 + 10_000_000).len(), 1);
    let renewed = store.renew(&pin.lease_id, 1234, T0 + 10_000_000).unwrap();
    assert_eq!(renewed.expires_at, None);
    assert!(renewed.pinned);

    // 解除 Pin 后才能回收。
    assert!(store.unpin(&pin.lease_id));
    assert!(!store.unpin(&pin.lease_id));
    assert_eq!(
        store.sweep_expired(T0 + 10_000_000),
        vec![key_of(&reference)]
    );
    assert_eq!(store.len(), 0);
    let error = store.read_check(&reference, T0 + 10_000_000).unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceNotFound);

    // 不存在的资源不能 Pin。
    let error = store
        .pin(
            &reference,
            "owner-holder",
            ResourceAccess::Owner(&owner()),
            T0,
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceNotFound);
}

#[test]
fn revoked_resource_cannot_be_leased_or_pinned() {
    let store = ResourceStore::new();
    let reference = sample_ref(1).with_expires_at(T0 + 10_000);
    store.publish(reference.clone(), T0).unwrap();
    assert!(store.revoke(&reference, T0 + 1));

    let error = store
        .lease(
            LeaseRequest::new(reference.clone(), 1000, "wf-1"),
            ResourceAccess::Owner(&owner()),
            T0 + 2,
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceDenied);

    let error = store
        .pin(
            &reference,
            "owner-holder",
            ResourceAccess::Owner(&owner()),
            T0 + 2,
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ResourceDenied);

    // 撤销但未过期：不被 sweep 回收（保留审计）；过期后可回收。
    assert!(store.sweep_expired(T0 + 3).is_empty());
    assert_eq!(store.sweep_expired(T0 + 10_001), vec![key_of(&reference)]);
}
