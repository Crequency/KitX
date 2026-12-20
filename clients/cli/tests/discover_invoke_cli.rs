//! WP1 产品路径 live：两个 CLI 子进程 + 真 UDP 发现 → DiscoveryRunner::snapshot()（按 nodeId，
//! fresh + is_dialable）→ 用 snapshot.discovered endpoint 真 TCP KSH-1 → mark_session_verified →
//! RemoteClient 调 kitx.system.info@1。授权只用显式 operator grant 文件（--operator-grant-file），
//! 不使用 test-only --listen-e2e-grant-peer。
//! R13P1-01：discover-invoke 必须带 --revocations-url（本地 mock CAP 回真实 Ed25519 签名吊销页）：
//! 撤销 peer device → KSH-1 被拒；未撤销可成功；stale / 拉取失败 fail-closed；缺 URL 直接 invalid。
//!
//! 运行：cargo test -j 4 --locked -p kitx-cli --test discover_invoke_cli -- --nocapture --test-threads=1
//! 仅单机 loopback（真 UDP + TCP loopback）；不是真 LAN/两机验收。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_cli::revocation::{revocation_list_payload, RevocationEntry, DOMAIN_REVOCATION_LIST};
use kitx_identity::{
    issue_device_certificate, AccountId, CertId, DeviceKeyMaterial, DeviceSecretKeys, IssuerId,
    IssuerSigningKey,
};
use kitx_standard::json::{parse_json, to_json_string, JsonValue, Number};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// 与 clients/cli/src/identity.rs 的 ephemeral_seed 完全一致（测试复算 server 的 ephemeral issuer 信任根）。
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

fn object(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

fn text(value: &str) -> JsonValue {
    JsonValue::String(value.to_string())
}

fn number(value: i64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn revocation_number(value: i64) -> JsonValue {
    JsonValue::String(value.to_string())
}

/// 一条 CAP device 吊销条目（kind=device；oracle 会按 learn 的 cert→node 映射命中）。
fn device_entry(serial: u64, node: &str, account: &str, revoked_at_ms: i64) -> RevocationEntry {
    RevocationEntry {
        serial,
        kind: "device".to_string(),
        subject_id: node.to_string(),
        account_id: account.to_string(),
        revoked_at_ms,
        reason: "R13P1-01 discover-invoke test revoke".to_string(),
        revoked_by: Some("test".to_string()),
    }
}

/// 构造 CAP 格式的签名 /v1/revocations 页面 JSON（Ed25519 issuer 根签名，同 revocation_listener_e2e）。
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
            object(vec![
                ("serial", revocation_number(entry.serial as i64)),
                ("kind", text(&entry.kind)),
                ("subjectId", text(&entry.subject_id)),
                ("accountId", text(&entry.account_id)),
                ("revokedAtMs", revocation_number(entry.revoked_at_ms)),
                ("reason", text(&entry.reason)),
                ("revokedBy", text("test")),
            ])
        })
        .collect();
    let page = object(vec![
        ("issuerId", text(issuer.issuer_id().as_str())),
        ("seq", revocation_number(seq as i64)),
        ("updatedAtMs", revocation_number(updated_at_ms)),
        ("entries", JsonValue::Array(entry_values)),
        ("signature", text(&signature.to_base64url())),
    ]);
    to_json_string(&page)
}

/// 极简 loopback mock CAP：每个请求 HTTP 200 返回当前 body（可被测试改写）。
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

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ServerHarness {
    child: Child,
    lines: mpsc::Receiver<String>,
    seen: Vec<String>,
    node_id: String,
    server_udp: SocketAddr,
    client_udp: SocketAddr,
    state_dir: PathBuf,
}

