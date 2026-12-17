//! Live CAP E2E（**仅 dev HMAC signer**）：create account → challenge → register device →
//! sync → 提交签名改名 → duplicate → snapshot → unknown_cursor → snapshot。
//!
//! 前置：一个以 dev 签名器运行的 KitX-Cloud CAP：
//!
//! ```powershell
//! kitx-account init  --data-dir .\e2e-data --issuer-id e2e.kitx.local --issuer-name "KitX E2E" `
//!     --base-url http://127.0.0.1:56896 --signer dev --allow-dev-signer
//! kitx-account serve --data-dir .\e2e-data --bind 127.0.0.1:56896 --signer dev --allow-dev-signer
//! $env:KITX_ACCOUNT_E2E_BASE_URL = "http://127.0.0.1:56896"
//! cargo run -p kitx-account -j 4 --locked --example live_cap_e2e
//! ```
//!
//! 或者直接用可重复脚本 `scripts/live-cap-e2e.ps1`（自动 init / 起停服务 / 跑本 example）。
//!
//! 说明：
//! - 本 example 为了实现「无需额外依赖」的零依赖联调，用 `HMAC-SHA256`（dev 占位）算持有证明与
//!   操作签名 —— 与 KitX-Cloud `DevHmacScheme` 完全一致（key=设备 signingPublicKey，message=统一
//!   域前缀 + domain + payload）。**绝不能用于真实 Ed25519 实例**：本 example 会检查 `/v1/issuer`
//!   的 `signatureAlgorithm == "hmac-sha256-dev"`，不是就退出并说明原因。
//! - 账号、设备密钥均为一次性测试数据；登录名带时间戳避免与已有账号冲突。

use std::time::{SystemTime, UNIX_EPOCH};

use kitx_account::payload;
use kitx_account::{
    AccountAuthority, AccountScope, HttpAccountAuthority, HttpRequest, HttpTransport,
    OperationEnvelope, ReceiptStatus, SnapshotRequest, StdHttpTransport, SyncRequest,
};
use kitx_standard::json::{parse_json, JsonValue};
use kitx_standard::sha256::sha256;

const SIGNATURE_DOMAIN_DEVICE_REGISTRATION: &str = "kitx.device-registration.v1";
const SIGNATURE_PREFIX: &[u8] = b"kitx-signature-v1\0";
const NODE_ID_PREFIX: &[u8] = b"kitx-node-v1";

fn main() {
    if let Err(error) = run() {
        eprintln!("live_cap_e2e FAILED: {error}");
        std::process::exit(1);
    }
    println!("live_cap_e2e PASS");
}

