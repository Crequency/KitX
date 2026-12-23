//! WP6：生产 operator peer-grant 路径的端到端边界测试（真实 GovernanceAuthorizer + NodeListener + RemoteClient）。
//!
//! 不使用 `--listen-e2e-grant-peer` / wildcard。Grant 来自 operator-authored JSON，经
//! `kitx_node::operator_grant` 解析并插入真实 `GrantStore`；授权判定仍由目标端 Kernel 的
//! `GovernanceAuthorizer` 执行。覆盖：
//! - 无 Grant → `permission.denied`（provider 不执行）；
//! - 有 Grant（同 peer、同 capability）→ 成功；`maxCalls=2` 时第 3 次 → `quota_exceeded`；
//! - 撤销后 → `permission.revoked`；已过期 → `permission.denied`（quota_exceeded，message 含 expired）；
//! - capability 只覆盖 `kitx.system.info@1` 时 camera 被拒；resource 只覆盖 `device:microphone` 时 camera 被拒；
//! - subject 不是该 peer 时被拒；
//! - read Grant 的 maxBytes 生效（过小 → 下载被拒）；正常 read Grant → ResourceRef → bytes → digest 校验；
//! - `Authorizer::audit_records()` 能追溯 grantId + allow/deny。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kitx_governance::AuditDecision;
use kitx_identity::{
    issue_device_certificate, AccountId, CertId, DeviceKeyMaterial, DeviceSecretKeys, IssuerId,
    IssuerSigningKey, MemoryRevocationOracle, RevocationOracle,
};
use kitx_kernel::Kernel;
use kitx_network::{
    handshake_as_client, HandshakeConfig, IdentityAdapter, IdentityAdapterConfig, IdentityProvider,
    SystemClock, TcpFrameParts, DEFAULT_FRAME_LIMIT,
};
use kitx_node::operator_grant::{
    install_operator_grants, parse_operator_grant_document, revoke_operator_grant,
    OperatorGrantSummary,
};
use kitx_node::{ListenerConfig, NodeListener};
use kitx_remote::{
    camera_contract_document, verify_resource_bytes, CallRequest, IdentityAdapterEnvelopeSigner,
    IdentityAdapterTrustCheck, IdentityEnvelopeVerifier, NetworkTransport, PhotoWorld,
    RemoteClient, RemoteResult, RemoteService, RemoteTransport, ResourceBytes, SimulatedCamera,
    PHOTO_CAPABILITY, PHOTO_MAJOR,
};
use kitx_standard::json::{to_json_string, JsonValue};

const ACCOUNT_SCOPE: &str = "issuer.kitx.test/acct-operator-test";

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// 与 `start_world` 的 client Party 使用同一 seed 的 NodeId（用于在启动前生成 operator 文件）。
fn client_node_id() -> String {
    let keys = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x22u8; 64]));
    keys.node_id().as_str().to_string()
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

fn connect_client(addr: SocketAddr, client: &Party) -> (Arc<NetworkTransport>, RemoteClient) {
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

struct World {
    now: i64,
    server_node_id: String,
    governance: Arc<kitx_governance::Authorizer>,
    store: Arc<kitx_governance::GrantStore>,
    listener: NodeListener,
    transport: Arc<NetworkTransport>,
    remote: RemoteClient,
    resources: Arc<ResourceBytes>,
    contract_digest: String,
    summaries: Vec<OperatorGrantSummary>,
}

impl Drop for World {
    fn drop(&mut self) {
        self.transport.close();
        let _ = self.listener.shutdown();
    }
}

impl World {
    fn call_camera(&self, now: i64) -> RemoteResult {
        let request = CallRequest::new(
            self.server_node_id.clone(),
            PHOTO_CAPABILITY.to_string(),
            PHOTO_MAJOR,
            JsonValue::Object(vec![]),
            8_000,
        )
        .with_contract_digest(self.contract_digest.clone());
        self.remote
            .call(&request, now)
            .expect("camera call over listener")
    }
}

fn start_world(now: i64, grants_document: Option<&str>) -> World {
    let issuer_id = IssuerId::parse("issuer.kitx.test").expect("issuer id");
    let issuer = IssuerSigningKey::from_seed(issuer_id, &[0x44u8; 32]);
    let account = AccountId::parse("acct-operator-test").expect("account id");
    let server = make_party(&issuer, &account, 0x11, "cert-operator-server", now);
    let client = make_party(&issuer, &account, 0x22, "cert-operator-client", now);

    let mut kernel = Kernel::new(server.node_id.clone());
    let contract = kernel
        .register_contract(camera_contract_document().expect("camera contract"))
        .expect("register camera contract");
    let contract_digest = contract.digest.clone();

    let store = Arc::new(kitx_governance::GrantStore::new());
    let summaries: Vec<OperatorGrantSummary> = match grants_document {
        None => Vec::new(),
        Some(document) => {
            let grants = parse_operator_grant_document(document).expect("parse operator grant doc");
            install_operator_grants(&store, &grants).expect("install operator grants")
        }
    };

    let governance = Arc::new(kitx_governance::Authorizer::new(store.clone()));
    let kernel_authorizer: Arc<dyn kitx_kernel::Authorizer> = Arc::new(
        kitx_governance::kernel_adapter::GovernanceAuthorizer::new(governance.clone()),
    );
    kernel.set_authorizer(kernel_authorizer);

    let resources = Arc::new(ResourceBytes::new());
    let owner =
        kitx_governance::ResourceOwner::new("acct-photo", format!("dev-{}", server.node_id));
    let camera = Arc::new(SimulatedCamera::new(
        owner,
        resources.clone(),
        &contract_digest,
        now,
    ));
    let camera_provider: Arc<dyn kitx_kernel::Provider> = camera;
    kernel
        .register_provider(camera_provider)
        .expect("register simulated camera");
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
        governance.clone(),
        signer,
        Arc::new(IdentityEnvelopeVerifier),
        resources.clone(),
        trust,
    ));
    let provider: Arc<dyn IdentityProvider> = server.adapter.clone();
    let listener = NodeListener::start(
        ListenerConfig::new("127.0.0.1:0".parse().expect("bind addr")),
        service,
        provider,
        Arc::new(kitx_network::crypto::software::SoftwareCrypto::new()),
        Arc::new(SystemClock),
    )
    .expect("start NodeListener");
    let (transport, remote) = connect_client(listener.local_addr(), &client);
    World {
        now,
        server_node_id: server.node_id,
        governance,
        store,
        listener,
        transport,
        remote,
        resources,
        contract_digest,
        summaries,
    }
}

