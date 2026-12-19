//! M3 单机双进程 integrated live：**真实 UDP 自发现 → discovered endpoint → 真 TCP KSH-1 →
//! RemoteClient `kitx.system.info@1`**。
//!
//! 与 `m3_multi_node_live.rs` 的区别：那条只验证静态 endpoint 的远程调用；本测试的拨号地址
//! **只来自** `DiscoveryRunner::snapshot()` 的 `PeerSnapshot.endpoints`，不读 listener stderr
//! 的 endpoint。
//!
//! 链路：
//! 1. 服务端：真实 CLI 子进程 `kitx node --listen 127.0.0.1:0 --listen-e2e-grant-peer ... --discover
//!    --discover-bind 127.0.0.1:<serverUdp> --discover-peer 127.0.0.1:<clientUdp> ...`；
//! 2. 客户端：本测试进程是第二个 node 身份（独立 DeviceCertificate / IdentityAdapter），
//!    用 m3-session 的 `spawn_discovery_runner` 绑真实 UDP socket（被动模式，advertised_endpoints=[]）；
//!    服务端的签名 Announce 经 UDP 送到 clientUdp → 轮询 `runner.snapshot()` 直到出现 server NodeId；
//! 3. 断言 snapshot.trust == "discovered"（握手前），取 `endpoints[0]` → `TcpFrameParts::connect` →
//!    `handshake_as_client` → `NetworkTransport` → `RemoteClient.call("kitx.system.info",1)`；
//! 4. 断言 success / output.os+arch / binding.contractDigest / invocationId / transcriptDigest；
//! 5. 握手成功后 `runner.mark_session_verified(&peer_identity, now)`，snapshot trust 不再是 discovered。
//!
//! 运行：
//!   cargo test -j 4 --locked -p kitx-cli --test m3_discovery_remote_live -- --nocapture --test-threads=1
//! 或 `pwsh -NoProfile -File clients/cli/scripts/m3-discovery-remote-live.ps1`。
//! 仅单机 loopback（真实 UDP + TCP loopback）；不是真 LAN/两机验收。