impl ServerHarness {
    fn start(
        state_dir: PathBuf,
        server_udp: SocketAddr,
        client_udp: SocketAddr,
        grant_file: Option<&Path>,
        with_simulated_camera: bool,
    ) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kitx"));
        command
            .arg("node")
            .args(["--listen", "127.0.0.1:0", "--state-dir"])
            .arg(&state_dir)
            .arg("--discover")
            .arg("--discover-bind")
            .arg(server_udp.to_string())
            .arg("--discover-peer")
            .arg(client_udp.to_string())
            .args(["--discover-interval-ms", "200", "--discover-ttl-ms", "3000"]);
        if let Some(path) = grant_file {
            command.arg("--operator-grant-file").arg(path);
        }
        if with_simulated_camera {
            command.arg("--with-simulated-camera");
        }
        command
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
            .env(
                "KITX_STANDARD",
                concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .expect("spawn kitx node --listen --discover");
        let stderr = child.stderr.take().expect("server stderr");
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

        let mut seen: Vec<String> = Vec::new();
        let mut node_id: Option<String> = None;
        let mut discovery_started = false;
        let deadline = Instant::now() + Duration::from_secs(25);
        while node_id.is_none() || !discovery_started {
            match line_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(line) => {
                    if node_id.is_none() {
                        if let Some(index) = line.find("nodeId=") {
                            let rest = &line[index + "nodeId=".len()..];
                            let value = rest.split_whitespace().next().unwrap_or("");
                            if !value.is_empty() {
                                node_id = Some(value.to_string());
                            }
                        }
                    }
                    if line.starts_with("[discovery] started") {
                        discovery_started = true;
                    }
                    println!("[server stderr] {line}");
                    seen.push(line);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if let Ok(Some(status)) = child.try_wait() {
                panic!(
                    "kitx node exited before ready: {status}; stderr:\n{}",
                    seen.join("\n")
                );
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "timed out waiting for kitx node --listen --discover to be ready; stderr:\n{}",
                    seen.join("\n")
                );
            }
        }
        let Some(node_id) = node_id else {
            panic!(
                "kitx node did not report nodeId; stderr:\n{}",
                seen.join("\n")
            );
        };
        assert!(
            discovery_started,
            "kitx node did not report discovery started; stderr:\n{}",
            seen.join("\n")
        );
        ServerHarness {
            child,
            lines: line_rx,
            seen,
            node_id,
            server_udp,
            client_udp,
            state_dir,
        }
    }

    fn drain(&mut self) {
        while let Ok(line) = self.lines.try_recv() {
            println!("[server stderr] {line}");
            self.seen.push(line);
        }
    }

    /// 关闭 stdin → 等 stdin EOF 正常退出；返回全部 server stderr。
    fn stop(mut self) -> Vec<String> {
        let _ = self.child.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.drain();
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    self.drain();
                    assert!(
                        status.success(),
                        "kitx node exited with {status}; stderr:\n{}",
                        self.seen.join("\n")
                    );
                    break;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        panic!(
                            "kitx node did not exit after stdin EOF; stderr:\n{}",
                            self.seen.join("\n")
                        );
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => panic!("try_wait kitx node: {error}"),
            }
        }
        let _ = std::fs::remove_dir_all(&self.state_dir);
        std::mem::take(&mut self.seen)
    }
}

impl Drop for ServerHarness {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.state_dir);
    }
}

