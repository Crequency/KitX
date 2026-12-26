//! R14：FFI CAP revocation e2e（mock CAP，真实 Ed25519 签名页 + loopback HTTP）。
//!
//! 覆盖：identityFile + revocationsUrl 的未撤销 peer 成功调用 system.info；device revoked
//! peer 握手拒绝；stale 页启动 invalid_config；错误签名启动 invalid_config；seq 回退 fail-closed。
//! 不引入公网；CAP 是本地 127.0.0.1 HTTP，签名页由真实 Ed25519 issuer 生成。

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_identity::{
    issue_device_certificate, verify_device_certificate, AccountId, CertId, DeviceCertificate,
    DeviceSecretKeys, IssuerId, IssuerSigningKey, MemoryRevocationOracle, RevocationKey,
    RevocationOracle, RevocationStatus,
};
use kitx_network::{
    handshake_as_client, Clock, HandshakeConfig, IdentityAdapter, IdentityAdapterConfig,
    IdentityProvider, SystemClock, TcpFrameParts, DEFAULT_FRAME_LIMIT,
};
use kitx_node_ffi::revocation::{
    revocation_list_payload, HttpRevocationSource, RefreshableRevocationOracle, RevocationEntry,
    RevocationSource, DOMAIN_REVOCATION_LIST,
};
use kitx_node_ffi::{
    kitx_node_create, kitx_node_destroy, kitx_node_network_start, kitx_node_network_status,
    kitx_node_shutdown, kitx_node_start, KitxNodeHandle, KitxSlice,
};
use kitx_remote::{
    CallRequest, IdentityAdapterEnvelopeSigner, IdentityEnvelopeVerifier, NetworkTransport,
    RemoteClient, RemoteResult, RemoteTransport,
};
use kitx_standard::json::{parse_json, write_json, JsonValue, Number};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn empty_slice() -> KitxSlice {
    KitxSlice {
        ptr: std::ptr::null(),
        len: 0,
    }
}

unsafe fn slice_bytes(slice: &KitxSlice) -> Vec<u8> {
    if slice.ptr.is_null() || slice.len == 0 {
        Vec::new()
    } else {
        std::slice::from_raw_parts(slice.ptr, slice.len).to_vec()
    }
}

unsafe fn read_json(slice: &KitxSlice) -> JsonValue {
    let bytes = slice_bytes(slice);
    parse_json(std::str::from_utf8(&bytes).expect("JSON utf8")).expect("JSON object")
}

fn field_text(value: &JsonValue, key: &str) -> String {
    value
        .lookup(key)
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string()
}

fn b64(bytes: &[u8]) -> String {
    kitx_network::b64::encode(bytes)
}

