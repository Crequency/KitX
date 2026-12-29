//! devices.list：协议解析 + Node 投影（confirmed snapshot）+ stdio dispatch 的只读测试。
//! 合成 AccountReplica（不联网、不读用户文件）；不写 account state。

use std::io::{Cursor, Write};
use std::sync::{Arc, Mutex};

use kitx_account::{
    AccountReplica, AccountScope, AccountSnapshot, DeviceRecord, DeviceRevocation,
    PreferenceRecord, RenameConflict, SyncPosition,
};
use kitx_kernel::Kernel;
use kitx_node::protocol::{parse_request, Request};
use kitx_node::wire::WireError;
use kitx_node::{AccountResolver, Node, NodeConfig, ReplicaAccountResolver};
use kitx_standard::json::{parse_json, to_json_string, JsonValue};

fn scope() -> AccountScope {
    AccountScope::new("issuer.kitx.test", "acct-devices")
}

fn preference(key: &str, value: &str, revision: u64) -> PreferenceRecord {
    PreferenceRecord {
        key: key.to_string(),
        value: JsonValue::string(value),
        revision,
        operation_id: None,
        actor_node_id: "node-self".to_string(),
    }
}

fn sample_snapshot() -> AccountSnapshot {
    let mut snapshot = AccountSnapshot::new();

    let mut other = DeviceRecord::new("node-other");
    other.display_name = "Other Device".to_string();
    snapshot.devices.insert(other.node_id.clone(), other);

    let mut me = DeviceRecord::new("node-self");
    me.display_name = "Self Laptop".to_string();
    me.name_revision = 7;
    me.name_actor_node_id = "node-self".to_string();
    me.name_operation_id = Some("node-self:3".to_string());
    me.preference_revision = 2;
    me.preferences
        .insert("theme".to_string(), preference("theme", "dark", 2));
    me.rename_conflicts.push(RenameConflict {
        display_name: "Lost Name".to_string(),
        revision: 5,
        actor_node_id: "node-other".to_string(),
        operation_id: None,
    });
    snapshot.devices.insert(me.node_id.clone(), me);

    // 墓碑只在 revoked_devices 里：v1 devices.list 不返回（不是已确认设备清单的一部分）。
    snapshot.revoked_devices.insert(
        "node-gone".to_string(),
        DeviceRevocation {
            node_id: "node-gone".to_string(),
            revision: 4,
            operation_id: None,
            actor_node_id: "node-admin".to_string(),
        },
    );
    snapshot
}

fn resolver_with_snapshot() -> ReplicaAccountResolver {
    let replica = AccountReplica::from_snapshot(
        scope(),
        "node-self",
        sample_snapshot(),
        SyncPosition {
            revision: 12,
            cursor: Some("cursor-1".to_string()),
        },
    );
    ReplicaAccountResolver::new(replica)
}