fn print_client_output(label: &str, output: &Output) {
    println!(
        "[{label} discover-invoke] exit={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// 运行真实 kitx discover-invoke 产品命令（不需要静态 TCP endpoint flag；只给发现引导 UDP）。
fn run_discover_invoke_cli(
    client_identity: &Path,
    node_id: &str,
    server_udp: SocketAddr,
    client_udp: SocketAddr,
    revocations_url: Option<&str>,
) -> Output {
    run_discover_invoke_cli_with_args(
        client_identity,
        node_id,
        server_udp,
        client_udp,
        revocations_url,
        &[],
    )
}

fn run_discover_invoke_cli_with_args(
    client_identity: &Path,
    node_id: &str,
    server_udp: SocketAddr,
    client_udp: SocketAddr,
    revocations_url: Option<&str>,
    extra_args: &[&str],
) -> Output {
    run_discover_invoke_cli_with_capability(
        client_identity,
        node_id,
        server_udp,
        client_udp,
        revocations_url,
        "kitx.system.info@1",
        extra_args,
    )
}

fn run_discover_invoke_cli_with_capability(
    client_identity: &Path,
    node_id: &str,
    server_udp: SocketAddr,
    client_udp: SocketAddr,
    revocations_url: Option<&str>,
    capability: &str,
    extra_args: &[&str],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kitx"));
    command
        .arg("discover-invoke")
        .arg(capability)
        .arg("--node")
        .arg(node_id)
        .arg("--identity-file")
        .arg(client_identity);
    if let Some(url) = revocations_url {
        command.arg("--revocations-url").arg(url);
    }
    command
        .arg("--discover-bind")
        .arg(format!("127.0.0.1:{}", client_udp.port()))
        .arg("--discover-peer")
        .arg(server_udp.to_string())
        .args([
            "--discover-wait-ms",
            "20000",
            "--timeout-ms",
            "8000",
            "--json",
        ])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env(
            "KITX_STANDARD",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard"),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.args(extra_args.iter().copied());
    let mut child = command.spawn().expect("spawn kitx discover-invoke");
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return child
                    .wait_with_output()
                    .expect("collect discover-invoke output")
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let output = child
                        .wait_with_output()
                        .expect("collect timed-out discover-invoke output");
                    panic!(
                        "discover-invoke timed out after 40s; stdout:\n{}\nstderr:\n{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => panic!("try_wait discover-invoke: {error}"),
        }
    }
}

fn parse_result_json(output: &Output) -> JsonValue {
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_json(stdout.trim()).unwrap_or_else(|error| {
        panic!(
            "discover-invoke --json stdout is not JSON: {error}\nstdout:\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn assert_snapshot_dial_logs(stderr: &str) {
    assert!(
        stderr.contains("snapshot nodeId=") && stderr.contains("trust=discovered"),
        "missing snapshot trust=discovered log:\n{stderr}"
    );
    assert!(
        stderr.contains("dialing discovered endpoint "),
        "missing dialing discovered endpoint log:\n{stderr}"
    );
    assert!(
        stderr.contains("KSH-1 OK"),
        "missing KSH-1 OK log:\n{stderr}"
    );
    assert!(
        stderr.contains("mark_session_verified nodeId="),
        "missing mark_session_verified log:\n{stderr}"
    );
    assert!(
        stderr.contains("trust=verified"),
        "missing trust=verified log:\n{stderr}"
    );
    assert!(
        stderr.contains("revocation oracle refreshed from CAP at startup"),
        "missing initial CAP revocation refresh log:\n{stderr}"
    );
    assert!(
        stderr.contains("revocation refresher started interval_ms="),
        "missing revocation refresher log (discover-invoke must use the CAP revocation oracle):\n{stderr}"
    );
}

#[test]
fn discover_invoke_cli_consumes_snapshot_then_operator_grant_authorizes() {
    let now = now_ms();
    let temp_root = std::env::temp_dir().join(format!(
        "kitx-discover-invoke-cli-{}-{}",
        std::process::id(),
        now
    ));
    let _ = std::fs::remove_dir_all(&temp_root);
    std::fs::create_dir_all(&temp_root).expect("create temp root");
    let _temp_guard = TempDirGuard(temp_root.clone());

    // ---- 客户端真实设备身份（server 走 loopback ephemeral identity，issuer seed 由 label 固定）----
    let issuer = IssuerSigningKey::from_seed(
        IssuerId::parse("kitx.local.test").expect("ephemeral issuer id"),
        &ephemeral_seed("node-listen"),
    );
    let root_public_text = issuer.trusted_issuer().root_public_key.to_base64url();
    let account = "acct-local-test";
    let account_scope = "kitx.local.test/acct-local-test";
    let keys = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x66u8; 64]));
    let cert = issue_device_certificate(
        &issuer,
        CertId::parse(&format!(
            "cert-discover-invoke-client-{}",
            std::process::id()
        ))
        .expect("client cert id"),
        AccountId::parse(account).expect("account id"),
        &keys.public_keys(),
        now - 60_000,
        now + 3_600_000,
    )
    .expect("issue client device certificate");
    let certificate_json = parse_json(
        &String::from_utf8(cert.to_json_bytes().expect("cert json")).expect("cert utf8"),
    )
    .expect("cert json value");
    let client_node = keys.node_id().to_string();
    let material = keys.to_key_material();
    let key_material_text = kitx_network::b64::encode(material.as_bytes());
    let bundle = object(vec![
        ("issuerId", text("kitx.local.test")),
        ("issuerRootPublicKey", text(&root_public_text)),
        ("keyMaterial", text(&key_material_text)),
        ("certificate", certificate_json),
        ("clockSkewMs", number(5_000)),
        ("maxRevocationAgeMs", number(300_000)),
    ]);
    let client_identity = temp_root.join("client.identity.json");
    std::fs::write(&client_identity, to_json_string(&bundle))
        .expect("write client identity bundle");

    // ---- mock CAP（loopback HTTP）：真实 Ed25519 issuer 签名的 /v1/revocations 页 ----
    let empty_page = signed_revocation_page(&issuer, 1, now, &[]);
    let (revocations_url, revocation_body) = spawn_mock_cap(empty_page);

    // ---- 显式 operator 授予的 peer Grant（真实 kitx_node::operator_grant 文件，version 1）----
    let grant_entry = object(vec![
        ("grantId", text("grant-operator-discover-invoke")),
        (
            "issuer",
            object(vec![("kind", text("local_user")), ("id", text("operator"))]),
        ),
        (
            "subject",
            object(vec![
                ("kind", text("device")),
                ("id", text(&client_node)),
                ("accountId", text(account_scope)),
                ("deviceId", text(&client_node)),
            ]),
        ),
        (
            "capabilities",
            JsonValue::Array(vec![text("kitx.system.info@1")]),
        ),
        ("resources", JsonValue::Array(vec![])),
        ("constraints", object(vec![("maxCalls", number(2))])),
    ]);
    let grant_document = object(vec![
        ("version", number(1)),
        ("grants", JsonValue::Array(vec![grant_entry])),
    ]);
    let grant_path = temp_root.join("operator-grants.json");
    std::fs::write(&grant_path, to_json_string(&grant_document))
        .expect("write operator grant file");

    // ==== 阶段 A：无 Grant 的 dispatcher → 真发现/握手成功 → 授权拒绝 ====
    let deny_server_udp = fresh_udp_port();
    let deny_client_udp = fresh_udp_port();
    assert_ne!(deny_server_udp, deny_client_udp);
    let deny_server = ServerHarness::start(
        temp_root.join("server-deny-state"),
        format!("127.0.0.1:{deny_server_udp}").parse().unwrap(),
        format!("127.0.0.1:{deny_client_udp}").parse().unwrap(),
        None,
        false,
    );
    let deny_node = deny_server.node_id.clone();
    let deny = run_discover_invoke_cli(
        &client_identity,
        &deny_node,
        deny_server.server_udp,
        deny_server.client_udp,
        Some(&revocations_url),
    );
    print_client_output("deny", &deny);
    assert!(
        !deny.status.success(),
        "no-Grant discover-invoke should fail; status={:?}",
        deny.status.code()
    );
    let deny_json = parse_result_json(&deny);
    let deny_error = deny_json
        .lookup("result")
        .and_then(|result| result.lookup("error"))
        .expect("no-Grant RemoteResult carries error");
    let deny_code = deny_error
        .lookup("code")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert_eq!(
        deny_code, "permission.denied",
        "no-Grant error should be permission.denied"
    );
    let deny_stderr = String::from_utf8_lossy(&deny.stderr);
    assert_snapshot_dial_logs(&deny_stderr);
    assert!(
        deny_stderr.contains("call failed"),
        "no-Grant log should say call failed:\n{deny_stderr}"
    );
    let _deny_logs = deny_server.stop();

    // ==== 阶段 B：同 operator grant 文件 → 成功 2 次（maxCalls=2）→ 第 3 次 quota_exceeded ====
    let allow_server_udp = fresh_udp_port();
    let allow_client_udp = fresh_udp_port();
    assert_ne!(allow_server_udp, allow_client_udp);
    let allow_server = ServerHarness::start(
        temp_root.join("server-allow-state"),
        format!("127.0.0.1:{allow_server_udp}").parse().unwrap(),
        format!("127.0.0.1:{allow_client_udp}").parse().unwrap(),
        Some(&grant_path),
        false,
    );
    let allow_node = allow_server.node_id.clone();
    let first = run_discover_invoke_cli(
        &client_identity,
        &allow_node,
        allow_server.server_udp,
        allow_server.client_udp,
        Some(&revocations_url),
    );
    print_client_output("first", &first);
    assert!(
        first.status.success(),
        "granted discover-invoke #1 should succeed"
    );
    let first_json = parse_result_json(&first);
    assert_eq!(
        first_json
            .lookup("result")
            .and_then(|result| result.lookup("status"))
            .and_then(JsonValue::as_str),
        Some("succeeded"),
        "first remote call status"
    );
    assert_eq!(
        first_json.lookup("fromNode").and_then(JsonValue::as_str),
        Some(allow_node.as_str()),
        "RemoteResult fromNode should be the server"
    );
    assert!(
        first_json
            .lookup("result")
            .and_then(|result| result.lookup("output"))
            .and_then(|output| output.lookup("os"))
            .and_then(JsonValue::as_str)
            .map(|os| !os.is_empty())
            .unwrap_or(false),
        "system.info output.os should be present"
    );
    let first_stderr = String::from_utf8_lossy(&first.stderr);
    assert_snapshot_dial_logs(&first_stderr);
    assert!(
        first_stderr.contains("call succeeded"),
        "success log missing 'call succeeded':\n{first_stderr}"
    );
    assert!(
        first_stderr.contains("snapshot nodeId=")
            && first_stderr.contains("fresh=true")
            && first_stderr.contains("dialable=true"),
        "snapshot log should show fresh=true/dialable=true:\n{first_stderr}"
    );

    let second = run_discover_invoke_cli(
        &client_identity,
        &allow_node,
        allow_server.server_udp,
        allow_server.client_udp,
        Some(&revocations_url),
    );
    print_client_output("second", &second);
    assert!(
        second.status.success(),
        "granted discover-invoke #2 should succeed (maxCalls=2)"
    );
    let second_json = parse_result_json(&second);
    assert_eq!(
        second_json
            .lookup("result")
            .and_then(|result| result.lookup("status"))
            .and_then(JsonValue::as_str),
        Some("succeeded")
    );

    let third = run_discover_invoke_cli(
        &client_identity,
        &allow_node,
        allow_server.server_udp,
        allow_server.client_udp,
        Some(&revocations_url),
    );
    print_client_output("third", &third);
    assert!(
        !third.status.success(),
        "third call should be quota-denied (maxCalls=2)"
    );
    let third_json = parse_result_json(&third);
    let third_error = third_json
        .lookup("result")
        .and_then(|result| result.lookup("error"))
        .expect("quota-denied RemoteResult carries error");
    assert_eq!(
        third_error.lookup("code").and_then(JsonValue::as_str),
        Some("permission.denied"),
        "quota denial error code"
    );
    assert_eq!(
        third_error
            .lookup("details")
            .and_then(|details| details.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("quota_exceeded"),
        "third call should report details.reason=quota_exceeded"
    );
    let allow_logs = allow_server.stop();
    println!("[allow server logs]\n{}", allow_logs.join("\n"));
    assert!(
        allow_logs.iter().any(|line| {
            line.contains("[kitx-cli] [operator-grant]")
                && line.contains("grantId=grant-operator-discover-invoke")
        }),
        "server should log installed operator grant summary; logs:\n{}",
        allow_logs.join("\n")
    );

    // ---- R13P1-01：缺 --revocations-url 不再悄悄 local-fresh（invalid_argument exit 2）----
    let other_node =
        DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x68u8; 64]))
            .node_id()
            .to_string();
    let missing_revocations = run_discover_invoke_cli(
        &client_identity,
        &other_node,
        "127.0.0.1:9".parse().unwrap(),
        "127.0.0.1:9".parse().unwrap(),
        None,
    );
    print_client_output("missing-revocations-url", &missing_revocations);
    assert_eq!(
        missing_revocations.status.code(),
        Some(2),
        "discover-invoke without --revocations-url should be invalid_argument exit 2"
    );
    let missing_text = String::from_utf8_lossy(&missing_revocations.stderr);
    assert!(
        missing_text.contains("--revocations-url"),
        "missing-url error should name --revocations-url:\n{missing_text}"
    );
    assert!(
        !missing_text.contains("snapshot nodeId="),
        "no discovery may happen without a revocation source:\n{missing_text}"
    );

    // ---- stale：签名有效但 updatedAtMs 过旧 → 首次 refresh 失败 → exit 2（fail-closed）----
    let stale_page = signed_revocation_page(&issuer, 2, now_ms() - 400_000, &[]);
    *revocation_body.lock().unwrap() = stale_page;
    let stale = run_discover_invoke_cli(
        &client_identity,
        &other_node,
        "127.0.0.1:9".parse().unwrap(),
        "127.0.0.1:9".parse().unwrap(),
        Some(&revocations_url),
    );
    print_client_output("stale-revocations", &stale);
    assert_eq!(
        stale.status.code(),
        Some(2),
        "stale CAP revocation page must fail-closed exit 2"
    );
    let stale_text = String::from_utf8_lossy(&stale.stderr);
    assert!(
        stale_text.contains("revocation refresh failed")
            && stale_text.to_lowercase().contains("stale"),
        "stale CAP page should surface as revocation refresh failure:\n{stale_text}"
    );
    assert!(
        !stale_text.contains("snapshot nodeId="),
        "stale oracle must fail before any discovery/dial:\n{stale_text}"
    );

    // ---- fetch error：CAP 不可达 → 首次 refresh 失败 → exit 2（fail-closed）----
    let dead_listener = TcpListener::bind("127.0.0.1:0").expect("bind temp dead CAP");
    let dead_base = format!("http://{}", dead_listener.local_addr().unwrap());
    drop(dead_listener);
    let fetch_error = run_discover_invoke_cli(
        &client_identity,
        &other_node,
        "127.0.0.1:9".parse().unwrap(),
        "127.0.0.1:9".parse().unwrap(),
        Some(&dead_base),
    );
    print_client_output("fetch-error-revocations", &fetch_error);
    assert_eq!(
        fetch_error.status.code(),
        Some(2),
        "unreachable CAP revocations must fail-closed exit 2"
    );
    let fetch_text = String::from_utf8_lossy(&fetch_error.stderr);
    assert!(
        fetch_text.contains("revocation refresh failed"),
        "fetch error should surface as revocation refresh failure:\n{fetch_text}"
    );
    assert!(
        !fetch_text.contains("snapshot nodeId="),
        "fetch error must fail before any discovery/dial:\n{fetch_text}"
    );
}

