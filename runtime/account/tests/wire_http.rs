//! HTTP/JSON 适配层与 snapshot 映射的测试（不依赖真实 socket）。

use std::collections::VecDeque;

use kitx_account::payload;
use kitx_account::{
    account_snapshot_from_json, account_snapshot_to_json, parse_http_response,
    percent_encode_path_segment, snapshot_response_from_cap_json, sync_request_from_json,
    sync_request_to_json, sync_response_from_json, sync_response_to_json, AccountAuthority,
    AccountScope, AccountSnapshot, AuthorityError, CloudChange, DeviceRecord, DeviceRevocation,
    FavoriteRecord, GrantRecord, GrantStatus, HttpAccountAuthority, HttpRequest, HttpResponse,
    HttpTransport, OperationEnvelope, OperationReceipt, PreferenceRecord, ReceiptStatus,
    RenameConflict, SnapshotRequest, SnapshotRequired, StdHttpTransport, SyncRequest, SyncResponse,
    SYNC_PROTOCOL_VERSION,
};
use kitx_standard::json::{parse_json, JsonValue};

fn scope() -> AccountScope {
    AccountScope::new("kitx.test.issuer", "account-001")
}

fn sample_operation() -> OperationEnvelope {
    OperationEnvelope::new(
        &scope(),
        "node-b:1",
        "node-b",
        1,
        "Device.Rename",
        "node-b",
        payload::device_rename("Bedroom PC"),
        10,
        "c2ln",
    )
}

fn cap_snapshot_json_text() -> String {
    r#"{
  "protocolVersion": "kitx-account-sync/v1",
  "issuerId": "kitx.test.issuer", "accountId": "account-001",
  "revision": "12", "cursor": "s1.12", "takenAtMs": 1766000000000,
  "account": {
    "accountId": "account-001", "displayName": "Home", "status": "active",
    "preferenceRevision": "5",
    "preferences": [{"key": "theme", "value": "dark"}]
  },
  "devices": [
    {"nodeId": "node-b", "accountId": "account-001", "displayName": "Bedroom PC",
     "displayNameRevision": "11", "preferenceRevision": "5",
     "preferences": [{"key": "wallpaper", "value": "mountain"}],
     "revokedAtMs": null, "revokedBy": null},
    {"nodeId": "node-gone", "accountId": "account-001", "displayName": "Old Phone",
     "displayNameRevision": "0", "preferenceRevision": "0", "preferences": [],
     "revokedAtMs": 1766000000000, "revokedBy": "acct:account-001"}
  ],
  "certificates": [],
  "revocations": {"seq": "4", "entries": [
    {"serial": "1", "kind": "device", "subjectId": "node-ghost",
     "accountId": "account-001", "revokedAtMs": 1766000000000, "reason": "lost", "revokedBy": "acct:account-001"},
    {"serial": "2", "kind": "certificate", "subjectId": "cert-1",
     "accountId": "account-001", "revokedAtMs": 1766000000000, "reason": "x", "revokedBy": "acct:account-001"}
  ]},
  "auditTail": []
}"#
    .to_string()
}