use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, UdpSocket};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_identity::{
    issue_device_certificate, AccountId, CertId, DeviceKeyMaterial, DeviceSecretKeys, IssuerId,
    IssuerSigningKey, MemoryRevocationOracle, RevocationOracle,
};
use kitx_network::discovery::runner::{
    spawn_discovery_runner, DiscoveryNotice, DiscoveryRunnerConfig,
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

fn fresh_udp_port() -> u16 {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind temp udp socket");
    socket.local_addr().expect("temp udp local_addr").port()
}

/// 真 UDP discovery → snapshot endpoint → 真 TCP KSH-1 → RemoteClient → kitx.system.info@1。
#[test]
fn m3_discovery_remote_live_system_info_call() {
    let standard = concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard");
    let now = now_ms();

    // ---- 客户端 node 身份（本测试进程；独立 DeviceCertificate）----
    let issuer = IssuerSigningKey::from_seed(
        IssuerId::parse("kitx.local.test").expect("ephemeral issuer id"),
        &ephemeral_seed("node-listen"),
    );
    let trusted = issuer.trusted_issuer();
    let account = AccountId::parse("acct-local-test").expect("ephemeral account id");
    let keys = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x55u8; 64]));
    let cert = issue_device_certificate(
        &issuer,
        CertId::parse(&format!("cert-m3-discovery-remote-{}", std::process::id()))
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

    // ---- UDP 端口：server 的 discovery socket 与 client 的 discovery socket（不同）----
    let server_udp_port = fresh_udp_port();
    let client_udp_port = fresh_udp_port();
    assert_ne!(
        server_udp_port, client_udp_port,
        "two discovery sockets need distinct UDP ports"
    );
    let server_udp: SocketAddr = format!("127.0.0.1:{server_udp_port}").parse().unwrap();
    let client_udp: SocketAddr = format!("127.0.0.1:{client_udp_port}").parse().unwrap();

    // ---- 服务端：真实 kitx node --listen --discover 子进程 ----
    let state_dir = std::env::temp_dir().join(format!(
        "kitx-m3-discovery-remote-live-{}-{}",
        std::process::id(),
        now
    ));
    let mut command = Command::new(env!("CARGO_BIN_EXE_kitx"));
    command
        .args(["node", "--listen", "127.0.0.1:0", "--state-dir"])
        .arg(&state_dir)
        .args(["--listen-e2e-grant-peer"])
        .arg(format!("{account_scope}|{client_node}"))
        .arg("--discover")
        .arg("--discover-bind")
        .arg(server_udp.to_string())
        .arg("--discover-peer")
        .arg(client_udp.to_string())
        .args(["--discover-interval-ms", "200", "--discover-ttl-ms", "3000"])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env("KITX_STANDARD", standard)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .expect("spawn kitx node --listen --discover");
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

    // ---- 客户端 discovery runner：真实 UdpDiscoverySocket（被动模式，只收 Announce）----
    let clock: Arc<dyn kitx_network::Clock> = Arc::new(SystemClock);
    let crypto: Arc<dyn kitx_network::CryptoSuite> =
        Arc::new(kitx_network::crypto::software::SoftwareCrypto::new());
    let identity: Arc<dyn IdentityProvider> = adapter.clone();
    let mut runner = spawn_discovery_runner(
        DiscoveryRunnerConfig {
            bind_addr: client_udp,
            advertised_endpoints: vec![],
            bootstrap_peers: vec![],
            announce_interval_ms: 200,
            table_ttl_ms: 3000,
            poll_timeout_ms: 50,
            ..DiscoveryRunnerConfig::default()
        },
        crypto.clone(),
        identity,
        clock.clone(),
        Box::new(|_notice: DiscoveryNotice| {}),
    )
    .expect("spawn client discovery runner (real UDP socket)");

    // ---- 轮询 snapshot 直到服务端的 Discovered 记录出现（拨号地址只来自 snapshot）----
    let mut seen_lines: Vec<String> = Vec::new();
    let mut discovered = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while discovered.is_none() {
        while let Ok(line) = line_rx.try_recv() {
            if line.starts_with("[discovery]") {
                println!("[m3 live][server stderr] {line}");
            }
            seen_lines.push(line);
        }
        let snapshot = runner.snapshot();
        if let Some(record) = snapshot
            .into_iter()
            .find(|record| record.node_id.to_text() != client_node)
        {
            discovered = Some(record);
            break;
        }
        if Instant::now() >= deadline {
            let snapshot_len = runner.snapshot().len();
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&state_dir);
            panic!(
                "timed out waiting for a discovered peer in DiscoveryRunner::snapshot (len={snapshot_len}, client_node={client_node}); server stderr so far:\n{}",
                seen_lines.join("\n")
            );
        }
        if let Ok(Some(status)) = child.try_wait() {
            let _ = std::fs::remove_dir_all(&state_dir);
            panic!(
                "kitx node exited before discovery: {status}; stderr so far:\n{}",
                seen_lines.join("\n")
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let discovered = discovered.expect("discovered peer record");
    let server_node = discovered.node_id.to_text();
    assert_ne!(
        server_node, client_node,
        "discovered peer must be the other node"
    );
    assert_eq!(
        discovered.trust.as_str(),
        "discovered",
        "before the handshake, snapshot trust must still be Discovered"
    );
    let endpoint = *discovered
        .endpoints
        .first()
        .expect("discovered peer must carry at least one endpoint");
    let endpoint_text = discovered
        .endpoints
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    println!("[m3 live] server pid={server_pid} nodeId={server_node}");
    println!(
        "[m3 live] snapshot peer {server_node} trust={} endpoints={endpoint_text}",
        discovered.trust.as_str()
    );
    println!("[m3 live] dialing discovered endpoint {endpoint} (from DiscoveryRunner::snapshot, not listener stderr)");

    // ---- 用 snapshot 的 endpoint 做真实 TCP + KSH-1 握手 ----
    let parts = TcpFrameParts::connect(endpoint, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .expect("tcp connect to discovered endpoint");
    let outcome = handshake_as_client(
        parts.into_connection(),
        adapter.as_ref(),
        crypto,
        clock.clone(),
        &HandshakeConfig::default(),
    )
    .expect("KSH-1 handshake with discovered endpoint");
    let peer_identity = outcome.info().peer.clone();
    assert_eq!(peer_identity.node_id.to_text(), server_node);
    let handshake_session_id = outcome.info().session_id.to_string();
    let handshake_transcript_digest = outcome.info().transcript_digest_text();
    let transport = NetworkTransport::start(outcome.session, None, clock);
    let signer = Arc::new(IdentityAdapterEnvelopeSigner::new(adapter.clone()).expect("signer"));
    let transport_dyn: Arc<dyn RemoteTransport> = transport.clone();
    let client = RemoteClient::new(transport_dyn, signer, Arc::new(IdentityEnvelopeVerifier));
    println!(
        "[m3 live] KSH-1 handshake OK sessionId={handshake_session_id} transcriptDigest={handshake_transcript_digest}"
    );

    // 握手成功后由拨号方把发现表的该 peer 提升为 Verified（runner 自身不自动 mark）。
    runner
        .mark_session_verified(&peer_identity, now_ms())
        .expect("mark_session_verified after successful handshake");
    let verified = runner
        .snapshot()
        .into_iter()
        .find(|record| record.node_id.to_text() == server_node)
        .expect("server peer after mark_session_verified");
    assert_ne!(
        verified.trust.as_str(),
        "discovered",
        "after handshake+mark_session_verified the snapshot trust must be upgraded"
    );
    println!(
        "[m3 live] snapshot trust after handshake={}",
        verified.trust.as_str()
    );

    // ---- RemoteClient.call：kitx.system.info@1 ----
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
        .expect("granted system.info call over discovered endpoint");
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
    assert_eq!(result.transcript_digest, handshake_transcript_digest);
    assert_eq!(result.session_id, handshake_session_id);
    assert!(
        result.invocation_id.starts_with("inv-") && result.invocation_id.len() == 30,
        "real invocation id shape: {}",
        result.invocation_id
    );

    println!("[m3 live] remote call kitx.system.info@1 OK (after UDP discovery)");
    println!("[m3 live] invocationId={}", result.invocation_id);
    println!("[m3 live] requestId={}", result.request_id);
    println!(
        "[m3 live] status={} contractDigest={contract_digest}",
        result.status().unwrap_or("<none>")
    );
    println!("[m3 live] resultDigest={output_digest}");
    println!("[m3 live] output={}", to_json_string(output));
    println!("[m3 live] transcriptDigest={}", result.transcript_digest);

    // ---- 收尾 ----
    transport.close();
    runner.stop();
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