#[test]
fn discover_invoke_rejects_revoked_peer_via_signed_cap_revocation_list() {
    let now = now_ms();
    let temp_root = std::env::temp_dir().join(format!(
        "kitx-discover-invoke-revoked-{}-{}",
        std::process::id(),
        now
    ));
    let _ = std::fs::remove_dir_all(&temp_root);
    std::fs::create_dir_all(&temp_root).expect("create temp root");
    let _temp_guard = TempDirGuard(temp_root.clone());

    let issuer = IssuerSigningKey::from_seed(
        IssuerId::parse("kitx.local.test").expect("ephemeral issuer id"),
        &ephemeral_seed("node-listen"),
    );
    let root_public_text = issuer.trusted_issuer().root_public_key.to_base64url();
    let account = "acct-local-test";
    let account_scope = "kitx.local.test/acct-local-test";
    let keys = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x69u8; 64]));
    let cert = issue_device_certificate(
        &issuer,
        CertId::parse(&format!(
            "cert-discover-invoke-revoked-{}",
            std::process::id()
        ))
        .expect("client cert id"),
        AccountId::parse(account).expect("account id"),
        &keys.public_keys(),
        now - 60_000,
        now + 3_600_000,
    )
    .expect("issue client device certificate");
    let certificate_json = parse_json(
        &String::from_utf8(cert.to_json_bytes().expect("cert json")).expect("cert utf8"),
    )
    .expect("cert json value");
    let material = keys.to_key_material();
    let key_material_text = kitx_network::b64::encode(material.as_bytes());
    let bundle = object(vec![
        ("issuerId", text("kitx.local.test")),
        ("issuerRootPublicKey", text(&root_public_text)),
        ("keyMaterial", text(&key_material_text)),
        ("certificate", certificate_json),
        ("clockSkewMs", number(5_000)),
        ("maxRevocationAgeMs", number(300_000)),
    ]);
    let client_identity = temp_root.join("client.identity.json");
    std::fs::write(&client_identity, to_json_string(&bundle))
        .expect("write client identity bundle");

    let server_udp = fresh_udp_port();
    let client_udp = fresh_udp_port();
    assert_ne!(server_udp, client_udp);
    let server = ServerHarness::start(
        temp_root.join("server-revoked-state"),
        format!("127.0.0.1:{server_udp}").parse().unwrap(),
        format!("127.0.0.1:{client_udp}").parse().unwrap(),
        None,
        false,
    );
    let server_node = server.node_id.clone();

    // CAP 签名吊销页：device 吊销条目指向被拨号的 server node（真实 Ed25519 签名）。
    let revoked_at = now_ms();
    let revoked = device_entry(1, &server_node, account_scope, revoked_at);
    let page = signed_revocation_page(&issuer, 1, revoked_at, &[revoked]);
    let (revocations_url, _revocation_body) = spawn_mock_cap(page);

    let output = run_discover_invoke_cli(
        &client_identity,
        &server_node,
        server.server_udp,
        server.client_udp,
        Some(&revocations_url),
    );
    print_client_output("revoked-peer", &output);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "revoked peer discover-invoke must fail; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("snapshot nodeId=") && stderr.contains("trust=discovered"),
        "should consume real UDP snapshot (trust=discovered) before dial:\n{stderr}"
    );
    assert!(
        stderr.contains("dialing discovered endpoint "),
        "should dial the discovered endpoint:\n{stderr}"
    );
    assert!(
        stderr.contains("KSH-1 failed"),
        "revoked peer KSH-1 must fail:\n{stderr}"
    );
    assert!(
        stderr.to_lowercase().contains("revoked"),
        "handshake failure should mention revoked:\n{stderr}"
    );
    assert!(
        !stderr.contains("KSH-1 OK"),
        "revoked peer must not reach KSH-1 OK:\n{stderr}"
    );
    assert!(
        !stderr.contains("mark_session_verified"),
        "revoked peer must not be marked verified:\n{stderr}"
    );
    assert!(
        !stderr.contains("call succeeded"),
        "revoked peer must not receive a successful call:\n{stderr}"
    );
    let _logs = server.stop();
}

