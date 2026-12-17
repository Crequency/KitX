//! kitx-remote 的单元/内存模拟测试（本轮未编译/未运行；见 README 的排期命令）。

use std::sync::Arc;
use std::time::Duration;

use kitx_governance::{ResourceKind, ResourceOwner, ResourcePattern, ResourceRef};
use kitx_kernel::{ErrorCode, InvocationId, InvocationStatus};
use kitx_standard::json::JsonValue;

use crate::client::{CallRequest, RemoteClient};
use crate::envelope::{RemoteFrame, RemoteResult};
use crate::error::RemoteError;
use crate::resources::verify_resource_bytes;
use crate::scenario::{
    build_signed_call, camera_contract_document, fresh_nonce, run_photo_scenario, PhotoWorld,
    PHONE_NODE_ID, PHOTO_CAPABILITY, PHOTO_MAJOR, PHOTO_MEDIA_TYPE,
};
use crate::scope::RemoteScope;
use crate::util::{empty_object, obj, sha256_digest};

fn capture_request(world: &PhotoWorld) -> CallRequest {
    CallRequest::new(
        world.phone_node.clone(),
        PHOTO_CAPABILITY,
        PHOTO_MAJOR,
        empty_object(),
        5_000,
    )
    .with_contract_digest(world.contract_digest.clone())
}

// 调用方已对 `phone_service.handle(...)` 做了 `.expect(...)`，这里接收 RemoteFrame。
fn expect_result(frame: RemoteFrame) -> RemoteResult {
    match frame {
        RemoteFrame::Result(result) => result,
        other => panic!("expected a result frame, got {other:?}"),
    }
}

fn reason_of(result: &RemoteResult) -> Option<&str> {
    result
        .error()
        .and_then(|error| error.lookup("details"))
        .and_then(|details| details.lookup("reason"))
        .and_then(|reason| reason.as_str())
}

#[test]
fn photo_scenario_round_trip_verifies_digest() {
    let outcome = run_photo_scenario().expect("photo scenario should succeed");
    assert!(outcome.capture_result.is_success());
    assert!(outcome.saved.verify_digest());
    assert_eq!(outcome.saved.digest_hex(), outcome.photo.digest);
    assert_eq!(outcome.saved.reference.digest, outcome.photo.digest);
    assert_eq!(outcome.saved.bytes.len() as u64, outcome.photo.size);
    assert_eq!(outcome.photo.media_type, PHOTO_MEDIA_TYPE);
    assert_eq!(outcome.photo.revision, 1);
    assert!(outcome.photo.immutable);
    assert!(outcome.photo.expires_at.is_some());
    assert!(outcome.photo.size > 0);
}

#[test]
fn repeated_calls_within_grant_then_quota_denied() {
    let world = PhotoWorld::new().expect("photo world");
    let mut digests = Vec::new();
    for index in 0..4 {
        let result = world
            .client
            .call(&capture_request(&world), world.now_ms)
            .expect("call");
        assert!(
            result.is_success(),
            "capture {index} failed: {:?}",
            result.error()
        );
        let photo = PhotoWorld::photo_from_result(&result).expect("photo ref");
        let saved = world
            .save_photo(&photo, world.now_ms)
            .expect("download + digest verify");
        assert!(saved.verify_digest());
        digests.push(photo.digest);
    }
    digests.sort();
    digests.dedup();
    assert_eq!(
        digests.len(),
        4,
        "every capture should publish a distinct photo"
    );

    let fifth = world
        .client
        .call(&capture_request(&world), world.now_ms)
        .expect("call");
    assert!(!fifth.is_success());
    assert_eq!(fifth.error_code(), Some("permission.denied"));
    assert_eq!(reason_of(&fifth), Some("quota_exceeded"));
}

#[test]
fn envelope_json_roundtrip_still_verifies() {
    let world = PhotoWorld::new().expect("photo world");
    let call = world
        .client
        .build_call(&capture_request(&world), world.now_ms)
        .expect("build signed call");
    let frame = RemoteFrame::Call(call);
    let json = frame.to_json();
    let restored = RemoteFrame::from_json(&json).expect("frame JSON roundtrip");
    assert_eq!(restored, frame);
    let result = expect_result(
        world
            .phone_service
            .handle(restored, &world.server_session, world.now_ms)
            .expect("handle"),
    );
    assert!(
        result.is_success(),
        "round-tripped envelope should verify: {:?}",
        result.error()
    );
}

#[test]
fn tampered_input_breaks_envelope_signature() {
    let world = PhotoWorld::new().expect("photo world");
    let mut call = world
        .client
        .build_call(&capture_request(&world), world.now_ms)
        .expect("build signed call");
    call.input = obj(vec![("facing", JsonValue::String("front".to_string()))]);
    let result = expect_result(
        world
            .phone_service
            .handle(RemoteFrame::Call(call), &world.server_session, world.now_ms)
            .expect("handle"),
    );
    assert!(!result.is_success());
    assert_eq!(result.error_code(), Some("permission.denied"));
    assert_eq!(reason_of(&result), Some("envelope_signature_invalid"));
    assert_eq!(
        world.phone_resources.len(),
        0,
        "no provider execution on bad signature"
    );
}

