//! M3 R5 补：CLI kitx node --listen 的进程级端到端测试（loopback、真实 SoftwareCrypto 握手）。
//!
//! 走全套 CLI 启动路径：assembly → Node → ephemeral loopback identity → IdentityAdapter →
//! IdentityAdapterEnvelopeSigner / IdentityAdapterTrustCheck → RemoteService → NodeListener →
//! serve_stdio。客户端用相同 issuer seed 复算临时身份信任根，签发自己的同账户设备证书，
//! 握手后发一条签名的 cancel 请求并验证 not_found ack（不需 Grant；成功 Call+Grant 在
//! runtime/node/tests/node_m3_listener.rs 里另有真实 e2e）。

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_identity::{
    issue_device_certificate, AccountId, CertId, DeviceSecretKeys, IssuerId, IssuerSigningKey,
    MemoryRevocationOracle, RevocationOracle,
};
use kitx_network::{
    handshake_as_client, HandshakeConfig, IdentityAdapter, IdentityAdapterConfig, IdentityProvider,
    SystemClock, TcpFrameParts, DEFAULT_FRAME_LIMIT,
};
use kitx_remote::{
    resource_ref_from_json, verify_resource_bytes, CallRequest, IdentityAdapterEnvelopeSigner,
    IdentityEnvelopeVerifier, NetworkTransport, RemoteClient, RemoteTransport,
};
use kitx_standard::json::{parse_json, JsonValue};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// 与 clients/cli/src/identity.rs 的 ephemeral_seed 完全一致（仅测试复算信任根用）。
fn ephemeral_seed(label: &str) -> [u8; 32] {
    let mut seed = [0x5Au8; 32];
    for (index, byte) in label.bytes().enumerate() {
        seed[index % 32] = seed[index % 32].wrapping_mul(31).wrapping_add(byte);
    }
    seed
}

#[test]
fn cli_node_listen_accepts_ephemeral_loopback_handshake_and_signed_cancel() {
    let standard = concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard");
    let state = std::env::temp_dir().join(format!("kitx-cli-listen-e2e-{}", std::process::id()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_kitx"))
        .args(["node", "--listen", "127.0.0.1:0", "--state-dir"])
        .arg(&state)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env("KITX_STANDARD", standard)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn kitx node --listen");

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

    let marker = "[kitx-cli] listener bound on ";
    let addr = loop {
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(line) => {
                if let Some(index) = line.find(marker) {
                    let value = line[index + marker.len()..].trim();
                    if let Ok(addr) = value.parse::<std::net::SocketAddr>() {
                        break addr;
                    }
                }
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("timed out waiting for 'listener bound on' on stderr");
            }
        }
    };

    // 复算 ephemeral loopback identity 的 issuer seed（kitx.local.test / acct-local-test）。
    let now = now_ms();
    let issuer = IssuerSigningKey::from_seed(
        IssuerId::parse("kitx.local.test").expect("issuer id"),
        &ephemeral_seed("node-listen"),
    );
    let trusted = issuer.trusted_issuer();
    let account = AccountId::parse("acct-local-test").expect("account id");
    let keys = DeviceSecretKeys::generate().expect("client keys");
    let cert = issue_device_certificate(
        &issuer,
        CertId::parse("cert-cli-listen-client").expect("cert id"),
        account,
        &keys.public_keys(),
        now - 60_000,
        now + 3_600_000,
    )
    .expect("client device certificate");
    let oracle = Arc::new(MemoryRevocationOracle::new(now));
    let oracle_dyn: Arc<dyn RevocationOracle + Send + Sync> = oracle;
    let adapter = Arc::new(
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
    );

    let crypto = Arc::new(kitx_network::crypto::software::SoftwareCrypto::new());
    let clock = Arc::new(SystemClock);
    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .expect("tcp connect to CLI listener");
    let outcome = handshake_as_client(
        parts.into_connection(),
        adapter.as_ref(),
        crypto,
        clock.clone(),
        &HandshakeConfig::default(),
    )
    .expect("KSH-1 handshake with kitx node --listen");
    let transport = NetworkTransport::start(outcome.session, None, clock);
    let signer = Arc::new(IdentityAdapterEnvelopeSigner::new(adapter.clone()).expect("signer"));
    let transport_dyn: Arc<dyn RemoteTransport> = transport.clone();
    let client = RemoteClient::new(transport_dyn, signer, Arc::new(IdentityEnvelopeVerifier));
    let ack = client
        .cancel("inv-000000000000000000000000AB", 1_000, now)
        .expect("signed cancel round trip over CLI listener");
    assert!(!ack.cancelled);
    assert_eq!(ack.reason, "not_found");

    transport.close();
    // 关 stdin → serve_stdio 返回 → listener.shutdown → 进程退出。
    let _ = child.stdin.take();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                assert!(status.success(), "kitx node exited with {status}");
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    panic!("kitx node did not exit after stdin EOF");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => panic!("try_wait: {error}"),
        }
    }
    let _ = std::fs::remove_dir_all(&state);
}