fn run() -> Result<(), String> {
    let base_url = std::env::var("KITX_ACCOUNT_E2E_BASE_URL").map_err(|_| {
        "set KITX_ACCOUNT_E2E_BASE_URL to a running KitX-Cloud CAP (see scripts/live-cap-e2e.ps1)"
    })?;
    let base = base_url.trim_end_matches('/').to_string();
    let mut transport = StdHttpTransport::default();

    // 0. /v1/issuer：取 issuerId 并确认这是 dev HMAC 签名器（本 example 只会 HMAC）。
    let issuer = request_json(
        &mut transport,
        "GET",
        &format!("{base}/v1/issuer"),
        None,
        None,
    )?;
    let issuer_id = required_str(&issuer, "issuerId")?.to_string();
    let alg = issuer
        .lookup("signatureAlgorithm")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    if alg != "hmac-sha256-dev" {
        return Err(format!(
            "live_cap_e2e needs a dev-signer CAP (signatureAlgorithm=hmac-sha256-dev, got `{alg}`); \
             start kitx-account with --signer dev --allow-dev-signer on loopback"
        ));
    }

    // 1. create account（POST /v1/accounts，open_registration 默认开启）→ tokens.accessToken。
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let login = std::env::var("KITX_ACCOUNT_E2E_LOGIN")
        .unwrap_or_else(|_| format!("e2e-{millis}@example.test"));
    let password = std::env::var("KITX_ACCOUNT_E2E_PASSWORD")
        .unwrap_or_else(|_| "correct horse battery staple".to_string());
    let create_body = payload::object(vec![
        ("loginId", payload::string(login.clone())),
        ("password", payload::string(password.clone())),
        ("displayName", payload::string("KitX E2E")),
    ]);
    let created = request_json(
        &mut transport,
        "POST",
        &format!("{base}/v1/accounts"),
        None,
        Some(&create_body),
    )?;
    let account = created
        .lookup("account")
        .ok_or_else(|| "POST /v1/accounts: response has no account object".to_string())?;
    let account_id = required_str(account, "accountId")?.to_string();
    let tokens = created
        .lookup("tokens")
        .ok_or_else(|| "POST /v1/accounts: response has no tokens object".to_string())?;
    let access_token = required_str(tokens, "accessToken")?.to_string();
    println!("[1/6] create account OK: accountId={account_id}");

    // 2. challenge（Bearer）。
    let challenge_json = request_json(
        &mut transport,
        "POST",
        &format!("{base}/v1/devices/challenge"),
        Some(&access_token),
        None,
    )?;
    let challenge = required_str(&challenge_json, "challenge")?.to_string();
    println!("[2/6] challenge OK");

    // 3. 设备密钥（一次性测试值）→ nodeId → 持有证明（dev HMAC）→ register。
    let signing_key = [0x11u8; 32];
    let agreement_key = [0x22u8; 32];
    let node_id = node_id_from_public_key(&signing_key);
    let registration_payload =
        registration_payload(&node_id, &signing_key, &agreement_key, &challenge);
    let proof = hmac_sha256(
        &signing_key,
        &domain_message(SIGNATURE_DOMAIN_DEVICE_REGISTRATION, &registration_payload),
    );
    let register_body = payload::object(vec![
        ("nodeId", payload::string(node_id.clone())),
        ("signingPublicKey", payload::string(base64url(&signing_key))),
        (
            "keyAgreementPublicKey",
            payload::string(base64url(&agreement_key)),
        ),
        ("displayName", payload::string("E2E Phone")),
        ("platform", payload::string("e2e")),
        ("challenge", payload::string(challenge.clone())),
        ("proofSignature", payload::string(base64url(&proof))),
        ("requestedTtlMs", JsonValue::Null),
    ]);
    let registered = request_json(
        &mut transport,
        "POST",
        &format!("{base}/v1/devices/register"),
        Some(&access_token),
        Some(&register_body),
    )?;
    if registered.lookup("certificate").is_none() {
        return Err("POST /v1/devices/register: response has no certificate".to_string());
    }
    println!("[3/6] register device OK: nodeId={node_id}");

    let scope = AccountScope::new(issuer_id.clone(), account_id.clone());
    let mut authority = HttpAccountAuthority::new(
        StdHttpTransport::default(),
        base.clone(),
        scope.clone(),
        node_id.clone(),
        access_token.clone(),
    );

    // 4. 首次 sync：拉取登记产生的 changes（Device.Registered / Device.CertificateIssued）。
    let first = authority
        .sync(SyncRequest::new(&issuer_id, &account_id, &node_id, None, 0))
        .map_err(|error| format!("first sync failed: {error}"))?;
    let (base_revision, base_cursor) = if let Some(required) = &first.snapshot_required {
        println!(
            "      first sync asked for snapshot ({}) — fetching it and continuing",
            required.reason
        );
        let snapshot = authority
            .fetch_snapshot(SnapshotRequest {
                issuer_id: issuer_id.clone(),
                account_id: account_id.clone(),
                actor_node_id: node_id.clone(),
                revision: Some(required.snapshot_revision),
            })
            .map_err(|error| format!("snapshot after snapshotRequired failed: {error}"))?;
        (snapshot.revision, snapshot.cursor)
    } else {
        if !first
            .changes
            .iter()
            .any(|change| change.kind == "Device.Registered" && change.target_id == node_id)
        {
            return Err("first sync did not return Device.Registered for the new node".to_string());
        }
        if !first
            .changes
            .iter()
            .any(|change| change.kind == "Device.CertificateIssued" && change.target_id == node_id)
        {
            return Err(
                "first sync did not return Device.CertificateIssued for the new node".to_string(),
            );
        }
        (first.revision, first.cursor.clone())
    };
    println!("[4/6] sync OK: revision={base_revision}, changes in view verified");

    // 5. fetch_snapshot → AccountSnapshot（设备存在 + 字段修订 0 = 登记初始名）。
    let snapshot = authority
        .fetch_snapshot(SnapshotRequest {
            issuer_id: issuer_id.clone(),
            account_id: account_id.clone(),
            actor_node_id: node_id.clone(),
            revision: None,
        })
        .map_err(|error| format!("snapshot fetch failed: {error}"))?;
    if snapshot.revision < base_revision {
        return Err(format!(
            "snapshot revision {} is older than sync revision {base_revision}",
            snapshot.revision
        ));
    }
    if snapshot.snapshot.device_display_name(&node_id).as_deref() != Some("E2E Phone") {
        return Err(
            "snapshot does not contain the registered device's initial display name".to_string(),
        );
    }
    println!(
        "[5/6] snapshot OK: revision={}, devices={}",
        snapshot.revision,
        snapshot.snapshot.devices.len()
    );

    // 6. 提交一个签名的 Device.Rename（dev HMAC）→ accepted → duplicate → snapshot 看到新名字。
    let mut operation = OperationEnvelope::new(
        &scope,
        format!("e2e-{node_id}-rename-1"),
        node_id.clone(),
        1,
        "Device.Rename",
        node_id.clone(),
        payload::device_rename("E2E Phone Renamed"),
        base_revision,
        "",
    );
    let signing_input = operation
        .signing_input()
        .map_err(|error| format!("cannot build operation signing input: {error}"))?;
    operation.signature = base64url(&hmac_sha256(&signing_key, &signing_input));

    let accepted = authority
        .sync(
            SyncRequest::new(
                &issuer_id,
                &account_id,
                &node_id,
                Some(base_cursor.clone()),
                base_revision,
            )
            .with_pending(vec![operation.clone()]),
        )
        .map_err(|error| format!("rename sync failed: {error}"))?;
    let receipt = accepted
        .receipts
        .iter()
        .find(|receipt| receipt.operation_id == operation.operation_id)
        .ok_or_else(|| "rename sync: no receipt for the operation".to_string())?;
    if receipt.status != ReceiptStatus::Accepted {
        return Err(format!(
            "rename was not accepted: status={} reason={:?} details={:?}",
            receipt.status, receipt.reason, receipt.details
        ));
    }
    let rename_revision = receipt
        .revision
        .ok_or_else(|| "accepted rename receipt has no revision".to_string())?;
    if !accepted
        .changes
        .iter()
        .any(|change| change.kind == "Device.Rename" && change.revision == rename_revision)
    {
        return Err("accepted rename revision is missing from response.changes".to_string());
    }

    // duplicate：同 op 重放（同 id 同内容）→ duplicate，首次生效 revision 不变。
    let duplicate = authority
        .sync(
            SyncRequest::new(
                &issuer_id,
                &account_id,
                &node_id,
                Some(accepted.cursor.clone()),
                accepted.revision,
            )
            .with_pending(vec![operation.clone()]),
        )
        .map_err(|error| format!("duplicate sync failed: {error}"))?;
    let duplicate_receipt = duplicate
        .receipts
        .iter()
        .find(|receipt| receipt.operation_id == operation.operation_id)
        .ok_or_else(|| "duplicate sync: no receipt for the operation".to_string())?;
    if duplicate_receipt.status != ReceiptStatus::Duplicate
        || duplicate_receipt.revision != Some(rename_revision)
    {
        return Err(format!(
            "replayed rename must be duplicate with revision {rename_revision}, got {} {:?}",
            duplicate_receipt.status, duplicate_receipt.revision
        ));
    }

    let snapshot2 = authority
        .fetch_snapshot(SnapshotRequest {
            issuer_id: issuer_id.clone(),
            account_id: account_id.clone(),
            actor_node_id: node_id.clone(),
            revision: None,
        })
        .map_err(|error| format!("snapshot after rename failed: {error}"))?;
    if snapshot2.snapshot.device_display_name(&node_id).as_deref() != Some("E2E Phone Renamed") {
        return Err("snapshot after rename does not show the new display name".to_string());
    }

    // unknown_cursor → snapshotRequired → 按 snapshotRevision 取快照。
    let probe = authority
        .sync(SyncRequest::new(
            &issuer_id,
            &account_id,
            &node_id,
            Some("s1.999999999".to_string()),
            duplicate.revision,
        ))
        .map_err(|error| format!("unknown-cursor sync failed: {error}"))?;
    let required = probe
        .snapshot_required
        .ok_or_else(|| "unknown cursor must yield snapshotRequired".to_string())?;
    if required.reason != "unknown_cursor" {
        return Err(format!(
            "unexpected snapshotRequired.reason: {}",
            required.reason
        ));
    }
    let final_snapshot = authority
        .fetch_snapshot(SnapshotRequest {
            issuer_id: issuer_id.clone(),
            account_id: account_id.clone(),
            actor_node_id: node_id.clone(),
            revision: Some(required.snapshot_revision),
        })
        .map_err(|error| format!("snapshot after unknown_cursor failed: {error}"))?;
    if final_snapshot.revision < required.snapshot_revision {
        return Err("snapshot revision older than snapshotRequired.snapshotRevision".to_string());
    }
    println!(
        "[6/6] rename accepted rev {rename_revision} -> duplicate OK -> snapshot name OK -> unknown_cursor OK"
    );
    println!(
        "live_cap_e2e: account={account_id} node={node_id} final_revision={} final_cursor={}",
        final_snapshot.revision, final_snapshot.cursor
    );
    Ok(())
}