#[test]
fn replay_is_rejected_without_double_execution() {
    let world = PhotoWorld::new().expect("photo world");
    let invocation_id = InvocationId::generate();
    let nonce = fresh_nonce(&world, 1);
    let call = build_signed_call(&world, &invocation_id, &nonce, world.now_ms as u64 + 5_000)
        .expect("signed call");
    let first = expect_result(
        world
            .phone_service
            .handle(
                RemoteFrame::Call(call.clone()),
                &world.server_session,
                world.now_ms,
            )
            .expect("first handle"),
    );
    assert!(first.is_success(), "first call: {:?}", first.error());
    assert_eq!(world.phone_resources.len(), 1);

    let second = expect_result(
        world
            .phone_service
            .handle(RemoteFrame::Call(call), &world.server_session, world.now_ms)
            .expect("second handle"),
    );
    assert!(!second.is_success());
    assert_eq!(second.error_code(), Some("protocol.error"));
    assert_eq!(reason_of(&second), Some("replay_detected"));
    assert_eq!(
        world.phone_resources.len(),
        1,
        "replayed call must not execute twice"
    );
}

#[test]
fn expired_deadline_is_rejected_before_execution() {
    let world = PhotoWorld::new().expect("photo world");
    let invocation_id = InvocationId::generate();
    let nonce = fresh_nonce(&world, 2);
    let call = build_signed_call(
        &world,
        &invocation_id,
        &nonce,
        world.now_ms as u64, // deadline == now → already expired
    )
    .expect("signed call");
    let result = expect_result(
        world
            .phone_service
            .handle(RemoteFrame::Call(call), &world.server_session, world.now_ms)
            .expect("handle"),
    );
    assert!(!result.is_success());
    assert_eq!(result.error_code(), Some("timed_out"));
    assert_eq!(reason_of(&result), Some("deadline_exceeded"));
    assert_eq!(world.phone_resources.len(), 0);
}

#[test]
fn self_claimed_peer_and_wrong_session_are_rejected() {
    let world = PhotoWorld::new().expect("photo world");

    let mut forged_peer = world
        .client
        .build_call(&capture_request(&world), world.now_ms)
        .expect("build signed call");
    forged_peer.from_node = "node-attacker".to_string();
    let result = expect_result(
        world
            .phone_service
            .handle(
                RemoteFrame::Call(forged_peer),
                &world.server_session,
                world.now_ms,
            )
            .expect("handle"),
    );
    assert!(!result.is_success());
    assert_eq!(reason_of(&result), Some("peer_identity_mismatch"));
    assert_eq!(world.phone_resources.len(), 0);

    let mut wrong_session = world
        .client
        .build_call(&capture_request(&world), world.now_ms)
        .expect("build signed call");
    wrong_session.session_id = "another-session".to_string();
    let result = expect_result(
        world
            .phone_service
            .handle(
                RemoteFrame::Call(wrong_session),
                &world.server_session,
                world.now_ms,
            )
            .expect("handle"),
    );
    assert!(!result.is_success());
    assert_eq!(reason_of(&result), Some("session_binding_mismatch"));
    assert_eq!(world.phone_resources.len(), 0);
}

#[test]
fn attenuated_delegation_is_checked_and_widening_is_rejected() {
    let world = PhotoWorld::new().expect("photo world");
    let parent = world.camera_scope().expect("camera parent scope");

    let child = RemoteScope::new(
        vec!["kitx.camera.capture@1".to_string()],
        1,
        vec!["device:camera".to_string()],
        Some(world.now_ms as u64 + 60_000),
        1,
        0,
        0,
    )
    .expect("child scope");
    parent
        .check_subset(&child)
        .expect("child scope is a valid attenuation");

    let widened_capability = RemoteScope::new(
        vec!["kitx.*@1".to_string()],
        1,
        vec!["device:camera".to_string()],
        Some(world.now_ms as u64 + 60_000),
        1,
        0,
        0,
    )
    .expect("syntactically valid wider scope");
    let widened_error = parent
        .check_subset(&widened_capability)
        .expect_err("capability widening must be rejected");
    assert_eq!(widened_error.code, ErrorCode::PERMISSION_SCOPE_EXCEEDED);

    let widened_expiry = RemoteScope::new(
        vec!["kitx.camera.capture@1".to_string()],
        1,
        vec!["device:camera".to_string()],
        Some(world.now_ms as u64 + 600_000),
        1,
        0,
        0,
    )
    .expect("syntactically valid wider expiry");
    let expiry_error = parent
        .check_subset(&widened_expiry)
        .expect_err("expiry widening must be rejected");
    assert_eq!(expiry_error.code, ErrorCode::PERMISSION_SCOPE_EXCEEDED);

    // 合法衰减：先由目标端签发不可变 ticket（P1-04 第二轮），再放进信封。
    let child_ticket = world
        .phone_service
        .issue_delegation_ticket(&world.computer_node, &child, world.now_ms)
        .expect("issue child delegation ticket");
    let allowed = world
        .client
        .call(
            &capture_request(&world).with_delegation(child_ticket),
            world.now_ms,
        )
        .expect("call with valid delegation");
    assert!(
        allowed.is_success(),
        "delegated call: {:?}",
        allowed.error()
    );
    assert_eq!(world.phone_resources.len(), 1);

    // 父范围不覆盖子能力：也签发 ticket 才能到 preview 的 capability 检查
    //（没有 ticket 会先被 delegation_unknown 拒）。目标 Node 的 preview 在 invoke 之前拒绝。
    let wrong_capability_scope = RemoteScope::new(
        vec!["kitx.system.info@1".to_string()],
        1,
        vec!["device:camera".to_string()],
        Some(world.now_ms as u64 + 60_000),
        1,
        0,
        0,
    )
    .expect("valid but insufficient scope");
    let wrong_ticket = world
        .phone_service
        .issue_delegation_ticket(&world.computer_node, &wrong_capability_scope, world.now_ms)
        .expect("issue wrong-capability ticket");
    let denied = world
        .client
        .call(
            &capture_request(&world).with_delegation(wrong_ticket),
            world.now_ms,
        )
        .expect("call with denied delegation");
    assert!(!denied.is_success());
    assert_eq!(denied.error_code(), Some("permission.scope_exceeded"));
    assert_eq!(
        world.phone_resources.len(),
        1,
        "denied preview must not execute provider"
    );
}