fn reason_of(result: &RemoteResult) -> Option<&str> {
    result
        .error()
        .and_then(|error| error.lookup("details"))
        .and_then(|details| details.lookup("reason"))
        .and_then(|reason| reason.as_str())
}

/// 生成一条 operator grant JSON 片段（resource 用 spec 的对象形状，走 operator loader 的解析）。
fn grant_fragment(
    grant_id: &str,
    subject_node: &str,
    capabilities: &[&str],
    resources: &[&str],
    max_calls: u64,
    max_bytes: Option<u64>,
    expires_at_unix_ms: Option<i64>,
) -> String {
    let capabilities_json = capabilities
        .iter()
        .map(|capability| format!(r#""{capability}""#))
        .collect::<Vec<_>>()
        .join(",");
    let resources_json = resources
        .iter()
        .map(|spec| {
            let (kind, pattern) = spec.split_once(':').expect("resource kind:pattern");
            format!(r#"{{"kind":"{kind}","pattern":"{pattern}"}}"#)
        })
        .collect::<Vec<_>>()
        .join(",");
    let mut constraints = vec![format!(r#""maxCalls":{max_calls}"#)];
    if let Some(max_bytes) = max_bytes {
        constraints.push(format!(r#""maxBytes":{max_bytes}"#));
    }
    if let Some(expires_at) = expires_at_unix_ms {
        constraints.push(format!(r#""expiresAt":{expires_at}"#));
    }
    let constraints_json = format!("{{{}}}", constraints.join(","));
    let account_scope = ACCOUNT_SCOPE;
    format!(
        r#"{{"grantId":"{grant_id}","subject":{{"kind":"device","id":"{subject_node}","accountId":"{account_scope}","deviceId":"{subject_node}"}},"capabilities":[{capabilities_json}],"resources":[{resources_json}],"constraints":{constraints_json}}}"#
    )
}

fn grant_document(grants: &[String]) -> String {
    format!(r#"{{"version":1,"grants":[{}]}}"#, grants.join(","))
}

fn camera_grant(grant_id: &str, client_node: &str, max_calls: u64, expires_at: i64) -> String {
    grant_fragment(
        grant_id,
        client_node,
        &["kitx.camera.capture@1"],
        &["device:camera"],
        max_calls,
        None,
        Some(expires_at),
    )
}

fn read_grant(
    grant_id: &str,
    client_node: &str,
    max_calls: u64,
    max_bytes: u64,
    expires_at: i64,
) -> String {
    grant_fragment(
        grant_id,
        client_node,
        &["kitx.tmpfs.read@1"],
        &["resource:acct-photo"],
        max_calls,
        Some(max_bytes),
        Some(expires_at),
    )
}

#[test]
fn operator_peer_grant_required_and_scoped_calls_and_max_calls() {
    let now = now_ms();
    let client_node = client_node_id();
    let document = grant_document(&[
        camera_grant("grant-operator-camera", &client_node, 2, now + 1_800_000),
        read_grant(
            "grant-operator-read",
            &client_node,
            50,
            1_000_000,
            now + 1_800_000,
        ),
    ]);
    let world = start_world(now, Some(&document));
    assert_eq!(world.summaries.len(), 2);
    assert!(world.summaries[0].to_line().contains("maxCalls=2"));
    assert!(world.summaries[0]
        .to_line()
        .contains("capabilities=kitx.camera.capture@1"));

    // 有 Grant（同 peer、同 capability）→ 成功；资源下载也由 read Grant 授权并校验 digest。
    let first = world.call_camera(now);
    assert!(
        first.is_success(),
        "granted camera call: {:?}",
        first.error()
    );
    let photo = PhotoWorld::photo_from_result(&first).expect("photo ref");
    let bytes = world
        .remote
        .download_resource(&photo, now, 8_000, 64 * 1024)
        .expect("resource download with operator read grant");
    verify_resource_bytes(&photo, &bytes).expect("digest verification");
    assert_eq!(bytes.len() as u64, photo.size);

    let second = world.call_camera(now);
    assert!(
        second.is_success(),
        "second granted call: {:?}",
        second.error()
    );
    assert_eq!(world.resources.len(), 2);

    let third = world.call_camera(now);
    assert!(!third.is_success());
    assert_eq!(third.error_code(), Some("permission.denied"));
    assert_eq!(reason_of(&third), Some("quota_exceeded"));
    assert_eq!(
        world.resources.len(),
        2,
        "exhausted grant must not execute provider"
    );

    let usage = world
        .store
        .usage("grant-operator-camera")
        .expect("camera usage");
    assert_eq!(usage.calls_used, 2);
    let read_usage = world
        .store
        .usage("grant-operator-read")
        .expect("read usage");
    assert!(read_usage.calls_used >= 1);
    assert!(read_usage.bytes_used > 0);

    let audit = world.governance.audit_records();
    assert!(
        audit.iter().any(|record| {
            record.decision == AuditDecision::Allow
                && record.grant_id.as_deref() == Some("grant-operator-camera")
                && record.capability == PHOTO_CAPABILITY
        }),
        "audit must trace the operator camera grant"
    );
    assert!(audit
        .iter()
        .any(|record| record.decision == AuditDecision::Deny
            && record.capability == PHOTO_CAPABILITY));

    // 无 Grant → permission.denied，provider 不执行。
    let no_grant = start_world(now, None);
    let denied = no_grant.call_camera(now);
    assert!(!denied.is_success());
    assert_eq!(denied.error_code(), Some("permission.denied"));
    assert_eq!(no_grant.resources.len(), 0);
    assert!(no_grant
        .governance
        .audit_records()
        .iter()
        .any(|record| record.decision == AuditDecision::Deny
            && record.capability == PHOTO_CAPABILITY));

    // capability 只覆盖 kitx.system.info@1 → camera 被拒。
    let wrong_cap_doc = grant_document(&[grant_fragment(
        "grant-operator-wrong-cap",
        &client_node,
        &["kitx.system.info@1"],
        &[],
        5,
        None,
        Some(now + 60_000),
    )]);
    let wrong_cap = start_world(now, Some(&wrong_cap_doc));
    let denied = wrong_cap.call_camera(now);
    assert!(!denied.is_success());
    assert_eq!(denied.error_code(), Some("permission.denied"));
    assert_eq!(wrong_cap.resources.len(), 0);

    // capability 对但 resource 只覆盖 device:microphone（不是 camera 契约要求的 device:camera）→ 被拒。
    let wrong_resource_doc = grant_document(&[grant_fragment(
        "grant-operator-wrong-resource",
        &client_node,
        &["kitx.camera.capture@1"],
        &["device:microphone"],
        5,
        None,
        Some(now + 60_000),
    )]);
    let wrong_resource = start_world(now, Some(&wrong_resource_doc));
    let denied = wrong_resource.call_camera(now);
    assert!(!denied.is_success());
    assert_eq!(denied.error_code(), Some("permission.denied"));
    assert_eq!(wrong_resource.resources.len(), 0);

    // subject 不是这个 peer（其它 nodeId）→ 被拒。
    let wrong_subject_doc = grant_document(&[grant_fragment(
        "grant-operator-wrong-subject",
        "node-not-the-client",
        &["kitx.camera.capture@1"],
        &["device:camera"],
        5,
        None,
        Some(now + 60_000),
    )]);
    let wrong_subject = start_world(now, Some(&wrong_subject_doc));
    let denied = wrong_subject.call_camera(now);
    assert!(!denied.is_success());
    assert_eq!(denied.error_code(), Some("permission.denied"));
    assert_eq!(wrong_subject.resources.len(), 0);
}

#[test]
fn operator_peer_grant_revocation_and_expiry_are_denied() {
    let now = now_ms();
    let client_node = client_node_id();

    // 撤销：先成功一次，revoke 后下一调用 permission.revoked。
    let revocable_doc = grant_document(&[camera_grant(
        "grant-operator-revocable",
        &client_node,
        5,
        now + 1_800_000,
    )]);
    let revocable = start_world(now, Some(&revocable_doc));
    let first = revocable.call_camera(now);
    assert!(
        first.is_success(),
        "granted camera call: {:?}",
        first.error()
    );
    assert!(revoke_operator_grant(
        revocable.governance.store(),
        "grant-operator-revocable",
        now
    ));
    let denied = revocable.call_camera(now);
    assert!(!denied.is_success());
    assert_eq!(denied.error_code(), Some("permission.revoked"));
    assert_eq!(revocable.resources.len(), 1);

    // 到期：expiresAt = now - 1 → 第一次调用即拒；error message 应含 expired。
    let expired_doc = grant_document(&[camera_grant(
        "grant-operator-expired",
        &client_node,
        5,
        now - 1,
    )]);
    let expired = start_world(now, Some(&expired_doc));
    let denied = expired.call_camera(now);
    assert!(!denied.is_success());
    assert_eq!(denied.error_code(), Some("permission.denied"));
    assert_eq!(reason_of(&denied), Some("quota_exceeded"));
    let error_text = to_json_string(denied.error().expect("error object"));
    assert!(
        error_text.contains("expired"),
        "expired grant should report an expired message: {error_text}"
    );
    assert_eq!(expired.resources.len(), 0);
}

#[test]
fn operator_peer_grant_max_bytes_limits_resource_reads() {
    let now = now_ms();
    let client_node = client_node_id();
    let document = grant_document(&[
        camera_grant("grant-operator-camera", &client_node, 5, now + 1_800_000),
        // 合成照片 > 64 字节：maxBytes=64 必然在首帧被 governance 拒。
        read_grant(
            "grant-operator-read-tiny",
            &client_node,
            50,
            64,
            now + 1_800_000,
        ),
    ]);
    let world = start_world(now, Some(&document));
    let capture = world.call_camera(now);
    assert!(capture.is_success(), "camera call: {:?}", capture.error());
    let photo = PhotoWorld::photo_from_result(&capture).expect("photo ref");
    assert!(
        photo.size > 64,
        "synthetic photo should be bigger than the tiny maxBytes"
    );
    let error = world
        .remote
        .download_resource(&photo, now, 8_000, 64 * 1024)
        .expect_err("maxBytes=64 must deny the resource read");
    assert_eq!(error.code.as_str(), "permission.denied");
    assert_eq!(
        world.resources.len(),
        1,
        "capture happened but read did not add a resource"
    );
}

#[test]
fn operator_peer_grant_file_rejects_wildcards_and_accepts_concrete_values() {
    let now = now_ms();
    let client_node = client_node_id();

    // capability wildcard：* / *@1 / 段通配 / @* / 缺省 @major（隐式 @*）全部显式拒绝。
    for capability in [
        "*",
        "*@1",
        "kitx.*@1",
        "kitx.camera.capture@*",
        "kitx.camera.capture",
    ] {
        let document = grant_document(&[grant_fragment(
            "grant-operator-wildcard-cap",
            &client_node,
            &[capability],
            &["device:camera"],
            1,
            None,
            Some(now + 60_000),
        )]);
        let error = parse_operator_grant_document(&document)
            .expect_err("wildcard capability must be rejected at the operator boundary");
        assert!(
            error.to_string().contains("wildcard"),
            "capability {capability:?}: {error}"
        );
    }

    // resource wildcard（device/string/object 以外的各类 pattern 也覆盖）。
    for resource in [
        "device:*",
        "resource:*",
        "path:~/Pictures/**",
        "media:image/*",
        "network:*.example.com:443",
        "device:cam?",
    ] {
        let document = grant_document(&[grant_fragment(
            "grant-operator-wildcard-resource",
            &client_node,
            &["kitx.camera.capture@1"],
            &[resource],
            1,
            None,
            Some(now + 60_000),
        )]);
        let error = parse_operator_grant_document(&document)
            .expect_err("wildcard resource must be rejected at the operator boundary");
        assert!(
            error.to_string().contains("wildcard"),
            "resource {resource}: {error}"
        );
    }

    // 合法具体值仍接受（且无资源 [] 也可用于 system.info 类能力）。
    let concrete = grant_document(&[grant_fragment(
        "grant-operator-concrete",
        &client_node,
        &["kitx.camera.capture@1"],
        &["device:camera"],
        1,
        None,
        Some(now + 60_000),
    )]);
    assert!(parse_operator_grant_document(&concrete).is_ok());
}
