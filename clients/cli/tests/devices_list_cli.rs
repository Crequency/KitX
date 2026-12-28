//! `kitx node --stdio` / `kitx-node` 的 `--account-state`：显式 flag 才加载 AccountReplica，
//! devices.list 从 confirmed snapshot 返回；不传 flag 不自动读 KITX_ACCOUNT_STATE。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_account::{AccountReplica, AccountScope, AccountSnapshot, DeviceRecord, SyncPosition};
use kitx_node::ReplicaAccountResolver;
use kitx_standard::json::{parse_json, JsonValue};

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "kitx-cli-devices-list-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_account_state(dir: &Path) -> PathBuf {
    let path = dir.join("account-state.json");
    let mut snapshot = AccountSnapshot::new();
    let mut other = DeviceRecord::new("node-cli-other");
    other.display_name = "Second Device".to_string();
    snapshot.devices.insert(other.node_id.clone(), other);
    let mut me = DeviceRecord::new("node-cli-self");
    me.display_name = "CLI Laptop".to_string();
    me.name_revision = 3;
    me.preference_revision = 1;
    snapshot.devices.insert(me.node_id.clone(), me);
    let replica = AccountReplica::from_snapshot(
        AccountScope::new("issuer.kitx.test", "acct-cli"),
        "node-cli-self",
        snapshot,
        SyncPosition {
            revision: 9,
            cursor: Some("cursor-1".to_string()),
        },
    );
    ReplicaAccountResolver::save_replica(&path, &replica).expect("save account state");
    path
}

fn run_node_stdio(program: &str, args: &[&str], env: &[(&str, String)], requests: &str) -> Output {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env(
            "KITX_STANDARD",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn kitx node");
    child
        .stdin
        .as_mut()
        .expect("child stdin")
        .write_all(requests.as_bytes())
        .expect("write requests");
    child.wait_with_output().expect("wait kitx node")
}

fn frames(output: &Output) -> Vec<JsonValue> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| parse_json(line).expect("stdout line is JSON"))
        .collect()
}

fn devices_result(frames: &[JsonValue]) -> &JsonValue {
    assert_eq!(
        frames[0].lookup("event").and_then(JsonValue::as_str),
        Some("ready"),
        "first stdout frame must be ready"
    );
    let frame = frames
        .iter()
        .find(|frame| frame.lookup("id").and_then(JsonValue::as_str) == Some("d-1"))
        .expect("devices.list response frame");
    assert!(
        frame.lookup("error").is_none(),
        "devices.list must not be an ErrorFrame: {frame:?}"
    );
    frame.lookup("result").expect("ControlResult.result")
}

const REQUEST: &str = "{\"protocol\":1,\"id\":\"d-1\",\"method\":\"devices.list\"}\n";