#[test]
fn revoked_read_grant_denies_resource_download() {
    let world = PhotoWorld::new().expect("photo world");
    let capture = world
        .client
        .call(&capture_request(&world), world.now_ms)
        .expect("capture");
    assert!(capture.is_success());
    let photo = PhotoWorld::photo_from_result(&capture).expect("photo ref");
    assert!(world
        .phone_governance
        .revoke("grant-tmpfs-read-sim", world.now_ms));

    let error = world
        .client
        .download_resource(&photo, world.now_ms, 5_000, 64 * 1024)
        .expect_err("read after grant revocation must fail");
    assert_eq!(error.code.as_str(), "permission.revoked");
    assert!(error.details.is_some());
}

#[test]
fn cancel_stops_inflight_invocation() {
    let world = Arc::new(PhotoWorld::new().expect("photo world"));
    world.camera.set_cancel_wait(true);
    let invocation_id = InvocationId::generate();
    let request = CallRequest::new(
        world.phone_node.clone(),
        PHOTO_CAPABILITY,
        PHOTO_MAJOR,
        empty_object(),
        10_000,
    )
    .with_contract_digest(world.contract_digest.clone())
    .with_invocation_id(invocation_id.clone());

    let calling_world = world.clone();
    let handle =
        std::thread::spawn(move || calling_world.client.call(&request, calling_world.now_ms));

    // 等到 Kernel 把 invocation 推进到 Running（provider 正循环等取消）再发取消。
    let mut waited_ms = 0u64;
    loop {
        let running = world
            .phone_kernel
            .status(&invocation_id)
            .map(|snapshot| snapshot.status == InvocationStatus::Running)
            .unwrap_or(false);
        if running {
            break;
        }
        assert!(waited_ms < 3_000, "invocation never reached Running");
        std::thread::sleep(Duration::from_millis(5));
        waited_ms += 5;
    }

    let ack = world
        .client
        .cancel(&invocation_id, 1_000, world.now_ms)
        .expect("cancel ack");
    assert_eq!(ack.invocation_id, invocation_id);
    assert!(ack.cancelled, "cancel should be accepted: {:?}", ack.reason);

    let result = handle
        .join()
        .expect("call thread panicked")
        .expect("call result");
    assert_eq!(result.status(), Some("cancelled"));
    assert_eq!(result.error_code(), Some("cancelled"));
    assert_eq!(world.phone_service.inflight_len(), 0);
}

#[test]
fn resource_digest_mismatch_is_detected() {
    let owner = ResourceOwner::new("acct-test", "dev-test");
    let good = sha256_digest(b"abc");
    let reference = ResourceRef::new(
        owner,
        "9f1c2d3e-4b5a-4c6d-8e7f-001122334455",
        1,
        good,
        3,
        "image/png",
        0,
    )
    .expect("reference");
    assert!(verify_resource_bytes(&reference, b"abc").is_ok());
    let error = verify_resource_bytes(&reference, b"abd").expect_err("digest mismatch");
    assert_eq!(error.code, ErrorCode::RESOURCE_DIGEST_MISMATCH);
}

