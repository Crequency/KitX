//! WP4 认证 LAP 真实验收（R18P1-02 方案 B）：同拓扑 3 个 state dirs A/B/C 共享一个真实 Ed25519 TLS CAP
//! （KitX-Cloud kitx-account.exe）。主证据是 authenticated 模式，不是旧 coordination-only 回归。
//!
//! 流程：真实 CAP init + 注册 A/B/C 设备（真实 issuer 证书）→ account init/sync → A 离线 rename(pending=1)
//! → 生成 pinned member book（3 张真实 DeviceCertificate）→ lap init --security-mode authenticated →
//! 各设备用 identity-file 真实 Ed25519 key 调 lap auth-vote → lap elect term1 用 3 张签名票 →
//! quorum TermCertificate + 仅 winner A 签的 SignedLapLease → signed heartbeat 新 leaseId →
//! 到 expiry 后 A lease --observe 清 auth.lease → B recover --from A C --term 2 (需 authenticated 来源，
//! 新 term > lastSeenTerm；pending 不丢) → 用 3 张 term2 签名票 elect B + grant lease → lap sync 真实 CAP:
//! pendingBefore=1 accepted=1 pendingAfter=0 revision 前进 → 重复 sync accepted=0 changesReceived=0 →
//! C account sync 看到 A 的改名。
//! 负例（CLI）：authenticated state 拒绝 raw --members/--vote；篡改 candidate/term/voter、伪造签名、
//! nonmember 签名票、重复/改票、低 term 都被拒；旧 unsigned coordination state 走认证路径被
//! insecure_state 拒绝。租约旧 leaseId replay / low-term / quorum 边界的更细单测见
//! runtime/account/tests/lap_auth.rs。
//!
//! 环境门：KITX_ACCOUNT_WP4_CAP_EXE = 已构建的 kitx-account.exe（未设置时 skip，返回 pass）
//!         KITX_ACCOUNT_WP4_AUTH_E2E_ROOT = 可选；测试 state/identity/CAP 工件目录（必须 .meta 下）。
//! 认证证书有真实有效期，所以本测试用真实墙钟 now_ms() 为 t0，再用 --now-ms 推进来验证 heartbeat/expiry。
//! 边界：认证协调器不是共识/BFT；fencing 仅本机 high-water，不约束 CAP/资源消费方；成员证书/簿由调用方提供。

use std::fs::File;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_account::{
    AccountScope, HttpRequest, HttpTransport, LapVote, SignedLapVote, StdHttpTransport,
    LAP_VOTE_DOMAIN,
};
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

fn assert_auth_security(value: &JsonValue) {
    assert_eq!(
        value.lookup("securityModel").and_then(JsonValue::as_str),
        Some("authenticated")
    );
    assert_eq!(
        value.lookup("consensus").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        value.lookup("fencing").and_then(JsonValue::as_str),
        Some("term+lease")
    );
    assert_eq!(
        value
            .lookup("safeForAutomaticFailover")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        value.lookup("signedVotes").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        value.lookup("signedLeases").and_then(JsonValue::as_bool),
        Some(true)
    );
}

fn failed_kitx(args: &[&str], context: &str) -> String {
    let output = run_kitx(args);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !output.status.success(),
        "{context}: expected kitx failure but succeeded: stdout={stdout} stderr={stderr}"
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "{context}: unexpected exit code: stderr={stderr} stdout={stdout}"
    );
    assert!(!stderr.is_empty(), "{context}: empty stderr");
    stderr
}

fn write_signed_vote_json(path: &Path, signed: &SignedLapVote) {
    std::fs::write(path, to_json_string(&signed.to_json())).expect("write signed vote JSON");
}

