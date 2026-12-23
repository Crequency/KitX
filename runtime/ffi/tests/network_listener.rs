//! WP2：FFI Node 的真实 TCP listener 验收（KSH-1 + RemoteService + Grant）。
//!
//! 这是**真实 TCP socket + 真实 KSH-1 握手/签名调用**的自动化用例；不是 in-memory 假传输。
//! 服务端身份是 test-only ephemeral（确定性 issuer seed，仅 `test-support` 构建）；客户端用同一
//! issuer seed 签发另一台设备证书。LAN 跨主机证据仍需用 `harness/` 的 C dlopen harness +
//! identity bundle 实跑，in-test loopback 不能冒充 LAN。
#![cfg(feature = "test-support")]

use std::net::SocketAddr;
use std::ptr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kitx_identity::{
    issue_device_certificate, AccountId, CertId, DeviceSecretKeys, IssuerId, IssuerSigningKey,
    MemoryRevocationOracle, RevocationOracle,
};
use kitx_network::{
    handshake_as_client, Clock, HandshakeConfig, IdentityAdapter, IdentityAdapterConfig,
    IdentityProvider, SystemClock, TcpFrameParts, DEFAULT_FRAME_LIMIT,
};
use kitx_node_ffi::{
    kitx_node_create, kitx_node_destroy, kitx_node_network_start, kitx_node_network_status,
    kitx_node_network_stop, kitx_node_shutdown, kitx_node_start, KitxNodeHandle, KitxSlice,
};
use kitx_remote::{
    CallRequest, IdentityAdapterEnvelopeSigner, IdentityEnvelopeVerifier, NetworkTransport,
    RemoteClient, RemoteTransport,
};
use kitx_standard::json::{parse_json, JsonValue};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn empty_slice() -> KitxSlice {
    KitxSlice {
        ptr: ptr::null(),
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

fn ephemeral_seed(label: &str) -> [u8; 32] {
    let mut seed = [0x5Au8; 32];
    for (index, byte) in label.bytes().enumerate() {
        seed[index % 32] = seed[index % 32].wrapping_mul(31).wrapping_add(byte);
    }
    seed
}

fn client_identity(label: &str, now: i64) -> Arc<IdentityAdapter> {
    let issuer = IssuerSigningKey::from_seed(
        IssuerId::parse("kitx.local.test").expect("issuer"),
        &ephemeral_seed(label),
    );
    let trusted = issuer.trusted_issuer();
    let keys = DeviceSecretKeys::generate().expect("client keys");
    let cert = issue_device_certificate(
        &issuer,
        CertId::parse(&format!("cert-ffi-client-{}", std::process::id())).expect("cert id"),
        AccountId::parse("acct-local-test").expect("account"),
        &keys.public_keys(),
        now - 60_000,
        now + 3_600_000,
    )
    .expect("client certificate");
    let oracle = Arc::new(MemoryRevocationOracle::new(now));
    let oracle_dyn: Arc<dyn RevocationOracle + Send + Sync> = oracle;
    Arc::new(
        IdentityAdapter::new(
            keys,
            cert,
            IdentityAdapterConfig {
                trusted_issuer: trusted,
                clock_skew_ms: 5_000,
                max_revocation_age_ms: 300_000,
            },
            oracle_dyn,
            now,
        )
        .expect("client identity adapter"),
    )
}

struct FfiNode {
    handle: *mut KitxNodeHandle,
}

impl FfiNode {
    unsafe fn create(config: &str) -> Self {
        let mut handle: *mut KitxNodeHandle = ptr::null_mut();
        let mut error = empty_slice();
        let code = kitx_node_create(
            config.as_ptr(),
            config.len(),
            &mut handle as *mut *mut KitxNodeHandle,
            &mut error as *mut KitxSlice,
        );
        assert_eq!(
            code,
            0,
            "create failed: {}",
            String::from_utf8_lossy(&slice_bytes(&error))
        );
        let node = Self { handle };
        let start_code = kitx_node_start(handle, &mut error as *mut KitxSlice);
        assert_eq!(
            start_code,
            0,
            "start failed: {}",
            String::from_utf8_lossy(&slice_bytes(&error))
        );
        node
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
            self.handle = ptr::null_mut();
        }
    }
}

#[test]
fn ffi_node_listener_accepts_real_tcp_remote_system_info() {
    let label = "wp2-ffi-lan-e2e";
    let now = now_ms();
    let client = client_identity(label, now);
    let client_node = client
        .local_identity()
        .expect("client local identity")
        .view
        .node_id
        .to_text();

    let node = unsafe { FfiNode::create(r#"{"testSupport":true}"#) };
    let grant = format!(
        r#"{{"grantId":"grant-wp2-listen","subject":{{"kind":"device","id":"{}","accountId":"kitx.local.test/acct-local-test","deviceId":"{}"}},"capabilities":["kitx.system.info@1"],"resources":[],"constraints":{{"maxCalls":2}}}}"#,
        client_node, client_node
    );
    let network_config = format!(
        r#"{{"bind":"127.0.0.1:0","ephemeralLabel":"{}","peerPolicy":"sameAccountOnly","grants":[{}]}}"#,
        label, grant
    );
    let mut status = empty_slice();
    let mut error = empty_slice();
    let code = unsafe {
        kitx_node_network_start(
            node.handle,
            network_config.as_ptr(),
            network_config.len(),
            &mut status as *mut KitxSlice,
            &mut error as *mut KitxSlice,
        )
    };
    assert_eq!(
        code,
        0,
        "network_start failed: {}",
        String::from_utf8_lossy(&unsafe { slice_bytes(&error) })
    );
    let status_value = unsafe { read_json(&status) };
    let addr: SocketAddr = field_text(&status_value, "localAddr")
        .parse()
        .expect("local addr");
    let server_node = field_text(&status_value, "nodeId");
    assert!(!server_node.is_empty());

    let crypto = Arc::new(kitx_network::crypto::software::SoftwareCrypto::new());
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .expect("TCP connect to FFI listener");
    let outcome = handshake_as_client(
        parts.into_connection(),
        client.as_ref(),
        crypto,
        Arc::clone(&clock),
        &HandshakeConfig::default(),
    )
    .expect("KSH-1 handshake with FFI listener");
    let transport = NetworkTransport::start(outcome.session, None, clock);
    let signer = Arc::new(IdentityAdapterEnvelopeSigner::new(Arc::clone(&client)).expect("signer"));
    let transport_dyn: Arc<dyn RemoteTransport> = transport.clone();
    let remote = RemoteClient::new(transport_dyn, signer, Arc::new(IdentityEnvelopeVerifier));
    let request = CallRequest::new(
        server_node,
        "kitx.system.info".to_string(),
        1,
        JsonValue::Object(vec![]),
        8_000,
    );
    let result = remote
        .call(&request, now_ms())
        .expect("remote system.info call");
    assert!(
        result.is_success(),
        "remote call failed: {:?}",
        result.error()
    );
    transport.close();

    let mut stopped = empty_slice();
    let mut stop_error = empty_slice();
    let stop_code = unsafe {
        kitx_node_network_stop(
            node.handle,
            2_000,
            &mut stopped as *mut KitxSlice,
            &mut stop_error as *mut KitxSlice,
        )
    };
    assert_eq!(
        stop_code,
        0,
        "network_stop failed: {}",
        String::from_utf8_lossy(&unsafe { slice_bytes(&stop_error) })
    );
    let stopped_value = unsafe { read_json(&stopped) };
    assert_eq!(
        stopped_value.lookup("running").and_then(JsonValue::as_bool),
        Some(false)
    );

    let mut again = empty_slice();
    let mut again_error = empty_slice();
    let status_code = unsafe {
        kitx_node_network_status(
            node.handle,
            &mut again as *mut KitxSlice,
            &mut again_error as *mut KitxSlice,
        )
    };
    assert_eq!(status_code, 0);
    let again_value = unsafe { read_json(&again) };
    assert_eq!(
        again_value.lookup("running").and_then(JsonValue::as_bool),
        Some(false)
    );
}

/// WP3：FFI Node 的 SimulatedCamera 产出的 ResourceRef 必须能在同一个 KSH-1 会话中
/// 真正 download → bytes → verify_resource_bytes(digest/size)；2 次 maxCalls 后第 3 次被 Governance 拒绝。
#[test]
fn ffi_node_listener_capture_resource_download_digest_and_max_calls() {
    let label = "wp3-ffi-resource-e2e";
    let now = now_ms();
    let client = client_identity(label, now);
    let client_node = client
        .local_identity()
        .expect("client local identity")
        .view
        .node_id
        .to_text();
    let node = unsafe { FfiNode::create(r#"{"testSupport":true}"#) };

    let expires_at = now + 1_800_000;
    let subject_json = format!(
        r#"{{"kind":"device","id":"{client_node}","accountId":"kitx.local.test/acct-local-test","deviceId":"{client_node}"}}"#
    );
    let camera_constraints = format!(r#"{{"maxCalls":2,"expiresAt":{expires_at}}}"#);
    let read_constraints = format!(r#"{{"maxCalls":50,"expiresAt":{expires_at}}}"#);
    let camera_grant = format!(
        r#"{{"grantId":"grant-wp3-camera","subject":{subject_json},"capabilities":["kitx.camera.capture@1"],"resources":["device:camera"],"constraints":{camera_constraints}}}"#
    );
    let read_grant = format!(
        r#"{{"grantId":"grant-wp3-read","subject":{subject_json},"capabilities":["kitx.tmpfs.read@1"],"resources":["resource:acct-photo"],"constraints":{read_constraints}}}"#
    );
    let network_config = format!(
        r#"{{"bind":"127.0.0.1:0","ephemeralLabel":"{label}","peerPolicy":"sameAccountOnly","grants":[{camera_grant},{read_grant}]}}"#
    );

    let mut status = empty_slice();
    let mut error = empty_slice();
    let code = unsafe {
        kitx_node_network_start(
            node.handle,
            network_config.as_ptr(),
            network_config.len(),
            &mut status as *mut KitxSlice,
            &mut error as *mut KitxSlice,
        )
    };
    assert_eq!(
        code,
        0,
        "network_start failed: {}",
        String::from_utf8_lossy(&unsafe { slice_bytes(&error) })
    );
    let status_value = unsafe { read_json(&status) };
    let addr: SocketAddr = field_text(&status_value, "localAddr")
        .parse()
        .expect("local addr");
    let server_node = field_text(&status_value, "nodeId");
    assert!(!server_node.is_empty());

    let crypto = Arc::new(kitx_network::crypto::software::SoftwareCrypto::new());
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .expect("TCP connect to FFI listener");
    let outcome = handshake_as_client(
        parts.into_connection(),
        client.as_ref(),
        crypto,
        Arc::clone(&clock),
        &HandshakeConfig::default(),
    )
    .expect("KSH-1 handshake with FFI listener");
    let transport = NetworkTransport::start(outcome.session, None, clock);
    let signer = Arc::new(IdentityAdapterEnvelopeSigner::new(Arc::clone(&client)).expect("signer"));
    let transport_dyn: Arc<dyn RemoteTransport> = transport.clone();
    let remote = RemoteClient::new(transport_dyn, signer, Arc::new(IdentityEnvelopeVerifier));

    let mut digests: Vec<String> = Vec::new();
    for attempt in 0..2 {
        let request = CallRequest::new(
            server_node.clone(),
            "kitx.camera.capture".to_string(),
            1,
            JsonValue::Object(vec![]),
            8_000,
        );
        let result = remote
            .call(&request, now_ms())
            .expect("remote camera capture call");
        assert!(
            result.is_success(),
            "capture attempt {attempt} failed: {:?}",
            result.error()
        );
        let photo = result
            .output()
            .and_then(|output| output.lookup("photo"))
            .expect("capture output has photo ResourceRef");
        let reference = kitx_remote::resource_ref_from_json(photo).expect("valid ResourceRef");
        assert!(reference.immutable);
        assert_eq!(reference.media_type, "image/png");
        assert_eq!(reference.owner.account, "acct-photo");

        let bytes = remote
            .download_resource(&reference, now_ms(), 8_000, 64 * 1024)
            .expect("download resource bytes through same KSH-1 session");
        kitx_remote::verify_resource_bytes(&reference, &bytes)
            .expect("downloaded bytes match ResourceRef digest/size");
        assert_eq!(bytes.len() as u64, reference.size);
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        digests.push(reference.digest);
    }
    assert_eq!(digests.len(), 2);
    assert_ne!(
        digests[0], digests[1],
        "two captures should be distinct revisions"
    );

    let third_request = CallRequest::new(
        server_node,
        "kitx.camera.capture".to_string(),
        1,
        JsonValue::Object(vec![]),
        8_000,
    );
    let third = remote
        .call(&third_request, now_ms())
        .expect("third camera call gets a result frame");
    assert!(!third.is_success());
    assert_eq!(third.error_code(), Some("permission.denied"));
    let reason = third
        .error()
        .and_then(|error| error.lookup("details"))
        .and_then(|details| details.lookup("reason"))
        .and_then(JsonValue::as_str);
    assert_eq!(
        reason,
        Some("quota_exceeded"),
        "third call should hit maxCalls=2"
    );

    transport.close();
    let mut stopped = empty_slice();
    let mut stop_error = empty_slice();
    let stop_code = unsafe {
        kitx_node_network_stop(
            node.handle,
            2_000,
            &mut stopped as *mut KitxSlice,
            &mut stop_error as *mut KitxSlice,
        )
    };
    assert_eq!(
        stop_code,
        0,
        "network_stop failed: {}",
        String::from_utf8_lossy(&unsafe { slice_bytes(&stop_error) })
    );
}