#[test]
fn kitx_node_stdio_account_state_flag_serves_confirmed_devices() {
    let dir = fresh_temp_dir("flag");
    let state = write_account_state(&dir);
    let state_dir = dir.join("state-dir");
    let output = run_node_stdio(
        env!("CARGO_BIN_EXE_kitx"),
        &[
            "node",
            "--stdio",
            "--state-dir",
            state_dir.to_str().expect("state dir utf8"),
            "--account-state",
            state.to_str().expect("state path utf8"),
        ],
        &[],
        REQUEST,
    );
    assert!(
        output.status.success(),
        "kitx node exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed = frames(&output);
    let result = devices_result(&parsed);
    assert_eq!(
        result.lookup("available").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        result.lookup("source").and_then(JsonValue::as_str),
        Some("account_replica")
    );
    assert_eq!(
        result.lookup("selfNodeId").and_then(JsonValue::as_str),
        Some("node-cli-self")
    );
    assert_eq!(
        result.lookup("revision").and_then(JsonValue::as_integer),
        Some(9)
    );
    assert_eq!(
        result
            .lookup("scope")
            .and_then(|scope| scope.lookup("issuerId"))
            .and_then(JsonValue::as_str),
        Some("issuer.kitx.test")
    );
    assert_eq!(
        result
            .lookup("scope")
            .and_then(|scope| scope.lookup("accountId"))
            .and_then(JsonValue::as_str),
        Some("acct-cli")
    );
    let devices = result
        .lookup("devices")
        .and_then(JsonValue::as_array)
        .expect("devices array");
    assert_eq!(devices.len(), 2);
    assert_eq!(
        devices[0].lookup("nodeId").and_then(JsonValue::as_str),
        Some("node-cli-other")
    );
    assert_eq!(
        devices[1].lookup("nodeId").and_then(JsonValue::as_str),
        Some("node-cli-self")
    );
    assert_eq!(
        devices[1].lookup("displayName").and_then(JsonValue::as_str),
        Some("CLI Laptop")
    );
    assert_eq!(
        devices[1]
            .lookup("nameRevision")
            .and_then(JsonValue::as_integer),
        Some(3)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn kitx_node_stdio_without_account_state_flag_does_not_auto_read_env() {
    let dir = fresh_temp_dir("no-flag");
    let state = write_account_state(&dir);
    let state_dir = dir.join("state-dir");
    let output = run_node_stdio(
        env!("CARGO_BIN_EXE_kitx"),
        &[
            "node",
            "--stdio",
            "--state-dir",
            state_dir.to_str().expect("state dir utf8"),
        ],
        &[("KITX_ACCOUNT_STATE", state.to_string_lossy().to_string())],
        REQUEST,
    );
    assert!(
        output.status.success(),
        "kitx node exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed = frames(&output);
    let result = devices_result(&parsed);
    assert_eq!(
        result.lookup("available").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        result
            .lookup("unavailableReason")
            .and_then(JsonValue::as_str),
        Some("account_state_not_configured")
    );
    assert_eq!(
        result
            .lookup("devices")
            .and_then(JsonValue::as_array)
            .map(Vec::len),
        Some(0)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn kitx_node_stdio_without_flag_never_reads_account_state_file() {
    let dir = fresh_temp_dir("no-read");
    // 文件存在但是非法 JSON：若误自动读取，会在 ready 前失败（退出 2），而不是返回 available:false。
    let state = dir.join("account-state.json");
    std::fs::write(&state, "not-json").expect("write invalid state");
    let state_dir = dir.join("state-dir");
    let output = run_node_stdio(
        env!("CARGO_BIN_EXE_kitx"),
        &[
            "node",
            "--stdio",
            "--state-dir",
            state_dir.to_str().expect("state dir utf8"),
        ],
        &[],
        REQUEST,
    );
    assert!(
        output.status.success(),
        "kitx node exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed = frames(&output);
    let result = devices_result(&parsed);
    assert_eq!(
        result.lookup("available").and_then(JsonValue::as_bool),
        Some(false)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn kitx_node_stdio_rejects_invalid_account_state_file() {
    let dir = fresh_temp_dir("invalid");
    let state = dir.join("account-state.json");
    std::fs::write(&state, "not-json").expect("write invalid state");
    let state_dir = dir.join("state-dir");
    let output = run_node_stdio(
        env!("CARGO_BIN_EXE_kitx"),
        &[
            "node",
            "--stdio",
            "--state-dir",
            state_dir.to_str().expect("state dir utf8"),
            "--account-state",
            state.to_str().expect("state path utf8"),
        ],
        &[],
        REQUEST,
    );
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid_argument"),
        "expected invalid_argument in stderr: {stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn kitx_node_binary_entry_also_accepts_account_state_flag() {
    let dir = fresh_temp_dir("bin");
    let state = write_account_state(&dir);
    let state_dir = dir.join("state-dir");
    let output = run_node_stdio(
        env!("CARGO_BIN_EXE_kitx-node"),
        &[
            "--stdio",
            "--state-dir",
            state_dir.to_str().expect("state dir utf8"),
            "--account-state",
            state.to_str().expect("state path utf8"),
        ],
        &[],
        REQUEST,
    );
    assert!(
        output.status.success(),
        "kitx-node exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed = frames(&output);
    let result = devices_result(&parsed);
    assert_eq!(
        result.lookup("selfNodeId").and_then(JsonValue::as_str),
        Some("node-cli-self")
    );
    let _ = std::fs::remove_dir_all(&dir);
}
