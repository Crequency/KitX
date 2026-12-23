//! WP4 coordination-only legacy 真实环境回归（不是安全验收主证据；认证 e2e 另见 lap_wp4_auth_e2e.rs）：
//! 3 个 state dirs（A/B/C）共享同一个真实 Ed25519 TLS CAP（KitX-Cloud kitx-account.exe），跑
//! init → 离线 rename(pending) → lap elect --coordination-only + grant lease → heartbeat →
//! lease 过期失效 → 接替者 B recover --coordination-only (pending 不丢) → elect term2 → lap sync(accepted=1) →
//! 重复 sync(accepted=0/changesReceived=0) → C 的 account sync 看到被接替者提交的改名。
//!
//! 环境门：
//!   KITX_ACCOUNT_WP4_CAP_EXE  = 已构建的 kitx-account.exe（未设置时 skip，返回 pass）
//!   KITX_ACCOUNT_WP4_E2E_ROOT = 可选，测试 state/identity/CAP 数据目录（必须指向 .meta 下以避免密钥外泄；
//!                              未设置时用系统临时目录并在结束时删除）
//!
//! 选票/租约无签名、无 MAC、无证书绑定，不是共识安全；status 必须带
//! securityModel=coordination-only / signedVotes=false / signedLeases=false / fencing=none。

use std::fs::File;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_account::{HttpRequest, HttpTransport, StdHttpTransport};
use kitx_identity::{DeviceKeyMaterial, DeviceRegistrationProof, DeviceSecretKeys};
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

fn json_u64(value: Option<&JsonValue>) -> Option<u64> {
    let value = value?;
    if let Some(text) = value.as_str() {
        text.parse::<u64>().ok()
    } else {
        value.as_integer().and_then(|n| u64::try_from(n).ok())
    }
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

fn run_kitx(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kitx"))
        .args(args)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env(
            "KITX_STANDARD",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard"),
        )
        .output()
        .expect("spawn kitx")
}

fn ok_json(output: Output) -> JsonValue {
    assert!(
        output.status.success(),
        "kitx failed: status={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    parse_json(stdout.trim())
        .unwrap_or_else(|error| panic!("non-JSON kitx stdout: {error}: {stdout}"))
}

fn pick_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port for CAP");
    listener.local_addr().expect("local_addr").port()
}

struct RootCleanup {
    path: PathBuf,
    keep: bool,
}

impl Drop for RootCleanup {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_dir_all(&self.path);
        } else {
            eprintln!("[wp4] artifacts kept at {}", self.path.display());
        }
    }
}

/// 由 Drop 精确按 PID 处理的真实 CAP 子进程。
struct CapProcess {
    child: Option<Child>,
}

impl CapProcess {
    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for CapProcess {
    fn drop(&mut self) {
        self.kill();
    }
}

fn spawn_cap(
    exe: &str,
    data_dir: &Path,
    port: u16,
    cert: &Path,
    key: &Path,
    log_dir: &Path,
) -> CapProcess {
    let stdout_path = log_dir.join(format!("cap-serve-{port}.stdout.log"));
    let stderr_path = log_dir.join(format!("cap-serve-{port}.stderr.log"));
    let stdout = File::create(&stdout_path).expect("create CAP stdout log");
    let stderr = File::create(&stderr_path).expect("create CAP stderr log");
    let child = Command::new(exe)
        .arg("serve")
        .arg("--data-dir")
        .arg(data_dir)
        .arg("--signer")
        .arg("identity")
        .arg("--bind")
        .arg(format!("127.0.0.1:{port}"))
        .arg("--tls-cert")
        .arg(cert)
        .arg("--tls-key")
        .arg(key)
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("spawn kitx-account serve");
    CapProcess { child: Some(child) }
}

fn wait_health(transport: &mut StdHttpTransport, base: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        let response = transport.send(HttpRequest {
            method: "GET".to_string(),
            url: format!("{base}/v1/health"),
            headers: vec![("Accept".to_string(), "application/json".to_string())],
            body: Vec::new(),
        });
        if matches!(response, Ok(ref response) if response.status == 200) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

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
        ("platform", text("lap-wp4-e2e")),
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

/// 写 CLI identity bundle（与 node --identity-file 同格式），让 kitx account rename 能离线签名。
fn write_identity_bundle(
    path: &Path,
    issuer_id: &str,
    issuer_root_public_key: &str,
    keys: &DeviceSecretKeys,
    certificate: &JsonValue,
) {
    let material = keys.to_key_material();
    let material_b64 = kitx_network::b64::encode(material.as_bytes());
    let bundle = object(vec![
        ("issuerId", text(issuer_id)),
        ("issuerRootPublicKey", text(issuer_root_public_key)),
        ("keyMaterial", text(&material_b64)),
        ("certificate", certificate.clone()),
        ("clockSkewMs", number(5_000)),
        ("maxRevocationAgeMs", number(300_000)),
    ]);
    std::fs::write(path, to_json_string(&bundle)).expect("write identity bundle");
}

fn device_display_name(devices: &JsonValue, node_id: &str) -> Option<String> {
    devices
        .lookup("devices")
        .and_then(JsonValue::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|device| {
                    device.lookup("node_id").and_then(JsonValue::as_str) == Some(node_id)
                })
                .and_then(|device| device.lookup("display_name").and_then(JsonValue::as_str))
        })
        .map(str::to_string)
}

