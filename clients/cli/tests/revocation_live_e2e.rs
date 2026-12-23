//! R9 live：真实 TLS CAP（Ed25519）→ CAP 签发真实设备证书 → CLI kitx node --listen
//! --identity-file --revocations-url https --tls-ca → 真实成功 system.info 调用（Grant）→
//! CAP revoke 客户端设备 → HttpRevocationSource 刷新 → 既有会话下一次 call 被拒 permission.revoked。
//!
//! env：KITX_REVOCATION_E2E_BASE_URL（https://...）、KITX_REVOCATION_E2E_CA_FILE（tls-cert.pem）。
//! 未设 BASE_URL → skip。配套脚本：clients/cli/scripts/revocation-live-e2e.ps1。

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_account::{HttpRequest, HttpTransport, StdHttpTransport};
use kitx_identity::{
    AccountId, DeviceCertificate, DeviceKeyMaterial, DeviceRegistrationProof, DeviceSecretKeys,
    Ed25519PublicKey, IssuerId, MemoryRevocationOracle, RevocationOracle, TrustedIssuer,
};
use kitx_network::{
    handshake_as_client, HandshakeConfig, IdentityAdapter, IdentityAdapterConfig, SystemClock,
    TcpFrameParts, DEFAULT_FRAME_LIMIT,
};
use kitx_remote::{
    CallRequest, IdentityAdapterEnvelopeSigner, IdentityEnvelopeVerifier, NetworkTransport,
    RemoteClient, RemoteTransport,
};
use kitx_standard::json::{parse_json, to_json_string, JsonValue, Number};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn object(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn text(value: &str) -> JsonValue {
    JsonValue::String(value.to_string())
}

fn number(value: i64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn http_json(
    transport: &mut StdHttpTransport,
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<&JsonValue>,
) -> Result<JsonValue, String> {
    let mut headers: Vec<(String, String)> =
        vec![("Accept".to_string(), "application/json".to_string())];
    if let Some(token) = token {
        headers.push(("Authorization".to_string(), format!("Bearer {token}")));
    }
    let body_bytes = match body {
        Some(value) => {
            headers.push(("Content-Type".to_string(), "application/json".to_string()));
            to_json_string(value).into_bytes()
        }
        None => Vec::new(),
    };
    let response = transport
        .send(HttpRequest {
            method: method.to_string(),
            url: url.to_string(),
            headers,
            body: body_bytes,
        })
        .map_err(|error| error.message)?;
    let body_text = String::from_utf8_lossy(&response.body).to_string();
    if response.status >= 400 {
        return Err(format!(
            "{method} {url} -> HTTP {}: {body_text}",
            response.status
        ));
    }
    parse_json(&body_text)
        .map_err(|error| format!("{method} {url}: invalid JSON: {error}: {body_text}"))
}

/// Challenge → Ed25519 DeviceRegistrationProof → register → CAP-issued certificate JSON。
fn register_device(
    transport: &mut StdHttpTransport,
    base: &str,
    token: &str,
    keys: &DeviceSecretKeys,
    display_name: &str,
) -> JsonValue {
    let challenge_json = http_json(
        transport,
        "POST",
        &format!("{base}/v1/devices/challenge"),
        Some(token),
        None,
    )
    .expect("POST /v1/devices/challenge");
    let challenge = challenge_json
        .lookup("challenge")
        .and_then(JsonValue::as_str)
        .expect("challenge field")
        .to_string();
    let proof =
        DeviceRegistrationProof::create(keys, challenge.as_bytes()).expect("registration proof");
    let public = keys.public_keys();
    let body = object(vec![
        ("nodeId", text(proof.node_id.as_str())),
        ("signingPublicKey", text(&public.signing.to_base64url())),
        (
            "keyAgreementPublicKey",
            text(&public.agreement.to_base64url()),
        ),
        ("displayName", text(display_name)),
        ("platform", text("revocation-live-e2e")),
        ("challenge", text(&challenge)),
        ("proofSignature", text(&proof.signature.to_base64url())),
        ("requestedTtlMs", JsonValue::Null),
    ]);
    let registered = http_json(
        transport,
        "POST",
        &format!("{base}/v1/devices/register"),
        Some(token),
        Some(&body),
    )
    .expect("POST /v1/devices/register");
    registered
        .lookup("certificate")
        .cloned()
        .expect("register response has certificate")
}

#[test]
fn real_cap_revocation_of_client_is_rejected_by_cli_node_listener() {
    let Ok(base_url) = std::env::var("KITX_REVOCATION_E2E_BASE_URL") else {
        eprintln!("skip revocation_live_e2e: KITX_REVOCATION_E2E_BASE_URL not set (use clients/cli/scripts/revocation-live-e2e.ps1)");
        return;
    };
    let ca_file = std::env::var("KITX_REVOCATION_E2E_CA_FILE").expect(
        "KITX_REVOCATION_E2E_CA_FILE must be set with KITX_REVOCATION_E2E_BASE_URL (PEM CA)",
    );
    let base = base_url.trim_end_matches('/').to_string();
    assert!(
        base.starts_with("https://"),
        "live revocation e2e uses https CAP: {base}"
    );

    let now = now_ms();
    let mut cap_transport = StdHttpTransport::default()
        .with_tls_ca_pem_file(&ca_file)
        .expect("load revocation E2E CA");

    // ---- 真 CAP：issuer pin / account / 两设备注册（server=CLI node, client=test peer）----
    let issuer_json = http_json(
        &mut cap_transport,
        "GET",
        &format!("{base}/v1/issuer"),
        None,
        None,
    )
    .expect("GET /v1/issuer");
    let issuer_id = issuer_json
        .lookup("issuerId")
        .and_then(JsonValue::as_str)
        .expect("issuerId")
        .to_string();
    let issuer_root_text = issuer_json
        .lookup("rootPublicKey")
        .and_then(JsonValue::as_str)
        .expect("rootPublicKey")
        .to_string();
    let trusted = TrustedIssuer::new(
        IssuerId::parse(&issuer_id).expect("issuerId parse"),
        Ed25519PublicKey::from_base64url(&issuer_root_text).expect("rootPublicKey"),
    );

    let millis = now_ms();
    let login = format!("revocation-live-{millis}@example.test");
    let password = "correct horse battery staple";
    let created = http_json(
        &mut cap_transport,
        "POST",
        &format!("{base}/v1/accounts"),
        None,
        Some(&object(vec![
            ("loginId", text(&login)),
            ("password", text(password)),
            ("displayName", text("KitX revocation live E2E")),
        ])),
    )
    .expect("POST /v1/accounts");
    let account_id = created
        .lookup("account")
        .and_then(|account| account.lookup("accountId"))
        .and_then(JsonValue::as_str)
        .expect("accountId")
        .to_string();
    let access_token = created
        .lookup("tokens")
        .and_then(|tokens| tokens.lookup("accessToken"))
        .and_then(JsonValue::as_str)
        .expect("accessToken")
        .to_string();
    let account_scope = format!("{issuer_id}/{account_id}");

    // server device：CLI --identity-file 使用（其 keyMaterial 会写临时 bundle）。
    let server_keys =
        DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x61u8; 64]));
    let server_node = server_keys.node_id().as_str().to_string();
    let server_certificate = register_device(
        &mut cap_transport,
        &base,
        &access_token,
        &server_keys,
        "Revocation Live Server",
    );
    let server_material = server_keys.to_key_material();
    let server_material_b64 = kitx_network::b64::encode(server_material.as_bytes());

    // client device：测试内 IdentityAdapter（真实 CAP 签发证书）。
    let client_keys =
        DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x62u8; 64]));
    let client_node = client_keys.node_id().as_str().to_string();
    let client_certificate_json = register_device(
        &mut cap_transport,
        &base,
        &access_token,
        &client_keys,
        "Revocation Live Client",
    );
    let client_certificate =
        DeviceCertificate::from_json_slice(to_json_string(&client_certificate_json).as_bytes())
            .expect("parse client CAP certificate");

    let client_oracle = Arc::new(MemoryRevocationOracle::new(now));
    let client_oracle_dyn: Arc<dyn RevocationOracle + Send + Sync> = client_oracle;
    let client_adapter = Arc::new(
        IdentityAdapter::new(
            client_keys,
            client_certificate,
            IdentityAdapterConfig {
                trusted_issuer: trusted.clone(),
                clock_skew_ms: 5_000,
                max_revocation_age_ms: 300_000,
            },
            client_oracle_dyn,
            now,
        )
        .expect("client identity adapter"),
    );

    // ---- identity bundle（CLI identity.rs 的格式）+ 临时路径 ----
    let temp_root =
        std::env::temp_dir().join(format!("kitx-revocation-live-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_root);
    std::fs::create_dir_all(&temp_root).expect("create temp root");
    let identity_path = temp_root.join("server.identity.json");
    let state_dir = temp_root.join("state");
    let identity_bundle = object(vec![
        ("issuerId", text(&issuer_id)),
        ("issuerRootPublicKey", text(&issuer_root_text)),
        ("keyMaterial", text(&server_material_b64)),
        ("certificate", server_certificate.clone()),
        ("clockSkewMs", number(5_000)),
        ("maxRevocationAgeMs", number(300_000)),
    ]);
    std::fs::write(&identity_path, to_json_string(&identity_bundle))
        .expect("write identity bundle");

    // ---- 启动真实 CLI node --listen（identity-file + https revocations + tls-ca + grant peer）----
    let mut command = Command::new(env!("CARGO_BIN_EXE_kitx"));
    command
        .args(["node", "--listen", "127.0.0.1:0", "--state-dir"])
        .arg(&state_dir)
        .args(["--identity-file"])
        .arg(&identity_path)
        .args(["--revocations-url", &base, "--tls-ca", &ca_file])
        .args(["--revocations-interval-ms", "500"])
        .args(["--listen-e2e-grant-peer"])
        .arg(format!("{account_scope}|{client_node}"))
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env(
            "KITX_STANDARD",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .expect("spawn CLI kitx node --listen (CAP identity)");
    let stderr = child.stderr.take().expect("child stderr");
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines() {
            match line {
                Ok(text) => {
                    if tx.send(text).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let mut addr: Option<std::net::SocketAddr> = None;
    let mut cli_node: Option<String> = None;
    let mut tls_lines: Vec<String> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while addr.is_none() || cli_node.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let line = match rx.recv_timeout(remaining) {
            Ok(line) => line,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "timed out waiting for CLI listener (last stderr: {:?})",
                    tls_lines.iter().rev().take(10).collect::<Vec<_>>()
                );
            }
        };
        tls_lines.push(line.clone());
        if let Some(index) = line.find("[kitx-cli] listener bound on ") {
            let value = line[index + "[kitx-cli] listener bound on ".len()..].trim();
            if let Ok(parsed) = value.parse::<std::net::SocketAddr>() {
                addr = Some(parsed);
            }
        }
        if let Some(index) = line.find("nodeId=") {
            let value = line[index + "nodeId=".len()..]
                .split_whitespace()
                .next()
                .unwrap_or("");
            if !value.is_empty() {
                cli_node = Some(value.to_string());
            }
        }
    }
    let addr = addr.expect("listener address");
    let cli_node = cli_node.expect("CLI nodeId");
    assert_eq!(
        cli_node, server_node,
        "CLI nodeId must equal identity-file device nodeId"
    );

    // ---- 真实握手 + 成功调用（Grant 由 --listen-e2e-grant-peer 下发）----
    let crypto = Arc::new(kitx_network::crypto::software::SoftwareCrypto::new());
    let clock = Arc::new(SystemClock);
    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .expect("tcp connect to CLI listener");
    let outcome = handshake_as_client(
        parts.into_connection(),
        client_adapter.as_ref(),
        crypto,
        clock.clone(),
        &HandshakeConfig::default(),
    )
    .expect("KSH-1 handshake with real CAP-issued identities");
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
        cli_node.clone(),
        "kitx.system.info".to_string(),
        1,
        JsonValue::Object(vec![]),
        8_000,
    );
    let before = remote
        .call(&request, now_ms())
        .expect("call before CAP revoke");
    assert!(
        before.is_success(),
        "granted system.info call before CAP revoke should succeed: {:?}",
        before.error()
    );

    // ---- 真实 CAP 撤销 client device（Ed25519-signed revocation list 由 CAP 生成）----
    let revoked_response = http_json(
        &mut cap_transport,
        "POST",
        &format!("{base}/v1/devices/{client_node}/revoke"),
        Some(&access_token),
        Some(&object(vec![("reason", text("revocation-live-e2e"))])),
    )
    .expect("POST /v1/devices/{nodeId}/revoke");
    assert!(
        revoked_response
            .lookup("nodeId")
            .and_then(JsonValue::as_str)
            == Some(client_node.as_str())
            || revoked_response.lookup("revocationSeq").is_some(),
        "revoke response unexpected: {revoked_response:?}"
    );

    // ---- 等 CLI 的 HttpRevocationSource 刷新（--revocations-interval-ms 500）→ 下一 call 应被拒 ----
    let poll_deadline = Instant::now() + Duration::from_secs(20);
    let mut denied = false;
    let mut attempts = 0u32;
    while Instant::now() < poll_deadline {
        attempts += 1;
        let result = remote
            .call(&request, now_ms())
            .expect("call during revocation refresh poll");
        if !result.is_success() {
            assert_eq!(
                result.error_code(),
                Some("permission.revoked"),
                "expected permission.revoked after real CAP revoke: {:?}",
                result.error()
            );
            denied = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(
        denied,
        "CLI listener did not deny in-session call after real CAP revocation within 20s (attempts={attempts})"
    );
    eprintln!("revocation_live_e2e: baseline call OK; after CAP revoke denied=permission.revoked attempts={attempts}");

    // ---- 收尾：关会话/关 stdin → CLI exit；清理临时文件 ----
    transport.close();
    let _ = child.stdin.take();
    let exit_deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                assert!(status.success(), "kitx node exited with {status}");
                break;
            }
            Ok(None) => {
                if Instant::now() >= exit_deadline {
                    let _ = child.kill();
                    panic!("kitx node did not exit after stdin EOF");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => panic!("try_wait: {error}"),
        }
    }
    let _ = std::fs::remove_dir_all(&temp_root);
}
