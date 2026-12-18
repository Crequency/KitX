//! Live CAP E2E — **默认 Ed25519（`--signer identity`）**：
//! create account → challenge → Ed25519 register proof → verify CAP certificate via kitx-identity →
//! sync → snapshot → Ed25519 signed Device.Rename → duplicate → snapshot → unknown_cursor →
//! /v1/revocations signature verification（含 revoke 后的非空列表）。
//!
//! 前置：一个默认 Ed25519 identity 签名器运行的 KitX-Cloud CAP（`kitx-account serve` 不带 `--signer dev`）：
//!
//! ```powershell
//! kitx-account init  --data-dir .\e2e-data --issuer-id e2e.kitx.local --issuer-name "KitX E2E" --base-url http://127.0.0.1:56897
//! kitx-account serve --data-dir .\e2e-data --bind 127.0.0.1:56897
//! $env:KITX_ACCOUNT_E2E_BASE_URL = "http://127.0.0.1:56897"
//! cargo run -p kitx-account -j 4 --locked --example live_cap_ed25519
//! ```
//!
//! 或者用脚本 `scripts/live-cap-ed25519-e2e.ps1`（自动 init / serve / example / finally 清理）。
//!
//! TLS（待 Cloud owner 加 `--tls-cert/--tls-key` 后）：`KITX_ACCOUNT_E2E_BASE_URL=https://...` 且
//! `KITX_ACCOUNT_E2E_TLS_CA=<ca.pem>`（信任锚 PEM；可用服务器自签证书/其 CA）。脚本用
//! `-TlsCert/-TlsKey/-TlsCa` 走同一条路径。未设 TLS_CA 时只允许 http:// loopback。
//! 本 example 用 `kitx-identity`（dev-dependency）的 `DeviceSecretKeys` 生成持有证明与操作签名，
//! 并用 `verify_device_certificate` / `verify_signature` 验 CAP 签发的证书与吊销列表签名。
//! 设备密钥材料是确定性测试值（`[0x5a; 64]`），只能用于一次性 loopback 测试。

use std::time::{SystemTime, UNIX_EPOCH};

use kitx_account::payload;
use kitx_account::{
    AccountAuthority, AccountScope, HttpAccountAuthority, HttpRequest, HttpTransport,
    OperationEnvelope, ReceiptStatus, SnapshotRequest, StdHttpTransport, SyncRequest,
};
use kitx_identity::{
    verify_device_certificate, verify_signature, AccountId, CertId, DeviceCertificate,
    DeviceKeyMaterial, DeviceRegistrationProof, DeviceSecretKeys, Ed25519PublicKey,
    Ed25519Signature, IssuerId, KeyAgreementPublicKey, NodeId, TrustedIssuer, CERTIFICATE_VERSION,
    DOMAIN_ACCOUNT_OPERATION,
};
use kitx_standard::json::{parse_json, JsonValue};

/// Cloud `DOMAIN_REVOCATION_LIST`；identity 尚未导出该常量（见 Cloud crypto.rs 注释）。
const REVOCATION_LIST_DOMAIN: &str = "kitx.revocation-list.v1";

fn main() {
    if let Err(error) = run() {
        eprintln!("live_cap_ed25519 FAILED: {error}");
        std::process::exit(1);
    }
    println!("live_cap_ed25519 PASS");
}