// ---------------------------------------------------------------- 最小 HTTP JSON 调用

fn request_json(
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
            kitx_standard::json::to_json_string(value).into_bytes()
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
        .map_err(|error| format!("{method} {url}: transport failed: {error}"))?;
    let text = String::from_utf8(response.body.clone())
        .map_err(|_| format!("{method} {url}: response body is not UTF-8"))?;
    let value = parse_json(&text)
        .map_err(|error| format!("{method} {url}: response body is not JSON: {error}"))?;
    if !(200..300).contains(&response.status) {
        return Err(format!(
            "{method} {url} -> HTTP {}: {}",
            response.status,
            kitx_standard::json::to_json_string(&value)
        ));
    }
    Ok(value)
}

fn required_str<'a>(value: &'a JsonValue, field: &str) -> Result<&'a str, String> {
    value
        .lookup(field)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("missing string field `{field}`"))
}

// ---------------------------------------------------------------- dev HMAC / base64url / 签名布局

/// HMAC-SHA256（RFC 2104），使用 kitx-standard 的 SHA-256。与 Cloud `DevHmacScheme` 等价。
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut key_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = sha256(key);
        key_block[..digest.len()].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(BLOCK + message.len());
    let mut outer = Vec::with_capacity(BLOCK + 32);
    for byte in &key_block {
        inner.push(byte ^ 0x36);
        outer.push(byte ^ 0x5c);
    }
    inner.extend_from_slice(message);
    let inner_hash = sha256(&inner);
    outer.extend_from_slice(&inner_hash);
    sha256(&outer)
}

