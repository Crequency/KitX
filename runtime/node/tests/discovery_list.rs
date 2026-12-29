//! discovery.list：协议解析 + Node 投影（只读 snapshot）+ stdio dispatch 测试。
//! 使用 fake DiscoverySource（不绑定 UDP / 不需要 identity / crypto / clock）。

use std::io::{Cursor, Write};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_kernel::Kernel;
use kitx_network::discovery::PeerSnapshot;
use kitx_network::identity::{AccountKey, DeviceTrustState, NodeId};
use kitx_node::protocol::{parse_request, Request};
use kitx_node::{DiscoverySource, Node, NodeConfig};
use kitx_standard::json::{parse_json, to_json_string, JsonValue};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

struct FakeDiscoverySource {
    self_id: String,
    ttl: i64,
    peers: Vec<PeerSnapshot>,
}

impl DiscoverySource for FakeDiscoverySource {
    fn self_node_id(&self) -> String {
        self.self_id.clone()
    }

    fn table_ttl_ms(&self) -> i64 {
        self.ttl
    }

    fn snapshot(&self) -> Vec<PeerSnapshot> {
        self.peers.clone()
    }
}

fn peer(
    seed: u8,
    endpoints: &[&str],
    trust: DeviceTrustState,
    seq: u64,
    last_announced: i64,
    ttl: i64,
    certificate_expires_at: Option<i64>,
    account: Option<AccountKey>,
) -> PeerSnapshot {
    PeerSnapshot {
        node_id: NodeId::from_signing_public_key(&[seed; 32]),
        endpoints: endpoints
            .iter()
            .map(|text| text.parse().expect("socket addr"))
            .collect(),
        trust,
        seq,
        last_announced_unix_ms: last_announced,
        expires_at_unix_ms: last_announced + ttl,
        certificate_expires_at_unix_ms: certificate_expires_at,
        account,
    }
}

fn fixture_peers(base: i64) -> Vec<PeerSnapshot> {
    // 故意乱序；Node 应按 NodeId 升序输出（DiscoveryTable BTreeMap 顺序）。
    vec![
        peer(
            5,
            &["127.0.0.1:24044"],
            DeviceTrustState::Revoked,
            1,
            base - 60_000,
            7000,
            None,
            None,
        ),
        peer(
            3,
            &["127.0.0.1:24042", "[::1]:24043"],
            DeviceTrustState::Verified,
            7,
            base - 60_000,
            7000,
            Some(base + 3_600_000),
            Some(AccountKey::new("issuer.test", "acct-1")),
        ),
        peer(
            1,
            &["127.0.0.1:24040"],
            DeviceTrustState::Discovered,
            12,
            base + 60_000,
            7000,
            None,
            None,
        ),
        peer(
            4,
            &["127.0.0.1:24043"],
            DeviceTrustState::Blocked,
            2,
            base + 60_000,
            7000,
            None,
            None,
        ),
        peer(
            2,
            &["127.0.0.1:24041"],
            DeviceTrustState::Shared,
            9,
            base + 60_000,
            7000,
            None,
            None,
        ),
    ]
}

fn node_with_peers(base: i64, ttl: i64) -> Node {
    Node::builder(Arc::new(Kernel::new("node-discovery-projection")))
        .discovery_source(Arc::new(FakeDiscoverySource {
            self_id: "node-discovery-self".to_string(),
            ttl,
            peers: fixture_peers(base),
        }))
        .build()
}

fn expected_peer_json(peer: &PeerSnapshot, now: i64) -> String {
    let endpoints = peer
        .endpoints
        .iter()
        .map(|endpoint| format!("\"{}\"", endpoint))
        .collect::<Vec<_>>()
        .join(",");
    let certificate = match peer.certificate_expires_at_unix_ms {
        Some(value) => value.to_string(),
        None => "null".to_string(),
    };
    let account = match &peer.account {
        Some(key) => format!(
            "{{\"issuerId\":\"{}\",\"accountId\":\"{}\"}}",
            key.issuer_id, key.account_id
        ),
        None => "null".to_string(),
    };
    format!(
        "{{\"nodeId\":\"{}\",\"endpoints\":[{}],\"trust\":\"{}\",\"seq\":{},\"lastAnnouncedUnixMs\":{},\"expiresAtUnixMs\":{},\"certificateExpiresAtUnixMs\":{},\"account\":{},\"fresh\":{},\"dialable\":{}}}",
        peer.node_id.to_text(),
        endpoints,
        peer.trust.as_str(),
        peer.seq,
        peer.last_announced_unix_ms,
        peer.expires_at_unix_ms,
        certificate,
        account,
        peer.is_fresh(now),
        peer.is_dialable(),
    )
}