#[test]
fn devices_list_request_accepts_omitted_null_or_object_params() {
    for line in [
        r#"{"protocol":1,"id":"d-1","method":"devices.list"}"#,
        r#"{"protocol":1,"id":"d-2","method":"devices.list","params":null}"#,
        r#"{"protocol":1,"id":"d-3","method":"devices.list","params":{}}"#,
    ] {
        let envelope = parse_request(line).expect("devices.list request should parse");
        assert!(matches!(envelope.request, Request::DevicesList));
    }
    let bad = parse_request(r#"{"protocol":1,"id":"d-4","method":"devices.list","params":[]}"#)
        .expect_err("array params must be rejected");
    assert_eq!(bad.error.code, "protocol.error");
}

#[test]
fn devices_list_without_resolver_is_unavailable_not_an_error() {
    let node = Node::new(
        Arc::new(Kernel::new("node-devices-unavailable")),
        NodeConfig::default(),
    );
    let result = node
        .devices_list()
        .expect("devices.list without resolver must still be a ControlResult");
    assert_eq!(
        to_json_string(&result),
        concat!(
            r#"{"available":false,"source":"account_replica","scope":null,"selfNodeId":null,"revision":null,"devices":[],"unavailableReason":"account_state_not_configured"}"#,
        )
    );
}

#[test]
fn devices_list_projects_confirmed_devices_with_camel_case_and_no_preferences() {
    let node = Node::builder(Arc::new(Kernel::new("node-devices-projection")))
        .account_resolver(Arc::new(resolver_with_snapshot()))
        .build();
    let result = node.devices_list().expect("devices.list");
    assert_eq!(
        to_json_string(&result),
        concat!(
            r#"{"available":true,"source":"account_replica","scope":{"issuerId":"issuer.kitx.test","accountId":"acct-devices"},"selfNodeId":"node-self","revision":12,"devices":["#,
            r#"{"nodeId":"node-other","displayName":"Other Device","nameRevision":0,"preferenceRevision":0,"renameConflictCount":0},"#,
            r#"{"nodeId":"node-self","displayName":"Self Laptop","nameRevision":7,"preferenceRevision":2,"renameConflictCount":1}"#,
            r#"],"unavailableReason":null}"#,
        )
    );
    let devices = result
        .lookup("devices")
        .and_then(JsonValue::as_array)
        .expect("devices array");
    assert_eq!(devices.len(), 2);
    for device in devices {
        assert!(device.lookup("preferences").is_none());
        assert!(device.lookup("nameActorNodeId").is_none());
        assert!(device.lookup("nameOperationId").is_none());
    }
    assert!(devices.iter().all(|device| {
        device.lookup("nodeId").and_then(JsonValue::as_str) != Some("node-gone")
    }));
}

#[test]
fn devices_list_empty_confirmed_snapshot_is_available_with_empty_list() {
    let replica = AccountReplica::new(scope(), "node-self");
    let node = Node::builder(Arc::new(Kernel::new("node-devices-empty")))
        .account_resolver(Arc::new(ReplicaAccountResolver::new(replica)))
        .build();
    let result = node.devices_list().expect("devices.list");
    assert_eq!(
        to_json_string(&result),
        concat!(
            r#"{"available":true,"source":"account_replica","scope":{"issuerId":"issuer.kitx.test","accountId":"acct-devices"},"selfNodeId":"node-self","revision":0,"devices":[],"unavailableReason":null}"#,
        )
    );
}

#[test]
fn devices_list_ignores_pending_rename_in_optimistic_projection() {
    let mut snapshot = AccountSnapshot::new();
    let mut me = DeviceRecord::new("node-self");
    me.display_name = "Confirmed Name".to_string();
    me.name_revision = 5;
    snapshot.devices.insert(me.node_id.clone(), me);

    let mut replica = AccountReplica::from_snapshot(
        scope(),
        "node-self",
        snapshot,
        SyncPosition {
            revision: 12,
            cursor: None,
        },
    );
    replica
        .submit_local(
            "Device.Rename",
            "node-self",
            parse_json(r#"{"name":"Pending Name"}"#).expect("payload"),
            1_000,
            |_| "sig-test".to_string(),
        )
        .expect("submit pending rename");
    assert_eq!(replica.pending_count(), 1);

    let node = Node::builder(Arc::new(Kernel::new("node-devices-pending")))
        .account_resolver(Arc::new(ReplicaAccountResolver::new(replica)))
        .build();
    let result = node.devices_list().expect("devices.list");
    let device = &result
        .lookup("devices")
        .and_then(JsonValue::as_array)
        .expect("devices array")[0];
    assert_eq!(
        device.lookup("displayName").and_then(JsonValue::as_str),
        Some("Confirmed Name")
    );
    assert_eq!(
        device
            .lookup("nameRevision")
            .and_then(JsonValue::as_integer),
        Some(5)
    );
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
fn devices_list_dispatches_as_stdio_control_result_and_rejects_bad_params() {
    let node = Node::builder(Arc::new(Kernel::new("node-devices-wire")))
        .account_resolver(Arc::new(resolver_with_snapshot()))
        .build();
    node.start().expect("start node");
    let requests = [
        r#"{"protocol":1,"id":"d-1","method":"devices.list"}"#,
        r#"{"protocol":1,"id":"d-2","method":"devices.list","params":null}"#,
        r#"{"protocol":1,"id":"d-3","method":"devices.list","params":[]}"#,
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
    assert_eq!(frames.len(), 5, "ready + 3 responses + shutdown");
    assert_eq!(
        frames[0].lookup("event").and_then(JsonValue::as_str),
        Some("ready")
    );
    let first = &frames[1];
    assert_eq!(first.lookup("id").and_then(JsonValue::as_str), Some("d-1"));
    let result = first.lookup("result").expect("ControlResult.result");
    assert_eq!(
        result.lookup("available").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        result.lookup("selfNodeId").and_then(JsonValue::as_str),
        Some("node-self")
    );
    assert_eq!(
        frames[2].lookup("id").and_then(JsonValue::as_str),
        Some("d-2")
    );
    assert!(frames[2].lookup("result").is_some());
    assert_eq!(
        frames[3].lookup("id").and_then(JsonValue::as_str),
        Some("d-3")
    );
    assert_eq!(
        frames[3]
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("protocol.error")
    );
    assert_eq!(
        frames[4]
            .lookup("result")
            .and_then(|result| result.lookup("shuttingDown"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
}

struct FailingResolver;

impl AccountResolver for FailingResolver {
    fn get_account(&self) -> Result<JsonValue, WireError> {
        Err(WireError::from_code(
            "internal",
            "synthetic account resolver failure",
        ))
    }

    fn get_devices(&self) -> Result<JsonValue, WireError> {
        Err(WireError::from_code(
            "internal",
            "synthetic account resolver failure",
        ))
    }

    fn submit_operation(&self, _envelope: &JsonValue) -> Result<JsonValue, WireError> {
        Err(WireError::from_code(
            "internal",
            "synthetic account resolver failure",
        ))
    }

    fn get_changes(&self, _after_revision: Option<u64>) -> Result<JsonValue, WireError> {
        Err(WireError::from_code(
            "internal",
            "synthetic account resolver failure",
        ))
    }
}

#[test]
fn devices_list_resolver_failure_is_an_error_frame_not_unavailable() {
    let node = Node::builder(Arc::new(Kernel::new("node-devices-error")))
        .account_resolver(Arc::new(FailingResolver))
        .build();
    let error = node
        .devices_list()
        .expect_err("resolver failure must not be reported as unavailable");
    assert_eq!(error.code, "internal");

    node.start().expect("start node");
    let requests = concat!(
        r#"{"protocol":1,"id":"d-err","method":"devices.list"}"#,
        "\n",
        r#"{"protocol":1,"id":"s-1","method":"shutdown"}"#,
        "\n",
    );
    let buffer = Arc::new(Mutex::new(Vec::new()));
    kitx_node::server::serve_stdio_io(
        node,
        Cursor::new(requests.as_bytes().to_vec()),
        BufferWriter(Arc::clone(&buffer)),
    )
    .expect("serve stdio");
    let text = String::from_utf8(buffer.lock().expect("buffer lock").clone()).expect("utf8");
    let frames: Vec<JsonValue> = text
        .lines()
        .map(|line| parse_json(line).expect("frame json"))
        .collect();
    assert_eq!(frames.len(), 3, "ready + error + shutdown");
    let frame = &frames[1];
    assert_eq!(
        frame.lookup("id").and_then(JsonValue::as_str),
        Some("d-err")
    );
    assert!(frame.lookup("result").is_none());
    assert_eq!(
        frame
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("internal")
    );
}
