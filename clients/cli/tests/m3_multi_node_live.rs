//! M3 单机双进程 live：**真实** `kitx node --listen`（NodeListener） + 独立客户端节点（本测试进程）
//! 通过真实 loopback TCP + KSH-1 SoftwareCrypto 握手调用 `kitx.system.info@1`。
//!
//! 这不是 fake transport：
//! - 服务端：真正的 `kitx node --listen 127.0.0.1:0` 子进程（真实 assembly → ephemeral
//!   IdentityAdapter → RemoteService → NodeListener → TCP accept → KSH-1 handshake）；
//! - 客户端：另一个 node 身份（自己的 DeviceSecretKeys/DeviceCertificate/IdentityAdapter），
//!   通过 `TcpFrameParts::connect` 连到子进程 stderr 打印的 bound addr，真实 handshake 后
//!   `NetworkTransport` + `RemoteClient` 发签名 Call；
//! - 测试用 Grant：服务端 CLI 仅以 `--listen-e2e-grant-peer <accountScope>|<clientNodeId>`
//!   注入（ephemeral loopback identity 的 issuer/account 与测试复算一致）；这不是生产后门，
//!   只用于单机 demo。
//!
//! 运行（可看到完整输出；不依赖外部 Cloud/CAP，不需要网络）：
//!   cargo test -j 4 --locked -p kitx-cli --test m3_multi_node_live -- --nocapture --test-threads=1
//! 或 `pwsh -NoProfile -File clients/cli/scripts/m3-multi-node-live.ps1`。
//!
//! 输出包含真实 server/client NodeId、endpoint、sessionId、transcriptDigest、invocationId、
//! result、contractDigest 与 resultDigest（对 output 做 KCJ document_digest）。
//! 说明：本测试**不做 UDP discovery**；自发现 live 由 m3-session 的 m3_discovery_live 覆盖。

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_identity::{
    issue_device_certificate, AccountId, CertId, DeviceKeyMaterial, DeviceSecretKeys, IssuerId,
    IssuerSigningKey, MemoryRevocationOracle, RevocationOracle,
};
use kitx_network::{
    handshake_as_client, HandshakeConfig, IdentityAdapter, IdentityAdapterConfig, IdentityProvider,
    SystemClock, TcpFrameParts, DEFAULT_FRAME_LIMIT,
};
use kitx_remote::{
    CallRequest, IdentityAdapterEnvelopeSigner, IdentityEnvelopeVerifier, NetworkTransport,
    RemoteClient, RemoteTransport,
};
use kitx_standard::json::{to_json_string, JsonValue};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// 与 clients/cli/src/identity.rs 的 ephemeral_seed 完全一致（只用于测试复算 ephemeral issuer 信任根）。
fn ephemeral_seed(label: &str) -> [u8; 32] {
    let mut seed = [0x5Au8; 32];
    for (index, byte) in label.bytes().enumerate() {
        seed[index % 32] = seed[index % 32].wrapping_mul(31).wrapping_add(byte);
    }
    seed
}

