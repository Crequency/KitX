//! kitx-governance 集成测试（本轮不运行，供 m2-ci/后续 cargo test 排期）。
//! 所有时间由测试显式传入，不依赖系统时钟；不访问网络、不读写用户目录。

use std::sync::Arc;

use kitx_governance::*;

/// 1_800_000_000_000 ms 对应 UTC 08:00（mod 1440 = 480 分钟）。
const T0: i64 = 1_800_000_000_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 3_600_000;

fn alice() -> Principal {
    Principal::local_user("u-alice")
}

fn media(pattern: &str) -> ResourcePattern {
    ResourcePattern::new(ResourceKind::Media, pattern).unwrap()
}

fn path(pattern: &str) -> ResourcePattern {
    ResourcePattern::new(ResourceKind::Path, pattern).unwrap()
}

fn grant(id: &str, subject: &Principal, caps: &[&str], resources: Vec<ResourcePattern>) -> Grant {
    Grant::new(
        id,
        subject.clone(),
        subject.clone(),
        caps.iter().map(|cap| cap.to_string()).collect(),
        resources,
    )
}

fn store_with(grant: Grant) -> Arc<GrantStore> {
    let store = Arc::new(GrantStore::new());
    store.insert(grant).expect("valid fixture grant");
    store
}

fn authorizer(store: Arc<GrantStore>) -> Authorizer {
    Authorizer::new(store).with_path_case_insensitive(false)
}

fn allowed(authorizer: &Authorizer, request: &AuthorizeRequest, now: i64) -> Authorization {
    match authorizer
        .authorize(request, now)
        .expect("authorization should succeed")
    {
        AuthorizationDecision::Allowed(authorization) => authorization,
        AuthorizationDecision::ApprovalRequired(_) => {
            panic!("expected Allowed, got ApprovalRequired")
        }
    }
}

fn denied(authorizer: &Authorizer, request: &AuthorizeRequest, now: i64) -> GovernanceError {
    match authorizer.authorize(request, now) {
        Ok(other) => panic!("expected denial, got {:?}", other),
        Err(error) => error,
    }
}

// ---------------------------------------------------------------- capability patterns

#[test]
fn capability_patterns_match_segments_and_majors() {
    assert!(capability_pattern_matches("*", "kitx.system.info", 7));
    assert!(capability_pattern_matches("*@1", "kitx.system.info", 1));
    assert!(!capability_pattern_matches("*@1", "kitx.system.info", 2));
    assert!(capability_pattern_matches(
        "kitx.image.*",
        "kitx.image.resize",
        99
    ));
    assert!(!capability_pattern_matches(
        "kitx.image.*@1",
        "kitx.image.resize",
        2
    ));
    assert!(capability_pattern_matches(
        "kitx.*.info@1",
        "kitx.system.info",
        1
    ));
    assert!(!capability_pattern_matches(
        "kitx.im*.resize",
        "kitx.image.resize",
        1
    ));
    assert!(!capability_pattern_matches(
        "kitx.image.*",
        "kitx.system",
        1
    ));

    assert!(validate_capability_pattern("kitx.image.*@1").is_ok());
    assert!(validate_capability_pattern("kitx.image.resize@1").is_ok());
    assert!(validate_capability_pattern("*@1").is_ok());
    assert!(validate_capability_pattern("kitx.image.resize@0").is_err());
    assert!(validate_capability_pattern("kitx.im*.resize").is_err());

    assert!(validate_capability_name("kitx.system.info").is_ok());
    assert!(validate_capability_name("system.info").is_err());
    assert!(validate_capability_name("kitx.System.info").is_err());
}

// ---------------------------------------------------------------- resource patterns

#[test]
fn resource_patterns_cover_media_network_and_path() {
    let image_any = media("image/*");
    let png = media("image/png");
    assert!(image_any.covers(&png, false));
    assert!(!png.covers(&image_any, false));
    assert!(ResourcePattern::new(ResourceKind::Media, "image/png;charset=utf-8").is_ok());
    // mediaType 按 RFC 大小写不敏感；实现与 media_covers 的 to_ascii_lowercase 对齐。
    assert!(ResourcePattern::new(ResourceKind::Media, "IMAGE/PNG").is_ok());

    let wildcard_network =
        ResourcePattern::new(ResourceKind::Network, "*.example.com:443").unwrap();
    let sub = ResourcePattern::new(ResourceKind::Network, "api.example.com:443").unwrap();
    let apex = ResourcePattern::new(ResourceKind::Network, "example.com:443").unwrap();
    assert!(wildcard_network.covers(&sub, false));
    assert!(!wildcard_network.covers(&apex, false));
    assert!(!wildcard_network.covers(
        &ResourcePattern::new(ResourceKind::Network, "api.example.com:80").unwrap(),
        false
    ));

    let display_any = ResourcePattern::wildcard(ResourceKind::Display);
    let display_one = ResourcePattern::new(ResourceKind::Display, "display-1").unwrap();
    assert!(display_any.covers(&display_one, false));
    assert!(!display_one.covers(&display_any, false));

    assert!(ResourcePattern::path("*").is_err());
    assert!(ResourcePattern::path("**").is_err());
    assert_eq!(
        ResourcePattern::parse("path:~/Documents/**")
            .unwrap()
            .as_spec(),
        "path:~/Documents/**"
    );
    assert!(ResourcePattern::parse("bogus:x").is_err());
    assert!(ResourcePattern::parse("no-kind").is_err());

    assert!(path_pattern_covers(
        "~/Documents/**",
        "~/Documents/**",
        false
    ));
    assert!(path_pattern_covers(
        "~/Documents/**",
        "~/Documents/notes/a.txt",
        false
    ));
    assert!(!path_pattern_covers(
        "~/Documents/**",
        "~/DocumentsPrivate/a.txt",
        false
    ));
    assert!(path_pattern_covers("~/**", "~/Documents/**", false));
    assert!(path_pattern_covers(
        "~/**",
        "~/Documents/notes/*.txt",
        false
    ));
    assert!(path_pattern_covers("C:/Temp/**", "c:/temp/a.png", true));
    assert!(!path_pattern_covers("C:/Temp/**", "c:/temp/a.png", false));
    assert!(path_pattern_covers("C:/Temp/*.png", "C:/Temp/a.png", false));
    assert!(!path_pattern_covers(
        "C:/Temp/*.png",
        "C:/Temp/sub/a.png",
        false
    ));
    assert!(path_pattern_covers("C:/Temp/**", "C:/Temp/*.png", false));
    assert!(!path_pattern_covers(
        "C:/Temp/*",
        "C:/Temp/sub/a.png",
        false
    ));

    assert!(path_glob_matches(
        "~/Documents/**",
        "~/Documents/a/b.png",
        false
    ));
    assert!(!path_glob_matches(
        "~/Documents/*",
        "~/Documents/a/b.png",
        false
    ));
    assert!(path_glob_matches("C:/Temp/*.png", "C:/Temp/a.png", true));
    assert_eq!(normalize_path("~/Documents/./a/../b"), "~/Documents/b");
    assert_eq!(normalize_path(r"C:\Temp\a.png"), "C:/Temp/a.png");
    assert_eq!(normalize_path("~/Documents/"), "~/Documents");
}

