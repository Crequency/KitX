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
    handshake_as_client, HandshakeConfig, IdentityAdapter, IdentityAdapterConfig, SystemClock,
    TcpFrameParts, DEFAULT_FRAME_LIMIT,
};
use kitx_remote::{
    IdentityAdapterEnvelopeSigner, IdentityEnvelopeVerifier, NetworkTransport, RemoteClient,
    RemoteTransport,
};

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
