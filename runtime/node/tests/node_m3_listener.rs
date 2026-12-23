//! M3 R3P1-03 / 补自动化测试：NodeListener loopback 真实握手 + 签名 cancel 往返 + shutdown 竞态 + 会话回收。

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_identity::{
    issue_device_certificate, AccountId, CertId, DeviceKeyMaterial, DeviceSecretKeys, IssuerId,
    IssuerSigningKey, MemoryRevocationOracle, RevocationOracle,
};
use kitx_kernel::Kernel;
use kitx_network::{
    handshake_as_client, HandshakeConfig, IdentityAdapter, IdentityAdapterConfig, IdentityProvider,
    SystemClock, TcpFrameParts, DEFAULT_FRAME_LIMIT,
};
use kitx_node::{ListenerConfig, NodeListener};
use kitx_remote::{
    camera_contract_document, verify_resource_bytes, CallRequest, IdentityAdapterEnvelopeSigner,
    IdentityAdapterTrustCheck, IdentityEnvelopeVerifier, NetworkTransport, PhotoWorld,
    RemoteClient, RemoteService, RemoteTransport, ResourceBytes, SimulatedCamera, PHOTO_CAPABILITY,
    PHOTO_MAJOR,
};
use kitx_standard::json::JsonValue;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

struct Party {
    adapter: Arc<IdentityAdapter>,
    oracle: Arc<MemoryRevocationOracle>,
    node_id: String,
}

fn make_party(
    issuer: &IssuerSigningKey,
    account: &AccountId,
    seed: u8,
    cert_id: &str,
    now: i64,
) -> Party {
    let material = DeviceKeyMaterial::from_bytes([seed; 64]);
    let keys = DeviceSecretKeys::from_key_material(&material);
    let certificate = issue_device_certificate(
        issuer,
        CertId::parse(cert_id).expect("cert id"),
        account.clone(),
        &keys.public_keys(),
        now - 60_000,
        now + 3_600_000,
    )
    .expect("issue device certificate");
    let oracle = Arc::new(MemoryRevocationOracle::new(now));
    let oracle_dyn: Arc<dyn RevocationOracle + Send + Sync> = oracle.clone();
    let config = IdentityAdapterConfig {
        trusted_issuer: issuer.trusted_issuer(),
        clock_skew_ms: 5_000,
        max_revocation_age_ms: 300_000,
    };
    let adapter =
        IdentityAdapter::new(keys, certificate, config, oracle_dyn, now).expect("identity adapter");
    let node_id = adapter
        .local_identity()
        .expect("local identity")
        .view
        .node_id
        .to_text();
    Party {
        adapter: Arc::new(adapter),
        oracle,
        node_id,
    }
}

fn make_service(party: &Party) -> Arc<RemoteService> {
    let kernel = Arc::new(Kernel::new("test-listener-node"));
    let governance = Arc::new(kitx_governance::Authorizer::new(Arc::new(
        kitx_governance::GrantStore::new(),
    )));
    let signer =
        Arc::new(IdentityAdapterEnvelopeSigner::new(Arc::clone(&party.adapter)).expect("signer"));
    let verifier = Arc::new(IdentityEnvelopeVerifier);
    let trust = Arc::new(IdentityAdapterTrustCheck::new(
        Arc::clone(&party.adapter),
        party.oracle.clone(),
        300_000,
    ));
    Arc::new(RemoteService::new(
        party.node_id.clone(),
        kernel,
        governance,
        signer,
        verifier,
        Arc::new(ResourceBytes::new()),
        trust,
    ))
}

fn start_listener(
    party: &Party,
    service: Arc<RemoteService>,
    config: ListenerConfig,
) -> NodeListener {
    let provider: Arc<dyn IdentityProvider> = party.adapter.clone();
    NodeListener::start(
        config,
        service,
        provider,
        Arc::new(kitx_network::crypto::software::SoftwareCrypto::new()),
        Arc::new(SystemClock),
    )
    .expect("listener start")
}

fn connect_client(
    addr: std::net::SocketAddr,
    client: &Party,
) -> (Arc<NetworkTransport>, RemoteClient) {
    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .expect("tcp connect");
    let connection = parts.into_connection();
    let crypto = Arc::new(kitx_network::crypto::software::SoftwareCrypto::new());
    let clock = Arc::new(SystemClock);
    let outcome = handshake_as_client(
        connection,
        client.adapter.as_ref(),
        crypto,
        clock.clone(),
        &HandshakeConfig::default(),
    )
    .expect("client handshake");
    let transport = NetworkTransport::start(outcome.session, None, clock);
    let signer =
        Arc::new(IdentityAdapterEnvelopeSigner::new(Arc::clone(&client.adapter)).expect("signer"));
    let verifier = Arc::new(IdentityEnvelopeVerifier);
    let transport_dyn: Arc<dyn RemoteTransport> = transport.clone();
    let remote = RemoteClient::new(transport_dyn, signer, verifier);
    (transport, remote)
}