/// R6/R7：经 CLI kitx node --listen 进程的成功路径——Grant 授权 → RemoteClient.call →
/// 资源下载 → digest 校验。Grant/资源由 test-only flags 注入 CLI 进程（--listen-e2e-grant-peer /
/// --listen-e2e-resource），其余（assembly→ephemeral identity→adapter→listener→serve_stdio）
/// 全部走真实 CLI 启动路径。
#[test]
fn cli_node_listen_successful_granted_call_and_resource_download() {
    let standard = concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard");
    let state = std::env::temp_dir().join(format!(
        "kitx-cli-listen-success-e2e-{}",
        std::process::id()
    ));
    let now = now_ms();
    let issuer = IssuerSigningKey::from_seed(
        IssuerId::parse("kitx.local.test").expect("issuer id"),
        &ephemeral_seed("node-listen"),
    );
    let trusted = issuer.trusted_issuer();
    let account = AccountId::parse("acct-local-test").expect("account id");
    let keys = DeviceSecretKeys::generate().expect("client keys");
    let cert = issue_device_certificate(
        &issuer,
        CertId::parse("cert-cli-listen-success-client").expect("cert id"),
        account,
        &keys.public_keys(),
        now - 60_000,
        now + 3_600_000,
    )
    .expect("client device certificate");
    let oracle = Arc::new(MemoryRevocationOracle::new(now));
    let oracle_dyn: Arc<dyn RevocationOracle + Send + Sync> = oracle;
    let adapter = Arc::new(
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
    );
    let client_node = adapter
        .local_identity()
        .expect("client local identity")
        .view
        .node_id
        .to_text();
    let account_scope = "kitx.local.test/acct-local-test";

    let mut command = Command::new(env!("CARGO_BIN_EXE_kitx"));
    command
        .args(["node", "--listen", "127.0.0.1:0", "--state-dir"])
        .arg(&state)
        .args(["--listen-e2e-grant-peer"])
        .arg(format!("{account_scope}|{client_node}"))
        .args(["--listen-e2e-resource", "kitx-cli-listen-resource-v1"])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env("KITX_STANDARD", standard)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .expect("spawn kitx node --listen (success e2e)");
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
    let mut resource_text: Option<String> = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while addr.is_none() || cli_node.is_none() || resource_text.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let line = match rx.recv_timeout(remaining) {
            Ok(line) => line,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("timed out waiting for CLI listener / e2e resource lines");
            }
        };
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
        if let Some(index) = line.find("[kitx-cli] e2e resource ") {
            resource_text = Some(
                line[index + "[kitx-cli] e2e resource ".len()..]
                    .trim()
                    .to_string(),
            );
        }
    }
    let addr = addr.expect("addr");
    let cli_node = cli_node.expect("cli nodeId");

    let crypto = Arc::new(kitx_network::crypto::software::SoftwareCrypto::new());
    let clock = Arc::new(SystemClock);
    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .expect("tcp connect to CLI listener");
    let outcome = handshake_as_client(
        parts.into_connection(),
        adapter.as_ref(),
        crypto,
        clock.clone(),
        &HandshakeConfig::default(),
    )
    .expect("KSH-1 handshake with CLI listener");
    let transport = NetworkTransport::start(outcome.session, None, clock);
    let signer = Arc::new(IdentityAdapterEnvelopeSigner::new(adapter.clone()).expect("signer"));
    let transport_dyn: Arc<dyn RemoteTransport> = transport.clone();
    let client = RemoteClient::new(transport_dyn, signer, Arc::new(IdentityEnvelopeVerifier));

    let request = CallRequest::new(
        cli_node,
        "kitx.system.info".to_string(),
        1,
        JsonValue::Object(vec![]),
        8_000,
    );
    let result = client
        .call(&request, now)
        .expect("granted system.info call over CLI listener");
    assert!(
        result.is_success(),
        "granted CLI listener call should succeed: {:?}",
        result.error()
    );

    let resource_value =
        parse_json(&resource_text.expect("e2e resource line")).expect("resource json");
    let resource = resource_ref_from_json(&resource_value).expect("ResourceRef from CLI e2e");
    let bytes = client
        .download_resource(&resource, now, 8_000, 64 * 1024)
        .expect("resource download over CLI listener");
    verify_resource_bytes(&resource, &bytes).expect("resource digest verification");
    assert_eq!(bytes, b"kitx-cli-listen-resource-v1");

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
    let _ = std::fs::remove_dir_all(&state);
}