#[test]
fn camera_contract_digest_is_stable() {
    let first = camera_contract_document().expect("contract");
    let second = camera_contract_document().expect("contract");
    assert_eq!(first.lookup("digest"), second.lookup("digest"));
    let digest = first
        .lookup("digest")
        .and_then(|v| v.as_str())
        .expect("digest");
    assert!(digest.starts_with("sha256:"));
    assert_eq!(digest.len(), 71);
    // 解析出来的权限资源模式能被 RemoteScope 覆盖。
    let scope = RemoteScope::new(
        vec![PHOTO_CAPABILITY.to_string()],
        PHOTO_MAJOR,
        vec!["device:*".to_string()],
        None,
        1,
        0,
        0,
    )
    .expect("scope");
    assert!(scope.covers(PHOTO_CAPABILITY, PHOTO_MAJOR));
    assert!(ResourcePattern::parse("device:camera").is_ok());
    assert!(ResourceKind::Device.as_str() == "device");
    assert_eq!(PHONE_NODE_ID, "dev-phone-sim");
}

#[test]
fn self_declared_delegation_without_target_ticket_is_rejected() {
    let world = PhotoWorld::new().expect("photo world");
    // camera_scope() 只是模板（无 grantId/ticket）。把它直接当 delegation 上送不能生效：
    // 信封自报的 remaining 不是授权，必须由目标端签发。
    let template = world.camera_scope().expect("template scope");
    let denied = world
        .client
        .call(
            &capture_request(&world).with_delegation(template),
            world.now_ms,
        )
        .expect("call with self-declared delegation");
    assert!(!denied.is_success());
    assert_eq!(denied.error_code(), Some("permission.scope_exceeded"));
    assert_eq!(world.phone_resources.len(), 0);
}

#[test]
fn delegation_remaining_calls_are_consumed_across_calls() {
    let world = PhotoWorld::new().expect("photo world");
    let template = world.camera_scope().expect("camera scope template"); // remaining_calls = 2
    let ticket_scope = world
        .phone_service
        .issue_delegation_ticket(&world.computer_node, &template, world.now_ms)
        .expect("issue delegation ticket");
    let request = capture_request(&world).with_delegation(ticket_scope.clone());

    let first = world
        .client
        .call(&request, world.now_ms)
        .expect("first call");
    assert!(first.is_success(), "first: {:?}", first.error());
    let second = world
        .client
        .call(&request, world.now_ms)
        .expect("second call");
    assert!(second.is_success(), "second: {:?}", second.error());

    let third = world
        .client
        .call(&request, world.now_ms)
        .expect("third call");
    assert!(!third.is_success());
    assert_eq!(third.error_code(), Some("permission.scope_exceeded"));
    assert_eq!(
        world.phone_resources.len(),
        2,
        "exhausted delegation must not execute provider"
    );

    // 自报更大的 remaining 不能抬高账本：prepare 以目标端记录（0）为准 → preview 拒。
    let mut refreshed = ticket_scope.clone();
    refreshed.remaining_calls = 99;
    let denied = world
        .client
        .call(
            &capture_request(&world).with_delegation(refreshed),
            world.now_ms,
        )
        .expect("call with a refreshed declaration");
    assert!(!denied.is_success());
    assert_eq!(denied.error_code(), Some("permission.scope_exceeded"));
    assert_eq!(world.phone_resources.len(), 2);
}

#[test]
fn delegation_remaining_bytes_are_consumed_across_calls() {
    let world = PhotoWorld::new().expect("photo world");
    let template = world.camera_scope().expect("scope template"); // remaining_bytes = 1_000_000
    let ticket_scope = world
        .phone_service
        .issue_delegation_ticket(&world.computer_node, &template, world.now_ms)
        .expect("issue delegation ticket");
    let budget = crate::envelope::RemoteBudget::new(0, 1, 400_000, 0);
    let request = capture_request(&world)
        .with_budget(budget)
        .with_delegation(ticket_scope);
    // 1_000_000 → 600_000 → 200_000 → 下一次声明 400_000 被 preview 拒绝。
    for _ in 0..2 {
        let result = world.client.call(&request, world.now_ms).expect("call");
        assert!(result.is_success(), "delegated call: {:?}", result.error());
    }
    let denied = world.client.call(&request, world.now_ms).expect("call");
    assert!(!denied.is_success());
    assert_eq!(denied.error_code(), Some("permission.scope_exceeded"));
    assert_eq!(world.phone_resources.len(), 2);
}