fn run() -> Result<(), String> {
    let base_url = std::env::var("KITX_ACCOUNT_E2E_BASE_URL").map_err(|_| {
        "set KITX_ACCOUNT_E2E_BASE_URL to a running Ed25519 KitX-Cloud CAP (see scripts/live-cap-ed25519-e2e.ps1)"
    })?;
    let base = base_url.trim_end_matches('/').to_string();
    let mut transport = build_transport()?;

    // 0. /v1/issuer：必须是默认 Ed25519 identity 签名器；pin issuerId + rootPublicKey。
    let issuer_json = request_json(
        &mut transport,
        "GET",
        &format!("{base}/v1/issuer"),
        None,
        None,
    )?;
    let issuer_id = required_str(&issuer_json, "issuerId")?.to_string();
    let alg = issuer_json
        .lookup("signatureAlgorithm")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    if alg != "ed25519" {
        return Err(format!(
            "live_cap_ed25519 needs the default Ed25519 identity signer (signatureAlgorithm=ed25519, got `{alg}`); \
             start kitx-account without --signer dev"
        ));
    }
    let root_public_key =
        Ed25519PublicKey::from_base64url(required_str(&issuer_json, "rootPublicKey")?)
            .map_err(|error| format!("invalid /v1/issuer rootPublicKey: {error}"))?;
    let trusted = TrustedIssuer::new(
        IssuerId::parse(&issuer_id).map_err(|error| format!("invalid issuerId: {error}"))?,
        root_public_key.clone(),
    );
    println!("issuer OK: signatureAlgorithm=ed25519 issuerId={issuer_id}");

    // 1. create account（POST /v1/accounts）→ tokens.accessToken。
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let login = std::env::var("KITX_ACCOUNT_E2E_LOGIN")
        .unwrap_or_else(|_| format!("e2e-ed25519-{millis}@example.test"));
    let password = std::env::var("KITX_ACCOUNT_E2E_PASSWORD")
        .unwrap_or_else(|_| "correct horse battery staple".to_string());
    let create_body = payload::object(vec![
        ("loginId", payload::string(login.clone())),
        ("password", payload::string(password.clone())),
        ("displayName", payload::string("KitX E2E Ed25519")),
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
    println!("[1/7] create account OK: accountId={account_id}");

    // 2. challenge（Bearer）。
    let challenge_json = request_json(
        &mut transport,
        "POST",
        &format!("{base}/v1/devices/challenge"),
        Some(&access_token),
        None,
    )?;
    let challenge = required_str(&challenge_json, "challenge")?.to_string();
    println!("[2/7] challenge OK");

    // 3. Ed25519 device keys → DeviceRegistrationProof → register → verify CAP-issued cert with identity.
    let material = DeviceKeyMaterial::from_bytes([0x5a; 64]);
    let keys = DeviceSecretKeys::from_key_material(&material);
    let public = keys.public_keys();
    let node_id = public.node_id();
    let proof = DeviceRegistrationProof::create(&keys, challenge.as_bytes())
        .map_err(|error| format!("DeviceRegistrationProof::create failed: {error}"))?;
    proof
        .verify()
        .map_err(|error| format!("identity rejected our own registration proof: {error}"))?;
    let register_body = payload::object(vec![
        ("nodeId", payload::string(proof.node_id.as_str())),
        (
            "signingPublicKey",
            payload::string(public.signing.to_base64url()),
        ),
        (
            "keyAgreementPublicKey",
            payload::string(public.agreement.to_base64url()),
        ),
        ("displayName", payload::string("E2E Ed25519 Phone")),
        ("platform", payload::string("e2e-ed25519")),
        ("challenge", payload::string(challenge.clone())),
        (
            "proofSignature",
            payload::string(proof.signature.to_base64url()),
        ),
        ("requestedTtlMs", JsonValue::Null),
    ]);
    let registered = request_json(
        &mut transport,
        "POST",
        &format!("{base}/v1/devices/register"),
        Some(&access_token),
        Some(&register_body),
    )?;
    let certificate_json = registered
        .lookup("certificate")
        .ok_or_else(|| "POST /v1/devices/register: response has no certificate".to_string())?;
    let certificate = identity_certificate_from_json(certificate_json)?;
    let now_ms = unix_ms();
    let verified =
        verify_device_certificate(&certificate, &trusted, now_ms, 60_000).map_err(|error| {
            format!("CAP-issued certificate failed kitx-identity verification: {error}")
        })?;
    if verified.node_id().as_str() != node_id.as_str() {
        return Err("verified certificate nodeId does not match our device".to_string());
    }
    if verified.issuer_id().as_str() != issuer_id.as_str() {
        return Err("verified certificate issuerId does not match the pinned issuer".to_string());
    }
    println!(
        "[3/7] register device OK: ed25519 proof accepted; certificate verified by kitx-identity (certId={}, nodeId={})",
        verified.cert_id().as_str(),
        node_id.as_str()
    );

    let scope = AccountScope::new(issuer_id.clone(), account_id.clone());
    let mut authority = HttpAccountAuthority::new(
        build_transport()?,
        base.clone(),
        scope.clone(),
        node_id.as_str().to_string(),
        access_token.clone(),
    );

    // 4. 首次 sync：登记产生的 changes（Device.Registered / Device.CertificateIssued）。
    let first = authority
        .sync(SyncRequest::new(
            &issuer_id,
            &account_id,
            node_id.as_str(),
            None,
            0,
        ))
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
                actor_node_id: node_id.as_str().to_string(),
                revision: Some(required.snapshot_revision),
            })
            .map_err(|error| format!("snapshot after snapshotRequired failed: {error}"))?;
        (snapshot.revision, snapshot.cursor)
    } else {
        if !first.changes.iter().any(|change| {
            change.kind == "Device.Registered" && change.target_id == node_id.as_str()
        }) {
            return Err("first sync did not return Device.Registered for the new node".to_string());
        }
        if !first.changes.iter().any(|change| {
            change.kind == "Device.CertificateIssued" && change.target_id == node_id.as_str()
        }) {
            return Err(
                "first sync did not return Device.CertificateIssued for the new node".to_string(),
            );
        }
        (first.revision, first.cursor.clone())
    };
    println!("[4/7] sync OK: revision={base_revision}, changes in view verified");

    // 5. fetch_snapshot → AccountSnapshot。
    let snapshot = authority
        .fetch_snapshot(SnapshotRequest {
            issuer_id: issuer_id.clone(),
            account_id: account_id.clone(),
            actor_node_id: node_id.as_str().to_string(),
            revision: None,
        })
        .map_err(|error| format!("snapshot fetch failed: {error}"))?;
    if snapshot.revision < base_revision {
        return Err(format!(
            "snapshot revision {} is older than sync revision {base_revision}",
            snapshot.revision
        ));
    }
    if snapshot
        .snapshot
        .device_display_name(node_id.as_str())
        .as_deref()
        != Some("E2E Ed25519 Phone")
    {
        return Err(
            "snapshot does not contain the registered device's initial display name".to_string(),
        );
    }
    println!(
        "[5/7] snapshot OK: revision={}, devices={}",
        snapshot.revision,
        snapshot.snapshot.devices.len()
    );

    // 6. Ed25519 签名的 Device.Rename → accepted → duplicate → snapshot 新名 → unknown_cursor。
    let mut operation = OperationEnvelope::new(
        &scope,
        format!("e2e-ed25519-{}-rename-1", node_id.as_str()),
        node_id.as_str(),
        1,
        "Device.Rename",
        node_id.as_str(),
        payload::device_rename("E2E Ed25519 Phone Renamed"),
        base_revision,
        "",
    );
    let signing_payload = operation
        .signing_payload()
        .map_err(|error| format!("cannot build operation signing payload: {error}"))?;
    let signature = keys
        .sign(DOMAIN_ACCOUNT_OPERATION, &signing_payload)
        .map_err(|error| format!("Ed25519 sign failed: {error}"))?;
    operation.signature = signature.to_base64url();

    let accepted = authority
        .sync(
            SyncRequest::new(
                &issuer_id,
                &account_id,
                node_id.as_str(),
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
            "Ed25519 rename was not accepted: status={} reason={:?} details={:?}",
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
    let duplicate = authority
        .sync(
            SyncRequest::new(
                &issuer_id,
                &account_id,
                node_id.as_str(),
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
            actor_node_id: node_id.as_str().to_string(),
            revision: None,
        })
        .map_err(|error| format!("snapshot after rename failed: {error}"))?;
    if snapshot2
        .snapshot
        .device_display_name(node_id.as_str())
        .as_deref()
        != Some("E2E Ed25519 Phone Renamed")
    {
        return Err("snapshot after rename does not show the new display name".to_string());
    }
    let probe = authority
        .sync(SyncRequest::new(
            &issuer_id,
            &account_id,
            node_id.as_str(),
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
            actor_node_id: node_id.as_str().to_string(),
            revision: Some(required.snapshot_revision),
        })
        .map_err(|error| format!("snapshot after unknown_cursor failed: {error}"))?;
    if final_snapshot.revision < required.snapshot_revision {
        return Err("snapshot revision older than snapshotRequired.snapshotRevision".to_string());
    }
    println!(
        "[6/7] Ed25519 rename accepted rev {rename_revision} -> duplicate OK -> snapshot name OK -> unknown_cursor OK"
    );

    // 7. /v1/revocations 验签（空列表 → revoke 自己 → 非空列表）。
    let revocations_before = request_json(
        &mut transport,
        "GET",
        &format!("{base}/v1/revocations?since=0"),
        None,
        None,
    )?;
    let entries_before = verify_revocation_list(&revocations_before, &issuer_id, &root_public_key)?;
    let revoke_body = payload::object(vec![("reason", payload::string("e2e-ed25519 cleanup"))]);
    request_json(
        &mut transport,
        "POST",
        &format!("{base}/v1/devices/{}/revoke", node_id.as_str()),
        Some(&access_token),
        Some(&revoke_body),
    )?;
    let revocations_after = request_json(
        &mut transport,
        "GET",
        &format!("{base}/v1/revocations?since=0"),
        None,
        None,
    )?;
    let entries_after = verify_revocation_list(&revocations_after, &issuer_id, &root_public_key)?;
    if entries_after != entries_before + 1 {
        return Err(format!(
            "revocation list should grow by one entry: before={entries_before} after={entries_after}"
        ));
    }
    let contains_device = revocations_after
        .lookup("entries")
        .and_then(JsonValue::as_array)
        .map(|entries| {
            entries.iter().any(|entry| {
                entry.lookup("kind").and_then(JsonValue::as_str) == Some("device")
                    && entry.lookup("subjectId").and_then(JsonValue::as_str)
                        == Some(node_id.as_str())
            })
        })
        .unwrap_or(false);
    if !contains_device {
        return Err("revocation list does not include the revoked E2E device".to_string());
    }
    println!(
        "[7/7] /v1/revocations signature verified (entries {entries_before} -> {entries_after}, includes our device)"
    );
    println!(
        "live_cap_ed25519: account={account_id} node={} final_revision={} final_cursor={}",
        node_id.as_str(),
        final_snapshot.revision,
        final_snapshot.cursor
    );
    Ok(())
}

/// `KITX_ACCOUNT_E2E_TLS_CA`（CA PEM 文件路径）→ `StdHttpTransport::with_tls_ca_pem_file`；
/// 未设置则返回默认 transport（只允许 http:// loopback，非 loopback 明文会被 StdHttpTransport 拒绝）。
fn build_transport() -> Result<StdHttpTransport, String> {
    let ca_path = std::env::var("KITX_ACCOUNT_E2E_TLS_CA")
        .ok()
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty());
    match ca_path {
        Some(path) => StdHttpTransport::default()
            .with_tls_ca_pem_file(path.as_str())
            .map_err(|error| {
                format!("cannot configure TLS from KITX_ACCOUNT_E2E_TLS_CA={path}: {error}")
            }),
        None => Ok(StdHttpTransport::default()),
    }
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

fn required_i64(value: &JsonValue, field: &str) -> Result<i64, String> {
    value
        .lookup(field)
        .and_then(JsonValue::as_integer)
        .and_then(|number| i64::try_from(number).ok())
        .ok_or_else(|| format!("missing integer field `{field}`"))
}

fn required_u64(value: &JsonValue, field: &str) -> Result<u64, String> {
    // Cloud 的 u64 字段（revocation list 的 seq / serial）在 wire 上是十进制字符串。
    let Some(found) = value.lookup(field) else {
        return Err(format!("missing unsigned integer field `{field}`"));
    };
    if let Some(text) = found.as_str() {
        return text
            .parse::<u64>()
            .map_err(|_| format!("invalid u64 string field `{field}`"));
    }
    found
        .as_integer()
        .and_then(|number| u64::try_from(number).ok())
        .ok_or_else(|| format!("missing unsigned integer field `{field}`"))
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// CAP `register_device` 响应里的 `certificate` → identity `DeviceCertificate`。
fn identity_certificate_from_json(value: &JsonValue) -> Result<DeviceCertificate, String> {
    let version = value
        .lookup("version")
        .and_then(JsonValue::as_integer)
        .unwrap_or(-1);
    if version != i128::from(CERTIFICATE_VERSION) {
        return Err(format!("unexpected certificate version {version}"));
    }
    Ok(DeviceCertificate {
        cert_id: CertId::parse(required_str(value, "certId")?)
            .map_err(|error| format!("invalid certId: {error}"))?,
        issuer_id: IssuerId::parse(required_str(value, "issuerId")?)
            .map_err(|error| format!("invalid issuerId: {error}"))?,
        account_id: AccountId::parse(required_str(value, "accountId")?)
            .map_err(|error| format!("invalid accountId: {error}"))?,
        node_id: NodeId::parse(required_str(value, "nodeId")?)
            .map_err(|error| format!("invalid nodeId: {error}"))?,
        signing_public_key: Ed25519PublicKey::from_base64url(required_str(
            value,
            "signingPublicKey",
        )?)
        .map_err(|error| format!("invalid signingPublicKey: {error}"))?,
        key_agreement_public_key: KeyAgreementPublicKey::from_base64url(required_str(
            value,
            "keyAgreementPublicKey",
        )?)
        .map_err(|error| format!("invalid keyAgreementPublicKey: {error}"))?,
        issued_at_ms: required_i64(value, "issuedAt")?,
        expires_at_ms: required_i64(value, "expiresAt")?,
        signature: Ed25519Signature::from_base64url(required_str(value, "signature")?)
            .map_err(|error| format!("invalid certificate signature: {error}"))?,
    })
}

fn push_lp(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// 验 `GET /v1/revocations` 的 Ed25519 签名（payload 布局同 Cloud `cert::revocation_list_payload`）。
/// 返回 entries 数量。
fn verify_revocation_list(
    body: &JsonValue,
    issuer_id: &str,
    root_public_key: &Ed25519PublicKey,
) -> Result<usize, String> {
    if required_str(body, "issuerId")? != issuer_id {
        return Err("revocation list issuerId does not match the pinned issuer".to_string());
    }
    let seq = required_u64(body, "seq")?;
    let updated_at_ms = required_i64(body, "updatedAtMs")?;
    let entries = body
        .lookup("entries")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "revocation list has no entries array".to_string())?;
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u16.to_be_bytes());
    payload.extend_from_slice(&seq.to_be_bytes());
    payload.extend_from_slice(&updated_at_ms.to_be_bytes());
    payload.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for entry in entries {
        payload.extend_from_slice(&required_u64(entry, "serial")?.to_be_bytes());
        push_lp(&mut payload, required_str(entry, "kind")?.as_bytes());
        push_lp(&mut payload, required_str(entry, "subjectId")?.as_bytes());
        push_lp(&mut payload, required_str(entry, "accountId")?.as_bytes());
        payload.extend_from_slice(&required_i64(entry, "revokedAtMs")?.to_be_bytes());
        push_lp(&mut payload, required_str(entry, "reason")?.as_bytes());
    }
    let signature = Ed25519Signature::from_base64url(required_str(body, "signature")?)
        .map_err(|error| format!("invalid revocation list signature encoding: {error}"))?;
    verify_signature(
        root_public_key,
        REVOCATION_LIST_DOMAIN,
        &payload,
        &signature,
    )
    .map_err(|error| format!("revocation list signature verification failed: {error}"))?;
    Ok(entries.len())
}