#[test]
fn wp4_auth_real_cap_three_state_dirs_signed_quorum_lease_recover_sync() {
    let Ok(exe) = std::env::var("KITX_ACCOUNT_WP4_CAP_EXE") else {
        eprintln!("skip lap_wp4_auth_e2e: KITX_ACCOUNT_WP4_CAP_EXE not set (use clients/cli/scripts/lap-wp4-auth-e2e.ps1)");
        return;
    };
    assert!(
        Path::new(&exe).is_file(),
        "KITX_ACCOUNT_WP4_CAP_EXE does not exist: {exe}"
    );

    let explicit_root = std::env::var("KITX_ACCOUNT_WP4_AUTH_E2E_ROOT").ok();
    let root = match &explicit_root {
        Some(path) => {
            let path = PathBuf::from(path);
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create wp4 auth e2e root");
            path
        }
        None => {
            let path =
                std::env::temp_dir().join(format!("kitx-lap-wp4-auth-e2e-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp wp4 auth e2e root");
            path
        }
    };
    let _root_guard = RootCleanup {
        path: root.clone(),
        keep: explicit_root.is_some(),
    };
    eprintln!("[wp4-auth] root={}", root.display());

    // ---- 真实 CAP：init + spawn + TLS health ----
    let cap_dir = root.join("cap");
    let port = pick_port();
    let base = format!("https://127.0.0.1:{port}");
    let init_output = Command::new(&exe)
        .arg("init")
        .arg("--data-dir")
        .arg(&cap_dir)
        .arg("--issuer-id")
        .arg("wp4auth.kitx.local")
        .arg("--issuer-name")
        .arg("KitX WP4 Auth CAP")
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
    eprintln!("[wp4-auth] CAP health OK base={base} (https, self-signed TLS CA pinned)");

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
    eprintln!("[wp4-auth] issuerId={issuer_id}");

    let login = format!("wp4-auth-{}@example.test", now_ms());
    let password = "correct horse battery staple";
    let created = http_json(
        &mut transport,
        "POST",
        &format!("{base}/v1/accounts"),
        None,
        Some(&object(vec![
            ("loginId", text(&login)),
            ("password", text(password)),
            ("displayName", text("KitX WP4 Auth account")),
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
    eprintln!("[wp4-auth] accountId={account_id}");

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
        "WP4 Auth Device A",
    );
    let cert_b = register_device(
        &mut transport,
        &base,
        &access_token,
        &keys_b,
        "WP4 Auth Device B",
    );
    let cert_c = register_device(
        &mut transport,
        &base,
        &access_token,
        &keys_c,
        "WP4 Auth Device C",
    );
    eprintln!("[wp4-auth] nodes nodeId A={node_a} B={node_b} C={node_c}");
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
    let identity_b_text = identity_b.to_string_lossy().to_string();
    let identity_c_text = identity_c.to_string_lossy().to_string();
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
    }

    // ---- A 离线改名：pending=1（稍后由 term2 的 B 同步到真实 CAP） ----
    let offline_name = "WP4 Auth Device A (offline rename)";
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

    // ---- pinned member book：只用真实 CAP 签发且由 issuer root 验过的 3 张设备证书 ----
    let members_value = object(vec![
        ("schema", text("kitx.lap.members/1")),
        (
            "scope",
            object(vec![
                ("issuerId", text(&issuer_id)),
                ("accountId", text(&account_id)),
            ]),
        ),
        ("issuerRootPublicKey", text(&issuer_root_public_key)),
        ("membershipRevision", number(1)),
        (
            "members",
            JsonValue::Array(vec![
                object(vec![("certificate", cert_a.clone())]),
                object(vec![("certificate", cert_b.clone())]),
                object(vec![("certificate", cert_c.clone())]),
            ]),
        ),
    ]);
    let members_path = root.join("members.json");
    let members_path_text = members_path.to_string_lossy().to_string();
    std::fs::write(&members_path, to_json_string(&members_value)).expect("write members book");

    // ---- lap init authenticated：A 从含 pending 的 account state 导入 ----
    let lap_init_a = ok_json(run_kitx(&[
        "lap",
        "init",
        "--security-mode",
        "authenticated",
        "--members-file",
        &members_path_text,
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
        "5000",
        "--heartbeat-ms",
        "2000",
        "--cooldown-ms",
        "1000",
        "--term",
        "0",
    ]));
    let lap_init_b = ok_json(run_kitx(&[
        "lap",
        "init",
        "--security-mode",
        "authenticated",
        "--members-file",
        &members_path_text,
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
        "5000",
        "--heartbeat-ms",
        "2000",
        "--cooldown-ms",
        "1000",
        "--term",
        "0",
    ]));
    let lap_init_c = ok_json(run_kitx(&[
        "lap",
        "init",
        "--security-mode",
        "authenticated",
        "--members-file",
        &members_path_text,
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
        "5000",
        "--heartbeat-ms",
        "2000",
        "--cooldown-ms",
        "1000",
        "--term",
        "0",
    ]));
    assert_auth_security(&lap_init_a);
    assert_auth_security(&lap_init_b);
    assert_auth_security(&lap_init_c);
    assert_eq!(json_u64(lap_init_a.lookup("pendingCount")), Some(1));
    assert_eq!(json_u64(lap_init_b.lookup("pendingCount")), Some(0));
    assert_eq!(json_u64(lap_init_c.lookup("pendingCount")), Some(0));
    assert_eq!(json_u64(lap_init_a.lookup("membershipRevision")), Some(1));
    assert_eq!(json_u64(lap_init_a.lookup("lastSeenTerm")), Some(0));
    assert_eq!(
        json_u64(lap_init_a.lookup("highWaterFencingToken")),
        Some(0)
    );
    let initial_revision = json_u64(lap_init_a.lookup("revision")).expect("initial revision");
    let pending_id_a = lap_init_a
        .lookup("pendingOperationIds")
        .and_then(JsonValue::as_array)
        .and_then(|items| items.first())
        .and_then(JsonValue::as_str)
        .expect("A has one pending operation id")
        .to_string();
    eprintln!(
        "[wp4-auth] lap init authenticated: initialRevision={initial_revision} pendingIdA={pending_id_a} pendingCountA=1 B=0 C=0"
    );

    // 认证必须用真实墙钟做证书有效期；t0=真实当前毫秒，之后用 --now-ms 推进 heartbeat/expiry。
    let t0 = now_ms();
    let t0s = t0.to_string();
    let election_id_1 = format!("auth-el-1-{t0}");

    // ---- term1 签名投票：每台设备用自己 identity-file 的 Ed25519 key 签（同一 electionId/term） ----
    let vote_a_1 = root.join("vote-a-term1.json");
    let vote_b_1 = root.join("vote-b-term1.json");
    let vote_c_1 = root.join("vote-c-term1.json");
    let vote_a_1_text = vote_a_1.to_string_lossy().to_string();
    let vote_b_1_text = vote_b_1.to_string_lossy().to_string();
    let vote_c_1_text = vote_c_1.to_string_lossy().to_string();
    for (state_text, identity_text, vote_text) in [
        (&state_a_text, &identity_a_text, &vote_a_1_text),
        (&state_b_text, &identity_b_text, &vote_b_1_text),
        (&state_c_text, &identity_c_text, &vote_c_1_text),
    ] {
        let vote_out = ok_json(run_kitx(&[
            "lap",
            "auth-vote",
            "--state-dir",
            state_text,
            "--identity-file",
            identity_text,
            "--election-id",
            &election_id_1,
            "--term",
            "1",
            "--candidate",
            &node_a,
            "--now-ms",
            &t0s,
            "--out",
            vote_text,
        ]));
        assert_eq!(
            vote_out.lookup("schema").and_then(JsonValue::as_str),
            Some("kitx.lap.vote/1")
        );
        assert!(Path::new(vote_text).is_file());
    }
    eprintln!("[wp4-auth] 3 real-key signed votes generated for term1 electionId={election_id_1}");
    let vote_value =
        parse_json(&std::fs::read_to_string(&vote_a_1).expect("read vote-a-term1.json"))
            .expect("parse vote-a-term1.json");
    let vote_a_signed = SignedLapVote::from_json(&vote_value).expect("SignedLapVote from CLI JSON");

    // ---- 负例：authenticated state 拒绝 raw --members/--vote ----
    let raw_members = format!("{node_a},{node_b},{node_c}");
    let raw_vote = format!("{node_a}={node_a}");
    let raw_stderr = failed_kitx(
        &[
            "lap",
            "elect",
            "--state-dir",
            &state_a_text,
            "--identity-file",
            &identity_a_text,
            "--term",
            "1",
            "--election-id",
            &election_id_1,
            "--members",
            &raw_members,
            "--vote",
            &raw_vote,
            "--now-ms",
            &t0s,
        ],
        "authenticated state raw --members/--vote",
    );
    assert!(
        raw_stderr.contains("rejects raw --members"),
        "raw flag error: {raw_stderr}"
    );

    // ---- 负例：旧 unsigned coordination-only state 走认证路径被 insecure_state 拒绝 ----
    let old_state = root.join("state-old-unsigned");
    let old_state_text = old_state.to_string_lossy().to_string();
    let old_init = ok_json(run_kitx(&[
        "lap",
        "init",
        "--state-dir",
        &old_state_text,
        "--issuer-id",
        &issuer_id,
        "--account-id",
        &account_id,
        "--node-id",
        &node_a,
        "--term",
        "1",
    ]));
    assert_eq!(
        old_init.lookup("securityModel").and_then(JsonValue::as_str),
        Some("coordination-only")
    );
    let old_stderr = failed_kitx(
        &[
            "lap",
            "elect",
            "--state-dir",
            &old_state_text,
            "--identity-file",
            &identity_a_text,
            "--term",
            "2",
            "--election-id",
            "old-unsigned-auth-attempt",
            "--vote-for",
            &node_a,
            "--now-ms",
            &t0s,
        ],
        "old unsigned state on authenticated elect path",
    );
    assert!(
        old_stderr.contains("insecure_state"),
        "old elect: {old_stderr}"
    );
    let old_recover_stderr = failed_kitx(
        &[
            "lap",
            "recover",
            "--state-dir",
            &old_state_text,
            "--from",
            &state_a_text,
            "--term",
            "2",
            "--now-ms",
            &t0s,
        ],
        "old unsigned state recover without --coordination-only",
    );
    assert!(
        old_recover_stderr.contains("insecure_state"),
        "old recover: {old_recover_stderr}"
    );

    // ---- 负例：篡改 candidate/term/voter、伪造签名、nonmember 签名票都被拒 ----
    let try_bad_vote = |path: &Path, context: &str| -> String {
        let path_text = path.to_string_lossy().to_string();
        failed_kitx(
            &[
                "lap",
                "elect",
                "--state-dir",
                &state_a_text,
                "--identity-file",
                &identity_a_text,
                "--term",
                "1",
                "--election-id",
                &election_id_1,
                "--signed-vote",
                &path_text,
                "--vote-for",
                &node_a,
                "--now-ms",
                &t0s,
            ],
            context,
        )
    };

    let mut tampered = vote_a_signed.clone();
    tampered.vote.candidate_node_id = node_b.clone();
    let bad_candidate = root.join("vote-bad-candidate.json");
    write_signed_vote_json(&bad_candidate, &tampered);
    let stderr = try_bad_vote(&bad_candidate, "tampered candidate");
    assert!(stderr.contains("signature"), "tampered candidate: {stderr}");

    let mut tampered = vote_a_signed.clone();
    tampered.vote.term = 2;
    let bad_term = root.join("vote-bad-term.json");
    write_signed_vote_json(&bad_term, &tampered);
    let stderr = try_bad_vote(&bad_term, "tampered term");
    assert!(stderr.contains("term"), "tampered term: {stderr}");

    let mut tampered = vote_a_signed.clone();
    tampered.vote.voter_node_id = node_b.clone();
    let bad_voter = root.join("vote-bad-voter.json");
    write_signed_vote_json(&bad_voter, &tampered);
    let stderr = try_bad_vote(&bad_voter, "tampered voter");
    assert!(
        stderr.contains("voterCertId") || stderr.contains("signature"),
        "tampered voter: {stderr}"
    );

    let attacker_keys =
        DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0xD4u8; 64]));
    let mut forged = vote_a_signed.clone();
    forged.signature = attacker_keys
        .sign(LAP_VOTE_DOMAIN, &forged.vote.signing_payload())
        .expect("attacker signs forged signature");
    let forged_path = root.join("vote-forged-signature.json");
    write_signed_vote_json(&forged_path, &forged);
    let stderr = try_bad_vote(&forged_path, "forged signature");
    assert!(stderr.contains("signature"), "forged signature: {stderr}");

    let attacker_node = attacker_keys.node_id().as_str().to_string();
    let attacker_vote = LapVote {
        scope: AccountScope::new(issuer_id.as_str(), account_id.as_str()),
        election_id: election_id_1.clone(),
        term: 1,
        voter_node_id: attacker_node.clone(),
        voter_cert_id: "cert-attacker".to_string(),
        candidate_node_id: node_a.clone(),
        candidate_revision: 0,
        membership_revision: 1,
        issued_at_ms: t0,
        nonce: format!("attacker-nonce-{t0}"),
    }
    .sign(&attacker_keys)
    .expect("attacker signs nonmember vote");
    let nonmember_path = root.join("vote-nonmember.json");
    write_signed_vote_json(&nonmember_path, &attacker_vote);
    let stderr = try_bad_vote(&nonmember_path, "nonmember signed vote");
    assert!(
        stderr.contains("nonmember") || stderr.contains("not a"),
        "nonmember vote: {stderr}"
    );

    // ---- 负例：同 voter 的第二张有效签名票（改票 candidate=node_b）→ duplicate/change rejected ----
    let vote_a_extra = root.join("vote-a-extra-change.json");
    let vote_a_extra_text = vote_a_extra.to_string_lossy().to_string();
    let extra_out = ok_json(run_kitx(&[
        "lap",
        "auth-vote",
        "--state-dir",
        &state_a_text,
        "--identity-file",
        &identity_a_text,
        "--election-id",
        &election_id_1,
        "--term",
        "1",
        "--candidate",
        &node_b,
        "--now-ms",
        &t0s,
        "--out",
        &vote_a_extra_text,
    ]));
    assert_eq!(
        extra_out.lookup("schema").and_then(JsonValue::as_str),
        Some("kitx.lap.vote/1")
    );
    let duplicate_stderr = failed_kitx(
        &[
            "lap",
            "elect",
            "--state-dir",
            &state_a_text,
            "--identity-file",
            &identity_a_text,
            "--term",
            "1",
            "--election-id",
            &election_id_1,
            "--signed-vote",
            &vote_a_1_text,
            "--signed-vote",
            &vote_a_extra_text,
            "--vote-for",
            &node_a,
            "--now-ms",
            &t0s,
        ],
        "duplicate/change vote",
    );
    assert!(
        duplicate_stderr.contains("already voted") || duplicate_stderr.contains("duplicate"),
        "duplicate/change vote: {duplicate_stderr}"
    );

    // 所有失败尝试都不应持久化（仍为刚 init 的 term 0 / 无 election）。
    let still_initial = ok_json(run_kitx(&[
        "lap",
        "status",
        "--state-dir",
        &state_a_text,
        "--now-ms",
        &t0s,
    ]));
    assert_eq!(json_u64(still_initial.lookup("term")), Some(0));
    assert!(matches!(
        still_initial.lookup("election"),
        Some(JsonValue::Null)
    ));
    assert!(matches!(
        still_initial.lookup("lease"),
        Some(JsonValue::Null)
    ));
    eprintln!("[wp4-auth] negative CLI attempts rejected without state mutation");

    // ---- 3 个 node 用同一组 3 张签名票 elect term1；仅 winner A 用自己 identity key 签 lease ----
    let elect_a = ok_json(run_kitx(&[
        "lap",
        "elect",
        "--state-dir",
        &state_a_text,
        "--identity-file",
        &identity_a_text,
        "--term",
        "1",
        "--election-id",
        &election_id_1,
        "--signed-vote",
        &vote_a_1_text,
        "--signed-vote",
        &vote_b_1_text,
        "--signed-vote",
        &vote_c_1_text,
        "--vote-for",
        &node_a,
        "--grant-lease",
        "--now-ms",
        &t0s,
    ]));
    assert_auth_security(&elect_a);
    assert_eq!(json_u64(elect_a.lookup("term")), Some(1));
    assert_eq!(
        elect_a.lookup("role").and_then(JsonValue::as_str),
        Some("coordinator")
    );
    assert_eq!(json_u64(elect_a.lookup("lastSeenTerm")), Some(1));
    assert_eq!(json_u64(elect_a.lookup("highWaterFencingToken")), Some(1));
    let cert_digest_a = elect_a
        .lookup("termCertificateDigest")
        .and_then(JsonValue::as_str)
        .expect("termCertificateDigest after quorum term1")
        .to_string();
    assert_eq!(cert_digest_a.len(), 64);
    assert_eq!(
        elect_a.lookup("leaseGranted").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        elect_a
            .lookup("election")
            .and_then(|election| election.lookup("winner"))
            .and_then(JsonValue::as_str),
        Some(node_a.as_str())
    );
    assert_eq!(
        json_u64(
            elect_a
                .lookup("election")
                .and_then(|e| e.lookup("voteCount"))
        ),
        Some(3)
    );
    let lease_a1 = elect_a.lookup("lease").expect("A has signed lease");
    assert_eq!(
        lease_a1.lookup("holder").and_then(JsonValue::as_str),
        Some(node_a.as_str())
    );
    assert_eq!(
        lease_a1
            .lookup("termCertificateDigest")
            .and_then(JsonValue::as_str),
        Some(cert_digest_a.as_str())
    );
    let lease1_id = lease_a1
        .lookup("leaseId")
        .and_then(JsonValue::as_str)
        .expect("signed leaseId")
        .to_string();
    let lease1_token = lease_a1
        .lookup("fencingToken")
        .and_then(JsonValue::as_str)
        .expect("signed lease fencingToken")
        .to_string();
    assert_eq!(lease1_token, format!("1:{lease1_id}"));
    assert_eq!(
        elect_a.lookup("leaseId").and_then(JsonValue::as_str),
        Some(lease1_id.as_str())
    );
    assert_eq!(
        elect_a.lookup("fencingToken").and_then(JsonValue::as_str),
        Some(lease1_token.as_str())
    );
    eprintln!(
        "[wp4-auth] term1 signed elect: winner={node_a} votes=3 certDigest={cert_digest_a} leaseId={lease1_id} fencingToken={lease1_token} role=coordinator"
    );

    // B/C 用同一组签名票也得到同一个 term certificate digest，但不安装 lease。
    let elect_b = ok_json(run_kitx(&[
        "lap",
        "elect",
        "--state-dir",
        &state_b_text,
        "--identity-file",
        &identity_b_text,
        "--term",
        "1",
        "--election-id",
        &election_id_1,
        "--signed-vote",
        &vote_a_1_text,
        "--signed-vote",
        &vote_b_1_text,
        "--signed-vote",
        &vote_c_1_text,
        "--vote-for",
        &node_a,
        "--now-ms",
        &t0s,
    ]));
    assert_auth_security(&elect_b);
    assert_eq!(json_u64(elect_b.lookup("term")), Some(1));
    assert_eq!(
        elect_b
            .lookup("termCertificateDigest")
            .and_then(JsonValue::as_str),
        Some(cert_digest_a.as_str())
    );
    assert_eq!(
        elect_b.lookup("role").and_then(JsonValue::as_str),
        Some("candidate")
    );
    assert!(matches!(elect_b.lookup("lease"), Some(JsonValue::Null)));
    let elect_c = ok_json(run_kitx(&[
        "lap",
        "elect",
        "--state-dir",
        &state_c_text,
        "--identity-file",
        &identity_c_text,
        "--term",
        "1",
        "--election-id",
        &election_id_1,
        "--signed-vote",
        &vote_a_1_text,
        "--signed-vote",
        &vote_b_1_text,
        "--signed-vote",
        &vote_c_1_text,
        "--vote-for",
        &node_a,
        "--now-ms",
        &t0s,
    ]));
    assert_auth_security(&elect_c);
    assert_eq!(
        elect_c
            .lookup("termCertificateDigest")
            .and_then(JsonValue::as_str),
        Some(cert_digest_a.as_str())
    );

    // ---- signed heartbeat：必须 identity-file；重新签新 leaseId ----
    let heartbeat_now = t0 + 1_000;
    let heartbeat_now_s = heartbeat_now.to_string();
    let heartbeat = ok_json(run_kitx(&[
        "lap",
        "lease",
        "--state-dir",
        &state_a_text,
        "--heartbeat",
        "--identity-file",
        &identity_a_text,
        "--now-ms",
        &heartbeat_now_s,
    ]));
    assert_auth_security(&heartbeat);
    let lease2_id = heartbeat
        .lookup("renewedLeaseId")
        .and_then(JsonValue::as_str)
        .expect("renewedLeaseId")
        .to_string();
    assert_ne!(lease2_id, lease1_id);
    let renewed_expires =
        json_u64(heartbeat.lookup("renewedExpiresAtMs")).expect("renewedExpiresAtMs");
    assert_eq!(
        json_u64(
            heartbeat
                .lookup("lease")
                .and_then(|l| l.lookup("expiresAtMs"))
        ),
        Some(renewed_expires)
    );
    assert_eq!(
        heartbeat.lookup("leaseId").and_then(JsonValue::as_str),
        Some(lease2_id.as_str())
    );
    let lease2_token = format!("1:{lease2_id}");
    assert_eq!(
        heartbeat.lookup("fencingToken").and_then(JsonValue::as_str),
        Some(lease2_token.as_str())
    );
    eprintln!(
        "[wp4-auth] signed heartbeat: leaseId={lease1_id} -> {lease2_id} expiresAtMs={renewed_expires}"
    );

    // ---- 到期：A observe → auth.lease 清空（leaseId/fencingToken null），但 termCertificate 仍可验证 ----
    let expire_now = renewed_expires + 1;
    let expire_now_s = expire_now.to_string();
    let observed_a = ok_json(run_kitx(&[
        "lap",
        "lease",
        "--state-dir",
        &state_a_text,
        "--observe",
        "--now-ms",
        &expire_now_s,
    ]));
    assert_auth_security(&observed_a);
    assert_eq!(
        observed_a
            .lookup("observedLeaseState")
            .and_then(JsonValue::as_str),
        Some("expired")
    );
    assert_eq!(
        observed_a.lookup("leaseState").and_then(JsonValue::as_str),
        Some("none")
    );
    assert!(matches!(observed_a.lookup("lease"), Some(JsonValue::Null)));
    assert!(matches!(
        observed_a.lookup("leaseId"),
        Some(JsonValue::Null)
    ));
    assert!(matches!(
        observed_a.lookup("fencingToken"),
        Some(JsonValue::Null)
    ));
    assert_eq!(
        observed_a
            .lookup("termCertificateDigest")
            .and_then(JsonValue::as_str),
        Some(cert_digest_a.as_str())
    );
    assert_eq!(
        json_u64(observed_a.lookup("cooldownUntilMs")),
        Some((expire_now + 1_000) as u64)
    );
    eprintln!("[wp4-auth] signed lease expired/observed at {expire_now}; auth.lease cleared");

    // ---- B recover：只接受 authenticated 来源，新 term 2 必须 > lastSeenTerm，合并 high-water/seen ----
    let t2 = expire_now + 1_001;
    let t2s = t2.to_string();
    let recovered = ok_json(run_kitx(&[
        "lap",
        "recover",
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
    assert_auth_security(&recovered);
    assert_eq!(json_u64(recovered.lookup("term")), Some(2));
    assert_eq!(json_u64(recovered.lookup("pendingCount")), Some(1));
    assert_eq!(json_u64(recovered.lookup("recoveredFrom")), Some(2));
    assert_eq!(json_u64(recovered.lookup("lastSeenTerm")), Some(2));
    assert_eq!(json_u64(recovered.lookup("highWaterFencingToken")), Some(2));
    assert_eq!(
        recovered.lookup("leaseState").and_then(JsonValue::as_str),
        Some("none")
    );
    assert!(matches!(recovered.lookup("lease"), Some(JsonValue::Null)));
    assert!(matches!(
        recovered.lookup("termCertificateDigest"),
        Some(JsonValue::Null)
    ));
    assert!(matches!(
        recovered.lookup("election"),
        Some(JsonValue::Null)
    ));
    let recovered_pending_id = recovered
        .lookup("pendingOperationIds")
        .and_then(JsonValue::as_array)
        .and_then(|items| items.first())
        .and_then(JsonValue::as_str)
        .expect("recovered pending operation id");
    assert_eq!(recovered_pending_id, pending_id_a);
    eprintln!(
        "[wp4-auth] authenticated recover: node={node_b} term=2 pending=1 lastSeenTerm=2 highWater=2 lease=null"
    );

    // ---- term2 签名票（A/B/C 用各自 identity-file；B 已 recover；A/C 仍停在 term1 但可预签新 term） ----
    let election_id_2 = format!("auth-el-2-{t2}");
    let vote_a_2 = root.join("vote-a-term2.json");
    let vote_b_2 = root.join("vote-b-term2.json");
    let vote_c_2 = root.join("vote-c-term2.json");
    let vote_a_2_text = vote_a_2.to_string_lossy().to_string();
    let vote_b_2_text = vote_b_2.to_string_lossy().to_string();
    let vote_c_2_text = vote_c_2.to_string_lossy().to_string();
    for (state_text, identity_text, vote_text) in [
        (&state_a_text, &identity_a_text, &vote_a_2_text),
        (&state_b_text, &identity_b_text, &vote_b_2_text),
        (&state_c_text, &identity_c_text, &vote_c_2_text),
    ] {
        let vote_out = ok_json(run_kitx(&[
            "lap",
            "auth-vote",
            "--state-dir",
            state_text,
            "--identity-file",
            identity_text,
            "--election-id",
            &election_id_2,
            "--term",
            "2",
            "--candidate",
            &node_b,
            "--now-ms",
            &t2s,
            "--out",
            vote_text,
        ]));
        assert_eq!(
            vote_out.lookup("schema").and_then(JsonValue::as_str),
            Some("kitx.lap.vote/1")
        );
    }

    let elect_b2 = ok_json(run_kitx(&[
        "lap",
        "elect",
        "--state-dir",
        &state_b_text,
        "--identity-file",
        &identity_b_text,
        "--term",
        "2",
        "--election-id",
        &election_id_2,
        "--signed-vote",
        &vote_a_2_text,
        "--signed-vote",
        &vote_b_2_text,
        "--signed-vote",
        &vote_c_2_text,
        "--vote-for",
        &node_b,
        "--grant-lease",
        "--now-ms",
        &t2s,
    ]));
    assert_auth_security(&elect_b2);
    assert_eq!(json_u64(elect_b2.lookup("term")), Some(2));
    assert_eq!(
        elect_b2.lookup("role").and_then(JsonValue::as_str),
        Some("coordinator")
    );
    assert_eq!(json_u64(elect_b2.lookup("pendingCount")), Some(1));
    assert_eq!(json_u64(elect_b2.lookup("lastSeenTerm")), Some(2));
    assert_eq!(json_u64(elect_b2.lookup("highWaterFencingToken")), Some(2));
    assert_eq!(
        elect_b2
            .lookup("election")
            .and_then(|e| e.lookup("winner"))
            .and_then(JsonValue::as_str),
        Some(node_b.as_str())
    );
    let cert_digest_b2 = elect_b2
        .lookup("termCertificateDigest")
        .and_then(JsonValue::as_str)
        .expect("term2 termCertificateDigest")
        .to_string();
    assert_ne!(cert_digest_b2, cert_digest_a);
    let lease_b2 = elect_b2.lookup("lease").expect("B term2 signed lease");
    assert_eq!(
        lease_b2.lookup("holder").and_then(JsonValue::as_str),
        Some(node_b.as_str())
    );
    let lease_b2_token = lease_b2
        .lookup("fencingToken")
        .and_then(JsonValue::as_str)
        .expect("B term2 fencingToken")
        .to_string();
    assert!(lease_b2_token.starts_with("2:"));
    eprintln!(
        "[wp4-auth] term2 signed elect+grant: winner={node_b} certDigest={cert_digest_b2} fencingToken={lease_b2_token} pending=1"
    );

    // ---- 负例：低 term 被持久 high-water 拒绝（state 不变） ----
    let low_term_stderr = failed_kitx(
        &[
            "lap",
            "elect",
            "--state-dir",
            &state_b_text,
            "--identity-file",
            &identity_b_text,
            "--term",
            "1",
            "--election-id",
            "auth-low-term-rejected",
            "--vote-for",
            &node_a,
            "--now-ms",
            &t2s,
        ],
        "low term authenticated elect",
    );
    assert!(
        low_term_stderr.contains("stale term"),
        "low term error: {low_term_stderr}"
    );
    let status_b_after_low = ok_json(run_kitx(&[
        "lap",
        "status",
        "--state-dir",
        &state_b_text,
        "--now-ms",
        &t2s,
    ]));
    assert_eq!(json_u64(status_b_after_low.lookup("term")), Some(2));
    assert_eq!(
        status_b_after_low
            .lookup("electionId")
            .and_then(JsonValue::as_str),
        Some(election_id_2.as_str())
    );
    assert_auth_security(&status_b_after_low);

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
        "accepted rename must advance revision"
    );
    assert_eq!(json_u64(sync_b1.lookup("term")), Some(2));
    assert_eq!(
        sync_b1.lookup("holder").and_then(JsonValue::as_str),
        Some(node_b.as_str())
    );
    eprintln!(
        "[wp4-auth] sync accepted: term=2 holder={node_b} pendingBefore=1 pendingAfter=0 accepted=1 revision={rev_before}->{rev_after}"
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
    assert_eq!(json_u64(sync_b2.lookup("changesReceived")), Some(0));
    assert_eq!(json_u64(sync_b2.lookup("pendingBefore")), Some(0));
    assert_eq!(json_u64(sync_b2.lookup("pendingAfter")), Some(0));
    assert_eq!(json_u64(sync_b2.lookup("revisionBefore")), Some(rev_after));
    assert_eq!(json_u64(sync_b2.lookup("revisionAfter")), Some(rev_after));
    let status_b_after_sync = ok_json(run_kitx(&[
        "lap",
        "status",
        "--state-dir",
        &state_b_text,
        "--now-ms",
        &(t2 + 1_000).to_string(),
    ]));
    assert_auth_security(&status_b_after_sync);
    assert_eq!(
        json_u64(status_b_after_sync.lookup("pendingCount")),
        Some(0)
    );
    assert_eq!(
        json_u64(status_b_after_sync.lookup("revision")),
        Some(rev_after)
    );
    assert_eq!(json_u64(status_b_after_sync.lookup("term")), Some(2));
    eprintln!(
        "[wp4-auth] repeat sync idempotent: accepted=0 changesReceived=0 revision={rev_after} pendingAfter=0"
    );

    // ---- C 的 account sync 看到被接受的真实 CAP 改名 ----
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
        "[wp4-auth] C sees A displayName={:?} after account sync (revisionAfter={:?})",
        device_display_name(&devices_c, &node_a),
        json_u64(sync_c.lookup("revisionAfter"))
    );

    cap.kill();
    eprintln!(
        "[wp4-auth] PASS: authenticated 3-state-dir real CAP: 3 real-key votes -> term1 cert+signed lease(A) -> signed heartbeat -> expiry -> B auth recover(pending=1, high-water=2) -> term2 signed elect(B) -> accepted=1 -> repeat accepted=0 changesReceived=0"
    );
}