#[test]
fn discover_invoke_simulated_camera_captures_downloads_and_counts_grant() {
    let now = now_ms();
    let temp_root = std::env::temp_dir().join(format!(
        "kitx-discover-invoke-camera-{}-{}",
        std::process::id(),
        now
    ));
    let _ = std::fs::remove_dir_all(&temp_root);
    std::fs::create_dir_all(&temp_root).expect("create temp root");
    let _temp_guard = TempDirGuard(temp_root.clone());

    let issuer = IssuerSigningKey::from_seed(
        IssuerId::parse("kitx.local.test").expect("ephemeral issuer id"),
        &ephemeral_seed("node-listen"),
    );
    let root_public_text = issuer.trusted_issuer().root_public_key.to_base64url();
    let account = "acct-local-test";
    let account_scope = "kitx.local.test/acct-local-test";
    let keys = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x6Au8; 64]));
    let cert = issue_device_certificate(
        &issuer,
        CertId::parse(&format!(
            "cert-discover-invoke-camera-{}",
            std::process::id()
        ))
        .expect("client cert id"),
        AccountId::parse(account).expect("account id"),
        &keys.public_keys(),
        now - 60_000,
        now + 3_600_000,
    )
    .expect("issue client device certificate");
    let certificate_json = parse_json(
        &String::from_utf8(cert.to_json_bytes().expect("cert json")).expect("cert utf8"),
    )
    .expect("cert json value");
    let client_node = keys.node_id().to_string();
    let material = keys.to_key_material();
    let key_material_text = kitx_network::b64::encode(material.as_bytes());
    let bundle = object(vec![
        ("issuerId", text("kitx.local.test")),
        ("issuerRootPublicKey", text(&root_public_text)),
        ("keyMaterial", text(&key_material_text)),
        ("certificate", certificate_json),
        ("clockSkewMs", number(5_000)),
        ("maxRevocationAgeMs", number(300_000)),
    ]);
    let client_identity = temp_root.join("client.identity.json");
    std::fs::write(&client_identity, to_json_string(&bundle))
        .expect("write client identity bundle");

    // WP3：operator grant 必须是具体 cap/resource（无 wildcard）：
    // - camera: kitx.camera.capture@1 + device:camera, maxCalls=2（第 3 次 quota_exceeded）
    // - read:   kitx.tmpfs.read@1 + resource:acct-photo, maxCalls=32 / maxBytes=1_000_000
    let subject = object(vec![
        ("kind", text("device")),
        ("id", text(&client_node)),
        ("accountId", text(account_scope)),
        ("deviceId", text(&client_node)),
    ]);
    let camera_grant = object(vec![
        ("grantId", text("grant-operator-camera-wp3")),
        (
            "issuer",
            object(vec![("kind", text("local_user")), ("id", text("operator"))]),
        ),
        ("subject", subject.clone()),
        (
            "capabilities",
            JsonValue::Array(vec![text("kitx.camera.capture@1")]),
        ),
        ("resources", JsonValue::Array(vec![text("device:camera")])),
        ("constraints", object(vec![("maxCalls", number(2))])),
    ]);
    let read_grant = object(vec![
        ("grantId", text("grant-operator-camera-read-wp3")),
        (
            "issuer",
            object(vec![("kind", text("local_user")), ("id", text("operator"))]),
        ),
        ("subject", subject.clone()),
        (
            "capabilities",
            JsonValue::Array(vec![text("kitx.tmpfs.read@1")]),
        ),
        (
            "resources",
            JsonValue::Array(vec![text("resource:acct-photo")]),
        ),
        (
            "constraints",
            object(vec![
                ("maxCalls", number(32)),
                ("maxBytes", number(1_000_000)),
            ]),
        ),
    ]);
    let grant_document = object(vec![
        ("version", number(1)),
        ("grants", JsonValue::Array(vec![camera_grant, read_grant])),
    ]);
    let grant_text = to_json_string(&grant_document);
    assert!(
        !grant_text.contains('*') && !grant_text.contains('?'),
        "WP3 operator grants must be concrete (no wildcard): {grant_text}"
    );
    let grant_path = temp_root.join("operator-camera-grants.json");
    std::fs::write(&grant_path, grant_text).expect("write operator camera grants");

    let empty_page = signed_revocation_page(&issuer, 1, now, &[]);
    let (revocations_url, _revocation_body) = spawn_mock_cap(empty_page);

    let server_udp = fresh_udp_port();
    let client_udp = fresh_udp_port();
    assert_ne!(server_udp, client_udp);
    let server = ServerHarness::start(
        temp_root.join("server-camera-state"),
        format!("127.0.0.1:{server_udp}").parse().unwrap(),
        format!("127.0.0.1:{client_udp}").parse().unwrap(),
        Some(&grant_path),
        true,
    );
    let server_node = server.node_id.clone();

    let mut digests: Vec<String> = Vec::new();
    for attempt in 0..2 {
        let out_path = temp_root.join(format!("capture-{attempt}.bin"));
        let out_text = out_path.to_string_lossy().to_string();
        let extra_args = ["--resource-out", out_text.as_str()];
        let output = run_discover_invoke_cli_with_capability(
            &client_identity,
            &server_node,
            server.server_udp,
            server.client_udp,
            Some(&revocations_url),
            "kitx.camera.capture@1",
            &extra_args,
        );
        print_client_output(&format!("camera-{attempt}"), &output);
        assert!(
            output.status.success(),
            "discover-invoke camera capture + resource download #{attempt} should succeed"
        );
        let value = parse_result_json(&output);
        assert_eq!(
            value
                .lookup("result")
                .and_then(|result| result.lookup("status"))
                .and_then(JsonValue::as_str),
            Some("succeeded"),
            "camera capture should return a succeeded RemoteResult"
        );
        let photo_value = value
            .lookup("result")
            .and_then(|result| result.lookup("output"))
            .and_then(|output| output.lookup("photo"))
            .expect("camera output.photo ResourceRef");
        let reference =
            kitx_remote::resource_ref_from_json(photo_value).expect("valid camera ResourceRef");
        assert_eq!(reference.media_type, "image/png");
        assert_eq!(reference.owner.account, "acct-photo");
        assert!(reference.size > 0, "photo resource should have bytes");

        let evidence = value
            .lookup("resourceDownload")
            .expect("--resource-out adds resourceDownload evidence to --json output");
        assert_eq!(
            evidence.lookup("digestMatch").and_then(JsonValue::as_bool),
            Some(true),
            "evidence digestMatch"
        );
        assert_eq!(
            evidence.lookup("sizeMatch").and_then(JsonValue::as_bool),
            Some(true),
            "evidence sizeMatch"
        );
        let bytes = std::fs::read(&out_path).expect("read saved resource bytes");
        assert_eq!(
            bytes.len() as u64,
            reference.size,
            "saved byte size must match ResourceRef.size"
        );
        let actual_hex = kitx_standard::sha256::sha256_hex(&bytes);
        assert_eq!(
            reference.digest,
            format!("sha256:{actual_hex}"),
            "saved bytes sha256 must match ResourceRef.digest"
        );
        assert_eq!(
            evidence.lookup("sha256").and_then(JsonValue::as_str),
            Some(actual_hex.as_str())
        );
        let stderr_text = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr_text.contains("resource download OK")
                && stderr_text.contains("resource verified digestMatch=true sizeMatch=true"),
            "resource download evidence logs missing:\n{stderr_text}"
        );
        digests.push(reference.digest);
    }
    assert_ne!(
        digests[0], digests[1],
        "two camera captures should produce different bytes/digests"
    );

    // 第 3 次 capture：camera grant maxCalls=2 已耗尽 → quota_exceeded（不再下载/写文件）。
    let third_out = temp_root.join("capture-3.bin");
    let third_text = third_out.to_string_lossy().to_string();
    let third_args = ["--resource-out", third_text.as_str()];
    let third = run_discover_invoke_cli_with_capability(
        &client_identity,
        &server_node,
        server.server_udp,
        server.client_udp,
        Some(&revocations_url),
        "kitx.camera.capture@1",
        &third_args,
    );
    print_client_output("camera-quota-third", &third);
    assert!(
        !third.status.success(),
        "third camera capture should be quota-denied"
    );
    let third_json = parse_result_json(&third);
    let third_error = third_json
        .lookup("result")
        .and_then(|result| result.lookup("error"))
        .expect("third camera result error");
    assert_eq!(
        third_error.lookup("code").and_then(JsonValue::as_str),
        Some("permission.denied")
    );
    assert_eq!(
        third_error
            .lookup("details")
            .and_then(|details| details.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("quota_exceeded"),
        "third capture must report quota_exceeded"
    );
    assert!(
        !third_out.exists(),
        "quota-denied capture must not write a resource file"
    );

    let server_logs = server.stop();
    let all_logs = server_logs.join("\n");
    assert!(
        all_logs.contains("[sim-camera]")
            && all_logs.contains("testOnly=true")
            && all_logs.contains("kitx.camera.capture@1"),
        "server should log test-only SimulatedCamera install evidence:\n{all_logs}"
    );
    assert!(all_logs.contains("grantId=grant-operator-camera-wp3"));
    assert!(all_logs.contains("grantId=grant-operator-camera-read-wp3"));
}