fn number(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

struct DeviceFixture {
    keys: DeviceSecretKeys,
    certificate: DeviceCertificate,
    node_id: String,
}

fn device_fixture(
    issuer: &IssuerSigningKey,
    cert_id: &str,
    account: &str,
    now: i64,
) -> DeviceFixture {
    let keys = DeviceSecretKeys::generate().expect("device keys");
    let certificate = issue_device_certificate(
        issuer,
        CertId::parse(cert_id).expect("cert id"),
        AccountId::parse(account).expect("account"),
        &keys.public_keys(),
        now - 60_000,
        now + 3_600_000,
    )
    .expect("device certificate");
    let node_id = keys.node_id().to_string();
    DeviceFixture {
        keys,
        certificate,
        node_id,
    }
}

fn write_identity_bundle(path: &Path, issuer: &IssuerSigningKey, fixture: &DeviceFixture) {
    let certificate_bytes = fixture
        .certificate
        .to_json_bytes()
        .expect("certificate JSON");
    let certificate_text = std::str::from_utf8(&certificate_bytes).expect("certificate UTF-8");
    let certificate = parse_json(certificate_text).expect("certificate JSON value");
    let value = JsonValue::Object(vec![
        (
            "issuerId".to_string(),
            JsonValue::String(issuer.issuer_id().as_str().to_string()),
        ),
        (
            "issuerRootPublicKey".to_string(),
            JsonValue::String(issuer.public_key().to_base64url()),
        ),
        (
            "keyMaterial".to_string(),
            JsonValue::String(b64(fixture.keys.to_key_material().as_bytes())),
        ),
        ("certificate".to_string(), certificate),
        ("clockSkewMs".to_string(), number(5_000)),
        ("maxRevocationAgeMs".to_string(), number(300_000)),
    ]);
    let mut text = String::new();
    write_json(&value, &mut text);
    std::fs::write(path, text).expect("write identity bundle");
}

fn temp_path(label: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    std::env::temp_dir().join(format!(
        "kitx-ffi-cap-{label}-{}-{}.json",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn client_adapter(
    fixture: &DeviceFixture,
    issuer: &IssuerSigningKey,
    now: i64,
) -> Arc<IdentityAdapter> {
    let oracle: Arc<dyn RevocationOracle + Send + Sync> =
        Arc::new(MemoryRevocationOracle::new(now));
    Arc::new(
        IdentityAdapter::new(
            DeviceSecretKeys::from_key_material(&fixture.keys.to_key_material()),
            fixture.certificate.clone(),
            IdentityAdapterConfig {
                trusted_issuer: issuer.trusted_issuer(),
                clock_skew_ms: 5_000,
                max_revocation_age_ms: 300_000,
            },
            oracle,
            now,
        )
        .expect("client adapter"),
    )
}

/// 客户端侧 CAP 吊销源 + Learning provider（lan_probe 修复的测试替身）。
fn client_cap_adapter(
    fixture: &DeviceFixture,
    issuer: &IssuerSigningKey,
    cap_url: &str,
    now: i64,
) -> (Arc<IdentityAdapter>, Arc<RefreshableRevocationOracle>) {
    let source: Arc<dyn RevocationSource> = Arc::new(HttpRevocationSource::new(cap_url, None));
    let oracle = RefreshableRevocationOracle::with_source_and_trust(
        source,
        300_000,
        now,
        issuer.trusted_issuer(),
    );
    oracle.refresh(now).expect("client CAP page");
    let adapter = IdentityAdapter::new(
        DeviceSecretKeys::from_key_material(&fixture.keys.to_key_material()),
        fixture.certificate.clone(),
        IdentityAdapterConfig {
            trusted_issuer: issuer.trusted_issuer(),
            clock_skew_ms: 5_000,
            max_revocation_age_ms: 300_000,
        },
        Arc::clone(&oracle) as Arc<dyn RevocationOracle + Send + Sync>,
        now,
    )
    .expect("client CAP adapter");
    (Arc::new(adapter), oracle)
}

struct LearningTestProvider {
    adapter: Arc<IdentityAdapter>,
    oracle: Arc<RefreshableRevocationOracle>,
}

impl IdentityProvider for LearningTestProvider {
    fn local_identity(&self) -> kitx_network::Result<kitx_network::LocalIdentity> {
        self.adapter.local_identity()
    }

    fn sign(&self, domain: &str, payload: &[u8]) -> kitx_network::Result<Vec<u8>> {
        self.adapter.sign(domain, payload)
    }

    fn verify_peer_certificate(
        &self,
        certificate: &[u8],
        now_unix_ms: i64,
    ) -> kitx_network::Result<kitx_network::PeerIdentity> {
        if let Ok(parsed) = DeviceCertificate::from_json_slice(certificate) {
            if verify_device_certificate(
                &parsed,
                self.adapter.trusted_issuer(),
                now_unix_ms,
                self.adapter.clock_skew_ms(),
            )
            .is_ok()
            {
                self.oracle.learn_certificate(
                    parsed.issuer_id.as_str(),
                    parsed.cert_id.as_str(),
                    parsed.node_id.as_str(),
                    parsed.account_id.as_str(),
                );
            }
        }
        self.adapter
            .verify_peer_certificate(certificate, now_unix_ms)
    }
}
fn cap_page(
    issuer: &IssuerSigningKey,
    seq: u64,
    updated_at_ms: i64,
    entries: &[RevocationEntry],
    bad_signature: bool,
) -> String {
    let payload = revocation_list_payload(seq, updated_at_ms, entries);
    let signature = if bad_signature {
        b64(&[0u8; 64])
    } else {
        issuer
            .sign(DOMAIN_REVOCATION_LIST, &payload)
            .expect("sign revocation page")
            .to_base64url()
    };
    let entries = entries
        .iter()
        .map(|entry| {
            JsonValue::Object(vec![
                ("serial".to_string(), number(entry.serial)),
                ("kind".to_string(), JsonValue::String(entry.kind.clone())),
                (
                    "subjectId".to_string(),
                    JsonValue::String(entry.subject_id.clone()),
                ),
                (
                    "accountId".to_string(),
                    JsonValue::String(entry.account_id.clone()),
                ),
                (
                    "revokedAtMs".to_string(),
                    JsonValue::Number(Number::new(entry.revoked_at_ms.to_string())),
                ),
                (
                    "reason".to_string(),
                    JsonValue::String(entry.reason.clone()),
                ),
            ])
        })
        .collect::<Vec<_>>();
    let page = JsonValue::Object(vec![
        (
            "issuerId".to_string(),
            JsonValue::String(issuer.issuer_id().as_str().to_string()),
        ),
        ("seq".to_string(), number(seq)),
        (
            "updatedAtMs".to_string(),
            JsonValue::Number(Number::new(updated_at_ms.to_string())),
        ),
        ("entries".to_string(), JsonValue::Array(entries)),
        ("signature".to_string(), JsonValue::String(signature)),
    ]);
    let mut text = String::new();
    write_json(&page, &mut text);
    text
}

fn revoked_device_entry(
    fixture: &DeviceFixture,
    issuer: &IssuerSigningKey,
    now: i64,
) -> RevocationEntry {
    RevocationEntry {
        serial: 1,
        kind: "device".to_string(),
        subject_id: fixture.node_id.clone(),
        account_id: format!("{}/{}", issuer.issuer_id().as_str(), "acct-ffi-e2e"),
        revoked_at_ms: now,
        reason: "e2e revoked".to_string(),
        revoked_by: Some("test".to_string()),
    }
}

struct MockCap {
    addr: SocketAddr,
    _thread: std::thread::JoinHandle<()>,
}

fn spawn_cap(pages: Vec<String>) -> MockCap {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock CAP bind");
    let addr = listener.local_addr().expect("mock CAP addr");
    let thread = std::thread::spawn(move || {
        let mut index = 0usize;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buffer = [0u8; 8192];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let request_line = String::from_utf8_lossy(&buffer[..read]);
            let path_ok = request_line
                .lines()
                .next()
                .map(|line| line.starts_with("GET /v1/revocations"))
                .unwrap_or(false);
            let page = &pages[index.min(pages.len() - 1)];
            index += 1;
            let (status, body) = if path_ok {
                ("200 OK", page.as_str())
            } else {
                ("404 Not Found", "{}")
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    MockCap {
        addr,
        _thread: thread,
    }
}

fn cap_url(mock: &MockCap) -> String {
    format!("http://{}", mock.addr)
}

struct FfiNode {
    handle: *mut KitxNodeHandle,
}

impl FfiNode {
    unsafe fn create_started() -> Self {
        let mut handle: *mut KitxNodeHandle = std::ptr::null_mut();
        let mut error = empty_slice();
        let code = kitx_node_create(
            b"{}".as_ptr(),
            2,
            &mut handle as *mut *mut KitxNodeHandle,
            &mut error as *mut KitxSlice,
        );
        assert_eq!(
            code,
            0,
            "create failed: {}",
            String::from_utf8_lossy(&slice_bytes(&error))
        );
        let code = kitx_node_start(handle, &mut error as *mut KitxSlice);
        assert_eq!(
            code,
            0,
            "start failed: {}",
            String::from_utf8_lossy(&slice_bytes(&error))
        );
        Self { handle }
    }
}

impl Drop for FfiNode {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let mut error = empty_slice();
                let _ = kitx_node_shutdown(self.handle, 0, &mut error as *mut KitxSlice);
                kitx_node_destroy(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

fn network_config(
    bind: &str,
    identity: &Path,
    cap: &str,
    client_node: &str,
    issuer_account: &str,
) -> String {
    let grant = JsonValue::Object(vec![
        (
            "grantId".to_string(),
            JsonValue::String("grant-ffi-e2e".to_string()),
        ),
        (
            "subject".to_string(),
            JsonValue::Object(vec![
                ("kind".to_string(), JsonValue::String("device".to_string())),
                ("id".to_string(), JsonValue::String(client_node.to_string())),
                (
                    "accountId".to_string(),
                    JsonValue::String(issuer_account.to_string()),
                ),
                (
                    "deviceId".to_string(),
                    JsonValue::String(client_node.to_string()),
                ),
            ]),
        ),
        (
            "capabilities".to_string(),
            JsonValue::Array(vec![JsonValue::String("kitx.system.info@1".to_string())]),
        ),
        ("resources".to_string(), JsonValue::Array(vec![])),
        (
            "constraints".to_string(),
            JsonValue::Object(vec![("maxCalls".to_string(), number(2))]),
        ),
    ]);
    let config = JsonValue::Object(vec![
        ("bind".to_string(), JsonValue::String(bind.to_string())),
        (
            "identityFile".to_string(),
            JsonValue::String(identity.display().to_string()),
        ),
        (
            "revocationsUrl".to_string(),
            JsonValue::String(cap.to_string()),
        ),
        (
            "peerPolicy".to_string(),
            JsonValue::String("sameAccountOnly".to_string()),
        ),
        ("grants".to_string(), JsonValue::Array(vec![grant])),
    ]);
    let mut text = String::new();
    write_json(&config, &mut text);
    text
}

struct StartedNetwork {
    node: FfiNode,
    _mock: MockCap,
    status: JsonValue,
}

fn start_network(
    issuer: &IssuerSigningKey,
    server: &DeviceFixture,
    client: &DeviceFixture,
    pages: Vec<String>,
    account: &str,
    now: i64,
) -> StartedNetwork {
    let mock = spawn_cap(pages);
    let identity_path = temp_path("server-identity");
    write_identity_bundle(&identity_path, issuer, server);
    let issuer_account = format!("{}/{}", issuer.issuer_id().as_str(), account);
    let config = network_config(
        "127.0.0.1:0",
        &identity_path,
        &cap_url(&mock),
        &client.node_id,
        &issuer_account,
    );
    let node = unsafe { FfiNode::create_started() };
    let mut status = empty_slice();
    let mut error = empty_slice();
    let code = unsafe {
        kitx_node_network_start(
            node.handle,
            config.as_ptr(),
            config.len(),
            &mut status as *mut KitxSlice,
            &mut error as *mut KitxSlice,
        )
    };
    if code != 0 {
        let text = String::from_utf8_lossy(&unsafe { slice_bytes(&error) }).to_string();
        panic!("network_start failed ({code}): {text}");
    }
    let _ = now;
    let status = unsafe { read_json(&status) };
    StartedNetwork {
        node,
        _mock: mock,
        status,
    }
}

fn network_status(node: &FfiNode) -> JsonValue {
    let mut status = empty_slice();
    let mut error = empty_slice();
    let code = unsafe { kitx_node_network_status(node.handle, &mut status, &mut error) };
    assert_eq!(
        code,
        0,
        "network_status failed: {}",
        String::from_utf8_lossy(&unsafe { slice_bytes(&error) })
    );
    unsafe { read_json(&status) }
}

fn wait_for_handshake_failure(node: &FfiNode, timeout: Duration) -> JsonValue {
    let started = Instant::now();
    let deadline = started + timeout;
    loop {
        let status = network_status(node);
        let failures = status
            .lookup("handshakeFailures")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0);
        let active = status
            .lookup("activeHandshakes")
            .and_then(JsonValue::as_integer)
            .unwrap_or(i128::MAX);
        if failures >= 1 && active == 0 {
            return status;
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out after {:?} waiting for handshakeFailures>=1 and activeHandshakes==0; elapsed={:?}; last status: {status:?}",
                timeout,
                started.elapsed()
            );
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn connect_and_call(
    client: &DeviceFixture,
    issuer: &IssuerSigningKey,
    status: &JsonValue,
    now: i64,
) -> Result<RemoteResult, String> {
    let adapter = client_adapter(client, issuer, now);
    connect_with_adapter(Arc::clone(&adapter), adapter.as_ref(), status, now)
}

fn connect_with_adapter(
    adapter: Arc<IdentityAdapter>,
    provider: &dyn IdentityProvider,
    status: &JsonValue,
    now: i64,
) -> Result<RemoteResult, String> {
    let addr: SocketAddr = field_text(status, "localAddr")
        .parse()
        .map_err(|_| "bad localAddr".to_string())?;
    let server_node = field_text(status, "nodeId");
    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .map_err(|error| format!("tcp: {error}"))?;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let outcome = handshake_as_client(
        parts.into_connection(),
        provider,
        Arc::new(kitx_network::crypto::software::SoftwareCrypto::new()),
        Arc::clone(&clock),
        &HandshakeConfig::default(),
    )
    .map_err(|error| format!("handshake: {error}"))?;
    let transport = NetworkTransport::start(outcome.session, None, clock);
    let signer = Arc::new(
        IdentityAdapterEnvelopeSigner::new(Arc::clone(&adapter))
            .map_err(|error| format!("signer: {error}"))?,
    );
    let transport_dyn: Arc<dyn RemoteTransport> = transport.clone();
    let remote = RemoteClient::new(transport_dyn, signer, Arc::new(IdentityEnvelopeVerifier));
    let request = CallRequest::new(
        server_node,
        "kitx.system.info".to_string(),
        1,
        JsonValue::Object(vec![]),
        8_000,
    );
    let result = remote.call(&request, now);
    transport.close();
    result.map_err(|error| format!("remote: {error}"))
}

#[test]
fn cap_revocation_allows_unrevoked_peer_and_system_info() {
    let now = now_ms();
    let issuer = IssuerSigningKey::from_seed(IssuerId::parse("kitx.cap.e2e").unwrap(), &[7u8; 32]);
    let server = device_fixture(&issuer, "cert-ffi-server", "acct-ffi-e2e", now);
    let client = device_fixture(&issuer, "cert-ffi-client", "acct-ffi-e2e", now);
    let page = cap_page(&issuer, 1, now, &[], false);
    let started = start_network(&issuer, &server, &client, vec![page], "acct-ffi-e2e", now);
    let result =
        connect_and_call(&client, &issuer, &started.status, now).expect("unrevoked peer call");
    assert!(
        result.is_success(),
        "unexpected result: {:?}",
        result.error()
    );
}

#[test]
fn cap_revocation_rejects_revoked_device_peer() {
    let now = now_ms();
    let issuer = IssuerSigningKey::from_seed(IssuerId::parse("kitx.cap.e2e").unwrap(), &[8u8; 32]);
    let server = device_fixture(&issuer, "cert-ffi-server", "acct-ffi-e2e", now);
    let client = device_fixture(&issuer, "cert-ffi-client", "acct-ffi-e2e", now);
    let entry = revoked_device_entry(&client, &issuer, now);
    let page = cap_page(&issuer, 1, now, &[entry], false);
    let started = start_network(&issuer, &server, &client, vec![page], "acct-ffi-e2e", now);
    let error = connect_and_call(&client, &issuer, &started.status, now)
        .expect_err("revoked peer must fail");
    assert!(
        error.contains("handshake"),
        "revoked peer must fail during handshake, got: {error}"
    );
    let status = wait_for_handshake_failure(&started.node, Duration::from_secs(10));
    assert!(
        status
            .lookup("handshakeFailures")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0)
            >= 1,
        "server must record a handshake failure for the revoked peer: {status:?}"
    );
    assert_eq!(
        status
            .lookup("activeHandshakes")
            .and_then(JsonValue::as_integer),
        Some(0),
        "server handshake thread must finish after recording the failure: {status:?}"
    );
}
#[test]
fn cap_revocation_client_rejects_revoked_server_device() {
    let now = now_ms();
    let issuer = IssuerSigningKey::from_seed(IssuerId::parse("kitx.cap.e2e").unwrap(), &[12u8; 32]);
    let server = device_fixture(&issuer, "cert-ffi-server", "acct-ffi-e2e", now);
    let client = device_fixture(&issuer, "cert-ffi-client", "acct-ffi-e2e", now);
    // 服务端只信空页；客户端 CAP 页把 server device 标记为 revoked。
    let server_page = cap_page(&issuer, 1, now, &[], false);
    let started = start_network(
        &issuer,
        &server,
        &client,
        vec![server_page],
        "acct-ffi-e2e",
        now,
    );
    let entry = revoked_device_entry(&server, &issuer, now);
    let client_page = cap_page(&issuer, 1, now, &[entry], false);
    let client_mock = spawn_cap(vec![client_page]);
    let (adapter, oracle) = client_cap_adapter(&client, &issuer, &cap_url(&client_mock), now);
    let provider = LearningTestProvider {
        adapter: Arc::clone(&adapter),
        oracle,
    };
    let error = connect_with_adapter(adapter, &provider, &started.status, now)
        .expect_err("revoked server device must be rejected by client");
    assert!(
        error.contains("handshake") && error.contains("revoked"),
        "unexpected error: {error}"
    );
}

#[test]
fn cap_revocation_stale_page_rejects_network_start() {
    let now = now_ms();
    let issuer = IssuerSigningKey::from_seed(IssuerId::parse("kitx.cap.e2e").unwrap(), &[9u8; 32]);
    let server = device_fixture(&issuer, "cert-ffi-server", "acct-ffi-e2e", now);
    let client = device_fixture(&issuer, "cert-ffi-client", "acct-ffi-e2e", now);
    let page = cap_page(&issuer, 1, now - 600_000, &[], false);
    let mock = spawn_cap(vec![page]);
    let identity_path = temp_path("stale-identity");
    write_identity_bundle(&identity_path, &issuer, &server);
    let account = format!("{}/acct-ffi-e2e", issuer.issuer_id().as_str());
    let config = network_config(
        "127.0.0.1:0",
        &identity_path,
        &cap_url(&mock),
        &client.node_id,
        &account,
    );
    let node = unsafe { FfiNode::create_started() };
    let mut status = empty_slice();
    let mut error = empty_slice();
    let code = unsafe {
        kitx_node_network_start(
            node.handle,
            config.as_ptr(),
            config.len(),
            &mut status as *mut KitxSlice,
            &mut error as *mut KitxSlice,
        )
    };
    assert_eq!(code, 2, "stale CAP must reject start");
    let error_value = unsafe { read_json(&error) };
    assert_eq!(field_text(&error_value, "code"), "lifecycle.invalid_config");
    assert!(field_text(&error_value, "message").contains("stale"));
}

#[test]
fn cap_revocation_bad_signature_rejects_network_start() {
    let now = now_ms();
    let issuer = IssuerSigningKey::from_seed(IssuerId::parse("kitx.cap.e2e").unwrap(), &[10u8; 32]);
    let server = device_fixture(&issuer, "cert-ffi-server", "acct-ffi-e2e", now);
    let client = device_fixture(&issuer, "cert-ffi-client", "acct-ffi-e2e", now);
    let page = cap_page(&issuer, 1, now, &[], true);
    let mock = spawn_cap(vec![page]);
    let identity_path = temp_path("bad-sig-identity");
    write_identity_bundle(&identity_path, &issuer, &server);
    let account = format!("{}/acct-ffi-e2e", issuer.issuer_id().as_str());
    let config = network_config(
        "127.0.0.1:0",
        &identity_path,
        &cap_url(&mock),
        &client.node_id,
        &account,
    );
    let node = unsafe { FfiNode::create_started() };
    let mut status = empty_slice();
    let mut error = empty_slice();
    let code = unsafe {
        kitx_node_network_start(
            node.handle,
            config.as_ptr(),
            config.len(),
            &mut status as *mut KitxSlice,
            &mut error as *mut KitxSlice,
        )
    };
    assert_eq!(code, 2, "bad signature must reject start");
    let error_value = unsafe { read_json(&error) };
    assert_eq!(field_text(&error_value, "code"), "lifecycle.invalid_config");
    assert!(field_text(&error_value, "message").contains("signature"));
}

#[test]
fn cap_revocation_seq_rollback_fails_closed() {
    let now = now_ms();
    let issuer = IssuerSigningKey::from_seed(IssuerId::parse("kitx.cap.e2e").unwrap(), &[11u8; 32]);
    let server = device_fixture(&issuer, "cert-ffi-server", "acct-ffi-e2e", now);
    let first = cap_page(&issuer, 2, now, &[], false);
    let rollback = cap_page(&issuer, 1, now + 1, &[], false);
    let mock = spawn_cap(vec![first, rollback]);
    let source: Arc<dyn RevocationSource> =
        Arc::new(HttpRevocationSource::new(cap_url(&mock), None));
    let oracle = RefreshableRevocationOracle::with_source_and_trust(
        source,
        1_000,
        now,
        issuer.trusted_issuer(),
    );
    oracle.refresh(now).expect("first signed page");
    let error = oracle
        .refresh(now)
        .expect_err("seq rollback must be rejected");
    assert!(error.contains("rolled back"), "unexpected error: {error}");
    let key = RevocationKey {
        issuer_id: issuer.issuer_id().clone(),
        cert_id: server.certificate.cert_id.clone(),
    };
    assert!(matches!(
        oracle.status_at(&key, now + 2_000),
        RevocationStatus::Unknown { .. }
    ));
}