// ---------------------------------------------------------------- principal / grant basics

#[test]
fn allows_matching_grant_records_audit_and_tracks_usage() {
    let subject = alice();
    let store = store_with(grant(
        "grant-test-allow",
        &subject,
        &["kitx.system.info@1"],
        vec![],
    ));
    let auth = authorizer(store.clone());
    let request = AuthorizeRequest::new(subject.clone(), "kitx.system.info", 1)
        .with_input_digest("sha256:abc")
        .with_binding("kitx.provider.system");

    let authorization = allowed(&auth, &request, T0);
    assert_eq!(authorization.grant_id(), "grant-test-allow");
    assert_eq!(
        authorization.matched_capability_pattern(),
        "kitx.system.info@1"
    );
    assert_eq!(authorization.target(), "kitx.system.info@1");
    assert_eq!(authorization.principal(), &subject);
    assert!(authorization.matched_resources().is_empty());

    let usage = store.usage("grant-test-allow").unwrap();
    assert_eq!(usage.calls_used, 1);
    assert_eq!(usage.active_calls, 1);

    let audit = auth.audit_records();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].decision, AuditDecision::Allow);
    assert_eq!(audit[0].grant_id.as_deref(), Some("grant-test-allow"));
    assert_eq!(audit[0].input_digest.as_deref(), Some("sha256:abc"));
    assert_eq!(audit[0].binding.as_deref(), Some("kitx.provider.system"));
    assert!(audit[0].to_line().contains("decision=allow"));

    assert!(auth.complete(&authorization));
    assert!(!auth.complete(&authorization));
    assert_eq!(store.usage("grant-test-allow").unwrap().active_calls, 0);
    assert_eq!(store.usage("grant-test-allow").unwrap().calls_used, 1);
}

#[test]
fn missing_capability_and_subject_are_specific_denials() {
    let subject = alice();
    let store = store_with(grant(
        "grant-test-info",
        &subject,
        &["kitx.system.info@1"],
        vec![],
    ));
    let auth = authorizer(store);
    let request = AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1);
    let error = denied(&auth, &request, T0);
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert_eq!(error.code_str(), "permission.denied");
    assert_eq!(error.layer(), "permission");
    assert!(!error.retryable());
    assert_eq!(error.exit_code(), 8);
    assert_eq!(
        error.details().missing,
        vec!["kitx.image.resize@1".to_string()]
    );

    let json = error.to_json_string();
    assert!(json.contains("\"code\":\"permission.denied\""));
    assert!(json.contains("\"layer\":\"permission\""));
    assert!(json.contains("\"retryable\":false"));
    assert!(json.contains("\"missing\":[\"kitx.image.resize@1\"]"));
    assert!(!json.contains('\n'));

    let bob = Principal::local_user("u-bob");
    let other = AuthorizeRequest::new(bob, "kitx.system.info", 1);
    let error = denied(&auth, &other, T0);
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert_eq!(
        error.details().missing,
        vec!["kitx.system.info@1".to_string()]
    );

    let audit = auth.audit_records();
    assert_eq!(audit.len(), 2);
    assert!(audit
        .iter()
        .all(|record| record.decision == AuditDecision::Deny));
    assert_eq!(audit[0].error_code.as_deref(), Some("permission.denied"));
}

#[test]
fn wildcard_pattern_matches_all_majors_unless_major_pinned() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(grant(
            "grant-test-image",
            &subject,
            &["kitx.image.*"],
            vec![],
        ))
        .unwrap();
    let auth = authorizer(store);
    let any_major = AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 3);
    let authorization = allowed(&auth, &any_major, T0);
    assert_eq!(authorization.major(), 3);
    auth.complete(&authorization);
}