#[test]
fn discover_invoke_help_documents_product_path_and_operator_grant() {
    let output = Command::new(env!("CARGO_BIN_EXE_kitx"))
        .arg("--help")
        .stdin(Stdio::null())
        .output()
        .expect("kitx --help");
    assert!(output.status.success(), "kitx --help should exit 0");
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(
        help.contains("discover-invoke"),
        "help mentions discover-invoke:\n{help}"
    );
    assert!(help.contains("--node <nodeId>"), "help mentions --node");
    assert!(
        help.contains("--operator-grant-file"),
        "help mentions --operator-grant-file"
    );
    assert!(
        help.contains("mark_session_verified"),
        "help mentions mark_session_verified"
    );
    assert!(
        help.contains("is_dialable"),
        "help mentions snapshot is_dialable"
    );
    assert!(
        help.contains("--revocations-url"),
        "help mentions --revocations-url (required with identity-file)"
    );
    assert!(help.contains("--tls-ca"), "help mentions --tls-ca");
    assert!(
        help.contains("--revocations-interval-ms"),
        "help mentions --revocations-interval-ms"
    );
    assert!(
        help.contains("fail-closed"),
        "help explains revocation fail-closed behavior"
    );
    assert!(
        help.contains("--with-simulated-camera"),
        "help mentions --with-simulated-camera test-only flag"
    );
    assert!(
        help.contains("--resource-out <file>"),
        "help mentions --resource-out resource download"
    );
}