fn lease_fragment(value: &JsonValue) -> String {
    value
        .lookup("lease")
        .map(to_json_string)
        .unwrap_or_else(|| "null".to_string())
}

fn assert_coordination_security(value: &JsonValue) {
    assert_eq!(
        value.lookup("securityModel").and_then(JsonValue::as_str),
        Some("coordination-only")
    );
    assert_eq!(
        value.lookup("consensus").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        value.lookup("fencing").and_then(JsonValue::as_str),
        Some("none")
    );
    assert_eq!(
        value
            .lookup("safeForAutomaticFailover")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        value.lookup("signedVotes").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        value.lookup("signedLeases").and_then(JsonValue::as_bool),
        Some(false)
    );
}

#[test]
fn wp4_real_cap_three_state_dirs_coordination_only_takeover_recovers_pending_and_sync_is_idempotent(
) {
    let Ok(exe) = std::env::var("KITX_ACCOUNT_WP4_CAP_EXE") else {
        eprintln!("skip lap_wp4_real_cap_e2e: KITX_ACCOUNT_WP4_CAP_EXE not set (use clients/cli/scripts/lap-wp4-real-cap-e2e.ps1)");
        return;
    };
    assert!(
        Path::new(&exe).is_file(),
        "KITX_ACCOUNT_WP4_CAP_EXE does not exist: {exe}"
    );

    let explicit_root = std::env::var("KITX_ACCOUNT_WP4_E2E_ROOT").ok();
    let root = match &explicit_root {
        Some(path) => {
            let path = PathBuf::from(path);
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create wp4 e2e root");
            path
        }
        None => {
            let path =
                std::env::temp_dir().join(format!("kitx-lap-wp4-e2e-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp wp4 e2e root");
            path
        }
    };
    let _root_guard = RootCleanup {
        path: root.clone(),
        keep: explicit_root.is_some(),
    };
    eprintln!("[wp4] root={}", root.display());

    // ---- 真实 CAP：init + spawn + TLS health ----
    let cap_dir = root.join("cap");
    let port = pick_port();
    let base = format!("https://127.0.0.1:{port}");
    let init_output = Command::new(&exe)
        .arg("init")
        .arg("--data-dir")
        .arg(&cap_dir)
        .arg("--issuer-id")
        .arg("wp4.kitx.local")
        .arg("--issuer-name")
        .arg("KitX WP4 CAP")
        .arg("--base-url")
        .arg(&base)
        .arg("--signer")
        .arg("identity")
        .arg("--self-signed")
        .output()
        .expect("run kitx-account init");
    assert!(
        init_output.status.success(),
        "kitx-account init failed: {}",
        String::from_utf8_lossy(&init_output.stderr)
    );
    let cert = cap_dir.join("tls-cert.pem");
    let key = cap_dir.join("tls-key.pem");
    assert!(
        cert.is_file() && key.is_file(),
        "init --self-signed did not produce TLS materials"
    );
    let cert_text = cert.to_string_lossy().to_string();

    let mut cap = spawn_cap(&exe, &cap_dir, port, &cert, &key, &root);
    let mut transport = StdHttpTransport::default()
        .with_tls_ca_pem_file(&cert_text)
        .expect("load CAP self-signed CA");
    assert!(
        wait_health(&mut transport, &base),
        "CAP did not become ready on {base}"
    );
    eprintln!("[wp4] CAP health OK base={base} (https, self-signed TLS CA pinned)");

    let issuer_json = http_json(
        &mut transport,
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
    let issuer_root_public_key = issuer_json
        .lookup("rootPublicKey")
        .and_then(JsonValue::as_str)
        .expect("rootPublicKey")
        .to_string();
    eprintln!("[wp4] issuerId={issuer_id}");

    let login = format!("wp4-{}@example.test", now_ms());
    let password = "correct horse battery staple";
    let created = http_json(
        &mut transport,
        "POST",
        &format!("{base}/v1/accounts"),
        None,
        Some(&object(vec![
            ("loginId", text(&login)),
            ("password", text(password)),
            ("displayName", text("KitX WP4 account")),
        ])),
    )
    .expect("POST /v1/accounts");
    let account_id = created
        .lookup("account")
        .and_then(|account| account.lookup("accountId"))
        .and_then(JsonValue::as_str)
        .expect("account.accountId")
        .to_string();
    let access_token = created
        .lookup("tokens")
        .and_then(|tokens| tokens.lookup("accessToken"))
        .and_then(JsonValue::as_str)
        .expect("tokens.accessToken")
        .to_string();
    eprintln!("[wp4] accountId={account_id}");

    let keys_a = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0xA1u8; 64]));
    let keys_b = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0xB2u8; 64]));
    let keys_c = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0xC3u8; 64]));
    let node_a = keys_a.node_id().as_str().to_string();
    let node_b = keys_b.node_id().as_str().to_string();
    let node_c = keys_c.node_id().as_str().to_string();
    let cert_a = register_device(
        &mut transport,
        &base,
        &access_token,
        &keys_a,
        "WP4 Device A",
    );
    let cert_b = register_device(
        &mut transport,
        &base,
        &access_token,
        &keys_b,
        "WP4 Device B",
    );
    let cert_c = register_device(
        &mut transport,
        &base,
        &access_token,
        &keys_c,
        "WP4 Device C",
    );
    eprintln!("[wp4] nodes nodeId A={node_a} B={node_b} C={node_c}");
    let identity_a = root.join("identity-a.json");
    let identity_b = root.join("identity-b.json");
    let identity_c = root.join("identity-c.json");
    write_identity_bundle(
        &identity_a,
        &issuer_id,
        &issuer_root_public_key,
        &keys_a,
        &cert_a,
    );
    write_identity_bundle(
        &identity_b,
        &issuer_id,
        &issuer_root_public_key,
        &keys_b,
        &cert_b,
    );
    write_identity_bundle(
        &identity_c,
        &issuer_id,
        &issuer_root_public_key,
        &keys_c,
        &cert_c,
    );

    let state_a = root.join("state-a");
    let state_b = root.join("state-b");
    let state_c = root.join("state-c");
    let state_a_text = state_a.to_string_lossy().to_string();
    let state_b_text = state_b.to_string_lossy().to_string();
    let state_c_text = state_c.to_string_lossy().to_string();
    let identity_a_text = identity_a.to_string_lossy().to_string();
    let account_state_a = state_a.join("account").join("state.json");
    let account_state_a_text = account_state_a.to_string_lossy().to_string();
    let account_state_b_text = state_b
        .join("account")
        .join("state.json")
        .to_string_lossy()
        .to_string();
    let account_state_c_text = state_c
        .join("account")
        .join("state.json")
        .to_string_lossy()
        .to_string();

    for (state_text, node_id) in [
        (&state_a_text, &node_a),
        (&state_b_text, &node_b),
        (&state_c_text, &node_c),
    ] {
        let initialized = ok_json(run_kitx(&[
            "account",
            "init",
            "--state-dir",
            state_text,
            "--issuer-id",
            &issuer_id,
            "--account-id",
            &account_id,
            "--node-id",
            node_id,
        ]));
        assert_eq!(
            initialized.lookup("created").and_then(JsonValue::as_bool),
            Some(true)
        );
        let synced = ok_json(run_kitx(&[
            "account",
            "sync",
            "--state-dir",
            state_text,
            "--url",
            &base,
            "--token",
            &access_token,
            "--tls-ca",
            &cert_text,
        ]));
        assert_eq!(json_u64(synced.lookup("pendingAfter")), Some(0));
        eprintln!(
            "[wp4] account init+sync nodeId={node_id} revisionAfter={:?} pendingAfter={:?}",
            json_u64(synced.lookup("revisionAfter")),
            json_u64(synced.lookup("pendingAfter"))
        );
    }

    // ---- 离线改名 A：Ed25519 签名，pending 写入 A 的 account state（真实 CAP 仍在线但不使用） ----
    let offline_name = "WP4 Device A (offline rename)";
    let renamed = ok_json(run_kitx(&[
        "account",
        "rename",
        offline_name,
        "--state-dir",
        &state_a_text,
        "--identity-file",
        &identity_a_text,
    ]));
    assert_eq!(
        renamed.lookup("outcome").and_then(JsonValue::as_str),
        Some("added")
    );
    assert_eq!(json_u64(renamed.lookup("pendingCount")), Some(1));
    eprintln!(
        "[wp4] account rename offline pending: {}",
        to_json_string(&renamed)
    );

    // ---- lap init：A 从含 pending 的 account state 导入；B/C 无 pending ----
    let lap_init_a = ok_json(run_kitx(&[
        "lap",
        "init",
        "--state-dir",
        &state_a_text,
        "--issuer-id",
        &issuer_id,
        "--account-id",
        &account_id,
        "--node-id",
        &node_a,
        "--from-account",
        &account_state_a_text,
        "--lease-ttl-ms",
        "60000",
        "--heartbeat-ms",
        "20000",
        "--cooldown-ms",
        "10000",
        "--term",
        "0",
    ]));
    let lap_init_b = ok_json(run_kitx(&[
        "lap",
        "init",
        "--state-dir",
        &state_b_text,
        "--issuer-id",
        &issuer_id,
        "--account-id",
        &account_id,
        "--node-id",
        &node_b,
        "--from-account",
        &account_state_b_text,
        "--lease-ttl-ms",
        "60000",
        "--heartbeat-ms",
        "20000",
        "--cooldown-ms",
        "10000",
        "--term",
        "0",
    ]));
    let lap_init_c = ok_json(run_kitx(&[
        "lap",
        "init",
        "--state-dir",
        &state_c_text,
        "--issuer-id",
        &issuer_id,
        "--account-id",
        &account_id,
        "--node-id",
        &node_c,
        "--from-account",
        &account_state_c_text,
        "--lease-ttl-ms",
        "60000",
        "--heartbeat-ms",
        "20000",
        "--cooldown-ms",
        "10000",
        "--term",
        "0",
    ]));
    assert_eq!(
        lap_init_a.lookup("nodeId").and_then(JsonValue::as_str),
        Some(node_a.as_str())
    );
    assert_eq!(json_u64(lap_init_a.lookup("pendingCount")), Some(1));
    assert_eq!(json_u64(lap_init_b.lookup("pendingCount")), Some(0));
    assert_eq!(json_u64(lap_init_c.lookup("pendingCount")), Some(0));
    let initial_revision = json_u64(lap_init_a.lookup("revision")).expect("initial revision");
    assert_eq!(
        json_u64(lap_init_b.lookup("revision")),
        Some(initial_revision)
    );
    assert_eq!(
        json_u64(lap_init_c.lookup("revision")),
        Some(initial_revision)
    );
    let pending_id_a = lap_init_a
        .lookup("pendingOperationIds")
        .and_then(JsonValue::as_array)
        .and_then(|items| items.first())
        .and_then(JsonValue::as_str)
        .expect("A has one pending operation id")
        .to_string();
    assert_coordination_security(&lap_init_a);
    assert_coordination_security(&lap_init_b);
    assert_coordination_security(&lap_init_c);
    eprintln!(
        "[wp4] lap init (coordination-only): initialRevision={initial_revision} pendingIdA={pending_id_a} pendingCountA=1 B=0 C=0"
    );

    // 合成时间（ms）：不依赖墙钟，便于 heartbeat/expire/cooldown 断言。
    let t0: i64 = 1_000_000;
    let t0s = t0.to_string();
    let members = format!("{node_a},{node_b},{node_c}");
    let vote_aa = format!("{node_a}={node_a}");
    let vote_ba = format!("{node_b}={node_a}");
    let vote_ca = format!("{node_c}={node_a}");

    // ---- term 1：3 个 state dir 用同一成员表/选票；winner=A，grant lease 装到各 monitor ----
    let elect_a = ok_json(run_kitx(&[
        "lap",
        "elect",
        "--coordination-only",
        "--state-dir",
        &state_a_text,
        "--term",
        "1",
        "--members",
        &members,
        "--vote",
        &vote_aa,
        "--vote",
        &vote_ba,
        "--vote",
        &vote_ca,
        "--grant-lease",
        "--now-ms",
        &t0s,
    ]));
    let elect_b = ok_json(run_kitx(&[
        "lap",
        "elect",
        "--coordination-only",
        "--state-dir",
        &state_b_text,
        "--term",
        "1",
        "--members",
        &members,
        "--vote",
        &vote_aa,
        "--vote",
        &vote_ba,
        "--vote",
        &vote_ca,
        "--grant-lease",
        "--now-ms",
        &t0s,
    ]));
    let elect_c = ok_json(run_kitx(&[
        "lap",
        "elect",
        "--coordination-only",
        "--state-dir",
        &state_c_text,
        "--term",
        "1",
        "--members",
        &members,
        "--vote",
        &vote_aa,
        "--vote",
        &vote_ba,
        "--vote",
        &vote_ca,
        "--grant-lease",
        "--now-ms",
        &t0s,
    ]));
    assert_eq!(json_u64(elect_a.lookup("term")), Some(1));
    assert_eq!(
        elect_a.lookup("role").and_then(JsonValue::as_str),
        Some("coordinator")
    );
    assert_eq!(
        elect_b.lookup("role").and_then(JsonValue::as_str),
        Some("participant")
    );
    assert_eq!(
        elect_c.lookup("role").and_then(JsonValue::as_str),
        Some("participant")
    );
    for elected in [&elect_a, &elect_b, &elect_c] {
        assert_eq!(
            elected
                .lookup("lease")
                .and_then(|lease| lease.lookup("holder"))
                .and_then(JsonValue::as_str),
            Some(node_a.as_str())
        );
        assert_eq!(
            elected
                .lookup("election")
                .and_then(|election| election.lookup("winner"))
                .and_then(JsonValue::as_str),
            Some(node_a.as_str())
        );
    }
    assert_eq!(json_u64(elect_a.lookup("pendingCount")), Some(1));
    assert_coordination_security(&elect_a);
    assert_coordination_security(&elect_b);
    assert_coordination_security(&elect_c);
    let expires1 = json_u64(
        elect_a
            .lookup("lease")
            .and_then(|lease| lease.lookup("expiresAtMs")),
    )
    .expect("lease expiresAtMs");
    eprintln!(
        "[wp4] term1 elect+grant: nodeId={node_a} term=1 lease={} holder={node_a} pendingCount=1 role=coordinator",
        lease_fragment(&elect_a)
    );

    // ---- heartbeat：A 当前 holder+term 的有效租约续租（expires 增大） ----
    let t_heartbeat = (t0 + 1_000).to_string();
    let heartbeat = ok_json(run_kitx(&[
        "lap",
        "lease",
        "--state-dir",
        &state_a_text,
        "--heartbeat",
        "--now-ms",
        &t_heartbeat,
    ]));
    let renewed_expires = json_u64(heartbeat.lookup("renewedExpiresAtMs")).expect("renewed expiry");
    assert!(
        renewed_expires > expires1,
        "heartbeat must extend lease: {expires1} -> {renewed_expires}"
    );
    assert_eq!(
        json_u64(
            heartbeat
                .lookup("lease")
                .and_then(|lease| lease.lookup("expiresAtMs"))
        ),
        Some(renewed_expires)
    );
    eprintln!(
        "[wp4] heartbeat: nodeId={node_a} term={:?} lease={} renewedExpiresAtMs={renewed_expires} pendingCount={:?}",
        json_u64(heartbeat.lookup("term")),
        lease_fragment(&heartbeat),
        json_u64(heartbeat.lookup("pendingCount"))
    );

    // ---- 让当前 LAP 失效：推进时间到租约过期之后，三节点 observe -> lease 清空/冷却 ----
    let expire_now = renewed_expires + 1;
    let expire_now_s = expire_now.to_string();
    for (label, state_text) in [
        ("A", &state_a_text),
        ("B", &state_b_text),
        ("C", &state_c_text),
    ] {
        let observed = ok_json(run_kitx(&[
            "lap",
            "lease",
            "--state-dir",
            state_text,
            "--observe",
            "--now-ms",
            &expire_now_s,
        ]));
        assert_eq!(
            observed
                .lookup("observedLeaseState")
                .and_then(JsonValue::as_str),
            Some("expired"),
            "node {label} lease must be expired at {expire_now}"
        );
        assert_eq!(
            observed.lookup("leaseState").and_then(JsonValue::as_str),
            Some("none")
        );
        assert!(matches!(observed.lookup("lease"), Some(JsonValue::Null)));
        assert_eq!(
            json_u64(observed.lookup("cooldownUntilMs")),
            Some((expire_now + 10_000) as u64)
        );
    }
    eprintln!(
        "[wp4] coordinator lease invalidated by expiry: nodeId={node_a} previousHolder={node_a} term=1 expireNow={expire_now} observedLeaseState=expired"
    );

    // ---- 接替者 B：recover --from A C -> 取最新 confirmed snapshot + pending 并集 ----
    let t2 = expire_now + 10_001; // 超过 cooldownUntilMs
    let t2s = t2.to_string();
    let recovered = ok_json(run_kitx(&[
        "lap",
        "recover",
        "--coordination-only",
        "--state-dir",
        &state_b_text,
        "--from",
        &state_a_text,
        "--from",
        &state_c_text,
        "--term",
        "2",
        "--now-ms",
        &t2s,
    ]));
    assert_eq!(json_u64(recovered.lookup("term")), Some(2));
    assert_eq!(json_u64(recovered.lookup("pendingCount")), Some(1));
    assert_eq!(json_u64(recovered.lookup("recoveredFrom")), Some(2));
    assert_eq!(
        recovered.lookup("leaseState").and_then(JsonValue::as_str),
        Some("none")
    );
    assert_coordination_security(&recovered);
    assert!(matches!(recovered.lookup("lease"), Some(JsonValue::Null)));
    let recovered_pending_id = recovered
        .lookup("pendingOperationIds")
        .and_then(JsonValue::as_array)
        .and_then(|items| items.first())
        .and_then(JsonValue::as_str)
        .expect("recovered pending operation id");
    assert_eq!(
        recovered_pending_id, pending_id_a,
        "recover must preserve A's pending operation"
    );
    eprintln!(
        "[wp4] recover: nodeId={node_b} term=2 lease=null holder={:?} pendingCount={:?} pendingOperationId={recovered_pending_id}",
        recovered.lookup("holder").and_then(JsonValue::as_str),
        json_u64(recovered.lookup("pendingCount"))
    );

    // ---- B 在 term 2 当选新 LAP：same members，三票给 B，grant lease ----
    let vote_ab = format!("{node_a}={node_b}");
    let vote_bb = format!("{node_b}={node_b}");
    let vote_cb = format!("{node_c}={node_b}");
    let elect_b2 = ok_json(run_kitx(&[
        "lap",
        "elect",
        "--coordination-only",
        "--state-dir",
        &state_b_text,
        "--term",
        "2",
        "--members",
        &members,
        "--vote",
        &vote_ab,
        "--vote",
        &vote_bb,
        "--vote",
        &vote_cb,
        "--grant-lease",
        "--now-ms",
        &t2s,
    ]));
    assert_eq!(json_u64(elect_b2.lookup("term")), Some(2));
    assert_eq!(
        elect_b2.lookup("role").and_then(JsonValue::as_str),
        Some("coordinator")
    );
    assert_eq!(
        elect_b2
            .lookup("lease")
            .and_then(|lease| lease.lookup("holder"))
            .and_then(JsonValue::as_str),
        Some(node_b.as_str())
    );
    assert_eq!(json_u64(elect_b2.lookup("pendingCount")), Some(1));
    eprintln!(
        "[wp4] term2 elect+grant: nodeId={node_b} term=2 lease={} holder={node_b} pendingCount=1",
        lease_fragment(&elect_b2)
    );

    // ---- 真实 CAP 同步：pending accepted=1，revision 前进，pending 清空 ----
    let sync_b1 = ok_json(run_kitx(&[
        "lap",
        "sync",
        "--state-dir",
        &state_b_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &cert_text,
    ]));
    assert_eq!(
        json_u64(sync_b1.lookup("pendingBefore")),
        Some(1),
        "syncB1: {:?}",
        sync_b1
    );
    assert_eq!(
        json_u64(sync_b1.lookup("accepted")),
        Some(1),
        "syncB1: {:?}",
        sync_b1
    );
    assert_eq!(
        json_u64(sync_b1.lookup("pendingAfter")),
        Some(0),
        "syncB1: {:?}",
        sync_b1
    );
    assert_eq!(json_u64(sync_b1.lookup("rejected")), Some(0));
    assert_eq!(json_u64(sync_b1.lookup("conflict")), Some(0));
    let rev_before = json_u64(sync_b1.lookup("revisionBefore")).expect("revisionBefore");
    let rev_after = json_u64(sync_b1.lookup("revisionAfter")).expect("revisionAfter");
    assert!(
        rev_after > rev_before,
        "accepted rename must advance revision: {:?}",
        sync_b1
    );
    assert_eq!(json_u64(sync_b1.lookup("term")), Some(2));
    assert_eq!(
        sync_b1.lookup("holder").and_then(JsonValue::as_str),
        Some(node_b.as_str())
    );
    eprintln!(
        "[wp4] sync accepted: nodeId={node_b} term=2 holder={node_b} pendingBefore=1 pendingAfter=0 accepted=1 revision={rev_before}->{rev_after} report={}",
        to_json_string(&sync_b1)
    );

    // ---- 重复 sync：不重复生效 ----
    let sync_b2 = ok_json(run_kitx(&[
        "lap",
        "sync",
        "--state-dir",
        &state_b_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &cert_text,
    ]));
    assert_eq!(
        json_u64(sync_b2.lookup("accepted")),
        Some(0),
        "syncB2: {:?}",
        sync_b2
    );
    assert_eq!(
        json_u64(sync_b2.lookup("changesReceived")),
        Some(0),
        "syncB2: {:?}",
        sync_b2
    );
    assert_eq!(json_u64(sync_b2.lookup("pendingBefore")), Some(0));
    assert_eq!(json_u64(sync_b2.lookup("pendingAfter")), Some(0));
    assert_eq!(json_u64(sync_b2.lookup("revisionBefore")), Some(rev_after));
    assert_eq!(json_u64(sync_b2.lookup("revisionAfter")), Some(rev_after));
    let status_b_after = ok_json(run_kitx(&[
        "lap",
        "status",
        "--state-dir",
        &state_b_text,
        "--now-ms",
        &(t2 + 1_000).to_string(),
    ]));
    assert_eq!(json_u64(status_b_after.lookup("pendingCount")), Some(0));
    assert_eq!(json_u64(status_b_after.lookup("revision")), Some(rev_after));
    assert_coordination_security(&status_b_after);
    eprintln!(
        "[wp4] repeat sync idempotent: nodeId={node_b} term=2 holder={node_b} pendingAfter=0 accepted=0 changesReceived=0 revision={rev_after} status={}",
        to_json_string(&status_b_after)
    );

    // ---- 另一台设备 C 重新 sync account state 后看到被接受的离线改名（CAP 侧真实生效） ----
    let sync_c = ok_json(run_kitx(&[
        "account",
        "sync",
        "--state-dir",
        &state_c_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &cert_text,
    ]));
    assert_eq!(json_u64(sync_c.lookup("pendingAfter")), Some(0));
    let devices_c = ok_json(run_kitx(&[
        "account",
        "devices",
        "--state-dir",
        &state_c_text,
    ]));
    assert_eq!(
        device_display_name(&devices_c, &node_a).as_deref(),
        Some(offline_name),
        "C must see A's accepted rename: {:?}",
        devices_c
    );
    eprintln!(
        "[wp4] C sees A displayName={:?} after account sync (revisionAfter={:?})",
        device_display_name(&devices_c, &node_a),
        json_u64(sync_c.lookup("revisionAfter"))
    );

    cap.kill();
    eprintln!(
        "[wp4] PASS: 3 state dirs A/B/C + real CAP: term1 coordinator A -> heartbeat -> expiry -> B recover(pending=1) -> term2 coordinator B -> accepted=1 -> repeat accepted=0 changesReceived=0"
    );
}