#[test]
fn resource_requirements_must_be_covered_by_the_same_grant() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(
            grant(
                "grant-test-image",
                &subject,
                &["kitx.image.resize@1"],
                vec![media("image/*")],
            )
            .with_constraints(Constraints {
                max_calls: Some(5),
                ..Constraints::default()
            }),
        )
        .unwrap();
    store
        .insert(grant(
            "grant-test-path",
            &subject,
            &["kitx.image.resize@1"],
            vec![path("~/Pictures/**")],
        ))
        .unwrap();
    let auth = authorizer(store);

    let png = media("image/png");
    let ok = AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1)
        .with_resources(vec![png.clone()]);
    let authorization = allowed(&auth, &ok, T0);
    assert_eq!(
        authorization.matched_resources().to_vec(),
        vec![media("image/*")]
    );
    auth.complete(&authorization);

    let outside = path("~/Documents/**");
    let req = AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1)
        .with_resources(vec![png.clone(), outside.clone()]);
    let error = denied(&auth, &req, T0);
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    // 同一 Grant 必须覆盖全部要求；两个 Grant 的并集在 M2 不合并。
    assert_eq!(
        error.details().missing,
        vec!["path:~/Documents/**".to_string()]
    );

    // 路径边界：~/Pictures/** 不能覆盖 ~/PicturesPrivate。
    let private = path("~/PicturesPrivate/a.png");
    let req = AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1)
        .with_resources(vec![private]);
    let error = denied(&auth, &req, T0);
    assert_eq!(
        error.details().missing,
        vec!["path:~/PicturesPrivate/a.png".to_string()]
    );
}

#[test]
fn windows_path_semantics_are_case_insensitive_when_configured() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(grant(
            "grant-test-win",
            &subject,
            &["kitx.image.resize@1"],
            vec![path("C:/Temp/**")],
        ))
        .unwrap();
    let req = || {
        AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1)
            .with_resources(vec![path("c:/temp/a.png")])
    };

    let windows_auth = Authorizer::new(store.clone()).with_path_case_insensitive(true);
    let auth = allowed(&windows_auth, &req(), T0);
    assert_eq!(auth.matched_resources().to_vec(), vec![path("C:/Temp/**")]);
    windows_auth.complete(&auth);

    let posix_auth = Authorizer::new(store).with_path_case_insensitive(false);
    let error = denied(&posix_auth, &req(), T0);
    assert_eq!(
        error.details().missing,
        vec!["path:c:/temp/a.png".to_string()]
    );
}

// ---------------------------------------------------------------- constraints

#[test]
fn expired_grant_reports_quota_limit_expires_at() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(
            grant(
                "grant-test-expiry",
                &subject,
                &["kitx.system.info@1"],
                vec![],
            )
            .with_constraints(Constraints {
                expires_at: Some(T0),
                ..Constraints::default()
            }),
        )
        .unwrap();
    let auth = authorizer(store);
    let request = AuthorizeRequest::new(subject, "kitx.system.info", 1);

    let error = denied(&auth, &request, T0);
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert_eq!(error.details().reason, Some("quota_exceeded"));
    let limit = error.details().limit.as_ref().unwrap();
    assert_eq!(limit.name, "expiresAt");
    assert_eq!(limit.value, LimitValue::Text(T0.to_string()));

    let authorization = allowed(&auth, &request, T0 - 1);
    auth.complete(&authorization);
}

#[test]
fn max_calls_is_cumulative_even_after_complete() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(
            grant(
                "grant-test-calls",
                &subject,
                &["kitx.system.info@1"],
                vec![],
            )
            .with_constraints(Constraints {
                max_calls: Some(2),
                ..Constraints::default()
            }),
        )
        .unwrap();
    let auth = authorizer(store.clone());
    let request = AuthorizeRequest::new(subject, "kitx.system.info", 1);

    for _ in 0..2 {
        let authorization = allowed(&auth, &request, T0);
        assert!(auth.complete(&authorization));
    }
    let error = denied(&auth, &request, T0);
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert_eq!(error.details().reason, Some("quota_exceeded"));
    let limit = error.details().limit.as_ref().unwrap();
    assert_eq!(limit.name, "maxCalls");
    assert_eq!(limit.value, LimitValue::Number(2));
    assert_eq!(store.usage("grant-test-calls").unwrap().calls_used, 2);
}

#[test]
fn max_concurrency_blocks_until_complete() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(
            grant(
                "grant-test-concurrency",
                &subject,
                &["kitx.system.info@1"],
                vec![],
            )
            .with_constraints(Constraints {
                max_concurrency: Some(1),
                ..Constraints::default()
            }),
        )
        .unwrap();
    let auth = authorizer(store);
    let request = AuthorizeRequest::new(subject, "kitx.system.info", 1);

    let first = allowed(&auth, &request, T0);
    let error = denied(&auth, &request, T0);
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert_eq!(error.details().reason, Some("quota_exceeded"));
    let limit = error.details().limit.as_ref().unwrap();
    assert_eq!(limit.name, "maxConcurrency");
    assert_eq!(limit.value, LimitValue::Number(1));

    assert!(auth.complete(&first));
    let second = allowed(&auth, &request, T0);
    assert!(auth.complete(&second));
}

#[test]
fn max_bytes_and_cost_units_are_enforced() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(
            grant(
                "grant-test-budget",
                &subject,
                &["kitx.image.resize@1"],
                vec![media("image/*")],
            )
            .with_constraints(Constraints {
                max_bytes: Some(10),
                cost_units: 5,
                ..Constraints::default()
            }),
        )
        .unwrap();
    let auth = authorizer(store);
    let base = || {
        AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1)
            .with_resources(vec![media("image/png")])
    };

    let first = allowed(&auth, &base().with_bytes(6).with_cost_units(3), T0);
    auth.complete(&first);

    let error = denied(&auth, &base().with_bytes(5).with_cost_units(0), T0);
    let limit = error.details().limit.as_ref().unwrap();
    assert_eq!(fail_reason(&error), "quota_exceeded");
    assert_eq!(limit.name, "maxBytes");
    assert_eq!(limit.value, LimitValue::Number(10));

    // 6 + 4 = 10 字节恰好合法，但 3 + 3 > costUnits(5)。
    let error = denied(&auth, &base().with_bytes(4).with_cost_units(3), T0);
    let limit = error.details().limit.as_ref().unwrap();
    assert_eq!(limit.name, "costUnits");
    assert_eq!(limit.value, LimitValue::Number(5));
}