#[test]
fn exhausted_delegation_cannot_be_reset_by_new_session_or_changed_fields() {
    let world = PhotoWorld::new().expect("photo world");
    let template = world.camera_scope().expect("scope template");
    let ticket_scope = world
        .phone_service
        .issue_delegation_ticket(&world.computer_node, &template, world.now_ms)
        .expect("issue delegation ticket");
    let request = capture_request(&world).with_delegation(ticket_scope.clone());
    for _ in 0..2 {
        let result = world.client.call(&request, world.now_ms).expect("call");
        assert!(result.is_success(), "delegated call: {:?}", result.error());
    }
    assert_eq!(world.phone_resources.len(), 2);
    assert_eq!(
        world
            .phone_service
            .delegation_remaining_calls(ticket_scope.grant_id.as_deref().unwrap()),
        Some(0)
    );

    // (a) 只改 grantId（伪造另一个 ticket id）→ 未知票，不能拿到新余额。
    let mut forged_ticket = ticket_scope.clone();
    forged_ticket.grant_id = Some("dlg-forged-ticket".to_string());
    let denied = world
        .client
        .call(
            &capture_request(&world).with_delegation(forged_ticket),
            world.now_ms,
        )
        .expect("call with forged ticket id");
    assert!(!denied.is_success());
    assert_eq!(denied.error_code(), Some("permission.scope_exceeded"));

    // (b) 同一 ticket 改 allowedCapabilities（无论放宽或收窄）→ 与目标端不可变记录不符。
    let mut changed_capabilities = ticket_scope.clone();
    changed_capabilities.allowed_capabilities = vec!["kitx.camera.capture@1".to_string()];
    let denied = world
        .client
        .call(
            &capture_request(&world).with_delegation(changed_capabilities),
            world.now_ms,
        )
        .expect("call with changed capabilities");
    assert!(!denied.is_success());
    assert_eq!(denied.error_code(), Some("permission.scope_exceeded"));

    // (c) 新 session（不同 sessionId/transcriptDigest）拿同一 ticket：余额按 ticket 记账，仍为 0。
    let phone_identity = crate::transport::SimulatedIdentity::new(
        world.phone_node.clone(),
        world.client_session.peer.issuer_id.clone(),
        world.client_session.peer.account_id.clone(),
        world.client_session.peer.cert_id.clone(),
    );
    let computer_identity = crate::transport::SimulatedIdentity::new(
        world.computer_node.clone(),
        world.server_session.peer.issuer_id.clone(),
        world.server_session.peer.account_id.clone(),
        world.server_session.peer.cert_id.clone(),
    );
    let transcript_two = sha256_digest(b"kitx-remote-test-second-session");
    let (client_session_two, server_session_two) = crate::transport::simulated_session_pair(
        "session-sim-second",
        &transcript_two,
        world.now_ms + 3_600_000,
        &computer_identity,
        &phone_identity,
    );
    let link_two = Arc::new(crate::transport::SimulatedLink::new(
        client_session_two,
        server_session_two,
        world.phone_service.clone(),
    ));
    let transport_two: Arc<dyn crate::transport::RemoteTransport> = link_two;
    let client_two = RemoteClient::new(
        transport_two,
        world.computer_signer.clone(),
        world.computer_verifier.clone(),
    );
    let new_session = client_two
        .call(&request, world.now_ms)
        .expect("new session call");
    assert!(!new_session.is_success());
    assert_eq!(new_session.error_code(), Some("permission.scope_exceeded"));

    // 新 session 上再拿无 ticket 的自报模板也不行。
    let fresh_template = world.camera_scope().expect("fresh template");
    let fresh = client_two
        .call(
            &capture_request(&world).with_delegation(fresh_template),
            world.now_ms,
        )
        .expect("fresh self-declared template");
    assert!(!fresh.is_success());
    assert_eq!(fresh.error_code(), Some("permission.scope_exceeded"));

    assert_eq!(world.phone_resources.len(), 2);
    assert_eq!(world.phone_service.delegation_len(), 1);
}

#[test]
fn rebuilt_clients_with_csprng_nonces_do_not_replay() {
    let world = PhotoWorld::new().expect("photo world");
    let transport: Arc<dyn crate::transport::RemoteTransport> = world.link.clone();
    let first_client = RemoteClient::new(
        transport.clone(),
        world.computer_signer.clone(),
        world.computer_verifier.clone(),
    );
    let second_client = RemoteClient::new(
        transport,
        world.computer_signer.clone(),
        world.computer_verifier.clone(),
    );
    // 旧实现 seed=nodeId+sessionId+counter 会让这两次调用得到同一个 nonce（第二次 replay_detected）。
    let first = first_client
        .call(&capture_request(&world), world.now_ms)
        .expect("first client call");
    let second = second_client
        .call(&capture_request(&world), world.now_ms)
        .expect("second client call");
    assert!(first.is_success(), "{:?}", first.error());
    assert!(
        second.is_success(),
        "a rebuilt client must not reuse a nonce: {:?}",
        second.error()
    );
    assert_eq!(world.phone_resources.len(), 2);
}

#[test]
fn nonce_source_is_injectable_for_deterministic_tests() {
    use std::sync::atomic::{AtomicU64, Ordering};

    struct CountingNonceSource {
        next: AtomicU64,
    }
    impl crate::nonce::NonceSource for CountingNonceSource {
        fn next_nonce(&self) -> Result<String, RemoteError> {
            Ok(format!(
                "{:032x}",
                self.next.fetch_add(1, Ordering::Relaxed)
            ))
        }
    }

    let world = PhotoWorld::new().expect("photo world");
    let transport: Arc<dyn crate::transport::RemoteTransport> = world.link.clone();
    let client = RemoteClient::with_nonce_source(
        transport,
        world.computer_signer.clone(),
        world.computer_verifier.clone(),
        Arc::new(CountingNonceSource {
            next: AtomicU64::new(7),
        }),
    );
    let call = client
        .build_call(&capture_request(&world), world.now_ms)
        .expect("build call");
    assert_eq!(call.nonce, format!("{:032x}", 7));
}