#[test]
fn sync_request_json_roundtrip_and_defaults() {
    let request = SyncRequest::new(
        "kitx.test.issuer",
        "account-001",
        "node-b",
        Some("s1.10".to_string()),
        10,
    )
    .with_pending(vec![sample_operation()]);
    let json = sync_request_to_json(&request);
    assert_eq!(
        json.lookup("protocolVersion").and_then(JsonValue::as_str),
        Some(SYNC_PROTOCOL_VERSION)
    );
    assert_eq!(
        json.lookup("knownRevision").and_then(JsonValue::as_str),
        Some("10")
    );
    assert_eq!(
        json.lookup("limit").and_then(JsonValue::as_integer),
        Some(200)
    );
    assert_eq!(
        json.lookup("cursor").and_then(JsonValue::as_str),
        Some("s1.10")
    );
    assert_eq!(
        json.lookup("pending")
            .and_then(JsonValue::as_array)
            .map(|items| items.len()),
        Some(1)
    );
    assert_eq!(sync_request_from_json(&json).unwrap(), request);

    // 缺省：protocolVersion=v1、knownRevision=0、limit=200、cursor=None、pending=[]。
    let minimal = parse_json(
        r#"{"issuerId":"kitx.test.issuer","accountId":"account-001","actorNodeId":"node-b"}"#,
    )
    .unwrap();
    let parsed = sync_request_from_json(&minimal).unwrap();
    assert_eq!(parsed.protocol_version, SYNC_PROTOCOL_VERSION);
    assert_eq!(parsed.known_revision, 0);
    assert_eq!(parsed.limit, 200);
    assert_eq!(parsed.cursor, None);
    assert!(parsed.pending.is_empty());

    // limit 越界 / 数字形态的 knownRevision 被拒绝。
    let bad_limit =
        parse_json(r#"{"issuerId":"a","accountId":"b","actorNodeId":"c","limit":0}"#).unwrap();
    assert!(sync_request_from_json(&bad_limit).is_err());
    let numeric_revision =
        parse_json(r#"{"issuerId":"a","accountId":"b","actorNodeId":"c","knownRevision":10}"#)
            .unwrap();
    assert!(sync_request_from_json(&numeric_revision).is_err());
}

#[test]
fn sync_response_json_roundtrip_and_snapshot_required_parse() {
    let response = SyncResponse {
        protocol_version: SYNC_PROTOCOL_VERSION.to_string(),
        issuer_id: "kitx.test.issuer".to_string(),
        account_id: "account-001".to_string(),
        revision: 13,
        cursor: "s1.13".to_string(),
        server_time_ms: 1_766_000_000_000,
        receipts: vec![
            OperationReceipt {
                operation_id: "node-b:1".to_string(),
                status: ReceiptStatus::Accepted,
                revision: Some(13),
                reason: None,
                details: None,
            },
            OperationReceipt {
                operation_id: "node-b:2".to_string(),
                status: ReceiptStatus::Conflict,
                revision: None,
                reason: Some("concurrent_update".to_string()),
                details: Some(payload::object(vec![(
                    "current",
                    payload::object(vec![("name", JsonValue::string("Playroom PC"))]),
                )])),
            },
        ],
        changes: vec![CloudChange {
            revision: 13,
            domain: "devices".to_string(),
            kind: "Device.Rename".to_string(),
            target_id: "node-b".to_string(),
            actor_node_id: "node-b".to_string(),
            at_ms: 1_766_000_000_000,
            payload: payload::device_rename("Bedroom PC"),
        }],
        has_more: false,
        snapshot_required: None,
        retry_after_ms: Some(1_500),
    };
    let json = sync_response_to_json(&response);
    assert_eq!(
        json.lookup("revision").and_then(JsonValue::as_str),
        Some("13")
    );
    assert_eq!(
        json.lookup("serverTimeMs").and_then(JsonValue::as_integer),
        Some(1_766_000_000_000)
    );
    assert_eq!(json.lookup("snapshotRequired"), Some(&JsonValue::Null));
    assert_eq!(
        json.lookup("retryAfterMs").and_then(JsonValue::as_integer),
        Some(1_500)
    );
    let receipts = json
        .lookup("receipts")
        .and_then(JsonValue::as_array)
        .unwrap();
    assert_eq!(
        receipts[0].lookup("status").and_then(JsonValue::as_str),
        Some("accepted")
    );
    assert_eq!(receipts[1].lookup("revision"), Some(&JsonValue::Null));
    assert!(
        matches!(receipts[0].lookup("details"), Some(JsonValue::Object(pairs)) if pairs.is_empty())
    );
    assert_eq!(sync_response_from_json(&json).unwrap(), response);

    let required_json = parse_json(
        r#"{"protocolVersion":"kitx-account-sync/v1","issuerId":"kitx.test.issuer","accountId":"account-001","revision":"21","cursor":"s1.21","serverTimeMs":1766000000100,"receipts":[],"changes":[],"hasMore":false,"snapshotRequired":{"reason":"history_compacted","snapshotRevision":"21","snapshotPath":"/v1/accounts/account-001/snapshot"}}"#,
    )
    .unwrap();
    let parsed = sync_response_from_json(&required_json).unwrap();
    assert_eq!(
        parsed.snapshot_required,
        Some(SnapshotRequired {
            reason: "history_compacted".to_string(),
            snapshot_revision: 21,
            snapshot_path: "/v1/accounts/account-001/snapshot".to_string(),
        })
    );
    assert_eq!(parsed.retry_after_ms, None);
    assert_eq!(parsed.cursor, "s1.21");

    let numeric_revision = parse_json(
        r#"{"protocolVersion":"kitx-account-sync/v1","issuerId":"a","accountId":"b","revision":21,"cursor":"s1.21","serverTimeMs":0,"receipts":[],"changes":[],"hasMore":false,"snapshotRequired":null}"#,
    )
    .unwrap();
    assert!(sync_response_from_json(&numeric_revision).is_err());
}

#[test]
fn cap_snapshot_json_maps_to_account_snapshot() {
    let document = parse_json(&cap_snapshot_json_text()).unwrap();
    let response = snapshot_response_from_cap_json(&document, &scope()).unwrap();
    assert_eq!(response.issuer_id, "kitx.test.issuer");
    assert_eq!(response.account_id, "account-001");
    assert_eq!(response.revision, 12);
    assert_eq!(response.cursor, "s1.12");
    assert_eq!(response.taken_at_ms, 1_766_000_000_000);

    let snapshot = &response.snapshot;
    assert_eq!(snapshot.devices.len(), 2);
    let device = &snapshot.devices["node-b"];
    assert_eq!(device.display_name, "Bedroom PC");
    assert_eq!(device.name_revision, 11);
    assert_eq!(device.preference_revision, 5);
    assert_eq!(device.preferences["wallpaper"].revision, 5);
    assert_eq!(
        device.preferences["wallpaper"].value,
        JsonValue::string("mountain")
    );
    assert_eq!(snapshot.account_preference_revision, 5);
    assert_eq!(
        snapshot.account_preferences["theme"].value,
        JsonValue::string("dark")
    );
    assert_ne!(snapshot.devices["node-gone"].name_revision, 11);
    assert!(snapshot.is_device_revoked("node-gone"));
    assert!(snapshot.is_device_revoked("node-ghost"));
    assert!(!snapshot.is_device_revoked("node-b"));
    assert!(snapshot.favorites.is_empty());
    assert!(snapshot.grants.is_empty());

    let other_scope = AccountScope::new("kitx.test.other", "account-001");
    assert!(matches!(
        snapshot_response_from_cap_json(&document, &other_scope),
        Err(kitx_account::ReplicaError::ScopeMismatch { .. })
    ));
}

#[test]
fn account_snapshot_local_json_roundtrip() {
    let mut snapshot = AccountSnapshot::new();
    let mut device = DeviceRecord::new("node-b");
    device.display_name = "Bedroom PC".to_string();
    device.name_revision = 11;
    device.name_actor_node_id = "node-b".to_string();
    device.name_operation_id = Some("node-b:1".to_string());
    device.preference_revision = 5;
    device.rename_conflicts.push(RenameConflict {
        display_name: "Alpha".to_string(),
        revision: 7,
        actor_node_id: "node-a".to_string(),
        operation_id: Some("node-a:1".to_string()),
    });
    device.preferences.insert(
        "wallpaper".to_string(),
        PreferenceRecord {
            key: "wallpaper".to_string(),
            value: JsonValue::string("mountain"),
            revision: 5,
            operation_id: Some("node-b:2".to_string()),
            actor_node_id: "node-b".to_string(),
        },
    );
    snapshot.devices.insert("node-b".to_string(), device);
    snapshot.account_preference_revision = 5;
    snapshot.account_preferences.insert(
        "theme".to_string(),
        PreferenceRecord {
            key: "theme".to_string(),
            value: JsonValue::string("dark"),
            revision: 5,
            operation_id: None,
            actor_node_id: String::new(),
        },
    );
    snapshot.favorites.insert(
        "photo-1".to_string(),
        FavoriteRecord {
            item_id: "photo-1".to_string(),
            present: true,
            revision: 3,
            operation_id: Some("node-b:3".to_string()),
            actor_node_id: "node-b".to_string(),
        },
    );
    snapshot.grants.insert(
        "grant-1".to_string(),
        GrantRecord {
            grant_id: "grant-1".to_string(),
            subject: "node-c".to_string(),
            capability: "kitx.fs.read@1".to_string(),
            resource: "~/photos/**".to_string(),
            status: GrantStatus::Revoked,
            created_revision: 2,
            revoked_revision: 4,
            revoked_operation_id: Some("node-a:2".to_string()),
        },
    );
    snapshot.revoked_devices.insert(
        "node-gone".to_string(),
        DeviceRevocation {
            node_id: "node-gone".to_string(),
            revision: 8,
            operation_id: Some("node-a:3".to_string()),
            actor_node_id: "node-a".to_string(),
        },
    );

    let json = account_snapshot_to_json(&snapshot);
    assert_eq!(
        json.lookup("version").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(account_snapshot_from_json(&json).unwrap(), snapshot);
}

struct MockTransport {
    requests: Vec<HttpRequest>,
    responses: VecDeque<Result<HttpResponse, AuthorityError>>,
}

impl HttpTransport for MockTransport {
    fn send(&mut self, request: HttpRequest) -> Result<HttpResponse, AuthorityError> {
        self.requests.push(request);
        self.responses
            .pop_front()
            .unwrap_or_else(|| Err(AuthorityError::new("mock_exhausted", "no canned response")))
    }
}

fn json_response(status: u16, value: &JsonValue) -> HttpResponse {
    HttpResponse {
        status,
        headers: vec![(
            "Content-Type".to_string(),
            "application/json; charset=utf-8".to_string(),
        )],
        body: kitx_standard::json::to_json_string(value).into_bytes(),
    }
}

#[test]
fn http_account_authority_sends_sync_and_snapshot_and_maps_errors() {
    let scope = scope();
    let request = SyncRequest::new(
        "kitx.test.issuer",
        "account-001",
        "node-b",
        Some("s1.10".to_string()),
        10,
    )
    .with_pending(vec![sample_operation()]);
    let expected = SyncResponse {
        protocol_version: SYNC_PROTOCOL_VERSION.to_string(),
        issuer_id: "kitx.test.issuer".to_string(),
        account_id: "account-001".to_string(),
        revision: 11,
        cursor: "s1.11".to_string(),
        server_time_ms: 1_766_000_000_000,
        receipts: vec![OperationReceipt {
            operation_id: "node-b:1".to_string(),
            status: ReceiptStatus::Accepted,
            revision: Some(11),
            reason: None,
            details: None,
        }],
        changes: Vec::new(),
        has_more: false,
        snapshot_required: None,
        retry_after_ms: None,
    };
    let sync_body = sync_response_to_json(&expected);
    let snapshot_doc = parse_json(&cap_snapshot_json_text()).unwrap();
    let snapshot_response = snapshot_response_from_cap_json(&snapshot_doc, &scope).unwrap();

    let mut mock = MockTransport {
        requests: Vec::new(),
        responses: VecDeque::from(vec![
            Ok(json_response(200, &sync_body)),
            Ok(json_response(200, &snapshot_doc)),
            Ok(HttpResponse {
                status: 403,
                headers: Vec::new(),
                body: br#"{"code":"permission.denied","layer":"permission","retryable":false,"message":"denied","details":{"kind":"denied"}}"#.to_vec(),
            }),
            Ok(HttpResponse {
                status: 503,
                headers: Vec::new(),
                body: br#"{"code":"resource.unavailable","layer":"resource","retryable":true,"message":"busy","details":{"kind":"unavailable"},"retryAfterMs":2500}"#.to_vec(),
            }),
        ]),
    };
    let mut authority = HttpAccountAuthority::new(
        mock,
        "http://127.0.0.1:56895/",
        scope.clone(),
        "node-b",
        "kt1_test_token",
    );

    let response = authority.sync(request.clone()).unwrap();
    assert_eq!(response, expected);
    {
        let sent = &authority.transport().requests[0];
        assert_eq!(sent.method, "POST");
        assert_eq!(sent.url, "http://127.0.0.1:56895/v1/sync");
        assert_eq!(sent.header("authorization"), Some("Bearer kt1_test_token"));
        assert_eq!(sent.header("content-type"), Some("application/json"));
        let body = parse_json(std::str::from_utf8(&sent.body).unwrap()).unwrap();
        assert_eq!(sync_request_from_json(&body).unwrap(), request);
    }

    let snapshot_request = SnapshotRequest {
        issuer_id: "kitx.test.issuer".to_string(),
        account_id: "account-001".to_string(),
        actor_node_id: "node-b".to_string(),
        revision: Some(12),
    };
    let snapshot = authority.fetch_snapshot(snapshot_request.clone()).unwrap();
    assert_eq!(snapshot, snapshot_response);
    {
        let sent = &authority.transport().requests[1];
        assert_eq!(sent.method, "GET");
        assert_eq!(
            sent.url,
            "http://127.0.0.1:56895/v1/accounts/account-001/snapshot?revision=12"
        );
        assert_eq!(sent.header("authorization"), Some("Bearer kt1_test_token"));
        assert!(sent.body.is_empty());
    }

    let denied = authority.fetch_snapshot(snapshot_request).unwrap_err();
    assert_eq!(denied.code, "permission.denied");
    assert_eq!(denied.status, Some(403));
    assert!(!denied.retryable);
    assert_eq!(denied.details_kind.as_deref(), Some("denied"));

    let unavailable = authority.sync(request).unwrap_err();
    assert_eq!(unavailable.code, "resource.unavailable");
    assert_eq!(unavailable.status, Some(503));
    assert!(unavailable.retryable);
    assert_eq!(unavailable.retry_after_ms, Some(2500));
    assert_eq!(unavailable.details_kind.as_deref(), Some("unavailable"));
    assert_eq!(authority.transport().requests.len(), 4);
}

#[test]
fn parse_http_response_handles_content_length_and_rejects_chunked() {
    let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
    let response = parse_http_response(raw).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"{}".to_vec());
    assert_eq!(response.header("content-type"), Some("application/json"));

    let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n";
    assert!(parse_http_response(chunked).is_err());
    assert!(parse_http_response(b"not an http response").is_err());
    assert_eq!(percent_encode_path_segment("acct/1 x"), "acct%2F1%20x");
}

#[test]
fn std_http_transport_refuses_insecure_plaintext_and_unconfigured_tls() {
    let mut transport = StdHttpTransport::default();
    let request = |url: &str| HttpRequest {
        method: "GET".to_string(),
        url: url.to_string(),
        headers: Vec::new(),
        body: Vec::new(),
    };

    // 非 loopback 的明文 http 默认拒绝（不得悄悄降级）。
    let error = transport
        .send(request("http://example.test/v1/health"))
        .unwrap_err();
    assert_eq!(error.code, "insecure_transport");

    // https 未配置 TLS 时明确报错，而不是尝试明文连接。
    let error = transport
        .send(request("https://example.test/v1/health"))
        .unwrap_err();
    assert_eq!(error.code, "tls_not_configured");

    // 非 http(s) scheme 拒绝。
    let error = transport.send(request("ftp://example.test/")).unwrap_err();
    assert_eq!(error.code, "invalid_url");

    // CA PEM 非法 → invalid_tls_ca（构造期即拒绝）。
    let error = StdHttpTransport::default()
        .with_tls_ca_pem(b"not a pem")
        .unwrap_err();
    assert_eq!(error.code, "invalid_tls_ca");
}
