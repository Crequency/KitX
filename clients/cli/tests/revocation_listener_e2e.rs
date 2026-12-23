//! R7：CAP 吊销 → RefreshableRevocationOracle(/HttpRevocationSource) 刷新后，
//! 经 NodeListener 的下一次 RemoteClient.call 立即被拒（permission.revoked）的集成测试。
//!
//! 用本地 mock CAP HTTP 端点回真实 Ed25519 签名的 /v1/revocations 页面（HttpRevocationSource
//! 会验签 + issuer pin + seq/updatedAt 单调），共享同一个 oracle 给 IdentityAdapter 与
//! IdentityAdapterTrustCheck；NodeListener 是真实 loopback KSH-1（SoftwareCrypto）。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kitx_cli::revocation::{
    revocation_list_payload, HttpRevocationSource, RefreshableRevocationOracle, RevocationEntry,
    DOMAIN_REVOCATION_LIST,
};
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
    CallRequest, IdentityAdapterEnvelopeSigner, IdentityAdapterTrustCheck,
    IdentityEnvelopeVerifier, NetworkTransport, RemoteClient, RemoteService, RemoteTransport,
    ResourceBytes,
};
use kitx_standard::contract::Standard;
use kitx_standard::json::{to_json_string, JsonValue};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn num_text(value: i64) -> JsonValue {
    JsonValue::String(value.to_string())
}

/// 一条 device 吊销的 RevocationEntry（CAP RevocationKind::Device）。
fn device_entry(serial: u64, node: &str, account: &str, revoked_at_ms: i64) -> RevocationEntry {
    RevocationEntry {
        serial,
        kind: "device".to_string(),
        subject_id: node.to_string(),
        account_id: account.to_string(),
        revoked_at_ms,
        reason: "e2e cap revoke".to_string(),
        revoked_by: Some("test".to_string()),
    }
}

/// 构造 CAP 格式的签名 /v1/revocations 页面 JSON（Ed25519 issuer 根签名）。
fn signed_revocation_page(
    issuer: &IssuerSigningKey,
    seq: u64,
    updated_at_ms: i64,
    entries: &[RevocationEntry],
) -> String {
    let payload = revocation_list_payload(seq, updated_at_ms, entries);
    let signature = issuer
        .sign(DOMAIN_REVOCATION_LIST, &payload)
        .expect("issuer sign revocation list");
    let entry_values: Vec<JsonValue> = entries
        .iter()
        .map(|entry| {
            JsonValue::Object(vec![
                ("serial".to_string(), num_text(entry.serial as i64)),
                ("kind".to_string(), JsonValue::String(entry.kind.clone())),
                (
                    "subjectId".to_string(),
                    JsonValue::String(entry.subject_id.clone()),
                ),
                (
                    "accountId".to_string(),
                    JsonValue::String(entry.account_id.clone()),
                ),
                ("revokedAtMs".to_string(), num_text(entry.revoked_at_ms)),
                (
                    "reason".to_string(),
                    JsonValue::String(entry.reason.clone()),
                ),
                (
                    "revokedBy".to_string(),
                    JsonValue::String("test".to_string()),
                ),
            ])
        })
        .collect();
    let page = JsonValue::Object(vec![
        (
            "issuerId".to_string(),
            JsonValue::String(issuer.issuer_id().as_str().to_string()),
        ),
        ("seq".to_string(), num_text(seq as i64)),
        ("updatedAtMs".to_string(), num_text(updated_at_ms)),
        ("entries".to_string(), JsonValue::Array(entry_values)),
        (
            "signature".to_string(),
            JsonValue::String(signature.to_base64url()),
        ),
    ]);
    to_json_string(&page)
}

/// 极简 loopback mock CAP：HTTP 200 返回当前 body（可被测试改写），真实下载器不参与。
fn spawn_mock_cap(initial_body: String) -> (String, Arc<Mutex<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock CAP");
    let addr = listener.local_addr().expect("mock CAP addr");
    let body = Arc::new(Mutex::new(initial_body));
    let writer_body = Arc::clone(&body);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request);
            let payload = writer_body.lock().unwrap().clone();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}"), body)
}