#[test]
fn replay_window_refuses_when_full_instead_of_evicting() {
    let mut window = crate::replay::ReplayWindow::new(60_000, 2);
    let nonce_one = "00000000000000000000000000000001";
    let nonce_two = "00000000000000000000000000000002";
    let nonce_three = "00000000000000000000000000000003";
    window.check_and_insert(nonce_one, 1).expect("first nonce");
    window.check_and_insert(nonce_two, 2).expect("second nonce");
    let full = window
        .check_and_insert(nonce_three, 3)
        .expect_err("full window");
    assert_eq!(full.code, ErrorCode::PROTOCOL_ERROR);
    assert_eq!(full.reason(), Some("replay_window_full"));
    // 满窗口也没有驱逐旧 nonce：旧 nonce 仍是 replay_detected。
    let duplicate = window
        .check_and_insert(nonce_one, 4)
        .expect_err("duplicate");
    assert_eq!(duplicate.reason(), Some("replay_detected"));
}

#[test]
fn replay_book_buckets_by_sender_and_session() {
    let mut book = crate::replay::ReplayBook::new(60_000, 8);
    let nonce = "0000000000000000000000000000000a";
    book.check_and_insert("node-a", "session-1", nonce, 1)
        .expect("first bucket");
    book.check_and_insert("node-b", "session-1", nonce, 2)
        .expect("other sender is a different bucket");
    assert_eq!(book.bucket_len("node-a", "session-1"), 1);
    assert_eq!(book.len(), 2);
}