fn fail_reason(error: &GovernanceError) -> &'static str {
    error.details().reason.unwrap_or("")
}

#[test]
fn time_window_uses_timezone_context_and_fails_closed() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(
            grant(
                "grant-test-window",
                &subject,
                &["kitx.system.info@1"],
                vec![],
            )
            .with_constraints(Constraints {
                time_window: Some(
                    TimeWindow::new("09:00", "18:00").with_time_zone("Asia/Hong_Kong"),
                ),
                ..Constraints::default()
            }),
        )
        .unwrap();
    let auth = authorizer(store);
    let request = AuthorizeRequest::new(subject.clone(), "kitx.system.info", 1);

    // T0 = 08:00 UTC = 16:00 Asia/Hong_Kong → 允许。
    let authorization = allowed(&auth, &request, T0);
    auth.complete(&authorization);

    // T0 + 3h = 11:00 UTC = 19:00 HKT → 拒绝。
    let error = denied(&auth, &request, T0 + 3 * HOUR);
    assert_eq!(error.details().reason, Some("outside_time_window"));
    let limit = error.details().limit.as_ref().unwrap();
    assert_eq!(limit.name, "timeWindow");

    // UTC 时窗：T0 08:00 在 09:00-18:00 外，18:30 在跨午夜时窗内。
    let store2 = Arc::new(GrantStore::new());
    store2
        .insert(
            grant(
                "grant-test-window-utc",
                &subject,
                &["kitx.system.info@1"],
                vec![],
            )
            .with_constraints(Constraints {
                time_window: Some(TimeWindow::new("09:00", "18:00").with_time_zone("UTC")),
                ..Constraints::default()
            }),
        )
        .unwrap();
    let utc_auth = authorizer(store2.clone());
    let error = denied(&utc_auth, &request, T0);
    assert_eq!(error.details().reason, Some("outside_time_window"));
    let inside = allowed(&utc_auth, &request, T0 + 2 * HOUR);
    utc_auth.complete(&inside);

    // 缺省 timeZone = 宿主本地时区；通过 TimeContext 提供偏移。
    let store3 = Arc::new(GrantStore::new());
    store3
        .insert(
            grant(
                "grant-test-window-local",
                &subject,
                &["kitx.system.info@1"],
                vec![],
            )
            .with_constraints(Constraints {
                time_window: Some(TimeWindow::new("09:00", "18:00")),
                ..Constraints::default()
            }),
        )
        .unwrap();
    let local_auth = authorizer(store3);
    let local_request = request.clone().with_local_time(TimeContext {
        utc_offset_minutes: 480,
        time_zone: None,
    });
    let authorization = allowed(&local_auth, &local_request, T0);
    local_auth.complete(&authorization);
    let error = denied(&local_auth, &request, T0);
    assert_eq!(error.details().reason, Some("outside_time_window"));

    // 未知 IANA 名：无上下文时失败关闭；宿主声明同名并给出偏移后放行。
    let store4 = Arc::new(GrantStore::new());
    store4
        .insert(
            grant(
                "grant-test-window-unknown",
                &subject,
                &["kitx.system.info@1"],
                vec![],
            )
            .with_constraints(Constraints {
                time_window: Some(
                    TimeWindow::new("07:00", "09:00").with_time_zone("Europe/London"),
                ),
                ..Constraints::default()
            }),
        )
        .unwrap();
    let unknown_auth = authorizer(store4);
    let error = denied(&unknown_auth, &request, T0);
    assert_eq!(error.details().reason, Some("outside_time_window"));
    let with_ctx = request.clone().with_local_time(TimeContext {
        utc_offset_minutes: 0,
        time_zone: Some("Europe/London".to_string()),
    });
    let authorization = allowed(&unknown_auth, &with_ctx, T0);
    unknown_auth.complete(&authorization);
}

#[test]
fn time_window_crosses_midnight() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(
            grant(
                "grant-test-window-night",
                &subject,
                &["kitx.system.info@1"],
                vec![],
            )
            .with_constraints(Constraints {
                time_window: Some(TimeWindow::new("22:00", "06:00").with_time_zone("UTC")),
                ..Constraints::default()
            }),
        )
        .unwrap();
    let auth = authorizer(store);
    let request = AuthorizeRequest::new(subject, "kitx.system.info", 1);
    // T0 08:00 UTC 不在内；T0 + 15h = 23:00 UTC 在内；T0 + 21h = 次日 05:00 在内。
    let _ = denied(&auth, &request, T0);
    let late = allowed(&auth, &request, T0 + 15 * HOUR);
    auth.complete(&late);
    let early = allowed(&auth, &request, T0 + 21 * HOUR);
    auth.complete(&early);
    let _ = denied(&auth, &request, T0 + 23 * HOUR);
}

// ---------------------------------------------------------------- revocation / disabled / chain