#[test]
fn revoked_device_is_rejected_by_node_listener_after_revocations_refresh() {
    let now = now_ms();
    let issuer = IssuerSigningKey::from_seed(
        IssuerId::parse("issuer.kitx.test").expect("issuer id"),
        &[0x44u8; 32],
    );
    let trusted = issuer.trusted_issuer();
    let account = AccountId::parse("acct-revocation-e2e").expect("account");
    let account_text = account.as_str().to_string();
    let account_scope = format!("{}/{}", issuer.issuer_id().as_str(), account_text);
    let server_keys =
        DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x11u8; 64]));
    let client_keys =
        DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x22u8; 64]));
    let server_node = server_keys.node_id().as_str().to_string();
    let client_node = client_keys.node_id().as_str().to_string();

    let server_cert = issue_device_certificate(
        &issuer,
        CertId::parse("cert-revocation-server").expect("cert id"),
        account.clone(),
        &server_keys.public_keys(),
        now - 60_000,
        now + 3_600_000,
    )
    .expect("server cert");
    let client_cert = issue_device_certificate(
        &issuer,
        CertId::parse("cert-revocation-client").expect("cert id"),
        account.clone(),
        &client_keys.public_keys(),
        now - 60_000,
        now + 3_600_000,
    )
    .expect("client cert");

    // ---- mock CAP：初始空列表（seq=1, updatedAt=now）→ HttpRevocationSource 刷新 ----
    let empty_page = signed_revocation_page(&issuer, 1, now, &[]);
    let (base, body) = spawn_mock_cap(empty_page);
    let max_age = 300_000i64;
    let oracle = RefreshableRevocationOracle::with_source_and_trust(
        Arc::new(HttpRevocationSource::new(base, None)),
        max_age,
        now,
        trusted.clone(),
    );
    oracle
        .refresh(now)
        .expect("initial signed revocation refresh");
    assert_eq!(oracle.last_seq(), Some(1));

    // server adapter + trust check 共用同一个 RefreshableRevocationOracle。
    let oracle_dyn: Arc<dyn RevocationOracle + Send + Sync> = oracle.clone();
    let adapter_config = IdentityAdapterConfig {
        trusted_issuer: trusted.clone(),
        clock_skew_ms: 30_000,
        max_revocation_age_ms: max_age,
    };
    let server_adapter = Arc::new(
        IdentityAdapter::new(
            server_keys,
            server_cert,
            adapter_config.clone(),
            oracle_dyn,
            now,
        )
        .expect("server identity adapter"),
    );
    let client_oracle = Arc::new(MemoryRevocationOracle::new(now));
    let client_oracle_dyn: Arc<dyn RevocationOracle + Send + Sync> = client_oracle;
    let client_adapter = Arc::new(
        IdentityAdapter::new(
            client_keys,
            client_cert,
            adapter_config,
            client_oracle_dyn,
            now,
        )
        .expect("client identity adapter"),
    );

    // ---- server kernel：标准契约 + 内建 system.info provider + granted client device ----
    let standard_root =
        std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard"));
    let standard = Standard::new(standard_root);
    let mut kernel = Kernel::new(server_node.clone());
    kernel
        .load_standard_contracts(&standard)
        .expect("load standard contracts");
    let _runtime = kitx_provider_kernel_adapter::register_builtins(&kernel, &standard)
        .expect("register builtin providers");
    let store = Arc::new(kitx_governance::GrantStore::new());
    let issuer_principal = kitx_governance::Principal::account(account_scope.clone());
    let subject = kitx_governance::Principal::device(client_node.clone())
        .with_account_id(account_scope.clone())
        .with_device_id(client_node.clone());
    let grant = kitx_governance::Grant::new(
        "grant-revocation-e2e-info",
        issuer_principal,
        subject,
        vec!["kitx.system.info@1".to_string()],
        vec![],
    )
    .with_constraints(kitx_governance::Constraints {
        expires_at: Some(now + 1_800_000),
        max_calls: Some(100),
        ..Default::default()
    });
    store.insert(grant).expect("insert system.info grant");
    let governance = Arc::new(kitx_governance::Authorizer::new(store));
    let kernel_authorizer: Arc<dyn kitx_kernel::Authorizer> = Arc::new(
        kitx_governance::kernel_adapter::GovernanceAuthorizer::new(governance.clone()),
    );
    kernel.set_authorizer(kernel_authorizer);
    let kernel = Arc::new(kernel);

    let signer = Arc::new(
        IdentityAdapterEnvelopeSigner::new(Arc::clone(&server_adapter)).expect("server signer"),
    );
    let trust = Arc::new(IdentityAdapterTrustCheck::new(
        Arc::clone(&server_adapter),
        oracle.clone(),
        max_age,
    ));
    let service = Arc::new(RemoteService::new(
        server_node.clone(),
        kernel,
        governance,
        signer,
        Arc::new(IdentityEnvelopeVerifier),
        Arc::new(ResourceBytes::new()),
        trust,
    ));
    // 与 CLI 生产路径一致：LearningIdentityProvider 在验证证书后才学习 cert→node/account，
    // 否则 kind=device 的 CAP 吊销条目无法从 cert revocation key 命中。
    let provider: Arc<dyn IdentityProvider> =
        Arc::new(kitx_cli::identity::LearningIdentityProvider::new(
            Arc::clone(&server_adapter),
            Arc::clone(&oracle),
        ));
    let clock = Arc::new(SystemClock);
    let listener = NodeListener::start(
        ListenerConfig::new("127.0.0.1:0".parse().unwrap()),
        service,
        provider,
        Arc::new(kitx_network::crypto::software::SoftwareCrypto::new()),
        clock.clone(),
    )
    .expect("listener start");
    let addr = listener.local_addr();

    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .expect("tcp connect");
    let outcome = handshake_as_client(
        parts.into_connection(),
        client_adapter.as_ref(),
        Arc::new(kitx_network::crypto::software::SoftwareCrypto::new()),
        clock.clone(),
        &HandshakeConfig::default(),
    )
    .expect("client handshake");
    let transport = NetworkTransport::start(outcome.session, None, clock);
    let client_signer =
        Arc::new(IdentityAdapterEnvelopeSigner::new(client_adapter).expect("client signer"));
    let transport_dyn: Arc<dyn RemoteTransport> = transport.clone();
    let remote = RemoteClient::new(
        transport_dyn,
        client_signer,
        Arc::new(IdentityEnvelopeVerifier),
    );
    let request = CallRequest::new(
        server_node.clone(),
        "kitx.system.info".to_string(),
        1,
        JsonValue::Object(vec![]),
        8_000,
    );

    // 基线：吊销前 granted system.info 调用成功。
    let before = remote.call(&request, now).expect("call before revoke");
    assert!(
        before.is_success(),
        "granted system.info call before revoke should succeed: {:?}",
        before.error()
    );

    // CAP 吊销 client device：seq=2, updatedAt=now+1 的新签名页（HttpRevocationSource 验签通过）。
    let revoked_entry = device_entry(1, &client_node, &account_text, now);
    let revoked_page = signed_revocation_page(&issuer, 2, now + 1, &[revoked_entry]);
    *body.lock().unwrap() = revoked_page;
    oracle
        .refresh(now + 1)
        .expect("revocation refresh after CAP revoke");
    assert_eq!(oracle.last_seq(), Some(2));

    // 吊销生效：同一会话的下一次 call 被 NodeListener 的 SessionTrustCheck 拒绝。
    let after = remote.call(&request, now + 1).expect("call after revoke");
    assert!(!after.is_success(), "revoked client call must fail");
    assert_eq!(
        after.error_code(),
        Some("permission.revoked"),
        "expected permission.revoked after CAP revoke: {:?}",
        after.error()
    );

    transport.close();
    let mut listener = listener;
    let report = listener.shutdown();
    assert_eq!(report.pending_handshakes, 0);
}