#[test]
fn real_software_crypto_loopback_handshake_and_remote_photo_call() {
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Mutex;

    use crate::directory::{RemoteDirectory, RouteQuery};
    use crate::identity_bridge::{
        IdentityAdapterEnvelopeSigner, IdentityAdapterTrustCheck, IdentityEnvelopeVerifier,
    };
    use crate::network_bridge::{map_network_error, NetworkTransport};
    use crate::signing::{EnvelopeSigner, EnvelopeVerifier};
    use crate::transport::RemoteTransport;
    use kitx_identity::{
        issue_device_certificate, AccountId, CertId, DeviceKeyMaterial, DeviceSecretKeys, IssuerId,
        IssuerSigningKey, RevocationKey, RevocationOracle, RevocationStatus,
    };
    use kitx_kernel::Kernel;
    use kitx_network::{
        accept_tcp, bind_tcp, handshake_as_client, handshake_as_server, CryptoSuite,
        HandshakeConfig, IdentityAdapter, IdentityAdapterConfig, SystemClock, TcpFrameParts,
        DEFAULT_FRAME_LIMIT,
    };

    // 测试用可控吊销 oracle（与 IdentityAdapter 及会话期 trust check 共用同一个 Arc）。
    struct SwitchOracle {
        status: Mutex<RevocationStatus>,
    }
    impl RevocationOracle for SwitchOracle {
        fn status(&self, _key: &RevocationKey) -> RevocationStatus {
            self.status.lock().expect("oracle lock").clone()
        }
    }

    let now = kitx_governance::now_unix_ms();
    let issuer_id = IssuerId::parse("issuer.kitx.test").expect("issuer id");
    let issuer = IssuerSigningKey::from_seed(issuer_id.clone(), &[0x44u8; 32]);
    let trusted = issuer.trusted_issuer();
    let account_id = AccountId::parse("acct-photo").expect("account id");
    let account_scope = format!("{}/{}", issuer_id.as_str(), account_id.as_str());

    let phone_keys =
        DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x11u8; 64]));
    let computer_keys =
        DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x22u8; 64]));
    let phone_public = phone_keys.public_keys();
    let computer_public = computer_keys.public_keys();
    let phone_node = phone_keys.node_id().as_str().to_string();
    let computer_node = computer_keys.node_id().as_str().to_string();

    let phone_cert = issue_device_certificate(
        &issuer,
        CertId::parse("cert-phone-real").expect("cert id"),
        account_id.clone(),
        &phone_public,
        now - 60_000,
        now + 3_600_000,
    )
    .expect("phone cert");
    let computer_cert = issue_device_certificate(
        &issuer,
        CertId::parse("cert-computer-real").expect("cert id"),
        account_id.clone(),
        &computer_public,
        now - 60_000,
        now + 3_600_000,
    )
    .expect("computer cert");

    // R2P1-02：统一使用 network 的 IdentityAdapter（不是 remote 自制第二份 adapter）。
    // 同一个 oracle 也交给会话期 trust check；吊销/blocked 语义只有一份实现。
    let oracle_status = Arc::new(SwitchOracle {
        status: Mutex::new(RevocationStatus::NotRevoked { checked_at_ms: now }),
    });
    let oracle: Arc<dyn RevocationOracle + Send + Sync> = oracle_status.clone();
    let adapter_config = IdentityAdapterConfig {
        trusted_issuer: trusted.clone(),
        clock_skew_ms: 30_000,
        max_revocation_age_ms: 60_000,
    };
    let phone_adapter = Arc::new(
        IdentityAdapter::new(
            phone_keys,
            phone_cert,
            adapter_config.clone(),
            oracle.clone(),
            now,
        )
        .expect("phone identity adapter"),
    );
    let computer_adapter = Arc::new(
        IdentityAdapter::new(
            computer_keys,
            computer_cert,
            adapter_config,
            oracle.clone(),
            now,
        )
        .expect("computer identity adapter"),
    );

    // 手机 Kernel：真实契约 + governance Grant（subject 用计算机真实 NodeId）+ 模拟相机 provider。
    let mut kernel = Kernel::new(phone_node.clone());
    let contract = kernel
        .register_contract(camera_contract_document().expect("contract"))
        .expect("register contract");
    let contract_digest = contract.digest.clone();
    let store = Arc::new(kitx_governance::GrantStore::new());
    let issuer_principal = kitx_governance::Principal::account(account_scope.clone());
    let subject = kitx_governance::Principal::device(computer_node.clone())
        .with_account_id(account_scope.clone())
        .with_device_id(computer_node.clone());
    let camera_grant = kitx_governance::Grant::new(
        "grant-camera-real",
        issuer_principal.clone(),
        subject.clone(),
        vec!["kitx.camera.capture@1".to_string()],
        vec![ResourcePattern::parse("device:camera").expect("device pattern")],
    )
    .with_constraints(kitx_governance::Constraints {
        expires_at: Some(now + 1_800_000),
        max_calls: Some(8),
        ..Default::default()
    });
    store.insert(camera_grant).expect("insert camera grant");
    let read_grant = kitx_governance::Grant::new(
        "grant-tmpfs-read-real",
        issuer_principal,
        subject,
        vec!["kitx.tmpfs.read@1".to_string()],
        vec![
            ResourcePattern::new(ResourceKind::Resource, "acct-photo".to_string())
                .expect("resource pattern"),
        ],
    )
    .with_constraints(kitx_governance::Constraints {
        expires_at: Some(now + 1_800_000),
        max_calls: Some(200),
        max_bytes: Some(4_000_000),
        ..Default::default()
    });
    store.insert(read_grant).expect("insert read grant");
    let governance = Arc::new(kitx_governance::Authorizer::new(store));
    let kernel_authorizer: Arc<dyn kitx_kernel::Authorizer> = Arc::new(
        kitx_governance::kernel_adapter::GovernanceAuthorizer::new(governance.clone()),
    );
    kernel.set_authorizer(kernel_authorizer);

    let resources = Arc::new(crate::resources::ResourceBytes::new());
    // 标准 ResourceRef 要求 owner.device 形如 dev-…；从真实 NodeId 派生稳定的资源设备 id。
    let owner = ResourceOwner::new("acct-photo", format!("dev-{phone_node}"));
    let camera = Arc::new(crate::scenario::SimulatedCamera::new(
        owner,
        resources.clone(),
        &contract_digest,
        now,
    ));
    let camera_provider: Arc<dyn kitx_kernel::Provider> = camera.clone();
    kernel
        .register_provider(camera_provider)
        .expect("register simulated camera over real identity setup");
    let phone_kernel = Arc::new(kernel);

    let phone_signer: Arc<dyn EnvelopeSigner> = Arc::new(
        IdentityAdapterEnvelopeSigner::new(phone_adapter.clone()).expect("phone envelope signer"),
    );
    let phone_verifier: Arc<dyn EnvelopeVerifier> = Arc::new(IdentityEnvelopeVerifier);
    let trust_check: Arc<dyn crate::identity_bridge::SessionTrustCheck> = Arc::new(
        IdentityAdapterTrustCheck::new(phone_adapter.clone(), oracle.clone(), 60_000),
    );
    let phone_service = Arc::new(crate::service::RemoteService::new(
        phone_node.clone(),
        phone_kernel.clone(),
        governance.clone(),
        phone_signer,
        phone_verifier,
        resources.clone(),
        trust_check,
    ));

    // 真实 SoftwareCrypto loopback KSH-1 握手（不是 InsecureTestCrypto / TestIdentity）。
    let listener = bind_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).expect("bind loopback");
    let addr = listener.local_addr().expect("listener local addr");
    let clock: Arc<dyn kitx_network::Clock> = Arc::new(SystemClock);
    let crypto: Arc<dyn CryptoSuite> =
        Arc::new(kitx_network::crypto::software::SoftwareCrypto::new());

    let server_adapter = phone_adapter.clone();
    let server_clock = clock.clone();
    let server_crypto = crypto.clone();
    let server = std::thread::spawn(move || {
        let (connection, _peer) = accept_tcp(&listener, DEFAULT_FRAME_LIMIT)
            .map_err(|error| map_network_error(&error))?;
        handshake_as_server(
            connection,
            server_adapter.as_ref(),
            server_crypto,
            server_clock,
            &HandshakeConfig::default(),
        )
        .map_err(|error| map_network_error(&error))
    });

    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .expect("tcp connect");
    let client_outcome = handshake_as_client(
        parts.into_connection(),
        computer_adapter.as_ref(),
        crypto,
        clock.clone(),
        &HandshakeConfig::default(),
    )
    .expect("client handshake with real SoftwareCrypto");
    let server_outcome = server
        .join()
        .expect("handshake thread panicked")
        .expect("server handshake with real SoftwareCrypto");

    assert_eq!(client_outcome.info().peer.node_id.to_string(), phone_node);
    assert_eq!(
        server_outcome.info().peer.node_id.to_string(),
        computer_node
    );
    assert_eq!(
        client_outcome.info().session_id.to_string(),
        server_outcome.info().session_id.to_string()
    );
    assert_eq!(
        client_outcome.info().peer.signing_public_key,
        phone_public.signing.to_bytes()
    );

    // 真实会话 → NetworkTransport（FrameKind Reserved(0x10)、requestId pending 路由）。
    let phone_transport = NetworkTransport::start(
        server_outcome.session,
        Some(phone_service.clone()),
        clock.clone(),
    );
    let client_transport = NetworkTransport::start(client_outcome.session, None, clock.clone());
    assert_eq!(
        client_transport.session().peer.signing_public_key,
        phone_public.signing.to_bytes()
    );
    assert_eq!(
        phone_transport.session().peer.signing_public_key,
        computer_public.signing.to_bytes()
    );

    let directory = RemoteDirectory::new();
    directory.upsert_catalogue(&phone_node, &phone_kernel.catalogue(), now);
    let route = directory
        .route(
            &RouteQuery::new(PHOTO_CAPABILITY, PHOTO_MAJOR)
                .with_expected_contract_digest(contract_digest.clone()),
        )
        .expect("route phone camera");
    assert_eq!(route.node_id, phone_node);

    let computer_signer: Arc<dyn EnvelopeSigner> = Arc::new(
        IdentityAdapterEnvelopeSigner::new(computer_adapter.clone())
            .expect("computer envelope signer"),
    );
    let computer_verifier: Arc<dyn EnvelopeVerifier> = Arc::new(IdentityEnvelopeVerifier);
    let transport: Arc<dyn RemoteTransport> = client_transport.clone();
    let client = RemoteClient::new(transport, computer_signer, computer_verifier);
    let request = CallRequest::new(
        route.node_id.clone(),
        route.capability.clone(),
        route.major,
        empty_object(),
        8_000,
    )
    .with_contract_digest(contract_digest.clone());

    let result = client
        .call(&request, now)
        .expect("remote call over real SoftwareCrypto session");
    assert!(
        result.is_success(),
        "real loopback remote call failed: {:?}",
        result.error()
    );
    let photo = PhotoWorld::photo_from_result(&result).expect("photo ref");
    assert_eq!(photo.owner.account, "acct-photo");
    assert_eq!(photo.owner.device, format!("dev-{phone_node}"));
    let bytes = client
        .download_resource(&photo, now, 8_000, 64 * 1024)
        .expect("resource download over real session");
    verify_resource_bytes(&photo, &bytes).expect("digest over real session");
    assert_eq!(bytes.len() as u64, photo.size);
    assert_eq!(resources.len(), 1);

    // network IdentityAdapter 的本地 blocked 名单也用于会话期检查：block 后下一次 Call 立刻被拒。
    let computer_node_id = kitx_network::NodeId::parse(&computer_node).expect("node id parse");
    phone_adapter.block_node(computer_node_id);
    let blocked = client
        .call(&request, now)
        .expect("blocked call should still get a signed failure result");
    assert!(!blocked.is_success(), "blocked peer must not execute");
    assert_eq!(blocked.error_code(), Some("permission.denied"));
    assert_eq!(resources.len(), 1);
    assert!(phone_adapter.unblock_node(computer_node_id));

    // ---- R2P1-01：先握手，再吊销手机证书 → 下一次 Call 立刻被拒绝（不等 session TTL）----
    *oracle_status.status.lock().expect("oracle lock") = RevocationStatus::Revoked {
        revoked_at_ms: Some(now + 1),
        reason: Some("test revoke after handshake".to_string()),
    };
    let denied = client
        .call(&request, now)
        .expect("revoked call should still get a signed failure result");
    assert!(!denied.is_success(), "revoked peer must not execute");
    assert_eq!(denied.error_code(), Some("permission.revoked"));
    assert_eq!(
        resources.len(),
        1,
        "revoked call must not reach the provider"
    );
    let denied_download = client
        .download_resource(&photo, now, 8_000, 64 * 1024)
        .expect_err("revoked peer must not read resources");
    assert_eq!(denied_download.code, ErrorCode::PERMISSION_REVOKED);

    client_transport.close();
    phone_transport.close();
}