fn base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let combined = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((combined >> 18) & 63) as usize] as char);
        out.push(TABLE[((combined >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((combined >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(combined & 63) as usize] as char);
        }
    }
    out
}

/// `kitx-signature-v1\0 || u16be(domain.len) || domain || payload`
fn domain_message(domain: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(SIGNATURE_PREFIX.len() + 2 + domain.len() + payload.len());
    out.extend_from_slice(SIGNATURE_PREFIX);
    out.extend_from_slice(&(domain.len() as u16).to_be_bytes());
    out.extend_from_slice(domain.as_bytes());
    out.extend_from_slice(payload);
    out
}

fn push_lp(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// NodeId = base64url_nopad(SHA-256(`kitx-node-v1` + signingPublicKey))。
fn node_id_from_public_key(signing_key: &[u8]) -> String {
    let mut input = Vec::with_capacity(NODE_ID_PREFIX.len() + signing_key.len());
    input.extend_from_slice(NODE_ID_PREFIX);
    input.extend_from_slice(signing_key);
    base64url(&sha256(&input))
}

/// `kitx.device-registration.v1` 的 payload 布局（与 Cloud cert::registration_payload 一致）：
/// `u16be(1) || lp(nodeId) || lp(b64url(signingPub)) || lp(b64url(agreementPub)) || lp(challenge)`
fn registration_payload(
    node_id: &str,
    signing_key: &[u8],
    agreement_key: &[u8],
    challenge: &str,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&1u16.to_be_bytes());
    push_lp(&mut out, node_id.as_bytes());
    push_lp(&mut out, base64url(signing_key).as_bytes());
    push_lp(&mut out, base64url(agreement_key).as_bytes());
    push_lp(&mut out, challenge.as_bytes());
    out
}