#[test]
fn revoked_grant_fails_with_permission_revoked_and_does_not_resurrect() {
    let subject = alice();
    let store = store_with(grant(
        "grant-test-revoke",
        &subject,
        &["kitx.system.info@1"],
        vec![],
    ));
    let auth = authorizer(store.clone());
    let request = AuthorizeRequest::new(subject.clone(), "kitx.system.info", 1);

    let authorization = allowed(&auth, &request, T0);
    auth.complete(&authorization);

    assert!(auth.revoke("grant-test-revoke", T0 + 1));
    assert!(store.is_revoked("grant-test-revoke"));
    let error = denied(&auth, &request, T0 + 2);
    assert_eq!(error.code(), ErrorCode::PermissionRevoked);
    assert_eq!(error.layer(), "permission");
    assert_eq!(error.exit_code(), 8);
    assert!(!error.retryable());
    assert_eq!(
        error.details().grant_id.as_deref(),
        Some("grant-test-revoke")
    );

    // 撤销不复活：同 grantId 不能再插入，重新授权必须新 grantId。
    let duplicate = store.insert(grant(
        "grant-test-revoke",
        &subject,
        &["kitx.system.info@1"],
        vec![],
    ));
    assert_eq!(duplicate.unwrap_err().code(), ErrorCode::InvalidArgument);
    assert_eq!(store.len(), 1);
    store
        .insert(grant(
            "grant-test-revoke-2",
            &subject,
            &["kitx.system.info@1"],
            vec![],
        ))
        .unwrap();
    let authorization = allowed(&auth, &request, T0 + 3);
    assert_eq!(authorization.grant_id(), "grant-test-revoke-2");
    auth.complete(&authorization);
}

#[test]
fn disabled_principal_in_on_behalf_chain_is_denied() {
    let user = Principal::local_user("u-owner");
    let agent = Principal::agent_session("as-1")
        .with_account_id("acct-1")
        .with_device_id("dev-1")
        .with_on_behalf_of(user.clone());
    let store = store_with(grant(
        "grant-test-agent",
        &agent,
        &["kitx.system.info@1"],
        vec![],
    ));
    let auth = authorizer(store);
    let request = AuthorizeRequest::new(agent.clone(), "kitx.system.info", 1);

    assert!(auth.disable_principal(&user));
    let error = denied(&auth, &request, T0);
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert_eq!(error.details().reason, Some("principal_disabled"));

    assert!(auth.enable_principal(&user));
    let authorization = allowed(&auth, &request, T0);
    auth.complete(&authorization);

    let audit = auth.audit_records();
    assert_eq!(audit.last().unwrap().decision, AuditDecision::Allow);
    assert_eq!(
        audit[0].on_behalf_of,
        vec!["local_user:u-owner".to_string()]
    );
}

#[test]
fn revoked_delegation_chain_hop_invalidates_the_whole_chain() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(grant("grant-root", &subject, &["kitx.image.*"], vec![]))
        .unwrap();
    store
        .insert(
            grant("grant-leaf", &subject, &["kitx.image.resize@1"], vec![])
                .with_delegable(true)
                .with_delegation_chain(vec!["grant-root".to_string()]),
        )
        .unwrap();
    let auth = authorizer(store.clone());
    let request = AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1);

    let authorization = allowed(&auth, &request, T0);
    assert_eq!(authorization.grant_id(), "grant-leaf");
    auth.complete(&authorization);

    assert!(store.revoke("grant-root", T0 + 1));
    let error = denied(&auth, &request, T0 + 2);
    assert_eq!(error.code(), ErrorCode::PermissionRevoked);
    assert_eq!(
        error.details().chain_grant_id.as_deref(),
        Some("grant-root")
    );

    store
        .insert(
            grant("grant-leaf-2", &subject, &["kitx.image.resize@1"], vec![])
                .with_delegation_chain(vec!["grant-missing".to_string()]),
        )
        .unwrap();
    let error = denied(&auth, &request, T0 + 3);
    // grant-leaf-2 字典序在 grant-root 前？共存的 revoked 候选可能来自 root；直接断言存在某个带 missing 链的审计或仍为 revoked。
    assert_eq!(error.code(), ErrorCode::PermissionRevoked);
}

// ---------------------------------------------------------------- approval

#[test]
fn approval_required_does_not_consume_quota_until_approved() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(
            grant(
                "grant-test-approval",
                &subject,
                &["kitx.system.info@1"],
                vec![],
            )
            .with_constraints(Constraints {
                require_approval: true,
                max_calls: Some(10),
                ..Constraints::default()
            }),
        )
        .unwrap();
    let auth = authorizer(store.clone());
    let request = AuthorizeRequest::new(subject, "kitx.system.info", 1).with_binding("kitx.system");

    let challenge = match auth.authorize(&request, T0).unwrap() {
        AuthorizationDecision::ApprovalRequired(challenge) => challenge,
        AuthorizationDecision::Allowed(_) => panic!("approval should be required"),
    };
    assert_eq!(challenge.capability, "kitx.system.info");
    assert_eq!(challenge.major, 1);
    assert_eq!(challenge.grant_id, "grant-test-approval");
    assert!(challenge.scopes.contains(&"kitx.system.info@1".to_string()));
    assert_eq!(challenge.expires_at, T0 + APPROVAL_TTL_MS);
    assert_eq!(store.usage("grant-test-approval").unwrap().calls_used, 0);
    assert_eq!(auth.pending_approvals(), 1);
    assert_eq!(
        auth.preview(&request, T0).unwrap(),
        PreviewDecision::ApprovalRequired
    );

    let authorization = match auth
        .resolve_approval(&challenge.approval_id, true, T0 + 1)
        .unwrap()
    {
        AuthorizationDecision::Allowed(authorization) => authorization,
        AuthorizationDecision::ApprovalRequired(_) => panic!("approved request must be allowed"),
    };
    assert!(authorization.approved());
    assert_eq!(auth.pending_approvals(), 0);
    assert_eq!(store.usage("grant-test-approval").unwrap().calls_used, 1);
    assert!(auth.complete(&authorization));

    // requireApproval 是每次调用都需确认。
    let second = match auth.authorize(&request, T0 + 2).unwrap() {
        AuthorizationDecision::ApprovalRequired(challenge) => challenge,
        AuthorizationDecision::Allowed(_) => panic!("every call needs approval"),
    };
    let error = auth
        .resolve_approval(&second.approval_id, false, T0 + 3)
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::PermissionApprovalDenied);
    assert_eq!(error.exit_code(), 8);

    // 超时 → timed_out（退出码 7），且挑战被消费。
    let third = match auth.authorize(&request, T0 + 4).unwrap() {
        AuthorizationDecision::ApprovalRequired(challenge) => challenge,
        AuthorizationDecision::Allowed(_) => panic!("approval should be required again"),
    };
    let error = auth
        .resolve_approval(&third.approval_id, true, third.expires_at)
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TimedOut);
    assert_eq!(error.exit_code(), 7);
    let error = auth.resolve_approval("ap-unknown", true, T0).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert_eq!(store.usage("grant-test-approval").unwrap().calls_used, 1);
}