fn expected_available_json(source: &FakeDiscoverySource, now: i64) -> String {
    let mut peers = source.peers.clone();
    peers.sort_by_key(|peer| peer.node_id);
    let peers = peers
        .iter()
        .map(|peer| expected_peer_json(peer, now))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"available\":true,\"source\":\"network_discovery\",\"selfNodeId\":\"{}\",\"nowUnixMs\":{},\"tableTtlMs\":{},\"peers\":[{}],\"unavailableReason\":null}}",
        source.self_id, now, source.ttl, peers
    )
}

#[test]
fn discovery_list_request_accepts_omitted_null_or_object_params() {
    for line in [
        r#"{"protocol":1,"id":"d-1","method":"discovery.list"}"#,
        r#"{"protocol":1,"id":"d-2","method":"discovery.list","params":null}"#,
        r#"{"protocol":1,"id":"d-3","method":"discovery.list","params":{}}"#,
        r#"{"protocol":1,"id":"d-4","method":"discovery.list","params":{"limit":10}}"#,
    ] {
        let envelope = parse_request(line).expect("discovery.list request should parse");
        assert!(matches!(envelope.request, Request::DiscoveryList));
    }
    let bad = parse_request(r#"{"protocol":1,"id":"d-5","method":"discovery.list","params":[]}"#)
        .expect_err("array params must be rejected");
    assert_eq!(bad.error.code, "protocol.error");
}

#[test]
fn discovery_list_without_source_is_unavailable_with_all_fields() {
    let node = Node::new(
        Arc::new(Kernel::new("node-discovery-unavailable")),
        NodeConfig::default(),
    );
    let before = now_ms();
    let result = node
        .discovery_list()
        .expect("discovery.list without source must still be a ControlResult");
    let after = now_ms();
    let now = result
        .lookup("nowUnixMs")
        .and_then(JsonValue::as_integer)
        .expect("nowUnixMs number") as i64;
    assert!(
        before <= now && now <= after,
        "nowUnixMs must be the Node's current time"
    );
    assert_eq!(
        to_json_string(&result),
        format!(
            r#"{{"available":false,"source":"network_discovery","selfNodeId":null,"nowUnixMs":{now},"tableTtlMs":null,"peers":[],"unavailableReason":"discovery_not_enabled"}}"#
        )
    );
}

#[test]
fn discovery_list_with_source_projects_real_snapshot_shape_in_node_id_order() {
    let base = now_ms();
    let ttl = 7000;
    let node = node_with_peers(base, ttl);
    let result = node.discovery_list().expect("discovery.list with source");
    let now = result
        .lookup("nowUnixMs")
        .and_then(JsonValue::as_integer)
        .expect("nowUnixMs number") as i64;
    let source = FakeDiscoverySource {
        self_id: "node-discovery-self".to_string(),
        ttl,
        peers: fixture_peers(base),
    };
    assert_eq!(
        to_json_string(&result),
        expected_available_json(&source, now),
        "projection must match the documented camelCase shape and NodeId order"
    );

    // 逐项断言关键语义：fresh/dialable 由 Node 依 now、expires、trust、endpoints 计算。
    let peers = result
        .lookup("peers")
        .and_then(JsonValue::as_array)
        .expect("peers array");
    assert_eq!(peers.len(), 5);
    let by_trust = |trust: &str| {
        peers
            .iter()
            .find(|peer| peer.lookup("trust").and_then(JsonValue::as_str) == Some(trust))
            .unwrap_or_else(|| panic!("missing trust {trust}"))
    };
    let discovered = by_trust("discovered");
    assert_eq!(
        discovered.lookup("fresh").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        discovered.lookup("dialable").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        discovered.lookup("certificateExpiresAtUnixMs"),
        Some(&JsonValue::Null)
    );
    assert_eq!(discovered.lookup("account"), Some(&JsonValue::Null));
    let verified = by_trust("verified");
    assert_eq!(
        verified.lookup("fresh").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        verified.lookup("dialable").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        verified
            .lookup("account")
            .and_then(|account| account.lookup("issuerId"))
            .and_then(JsonValue::as_str),
        Some("issuer.test")
    );
    assert_eq!(
        verified
            .lookup("account")
            .and_then(|account| account.lookup("accountId"))
            .and_then(JsonValue::as_str),
        Some("acct-1")
    );
    let shared = by_trust("shared");
    assert_eq!(
        shared.lookup("dialable").and_then(JsonValue::as_bool),
        Some(true)
    );
    for trust in ["blocked", "revoked"] {
        let peer = by_trust(trust);
        assert_eq!(
            peer.lookup("dialable").and_then(JsonValue::as_bool),
            Some(false)
        );
    }
    // 不暴露 lastSource / 证书 / 签名 / 本地 bind 地址。
    for peer in peers {
        assert!(peer.lookup("lastSource").is_none());
        assert!(peer.lookup("signature").is_none());
        assert!(peer.lookup("certificate").is_none());
        assert!(peer.lookup("udpLocalAddr").is_none());
    }
}

#[test]
fn discovery_list_with_empty_source_is_available_with_empty_peers() {
    let node = Node::builder(Arc::new(Kernel::new("node-discovery-empty")))
        .discovery_source(Arc::new(FakeDiscoverySource {
            self_id: "node-discovery-self".to_string(),
            ttl: 1234,
            peers: Vec::new(),
        }))
        .build();
    let result = node.discovery_list().expect("discovery.list");
    assert_eq!(
        result.lookup("available").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        result.lookup("tableTtlMs").and_then(JsonValue::as_integer),
        Some(1234)
    );
    assert_eq!(
        result.lookup("selfNodeId").and_then(JsonValue::as_str),
        Some("node-discovery-self")
    );
    assert_eq!(
        result
            .lookup("peers")
            .and_then(JsonValue::as_array)
            .map(Vec::len),
        Some(0)
    );
    assert_eq!(result.lookup("unavailableReason"), Some(&JsonValue::Null));
}

#[test]
fn discovery_list_does_not_change_devices_list_semantics() {
    // 注入 discovery source 不会让 devices.list 变为 available，也不会加发现字段。
    let node = Node::builder(Arc::new(Kernel::new("node-discovery-devices-independent")))
        .discovery_source(Arc::new(FakeDiscoverySource {
            self_id: "node-discovery-self".to_string(),
            ttl: 7000,
            peers: Vec::new(),
        }))
        .build();
    let devices = node.devices_list().expect("devices.list");
    assert_eq!(
        devices.lookup("available").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        devices
            .lookup("unavailableReason")
            .and_then(JsonValue::as_str),
        Some("account_state_not_configured")
    );
    assert!(devices.lookup("peers").is_none());
    assert!(devices.lookup("online").is_none());
    for device in devices
        .lookup("devices")
        .and_then(JsonValue::as_array)
        .expect("devices array")
    {
        assert!(device.lookup("online").is_none());
        assert!(device.lookup("discovered").is_none());
    }
}

#[derive(Clone)]
struct BufferWriter(Arc<Mutex<Vec<u8>>>);

impl Write for BufferWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("buffer lock").extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn discovery_list_dispatches_as_stdio_control_result_and_rejects_bad_params() {
    let base = now_ms();
    let node = node_with_peers(base, 7000);
    node.start().expect("start node");
    let requests = [
        r#"{"protocol":1,"id":"d-1","method":"discovery.list"}"#,
        r#"{"protocol":1,"id":"d-2","method":"discovery.list","params":null}"#,
        r#"{"protocol":1,"id":"d-3","method":"discovery.list","params":{}}"#,
        r#"{"protocol":1,"id":"d-4","method":"discovery.list","params":[]}"#,
        r#"{"protocol":1,"id":"s-1","method":"shutdown"}"#,
    ]
    .join("\n")
        + "\n";
    let buffer = Arc::new(Mutex::new(Vec::new()));
    kitx_node::server::serve_stdio_io(
        node,
        Cursor::new(requests.into_bytes()),
        BufferWriter(Arc::clone(&buffer)),
    )
    .expect("serve stdio");
    let text = String::from_utf8(buffer.lock().expect("buffer lock").clone()).expect("utf8");
    let frames: Vec<JsonValue> = text
        .lines()
        .map(|line| parse_json(line).expect("frame json"))
        .collect();
    assert_eq!(frames.len(), 6, "ready + 4 responses + shutdown");
    assert_eq!(
        frames[0].lookup("event").and_then(JsonValue::as_str),
        Some("ready")
    );
    for (index, id) in [(1, "d-1"), (2, "d-2"), (3, "d-3")] {
        assert_eq!(
            frames[index].lookup("id").and_then(JsonValue::as_str),
            Some(id)
        );
        let result = frames[index]
            .lookup("result")
            .expect("ControlResult.result");
        assert_eq!(
            result.lookup("available").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            result.lookup("source").and_then(JsonValue::as_str),
            Some("network_discovery")
        );
        assert_eq!(
            result
                .lookup("peers")
                .and_then(JsonValue::as_array)
                .map(Vec::len),
            Some(5)
        );
        assert!(frames[index].lookup("invocationId").is_none());
    }
    assert_eq!(
        frames[4].lookup("id").and_then(JsonValue::as_str),
        Some("d-4")
    );
    assert!(frames[4].lookup("result").is_none());
    assert_eq!(
        frames[4]
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("protocol.error")
    );
    assert_eq!(
        frames[5]
            .lookup("result")
            .and_then(|result| result.lookup("shuttingDown"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
}