fn fixture(now: i64) -> (Party, Party, Arc<RemoteService>) {
    let issuer_id = IssuerId::parse("issuer.kitx.test").expect("issuer id");
    let issuer = IssuerSigningKey::from_seed(issuer_id, &[0x44u8; 32]);
    let account = AccountId::parse("acct-listener-test").expect("account id");
    let server = make_party(&issuer, &account, 0x11, "cert-listener-server", now);
    let client = make_party(&issuer, &account, 0x22, "cert-listener-client", now);
    let service = make_service(&server);
    (server, client, service)
}

#[test]
fn listener_accepts_real_handshake_and_answers_signed_cancel() {
    let now = now_ms();
    let (server, client, service) = fixture(now);
    let listener = start_listener(
        &server,
        service,
        ListenerConfig::new("127.0.0.1:0".parse().unwrap()),
    );
    let addr = listener.local_addr();
    assert!(addr.port() > 0);

    let (transport, remote) = connect_client(addr, &client);
    let ack = remote
        .cancel("inv-000000000000000000000000AB", 1_000, now)
        .expect("signed cancel round trip");
    assert!(!ack.cancelled);
    assert_eq!(ack.reason, "not_found");

    let snapshot = listener.snapshot();
    assert_eq!(snapshot.accepted_sessions, 1);
    assert_eq!(snapshot.held_sessions, 1);

    // 会话仍存活时 shutdown：关闭 1 条已登记会话。
    let mut listener = listener;
    let report = listener.shutdown();
    assert_eq!(report.closed_sessions, 1);
    drop(transport);
    assert!(report.accept_thread_joined);
    assert_eq!(report.pending_handshakes, 0);
    assert_eq!(listener.snapshot().held_sessions, 0);
}

#[test]
fn shutdown_waits_for_inflight_handshake_and_refuses_late_session() {
    let now = now_ms();
    let (server, _client, service) = fixture(now);
    let mut config = ListenerConfig::new("127.0.0.1:0".parse().unwrap());
    config.handshake.handshake_timeout_ms = 200;
    config.accept_poll_ms = 5;
    let listener = start_listener(&server, service, config);
    let addr = listener.local_addr();

    // 只 connect 不发任何握手字节 → 握手线程阻塞在 read，直到 handshake_timeout。
    let _silent = std::net::TcpStream::connect(addr).expect("raw tcp connect");
    let deadline = Instant::now() + Duration::from_secs(2);
    while listener.snapshot().active_handshakes == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(listener.snapshot().active_handshakes >= 1);

    let started = Instant::now();
    let mut listener = listener;
    let report = listener.shutdown();
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(100),
        "shutdown should wait for the in-flight handshake: {elapsed:?}"
    );
    assert_eq!(report.pending_handshakes, 0);
    assert_eq!(report.accepted_sessions, 0);
    assert_eq!(report.closed_sessions, 0);
    assert_eq!(listener.snapshot().held_sessions, 0);
}