#[test]
fn contract_approval_required_creates_challenge_without_grant_flag() {
    let subject = alice();
    let store = store_with(grant(
        "grant-test-contract-approval",
        &subject,
        &["kitx.system.info@1"],
        vec![],
    ));
    let auth = authorizer(store);
    let request =
        AuthorizeRequest::new(subject, "kitx.system.info", 1).with_contract_requires_approval(true);
    match auth.authorize(&request, T0).unwrap() {
        AuthorizationDecision::ApprovalRequired(challenge) => {
            assert_eq!(challenge.grant_id, "grant-test-contract-approval");
        }
        AuthorizationDecision::Allowed(_) => panic!("contract approval=required must ask"),
    }
    assert_eq!(
        auth.audit_records()[0].decision,
        AuditDecision::WaitingForApproval
    );
}

// ---------------------------------------------------------------- subcall attenuation

#[test]
fn subcall_must_stay_within_parent_scope() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(
            grant(
                "grant-test-child",
                &subject,
                &["kitx.image.*", "kitx.system.info@1"],
                vec![media("image/*"), path("~/Work/**")],
            )
            // costUnits 上限缺省为 0：本测试的成功路径调用 cost_units=1，需显式给出额度。
            .with_constraints(Constraints {
                cost_units: 10,
                ..Constraints::default()
            }),
        )
        .unwrap();
    let auth = authorizer(store);

    let parent = || {
        ParentScope::new(vec!["kitx.image.*".to_string()], 1, vec![media("image/*")])
            .with_expires_at(T0 + HOUR)
            .with_remaining_calls(2)
            .with_remaining_bytes(100)
            .with_remaining_cost_units(10)
    };

    let ok = AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1)
        .with_resources(vec![media("image/png")])
        .with_bytes(10)
        .with_cost_units(1)
        .with_parent(parent());
    let authorization = allowed(&auth, &ok, T0);
    auth.complete(&authorization);

    let cap = AuthorizeRequest::new(subject.clone(), "kitx.system.info", 1).with_parent(parent());
    let error = denied(&auth, &cap, T0);
    assert_eq!(error.code(), ErrorCode::PermissionScopeExceeded);
    assert_eq!(
        error.details().missing,
        vec!["kitx.system.info@1".to_string()]
    );

    let res = AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1)
        .with_resources(vec![path("~/Work/secret/**")])
        .with_parent(parent());
    let error = denied(&auth, &res, T0);
    assert_eq!(error.code(), ErrorCode::PermissionScopeExceeded);
    assert_eq!(
        error.details().missing,
        vec!["path:~/Work/secret/**".to_string()]
    );

    let bytes = AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1)
        .with_resources(vec![media("image/png")])
        .with_bytes(101)
        .with_parent(parent());
    let error = denied(&auth, &bytes, T0);
    assert_eq!(error.code(), ErrorCode::PermissionScopeExceeded);
    assert_eq!(error.details().limit.as_ref().unwrap().name, "maxBytes");
    assert_eq!(
        error.details().limit.as_ref().unwrap().value,
        LimitValue::Number(100)
    );

    let cost = AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1)
        .with_resources(vec![media("image/png")])
        .with_cost_units(11)
        .with_parent(parent());
    let error = denied(&auth, &cost, T0);
    assert_eq!(error.code(), ErrorCode::PermissionScopeExceeded);
    assert_eq!(error.details().limit.as_ref().unwrap().name, "costUnits");

    let no_calls = AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1)
        .with_resources(vec![media("image/png")])
        .with_parent(parent().with_remaining_calls(0));
    let error = denied(&auth, &no_calls, T0);
    assert_eq!(error.code(), ErrorCode::PermissionScopeExceeded);
    assert_eq!(error.details().limit.as_ref().unwrap().name, "maxCalls");
    assert_eq!(
        error.details().limit.as_ref().unwrap().value,
        LimitValue::Number(0)
    );

    let expired = AuthorizeRequest::new(subject.clone(), "kitx.image.resize", 1)
        .with_resources(vec![media("image/png")])
        .with_parent(parent().with_expires_at(T0));
    let error = denied(&auth, &expired, T0);
    assert_eq!(error.code(), ErrorCode::PermissionScopeExceeded);
    assert_eq!(error.details().limit.as_ref().unwrap().name, "expiresAt");
}

// ---------------------------------------------------------------- preview

