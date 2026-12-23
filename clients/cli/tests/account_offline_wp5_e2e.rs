//! WP5：真实 Ed25519 TLS CAP 的「离线改名 → 重启 pending → 重连双向同步/幂等」e2e。
//!
//! 环境门：KITX_ACCOUNT_WP5_CAP_EXE 指向已构建的 kitx-account.exe；未设置 → skip（pass）。
//! 配套脚本：clients/cli/scripts/account-cli-wp5-e2e.ps1。
//!
//! 测试自己 init / spawn / 停止 / 重启真实 CAP（--signer identity --self-signed，文件存储），
//! 用真实 HTTPS（rustls + --tls-ca）创建账户、注册设备 A/B，然后：
//!   sync A/B → 停 CAP → kitx account rename A（离线 Ed25519 签名 → pending 持久化）
//!   → 新 CLI 进程 show 仍 pending=1 / pending 列出 → 重启 CAP → sync A accepted=1
//!   → B sync 后 devices 显示 A 新名 → 再次 sync A/B accepted=0、changesReceived=0
//!   → B 端签名改名 submit → sync B accepted=1 → A sync 看到 B 新名。
//! 全程是真实 CAP（数据目录持久化，不是 InMemoryCap）。

use std::fs::File;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_account::{AccountScope, HttpRequest, HttpTransport, OperationEnvelope, StdHttpTransport};
use kitx_identity::{
    DeviceKeyMaterial, DeviceRegistrationProof, DeviceSecretKeys, DOMAIN_ACCOUNT_OPERATION,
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

/// 测试临时根目录：Drop 时删除（声明在 CapProcess 之前，保证先杀 CAP 再删文件）。
struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        if std::env::var("KITX_ACCOUNT_WP5_E2E_KEEP").is_ok() {
            eprintln!("[wp5] keeping temp root: {}", self.0.display());
            return;
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 测试自己 spawn 的真实 CAP 子进程；Drop 时精确按 PID kill + wait。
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
        ("platform", text("account-offline-wp5-e2e")),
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

#[test]
fn wp5_offline_rename_survives_restart_and_syncs_bidirectionally() {
    let Ok(exe) = std::env::var("KITX_ACCOUNT_WP5_CAP_EXE") else {
        eprintln!("skip account_offline_wp5_e2e: KITX_ACCOUNT_WP5_CAP_EXE not set (use clients/cli/scripts/account-cli-wp5-e2e.ps1)");
        return;
    };
    assert!(
        Path::new(&exe).is_file(),
        "KITX_ACCOUNT_WP5_CAP_EXE does not exist: {exe}"
    );

    let root = std::env::temp_dir().join(format!("kitx-account-wp5-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create temp root");
    let _root_guard = TempRoot(root.clone());

    let data_dir = root.join("cap");
    let init_output = Command::new(&exe)
        .arg("init")
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--issuer-id")
        .arg("wp5.kitx.local")
        .arg("--issuer-name")
        .arg("KitX WP5 CAP")
        .arg("--base-url")
        .arg("https://127.0.0.1:56896")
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
    let cert = data_dir.join("tls-cert.pem");
    let key = data_dir.join("tls-key.pem");
    assert!(
        cert.is_file() && key.is_file(),
        "init --self-signed did not produce TLS materials"
    );
    let cert_text = cert.to_string_lossy().to_string();

    // ---- 启动真实 CAP（Ed25519 identity signer + 自签 TLS 1.3）----
    let mut port = pick_port();
    let mut base = format!("https://127.0.0.1:{port}");
    let mut cap = spawn_cap(&exe, &data_dir, port, &cert, &key, &root);
    let mut transport = StdHttpTransport::default()
        .with_tls_ca_pem_file(&cert_text)
        .expect("load CAP self-signed CA");
    assert!(
        wait_health(&mut transport, &base),
        "CAP did not become ready on {base}"
    );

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

    let login = format!("wp5-{}@example.test", now_ms());
    let password = "correct horse battery staple";
    let created = http_json(
        &mut transport,
        "POST",
        &format!("{base}/v1/accounts"),
        None,
        Some(&object(vec![
            ("loginId", text(&login)),
            ("password", text(password)),
            ("displayName", text("KitX WP5 account")),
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

    let keys_a = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0xA1u8; 64]));
    let keys_b = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0xB2u8; 64]));
    let node_a = keys_a.node_id().as_str().to_string();
    let node_b = keys_b.node_id().as_str().to_string();
    let cert_a = register_device(
        &mut transport,
        &base,
        &access_token,
        &keys_a,
        "WP5 Device A",
    );
    let _cert_b = register_device(
        &mut transport,
        &base,
        &access_token,
        &keys_b,
        "WP5 Device B",
    );

    let identity_a = root.join("identity-a.json");
    write_identity_bundle(
        &identity_a,
        &issuer_id,
        &issuer_root_public_key,
        &keys_a,
        &cert_a,
    );
    let identity_a_text = identity_a.to_string_lossy().to_string();

    // A 用 --state-dir（默认 <dir>/account/state.json）；B 用 --state（显式文件）。
    let state_a_dir = root.join("state-a");
    let state_a_dir_text = state_a_dir.to_string_lossy().to_string();
    let state_a_file = state_a_dir.join("account").join("state.json");
    let state_b = root.join("state-b.json");
    let state_b_text = state_b.to_string_lossy().to_string();

    let init_a = ok_json(run_kitx(&[
        "account",
        "init",
        "--state-dir",
        &state_a_dir_text,
        "--issuer-id",
        &issuer_id,
        "--account-id",
        &account_id,
        "--node-id",
        &node_a,
    ]));
    assert_eq!(
        init_a.lookup("created").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(
        state_a_file.is_file(),
        "state-dir init must create account/state.json"
    );

    let init_b = ok_json(run_kitx(&[
        "account",
        "init",
        "--state",
        &state_b_text,
        "--issuer-id",
        &issuer_id,
        "--account-id",
        &account_id,
        "--node-id",
        &node_b,
    ]));
    assert_eq!(
        init_b.lookup("created").and_then(JsonValue::as_bool),
        Some(true)
    );

    let sync_a1 = ok_json(run_kitx(&[
        "account",
        "sync",
        "--state-dir",
        &state_a_dir_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &cert_text,
    ]));
    assert_eq!(
        json_u64(sync_a1.lookup("pendingAfter")),
        Some(0),
        "sync A1: {sync_a1:?}"
    );
    eprintln!(
        "[wp5] initial sync A: revisionAfter={:?} pendingAfter={:?}",
        json_u64(sync_a1.lookup("revisionAfter")),
        json_u64(sync_a1.lookup("pendingAfter"))
    );
    let sync_b1 = ok_json(run_kitx(&[
        "account",
        "sync",
        "--state",
        &state_b_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &cert_text,
    ]));
    assert_eq!(
        json_u64(sync_b1.lookup("pendingAfter")),
        Some(0),
        "sync B1: {sync_b1:?}"
    );
    eprintln!(
        "[wp5] initial sync B: revisionAfter={:?} pendingAfter={:?}",
        json_u64(sync_b1.lookup("revisionAfter")),
        json_u64(sync_b1.lookup("pendingAfter"))
    );

    // ---- CAP 停机：离线改名 ----
    cap.kill();
    let down = transport.send(HttpRequest {
        method: "GET".to_string(),
        url: format!("{base}/v1/health"),
        headers: vec![("Accept".to_string(), "application/json".to_string())],
        body: Vec::new(),
    });
    assert!(
        down.is_err(),
        "CAP must be down for the offline part: {:?}",
        down.map(|response| response.status)
    );

    let offline_name = "WP5 Device A (offline rename)";
    let renamed_offline = ok_json(run_kitx(&[
        "account",
        "rename",
        offline_name,
        "--state-dir",
        &state_a_dir_text,
        "--identity-file",
        &identity_a_text,
    ]));
    assert_eq!(
        renamed_offline
            .lookup("outcome")
            .and_then(JsonValue::as_str),
        Some("added"),
        "offline rename: {renamed_offline:?}"
    );
    assert_eq!(json_u64(renamed_offline.lookup("pendingCount")), Some(1));
    assert_eq!(
        renamed_offline.lookup("type").and_then(JsonValue::as_str),
        Some("Device.Rename")
    );
    eprintln!(
        "[wp5] offline rename result: {}",
        to_json_string(&renamed_offline)
    );

    // 重启 CLI（新进程）加载 state：pending 仍在。
    let show_pending = ok_json(run_kitx(&[
        "account",
        "show",
        "--state-dir",
        &state_a_dir_text,
    ]));
    assert_eq!(
        json_u64(show_pending.lookup("pendingCount")),
        Some(1),
        "pending must survive CLI restart: {show_pending:?}"
    );
    let pending_view = ok_json(run_kitx(&[
        "account",
        "pending",
        "--state-dir",
        &state_a_dir_text,
    ]));
    assert_eq!(json_u64(pending_view.lookup("pendingCount")), Some(1));
    let pending_items = pending_view
        .lookup("pending")
        .and_then(JsonValue::as_array)
        .expect("pending array");
    assert_eq!(pending_items.len(), 1);
    assert_eq!(
        pending_items[0].lookup("type").and_then(JsonValue::as_str),
        Some("Device.Rename")
    );
    assert_eq!(
        pending_items[0]
            .lookup("payload")
            .and_then(|payload| payload.lookup("name"))
            .and_then(JsonValue::as_str),
        Some(offline_name)
    );

    let state_value = parse_json(&std::fs::read_to_string(&state_a_file).expect("read state file"))
        .expect("account state is JSON");
    assert_eq!(
        state_value
            .lookup("pending")
            .and_then(JsonValue::as_array)
            .map(|items| items.len()),
        Some(1),
        "state file must persist the pending rename"
    );
    assert_eq!(json_u64(state_value.lookup("localSequence")), Some(1));
    eprintln!(
        "[wp5] after CLI restart: pendingCount={:?} pendingItem={} localSequence={:?}",
        json_u64(show_pending.lookup("pendingCount")),
        to_json_string(&pending_items[0]),
        json_u64(state_value.lookup("localSequence"))
    );

    // ---- CAP 恢复（新端口；state 不依赖 URL）→ sync 补交 ----
    port = pick_port();
    base = format!("https://127.0.0.1:{port}");
    cap = spawn_cap(&exe, &data_dir, port, &cert, &key, &root);
    assert!(
        wait_health(&mut transport, &base),
        "restarted CAP did not become ready on {base}"
    );

    let sync_a2 = ok_json(run_kitx(&[
        "account",
        "sync",
        "--state-dir",
        &state_a_dir_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &cert_text,
    ]));
    assert_eq!(
        json_u64(sync_a2.lookup("accepted")),
        Some(1),
        "offline rename should be accepted after CAP recovery: {sync_a2:?}"
    );
    assert_eq!(json_u64(sync_a2.lookup("pendingBefore")), Some(1));
    assert_eq!(json_u64(sync_a2.lookup("pendingAfter")), Some(0));
    eprintln!("[wp5] reconnect sync A: {}", to_json_string(&sync_a2));
    assert!(
        json_u64(sync_a2.lookup("revisionAfter")).unwrap_or(0)
            > json_u64(sync_a2.lookup("revisionBefore")).unwrap_or(0),
        "accepted rename must advance the revision: {sync_a2:?}"
    );

    let sync_b2 = ok_json(run_kitx(&[
        "account",
        "sync",
        "--state",
        &state_b_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &cert_text,
    ]));
    assert_eq!(
        json_u64(sync_b2.lookup("pendingAfter")),
        Some(0),
        "sync B2: {sync_b2:?}"
    );
    let devices_b = ok_json(run_kitx(&["account", "devices", "--state", &state_b_text]));
    assert_eq!(
        device_display_name(&devices_b, &node_a).as_deref(),
        Some(offline_name),
        "second device must see A's rename after syncing: {devices_b:?}"
    );
    eprintln!(
        "[wp5] second device B sees A displayName={:?}",
        device_display_name(&devices_b, &node_a)
    );

    // 重复 sync 幂等：accepted=0、changesReceived=0、revision 不动。
    let sync_a3 = ok_json(run_kitx(&[
        "account",
        "sync",
        "--state-dir",
        &state_a_dir_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &cert_text,
    ]));
    assert_eq!(
        json_u64(sync_a3.lookup("accepted")),
        Some(0),
        "second sync must not accept again: {sync_a3:?}"
    );
    assert_eq!(
        json_u64(sync_a3.lookup("changesReceived")),
        Some(0),
        "second sync must receive no changes: {sync_a3:?}"
    );
    assert_eq!(
        json_u64(sync_a3.lookup("revisionBefore")),
        json_u64(sync_a3.lookup("revisionAfter"))
    );
    let sync_b3 = ok_json(run_kitx(&[
        "account",
        "sync",
        "--state",
        &state_b_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &cert_text,
    ]));
    assert_eq!(json_u64(sync_b3.lookup("accepted")), Some(0));
    assert_eq!(json_u64(sync_b3.lookup("changesReceived")), Some(0));
    eprintln!("[wp5] repeat sync A: {}", to_json_string(&sync_a3));
    eprintln!("[wp5] repeat sync B: {}", to_json_string(&sync_b3));

    // ---- 反向：B 端用 Ed25519 签名的 Device.Rename → submit（离线入 pending）→ sync 接受 ----
    let show_b = ok_json(run_kitx(&["account", "show", "--state", &state_b_text]));
    let base_revision_b = json_u64(show_b.lookup("revision")).expect("B revision");
    let online_name = "WP5 Device B (online rename)";
    let scope = AccountScope::new(issuer_id.clone(), account_id.clone());
    let mut operation = OperationEnvelope::new(
        &scope,
        format!("{node_b}:1"),
        node_b.clone(),
        1,
        "Device.Rename",
        node_b.clone(),
        object(vec![("name", text(online_name))]),
        base_revision_b,
        "",
    );
    let signing_payload = operation.signing_payload().expect("signing payload");
    let signature = keys_b
        .sign(DOMAIN_ACCOUNT_OPERATION, &signing_payload)
        .expect("sign Device.Rename (B)");
    operation.signature = signature.to_base64url();
    let envelope_b = root.join("rename-b.json");
    std::fs::write(&envelope_b, to_json_string(&operation.to_json_value()))
        .expect("write envelope");
    let envelope_b_text = envelope_b.to_string_lossy().to_string();

    let submitted_b = ok_json(run_kitx(&[
        "account",
        "submit",
        &envelope_b_text,
        "--state",
        &state_b_text,
    ]));
    assert_eq!(
        submitted_b.lookup("outcome").and_then(JsonValue::as_str),
        Some("added"),
        "submit B: {submitted_b:?}"
    );
    assert_eq!(json_u64(submitted_b.lookup("pendingCount")), Some(1));
    let sync_b4 = ok_json(run_kitx(&[
        "account",
        "sync",
        "--state",
        &state_b_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &cert_text,
    ]));
    assert_eq!(
        json_u64(sync_b4.lookup("accepted")),
        Some(1),
        "B's rename should be accepted: {sync_b4:?}"
    );
    assert_eq!(json_u64(sync_b4.lookup("pendingAfter")), Some(0));
    eprintln!("[wp5] B rename accepted: {}", to_json_string(&sync_b4));

    let sync_a4 = ok_json(run_kitx(&[
        "account",
        "sync",
        "--state-dir",
        &state_a_dir_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &cert_text,
    ]));
    assert_eq!(
        json_u64(sync_a4.lookup("pendingAfter")),
        Some(0),
        "sync A4: {sync_a4:?}"
    );
    let devices_a = ok_json(run_kitx(&[
        "account",
        "devices",
        "--state-dir",
        &state_a_dir_text,
    ]));
    assert_eq!(
        device_display_name(&devices_a, &node_b).as_deref(),
        Some(online_name),
        "A must see B's rename (bidirectional): {devices_a:?}"
    );
    eprintln!(
        "[wp5] A sees B displayName={:?}",
        device_display_name(&devices_a, &node_b)
    );

    // 最后再确认一轮幂等（A 端）。
    let sync_a5 = ok_json(run_kitx(&[
        "account",
        "sync",
        "--state-dir",
        &state_a_dir_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &cert_text,
    ]));
    assert_eq!(json_u64(sync_a5.lookup("accepted")), Some(0));
    assert_eq!(json_u64(sync_a5.lookup("changesReceived")), Some(0));
    eprintln!("[wp5] final repeat sync A: {}", to_json_string(&sync_a5));

    cap.kill();
    eprintln!("wp5 e2e OK: nodeA={node_a} nodeB={node_b} account={account_id}");
}