/// 1) spawn `kitx node --listen 127.0.0.1:0`（真正的第二进程）；
/// 2) 用另一个设备身份（独立 DeviceCertificate / IdentityAdapter）做真实 TCP KSH-1 握手；
/// 3) RemoteClient 调 `kitx.system.info@1` 并输出 invocationId / result / digest。
#[test]
fn m3_two_process_live_system_info_call() {
    let standard = concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard");
    let now = now_ms();

    // ---- 客户端节点：同一 ephemeral loopback issuer 下的独立 DeviceCertificate ----
    let issuer = IssuerSigningKey::from_seed(
        IssuerId::parse("kitx.local.test").expect("ephemeral issuer id"),
        &ephemeral_seed("node-listen"),
    );
    let trusted = issuer.trusted_issuer();
    let account = AccountId::parse("acct-local-test").expect("ephemeral account id");
    let keys = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x33u8; 64]));
    let cert = issue_device_certificate(
        &issuer,
        CertId::parse(&format!("cert-m3-live-client-{}", std::process::id()))
            .expect("client cert id"),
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

    // ---- 服务端进程：真实 CLI 启动路径；Grant 仅通过 test-only flag 注入 ----
    let state_dir = std::env::temp_dir().join(format!(
        "kitx-m3-live-multi-node-{}-{}",
        std::process::id(),
        now
    ));
    let mut command = Command::new(env!("CARGO_BIN_EXE_kitx"));
    command
        .args(["node", "--listen", "127.0.0.1:0", "--state-dir"])
        .arg(&state_dir)
        .args(["--listen-e2e-grant-peer"])
        .arg(format!("{account_scope}|{client_node}"))
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env("KITX_STANDARD", standard)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn kitx node --listen");
    let server_pid = child.id();

    let stderr = child.stderr.take().expect("child stderr");
    let (line_tx, line_rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines() {
            match line {
                Ok(text) => {
                    if line_tx.send(text).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let mut addr: Option<SocketAddr> = None;
    let mut server_node: Option<String> = None;
    let mut seen: Vec<String> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while addr.is_none() || server_node.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let line = match line_rx.recv_timeout(remaining) {
            Ok(line) => line,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&state_dir);
                panic!(
                    "timed out waiting for CLI listener/nodeId; stderr so far:\n{}",
                    seen.join("\n")
                );
            }
        };
        seen.push(line.clone());
        if let Some(index) = line.find("[kitx-cli] listener bound on ") {
            let value = line[index + "[kitx-cli] listener bound on ".len()..].trim();
            if let Ok(parsed) = value.parse::<SocketAddr>() {
                addr = Some(parsed);
            }
        }
        if let Some(index) = line.find("nodeId=") {
            let value = line[index + "nodeId=".len()..]
                .split_whitespace()
                .next()
                .unwrap_or("");
            if !value.is_empty() {
                server_node = Some(value.to_string());
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            let _ = std::fs::remove_dir_all(&state_dir);
            panic!(
                "kitx node exited before becoming ready: {status}; stderr so far:\n{}",
                seen.join("\n")
            );
        }
    }
    let addr = addr.expect("listener bound address");
    let server_node = server_node.expect("server nodeId from CLI stderr");
    assert_ne!(
        server_node, client_node,
        "server and client must be two distinct node identities"
    );
    println!("[m3 live] server pid={server_pid} nodeId={server_node} endpoint={addr}");
    println!("[m3 live] client nodeId={client_node}");
    println!(
        "[m3 live] peer {server_node} endpoint={addr} (static endpoint from listener stderr; no UDP discovery here)"
    );

    // ---- 真实 TCP：TcpFrameParts → KSH-1 SoftwareCrypto 握手 → NetworkTransport → RemoteClient ----
    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .expect("tcp connect to CLI listener");
    let crypto = Arc::new(kitx_network::crypto::software::SoftwareCrypto::new());
    let clock = Arc::new(SystemClock);
    let outcome = handshake_as_client(
        parts.into_connection(),
        adapter.as_ref(),
        crypto,
        clock.clone(),
        &HandshakeConfig::default(),
    )
    .expect("KSH-1 handshake with kitx node --listen");
    let handshake_session_id = outcome.info().session_id.to_string();
    let handshake_transcript_digest = outcome.info().transcript_digest_text();
    assert_eq!(outcome.info().peer.node_id.to_text(), server_node);
    let transport = NetworkTransport::start(outcome.session, None, clock);
    let signer = Arc::new(IdentityAdapterEnvelopeSigner::new(adapter.clone()).expect("signer"));
    let transport_dyn: Arc<dyn RemoteTransport> = transport.clone();
    let client = RemoteClient::new(transport_dyn, signer, Arc::new(IdentityEnvelopeVerifier));
    println!(
        "[m3 live] KSH-1 handshake OK sessionId={handshake_session_id} transcriptDigest={handshake_transcript_digest}"
    );

    // ---- 远程调用：真实签名信封 → CLI NodeListener → RemoteService → Kernel system.info ----
    let call_now = now_ms();
    let request = CallRequest::new(
        server_node.clone(),
        "kitx.system.info".to_string(),
        1,
        JsonValue::Object(vec![]),
        8_000,
    );
    let result = client
        .call(&request, call_now)
        .expect("granted system.info call over CLI listener");
    assert!(
        result.is_success(),
        "remote system.info call should succeed: {:?}",
        result.error()
    );
    assert_eq!(result.from_node, server_node);
    assert_eq!(result.to_node, client_node);
    let output = result.output().expect("system.info output");
    let os = output
        .lookup("os")
        .and_then(|value| value.as_str())
        .expect("system.info output.os");
    let arch = output
        .lookup("arch")
        .and_then(|value| value.as_str())
        .expect("system.info output.arch");
    assert!(!os.is_empty() && !arch.is_empty());
    let output_digest = kitx_standard::kcj::document_digest(output).expect("output digest");
    let contract_digest = result
        .result
        .lookup("binding")
        .and_then(|binding| binding.lookup("contractDigest"))
        .and_then(|value| value.as_str())
        .unwrap_or("<missing>");
    assert_ne!(
        contract_digest, "<missing>",
        "invocation result should carry contractDigest"
    );

    println!("[m3 live] remote call kitx.system.info@1 OK");
    println!("[m3 live] invocationId={}", result.invocation_id);
    println!("[m3 live] requestId={}", result.request_id);
    println!(
        "[m3 live] status={} contractDigest={contract_digest}",
        result.status().unwrap_or("<none>")
    );
    println!("[m3 live] resultDigest={output_digest}");
    println!("[m3 live] output={}", to_json_string(output));
    println!("[m3 live] transcriptDigest={}", result.transcript_digest);
    assert_eq!(result.transcript_digest, handshake_transcript_digest);
    assert_eq!(result.session_id, handshake_session_id);
    assert!(
        result.invocation_id.starts_with("inv-") && result.invocation_id.len() == 30,
        "real invocation id shape: {}",
        result.invocation_id
    );

    // ---- 收尾：关传输、stdin EOF → CLI 正常退出 ----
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
                    let _ = child.wait();
                    panic!("kitx node did not exit after stdin EOF");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => panic!("try_wait: {error}"),
        }
    }
    if std::env::var_os("KITX_M3_LIVE_KEEP_STATE").is_none() {
        let _ = std::fs::remove_dir_all(&state_dir);
    }
}