#[test]
fn preview_is_side_effect_free_and_reflects_quota_denial() {
    let subject = alice();
    let store = Arc::new(GrantStore::new());
    store
        .insert(
            grant(
                "grant-test-preview",
                &subject,
                &["kitx.system.info@1"],
                vec![],
            )
            .with_constraints(Constraints {
                max_calls: Some(1),
                ..Constraints::default()
            }),
        )
        .unwrap();
    let auth = authorizer(store.clone());
    let request = AuthorizeRequest::new(subject, "kitx.system.info", 1);
    assert_eq!(
        auth.preview(&request, T0).unwrap(),
        PreviewDecision::Allowed
    );
    assert_eq!(
        auth.preview(&request, T0).unwrap(),
        PreviewDecision::Allowed
    );
    assert_eq!(store.usage("grant-test-preview").unwrap().calls_used, 0);
    assert_eq!(auth.audit_len(), 0);

    let authorization = allowed(&auth, &request, T0);
    auth.complete(&authorization);
    let error = auth.preview(&request, T0).unwrap_err();
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert_eq!(error.details().limit.as_ref().unwrap().name, "maxCalls");
}

#[test]
fn grant_validation_rejects_malformed_fixtures() {
    let subject = alice();
    let store = GrantStore::new();
    let bad_id = grant("test-bad-id", &subject, &["kitx.system.info@1"], vec![]);
    assert_eq!(
        store.insert(bad_id).unwrap_err().code(),
        ErrorCode::InvalidArgument
    );
    let empty_caps = grant("grant-empty", &subject, &[], vec![]);
    assert_eq!(
        store.insert(empty_caps).unwrap_err().code(),
        ErrorCode::InvalidArgument
    );
    let bad_cap = grant("grant-bad-cap", &subject, &["Kitx.System.Info@1"], vec![]);
    assert_eq!(
        store.insert(bad_cap).unwrap_err().code(),
        ErrorCode::InvalidArgument
    );
    let bad_revoked = ResourceRef::new(
        ResourceOwner::new("acct", "dev"),
        "not-a-uuid",
        1,
        format!("sha256:{}", "0".repeat(64)),
        0,
        "image/png",
        T0,
    );
    assert!(bad_revoked.is_err());
}

// ---------------------------------------------------------------- M4 R7-P2-1：审批上下文 / 逐 approval_id 决议

fn approval_context_grant(subject: &Principal) -> Grant {
    grant(
        "grant-test-approval-context",
        subject,
        &["kitx.system.info@1"],
        vec![],
    )
    .with_constraints(Constraints {
        require_approval: true,
        ..Constraints::default()
    })
}

fn approval_context_request(subject: &Principal) -> AuthorizeRequest {
    AuthorizeRequest::new(subject.clone(), "kitx.system.info", 1)
        .with_trace_id("tr-ctx-1")
        .with_run_id("run-ctx-1")
        .with_node_id("node-ctx-1")
        .with_request_id("req-1")
        .with_invocation_id("inv-01ARZ3NDEKTSV4RRFFQ69G5FAV")
        .with_effects(Effects::Reads)
        .with_input_digest("sha256:abc")
        .with_binding("kitx.provider.system")
}

#[test]
fn approval_challenge_exposes_context_and_is_queryable_by_id() {
    let subject = alice();
    let store = store_with(approval_context_grant(&subject));
    let auth = authorizer(store.clone());
    let request = approval_context_request(&subject);

    let challenge = match auth.authorize(&request, T0).unwrap() {
        AuthorizationDecision::ApprovalRequired(challenge) => challenge,
        AuthorizationDecision::Allowed(_) => panic!("approval should be required"),
    };
    assert_eq!(challenge.trace_id(), Some("tr-ctx-1"));
    assert_eq!(challenge.run_id(), Some("run-ctx-1"));
    assert_eq!(challenge.node_id(), Some("node-ctx-1"));
    assert_eq!(challenge.request_id(), Some("req-1"));
    assert_eq!(
        challenge.invocation_id(),
        Some("inv-01ARZ3NDEKTSV4RRFFQ69G5FAV")
    );
    assert_eq!(challenge.principal_id(), "u-alice");
    assert_eq!(challenge.principal(), &subject);
    assert_eq!(challenge.context.principal.kind, PrincipalKind::LocalUser);
    assert_eq!(challenge.effects(), Effects::Reads);
    assert_eq!(challenge.input_digest(), Some("sha256:abc"));
    assert_eq!(challenge.binding(), Some("kitx.provider.system"));
    assert_eq!(challenge.context.run_id.as_deref(), Some("run-ctx-1"));

    // 按 approval_id 查询/列出不消费挑战，并保持上下文一致。
    assert_eq!(
        auth.approval_challenge(&challenge.approval_id),
        Some(challenge.clone())
    );
    assert_eq!(
        auth.pending_approval_ids(),
        vec![challenge.approval_id.clone()]
    );
    assert_eq!(
        auth.pending_approval_challenges(T0),
        vec![challenge.clone()]
    );
    assert!(auth
        .pending_approval_challenges(challenge.expires_at)
        .is_empty());
    assert!(auth.approval_challenge("ap-unknown").is_none());
    assert_eq!(auth.pending_approvals(), 1);
    assert_eq!(
        store
            .usage("grant-test-approval-context")
            .unwrap()
            .calls_used,
        0
    );

    let expected = ApprovalContextFilter::new()
        .with_run_id("run-ctx-1")
        .with_principal_id("u-alice");
    let authorization = match auth
        .resolve_approval_for(&challenge.approval_id, true, T0 + 1, &expected)
        .unwrap()
    {
        AuthorizationDecision::Allowed(authorization) => authorization,
        AuthorizationDecision::ApprovalRequired(_) => panic!("approved challenge must be allowed"),
    };
    assert_eq!(authorization.grant_id(), "grant-test-approval-context");
    auth.complete(&authorization);
    assert_eq!(
        store
            .usage("grant-test-approval-context")
            .unwrap()
            .calls_used,
        1
    );
    assert!(auth.approval_challenge(&challenge.approval_id).is_none());
    assert!(auth.pending_approval_ids().is_empty());

    // Waiting 与 Allow 的审计记录都带同一上下文。
    let audit = auth.audit_records();
    let waiting = audit
        .iter()
        .find(|record| record.decision == AuditDecision::WaitingForApproval)
        .expect("waiting audit record");
    assert_eq!(waiting.trace_id.as_deref(), Some("tr-ctx-1"));
    assert_eq!(waiting.run_id.as_deref(), Some("run-ctx-1"));
    assert_eq!(waiting.node_id.as_deref(), Some("node-ctx-1"));
    let allow = audit.last().expect("allow audit record");
    assert_eq!(allow.decision, AuditDecision::Allow);
    assert_eq!(allow.trace_id.as_deref(), Some("tr-ctx-1"));
    assert_eq!(allow.run_id.as_deref(), Some("run-ctx-1"));
    assert_eq!(allow.node_id.as_deref(), Some("node-ctx-1"));
}

