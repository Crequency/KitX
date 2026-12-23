//! R7：CLI account 进程级 e2e（真实 Ed25519 KitX-Cloud CAP）。
//!
//! 需要环境变量 KITX_ACCOUNT_E2E_BASE_URL 指向一个已启动的 Ed25519 CAP；未设置时跳过（pass）。
//! 配套脚本：clients/cli/scripts/account-cli-e2e.ps1（init → serve → cargo test → stop）。
//!
//! 覆盖：kitx account init → show → sync（空 state 自动 snapshot）→ devices/changes →
//! 构造 Ed25519 签名的 Device.Rename envelope → submit（pending=1）→ sync（accepted）→
//! show pending=0 → devices 显示新 displayName。

use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_account::{AccountScope, HttpRequest, HttpTransport, OperationEnvelope, StdHttpTransport};
use kitx_identity::{
    AccountId, DeviceKeyMaterial, DeviceRegistrationProof, DeviceSecretKeys,
    DOMAIN_ACCOUNT_OPERATION,
};
use kitx_standard::json::{parse_json, to_json_string, JsonValue};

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

#[test]
fn cli_account_e2e_with_real_ed25519_cap() {
    let Ok(base_url) = std::env::var("KITX_ACCOUNT_E2E_BASE_URL") else {
        eprintln!("skip cli_account_e2e: KITX_ACCOUNT_E2E_BASE_URL not set (use clients/cli/scripts/account-cli-e2e.ps1)");
        return;
    };
    let ca_file = std::env::var("KITX_ACCOUNT_E2E_CA_FILE").expect(
        "KITX_ACCOUNT_E2E_CA_FILE must be set with KITX_ACCOUNT_E2E_BASE_URL (PEM CA for self-signed HTTPS CAP)",
    );
    let base = base_url.trim_end_matches('/').to_string();
    assert!(
        base.starts_with("https://"),
        "account e2e now runs against TLS CAP (https://); base={base}"
    );
    let mut transport = StdHttpTransport::default()
        .with_tls_ca_pem_file(&ca_file)
        .expect("load E2E CA for direct CAP HTTP calls");

    // ---- CAP: issuer / account / challenge / device register（真实 Ed25519）----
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

    let millis = now_ms();
    let login = format!("cli-account-e2e-{millis}@example.test");
    let password = "correct horse battery staple";
    let created = http_json(
        &mut transport,
        "POST",
        &format!("{base}/v1/accounts"),
        None,
        Some(&object(vec![
            ("loginId", text(&login)),
            ("password", text(password)),
            ("displayName", text("KitX CLI account E2E")),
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

    let challenge_json = http_json(
        &mut transport,
        "POST",
        &format!("{base}/v1/devices/challenge"),
        Some(&access_token),
        None,
    )
    .expect("POST /v1/devices/challenge");
    let challenge = challenge_json
        .lookup("challenge")
        .and_then(JsonValue::as_str)
        .expect("challenge")
        .to_string();

    let keys = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([0x5bu8; 64]));
    let public = keys.public_keys();
    let node_id = keys.node_id().as_str().to_string();
    let proof =
        DeviceRegistrationProof::create(&keys, challenge.as_bytes()).expect("registration proof");
    let register_body = object(vec![
        ("nodeId", text(proof.node_id.as_str())),
        ("signingPublicKey", text(&public.signing.to_base64url())),
        (
            "keyAgreementPublicKey",
            text(&public.agreement.to_base64url()),
        ),
        ("displayName", text("CLI E2E Device")),
        ("platform", text("cli-account-e2e")),
        ("challenge", text(&challenge)),
        ("proofSignature", text(&proof.signature.to_base64url())),
        ("requestedTtlMs", JsonValue::Null),
    ]);
    let registered = http_json(
        &mut transport,
        "POST",
        &format!("{base}/v1/devices/register"),
        Some(&access_token),
        Some(&register_body),
    )
    .expect("POST /v1/devices/register");
    assert!(
        registered.lookup("certificate").is_some(),
        "register response must contain certificate"
    );

    // ---- CLI: init → show → sync → devices/changes ----
    let state =
        std::env::temp_dir().join(format!("kitx-account-cli-e2e-{}.json", std::process::id()));
    let envelope_path = std::env::temp_dir().join(format!(
        "kitx-account-cli-e2e-envelope-{}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&state);
    let state_text = state.to_string_lossy().to_string();
    let envelope_text = envelope_path.to_string_lossy().to_string();

    let init = ok_json(run_kitx(&[
        "account",
        "init",
        "--state",
        &state_text,
        "--issuer-id",
        &issuer_id,
        "--account-id",
        &account_id,
        "--node-id",
        &node_id,
    ]));
    assert_eq!(
        init.lookup("created").and_then(JsonValue::as_bool),
        Some(true)
    );

    let show0 = ok_json(run_kitx(&["account", "show", "--state", &state_text]));
    assert_eq!(json_u64(show0.lookup("pendingCount")), Some(0));
    assert_eq!(
        show0.lookup("nodeId").and_then(JsonValue::as_str),
        Some(node_id.as_str())
    );

    let sync1 = ok_json(run_kitx(&[
        "account",
        "sync",
        "--state",
        &state_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &ca_file,
    ]));
    assert!(
        sync1.lookup("snapshotReason").is_some() || sync1.lookup("changesApplied").is_some(),
        "first sync report unexpected: {sync1:?}"
    );
    assert_eq!(json_u64(sync1.lookup("pendingAfter")), Some(0));

    let devices1 = ok_json(run_kitx(&["account", "devices", "--state", &state_text]));
    let device_list = devices1
        .lookup("devices")
        .and_then(JsonValue::as_array)
        .expect("devices array");
    assert!(
        device_list.iter().any(|device| {
            device.lookup("node_id").and_then(JsonValue::as_str) == Some(node_id.as_str())
        }),
        "devices after sync must contain registered node: {devices1:?}"
    );

    let changes1 = ok_json(run_kitx(&[
        "account",
        "changes",
        "--state",
        &state_text,
        "--after",
        "0",
    ]));
    // 首次 sync 安装 snapshot 会清空 change_log（replica.rs install_snapshot），所以此处只验形状。
    assert!(
        changes1
            .lookup("changes")
            .and_then(JsonValue::as_array)
            .is_some(),
        "changes response must contain changes array: {changes1:?}"
    );
    assert!(
        json_u64(changes1.lookup("revision")).unwrap_or(0) >= 1,
        "changes revision should be at least 1: {changes1:?}"
    );

    let shown_after_sync = ok_json(run_kitx(&["account", "show", "--state", &state_text]));
    let base_revision = json_u64(shown_after_sync.lookup("revision")).expect("revision after sync");

    // ---- Ed25519 签名的 Device.Rename → CLI submit → show pending=1 → sync accepted ----
    let scope = AccountScope::new(issuer_id.clone(), account_id.clone());
    let mut operation = OperationEnvelope::new(
        &scope,
        format!("cli-account-e2e-{}-rename-1", node_id),
        node_id.clone(),
        1,
        "Device.Rename",
        node_id.clone(),
        object(vec![("name", text("CLI E2E Device Renamed"))]),
        base_revision,
        "",
    );
    let signing_payload = operation.signing_payload().expect("signing payload");
    let signature = keys
        .sign(DOMAIN_ACCOUNT_OPERATION, &signing_payload)
        .expect("sign Device.Rename");
    operation.signature = signature.to_base64url();
    std::fs::write(&envelope_path, to_json_string(&operation.to_json_value()))
        .expect("write envelope");

    let submitted = ok_json(run_kitx(&[
        "account",
        "submit",
        &envelope_text,
        "--state",
        &state_text,
    ]));
    assert_eq!(
        submitted.lookup("outcome").and_then(JsonValue::as_str),
        Some("added")
    );
    assert_eq!(json_u64(submitted.lookup("pendingCount")), Some(1));

    let show_pending = ok_json(run_kitx(&["account", "show", "--state", &state_text]));
    assert_eq!(json_u64(show_pending.lookup("pendingCount")), Some(1));

    let sync2 = ok_json(run_kitx(&[
        "account",
        "sync",
        "--state",
        &state_text,
        "--url",
        &base,
        "--token",
        &access_token,
        "--tls-ca",
        &ca_file,
    ]));
    assert_eq!(
        json_u64(sync2.lookup("accepted")),
        Some(1),
        "rename should be accepted: {sync2:?}"
    );
    assert_eq!(json_u64(sync2.lookup("pendingAfter")), Some(0));

    let show_done = ok_json(run_kitx(&["account", "show", "--state", &state_text]));
    assert_eq!(json_u64(show_done.lookup("pendingCount")), Some(0));

    let devices2 = ok_json(run_kitx(&["account", "devices", "--state", &state_text]));
    let renamed = devices2
        .lookup("devices")
        .and_then(JsonValue::as_array)
        .and_then(|devices| {
            devices.iter().find(|device| {
                device.lookup("node_id").and_then(JsonValue::as_str) == Some(node_id.as_str())
            })
        })
        .expect("renamed device in devices");
    assert_eq!(
        renamed.lookup("display_name").and_then(JsonValue::as_str),
        Some("CLI E2E Device Renamed"),
        "rename must be reflected in devices: {devices2:?}"
    );

    let _ = std::fs::remove_file(&state);
    let _ = std::fs::remove_file(&envelope_path);
}