#[test]
fn ended_session_is_pruned_from_snapshot_without_shutdown() {
    let now = now_ms();
    let (server, client, service) = fixture(now);
    let listener = start_listener(
        &server,
        service,
        ListenerConfig::new("127.0.0.1:0".parse().unwrap()),
    );
    let addr = listener.local_addr();
    let (transport, _remote) = connect_client(addr, &client);
    // 客户端握手返回不保证服务端已把会话登记进 Weak 表；短暂等待登记完成。
    let registered = Instant::now() + Duration::from_secs(2);
    while listener.snapshot().held_sessions == 0 && Instant::now() < registered {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(listener.snapshot().held_sessions, 1);
    transport.close();
    drop(transport);

    let deadline = Instant::now() + Duration::from_secs(3);
    while listener.snapshot().held_sessions != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(listener.snapshot().held_sessions, 0);
    let mut listener = listener;
    let report = listener.shutdown();
    assert_eq!(report.closed_sessions, 0);
    assert_eq!(report.pending_handshakes, 0);
}

/// 成功 capability 调用（governance Grant 授权）→ Resource download → digest 校验，
/// 全程经 NodeListener + 真实 KSH-1 SoftwareCrypto + 真实 IdentityAdapter（loopback）。
#[test]
fn listener_granted_camera_call_and_resource_download_succeed() {
    let now = now_ms();
    let (server, client, _unused_service) = fixture(now);

    // Kernel + 标准合同 + 模拟相机 provider。
    let mut kernel = Kernel::new(server.node_id.clone());
    let contract = kernel
        .register_contract(camera_contract_document().expect("camera contract"))
        .expect("register camera contract");
    let contract_digest = contract.digest.clone();

    // Governance：grant camera capture + tmpfs read（subject = 客户端真实 NodeId）。
    let account_scope = "issuer.kitx.test/acct-listener-test".to_string();
    let issuer_principal = kitx_governance::Principal::account(account_scope.clone());
    let subject = kitx_governance::Principal::device(client.node_id.clone())
        .with_account_id(account_scope.clone())
        .with_device_id(client.node_id.clone());
    let store = Arc::new(kitx_governance::GrantStore::new());
    let camera_grant = kitx_governance::Grant::new(
        "grant-listener-camera",
        issuer_principal.clone(),
        subject.clone(),
        vec!["kitx.camera.capture@1".to_string()],
        vec![kitx_governance::ResourcePattern::parse("device:camera").expect("device pattern")],
    )
    .with_constraints(kitx_governance::Constraints {
        expires_at: Some(now + 1_800_000),
        max_calls: Some(8),
        ..Default::default()
    });
    store.insert(camera_grant).expect("insert camera grant");
    let read_grant = kitx_governance::Grant::new(
        "grant-listener-read",
        issuer_principal,
        subject,
        vec!["kitx.tmpfs.read@1".to_string()],
        vec![kitx_governance::ResourcePattern::new(
            kitx_governance::ResourceKind::Resource,
            "acct-photo".to_string(),
        )
        .expect("resource pattern")],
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

    let resources = Arc::new(ResourceBytes::new());
    let owner =
        kitx_governance::ResourceOwner::new("acct-photo", format!("dev-{}", server.node_id));
    let camera = Arc::new(SimulatedCamera::new(
        owner,
        Arc::clone(&resources),
        &contract_digest,
        now,
    ));
    let camera_provider: Arc<dyn kitx_kernel::Provider> = camera;
    kernel
        .register_provider(camera_provider)
        .expect("register camera provider");
    let kernel = Arc::new(kernel);

    let signer = Arc::new(
        IdentityAdapterEnvelopeSigner::new(Arc::clone(&server.adapter)).expect("server signer"),
    );
    let trust = Arc::new(IdentityAdapterTrustCheck::new(
        Arc::clone(&server.adapter),
        server.oracle.clone(),
        300_000,
    ));
    let service = Arc::new(RemoteService::new(
        server.node_id.clone(),
        kernel,
        governance,
        signer,
        Arc::new(IdentityEnvelopeVerifier),
        Arc::clone(&resources),
        trust,
    ));

    let listener = start_listener(
        &server,
        service,
        ListenerConfig::new("127.0.0.1:0".parse().unwrap()),
    );
    let addr = listener.local_addr();
    let (_transport, remote) = connect_client(addr, &client);

    let request = CallRequest::new(
        server.node_id.clone(),
        PHOTO_CAPABILITY.to_string(),
        PHOTO_MAJOR,
        JsonValue::Object(vec![]),
        8_000,
    )
    .with_contract_digest(contract_digest.clone());
    let result = remote
        .call(&request, now)
        .expect("remote call over listener");
    assert!(
        result.is_success(),
        "granted camera call should succeed: {:?}",
        result.error()
    );

    let photo = PhotoWorld::photo_from_result(&result).expect("photo ref from result");
    assert_eq!(photo.owner.account, "acct-photo");
    assert_eq!(photo.owner.device, format!("dev-{}", server.node_id));

    let bytes = remote
        .download_resource(&photo, now, 8_000, 64 * 1024)
        .expect("resource download over listener");
    verify_resource_bytes(&photo, &bytes).expect("resource digest verification");
    assert_eq!(bytes.len() as u64, photo.size);
    assert_eq!(resources.len(), 1);

    let snapshot = listener.snapshot();
    assert!(snapshot.accepted_sessions >= 1);
    assert!(snapshot.held_sessions >= 1);

    let mut listener = listener;
    let report = listener.shutdown();
    assert_eq!(report.pending_handshakes, 0);
    assert!(report.closed_sessions >= 1);
}