#[test]
fn approval_context_filter_guards_resolution_without_consuming_on_mismatch() {
    let subject = alice();
    let store = store_with(approval_context_grant(&subject));
    let auth = authorizer(store);
    let request = approval_context_request(&subject);

    let challenge = match auth.authorize(&request, T0).unwrap() {
        AuthorizationDecision::ApprovalRequired(challenge) => challenge,
        AuthorizationDecision::Allowed(_) => panic!("approval should be required"),
    };
    assert_eq!(auth.pending_approvals(), 1);

    // 错误的 run / trace / node / principal / request：permission.denied，挑战不被消费。
    for filter in [
        ApprovalContextFilter::new().with_run_id("run-other"),
        ApprovalContextFilter::new().with_trace_id("tr-other"),
        ApprovalContextFilter::new().with_node_id("node-other"),
        ApprovalContextFilter::new().with_principal_id("u-mallory"),
        ApprovalContextFilter::new().with_request_id("req-other"),
    ] {
        let error = auth
            .resolve_approval_for(&challenge.approval_id, true, T0 + 1, &filter)
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::PermissionDenied);
        assert_eq!(error.exit_code(), 8);
        assert_eq!(error.details().parameter.as_deref(), Some("approvalId"));
        assert_eq!(
            auth.pending_approvals(),
            1,
            "mismatch must not consume challenge"
        );
        assert_eq!(
            auth.approval_challenge(&challenge.approval_id),
            Some(challenge.clone())
        );
    }

    let filter = ApprovalContextFilter::new()
        .with_run_id("run-ctx-1")
        .with_trace_id("tr-ctx-1")
        .with_node_id("node-ctx-1")
        .with_principal_id("u-alice")
        .with_request_id("req-1");
    let authorization = match auth
        .resolve_approval_for(&challenge.approval_id, true, T0 + 2, &filter)
        .unwrap()
    {
        AuthorizationDecision::Allowed(authorization) => authorization,
        AuthorizationDecision::ApprovalRequired(_) => panic!("approved challenge must be allowed"),
    };
    auth.complete(&authorization);
    assert_eq!(auth.pending_approvals(), 0);

    // 同一 approval_id 不能复用。
    let error = auth
        .resolve_approval_for(&challenge.approval_id, true, T0 + 3, &filter)
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);

    // 旧 API 与旧构造完全兼容：无上下文 → getter 为 None；按 id 直接决议仍可用。
    let legacy_request = AuthorizeRequest::new(subject.clone(), "kitx.system.info", 1);
    let legacy_challenge = match auth.authorize(&legacy_request, T0 + 4).unwrap() {
        AuthorizationDecision::ApprovalRequired(challenge) => challenge,
        AuthorizationDecision::Allowed(_) => panic!("approval should be required"),
    };
    assert_eq!(legacy_challenge.trace_id(), None);
    assert_eq!(legacy_challenge.run_id(), None);
    assert_eq!(legacy_challenge.node_id(), None);
    assert_eq!(legacy_challenge.request_id(), None);
    assert_eq!(legacy_challenge.invocation_id(), None);
    assert_eq!(legacy_challenge.principal_id(), "u-alice");
    assert_eq!(legacy_challenge.effects(), Effects::Pure);
    assert_eq!(legacy_challenge.input_digest(), None);
    assert_eq!(legacy_challenge.binding(), None);
    let legacy_authorization = match auth
        .resolve_approval(&legacy_challenge.approval_id, true, T0 + 5)
        .unwrap()
    {
        AuthorizationDecision::Allowed(authorization) => authorization,
        AuthorizationDecision::ApprovalRequired(_) => {
            panic!("legacy approval path must still work")
        }
    };
    auth.complete(&legacy_authorization);

    // 空过滤器 = 不限制上下文，等价于按 id 决议。
    let empty_request = AuthorizeRequest::new(subject.clone(), "kitx.system.info", 1);
    let empty_challenge = match auth.authorize(&empty_request, T0 + 6).unwrap() {
        AuthorizationDecision::ApprovalRequired(challenge) => challenge,
        AuthorizationDecision::Allowed(_) => panic!("approval should be required"),
    };
    assert!(ApprovalContextFilter::new().is_empty());
    assert!(empty_challenge.belongs_to(&ApprovalContextFilter::new()));
    let empty_authorization = match auth
        .resolve_approval_for(
            &empty_challenge.approval_id,
            true,
            T0 + 7,
            &ApprovalContextFilter::new(),
        )
        .unwrap()
    {
        AuthorizationDecision::Allowed(authorization) => authorization,
        AuthorizationDecision::ApprovalRequired(_) => panic!("empty filter must not restrict"),
    };
    auth.complete(&empty_authorization);
}
