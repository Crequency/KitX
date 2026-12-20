//! kitx lap CLI state-dir 本地流程（不依赖 CAP / 网络）：
//! init → elect(+lease) → submit(pending) → status → recover(接替) → status。
//! 只写码，未运行（Lead 指示）。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_account::{payload, AccountReplica, AccountScope, OperationEnvelope};
use kitx_standard::json::{parse_json, to_json_string, JsonValue};

fn temp_state_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("kitx-lap-cli-{tag}-{nanos}"))
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

fn kitx_output(args: &[String]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_kitx"))
        .args(args)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .output()
        .expect("run kitx")
}

fn ok_json(output: std::process::Output) -> JsonValue {
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        output.status.success(),
        "kitx failed (status {:?}): stderr={} stdout={}",
        output.status.code(),
        stderr,
        stdout
    );
    parse_json(stdout.trim()).unwrap_or_else(|error| {
        panic!("kitx lap output is not JSON: {error}: stdout={stdout:?} stderr={stderr:?}")
    })
}

fn run_kitx(args: &[String]) -> JsonValue {
    ok_json(kitx_output(args))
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

fn signer(operation: &OperationEnvelope) -> String {
    format!(
        "test-signature:{}:{}",
        operation.actor_node_id, operation.sequence
    )
}

#[test]
fn lap_cli_init_elect_submit_status_and_recover_keep_pending() {
    let root = temp_state_root("flow");
    let dir_a = root.join("a");
    let dir_b = root.join("b");

    let status_a = run_kitx(&[
        "lap".to_string(),
        "init".to_string(),
        "--state-dir".to_string(),
        path_text(&dir_a),
        "--issuer-id".to_string(),
        "issuer.lap.test".to_string(),
        "--account-id".to_string(),
        "acct-lap".to_string(),
        "--node-id".to_string(),
        "node-a".to_string(),
    ]);
    assert_eq!(
        status_a.lookup("nodeId").and_then(JsonValue::as_str),
        Some("node-a")
    );
    assert_eq!(
        status_a.lookup("term").and_then(JsonValue::as_integer),
        Some(0)
    );

    assert_coordination_security(&status_a);

    let elected_output = kitx_output(&[
        "lap".to_string(),
        "elect".to_string(),
        "--coordination-only".to_string(),
        "--state-dir".to_string(),
        path_text(&dir_a),
        "--term".to_string(),
        "1".to_string(),
        "--members".to_string(),
        "node-a,node-b,node-c".to_string(),
        "--vote".to_string(),
        "node-a=node-a".to_string(),
        "--vote".to_string(),
        "node-b=node-a".to_string(),
        "--vote".to_string(),
        "node-c=node-a".to_string(),
        "--grant-lease".to_string(),
        "--now-ms".to_string(),
        "1000".to_string(),
    ]);
    let elected_stderr = String::from_utf8_lossy(&elected_output.stderr).to_string();
    assert!(
        elected_stderr.contains("WARN"),
        "--grant-lease must emit a stderr WARN: {elected_stderr}"
    );
    assert!(
        elected_stderr.contains("fencing"),
        "WARN must say lease is not fencing: {elected_stderr}"
    );
    let elected = ok_json(elected_output);
    assert_eq!(
        elected.lookup("term").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        elected.lookup("role").and_then(JsonValue::as_str),
        Some("coordinator")
    );
    assert_eq!(
        elected.lookup("leaseGranted").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        elected
            .lookup("lease")
            .and_then(|lease| lease.lookup("holder"))
            .and_then(JsonValue::as_str),
        Some("node-a")
    );
    assert_eq!(
        elected
            .lookup("election")
            .and_then(|election| election.lookup("winner"))
            .and_then(JsonValue::as_str),
        Some("node-a")
    );
    assert_coordination_security(&elected);

    // node-b 离线提交的 pending 操作（test signature；CAP 不参与这条本地流程）。
    let scope = AccountScope::new("issuer.lap.test", "acct-lap");
    let mut origin = AccountReplica::new(scope, "node-b");
    let envelope = origin
        .submit_local(
            "Device.Rename",
            "node-b",
            payload::device_rename("Bedroom PC"),
            1_500,
            signer,
        )
        .unwrap();
    let envelope_path = root.join("envelope.json");
    std::fs::write(&envelope_path, to_json_string(&envelope.to_json_value())).unwrap();
    let receipt = run_kitx(&[
        "lap".to_string(),
        "submit".to_string(),
        "--state-dir".to_string(),
        path_text(&dir_a),
        "--now-ms".to_string(),
        "1600".to_string(),
        path_text(&envelope_path),
    ]);
    assert_eq!(
        receipt.lookup("cached").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        receipt
            .lookup("pendingCount")
            .and_then(JsonValue::as_integer),
        Some(1)
    );

    let status_b = run_kitx(&[
        "lap".to_string(),
        "init".to_string(),
        "--state-dir".to_string(),
        path_text(&dir_b),
        "--issuer-id".to_string(),
        "issuer.lap.test".to_string(),
        "--account-id".to_string(),
        "acct-lap".to_string(),
        "--node-id".to_string(),
        "node-b".to_string(),
    ]);
    assert_eq!(
        status_b.lookup("nodeId").and_then(JsonValue::as_str),
        Some("node-b")
    );

    // 接替：node-b 从 node-a 的持久 state 恢复（pending 不丢），新 term=2。
    let recovered = run_kitx(&[
        "lap".to_string(),
        "recover".to_string(),
        "--coordination-only".to_string(),
        "--state-dir".to_string(),
        path_text(&dir_b),
        "--from".to_string(),
        path_text(&dir_a),
        "--term".to_string(),
        "2".to_string(),
        "--now-ms".to_string(),
        "2000".to_string(),
    ]);
    assert_eq!(
        recovered.lookup("term").and_then(JsonValue::as_integer),
        Some(2)
    );
    assert_eq!(
        recovered
            .lookup("pendingCount")
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        recovered
            .lookup("recoveredFrom")
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        recovered.lookup("leaseState").and_then(JsonValue::as_str),
        Some("none")
    );
    assert_coordination_security(&recovered);

    // 重新加载 status（进程退出重启的等价）：term/pending 仍在。
    let after = run_kitx(&[
        "lap".to_string(),
        "status".to_string(),
        "--state-dir".to_string(),
        path_text(&dir_b),
        "--json".to_string(),
        "--now-ms".to_string(),
        "2100".to_string(),
    ]);
    assert_eq!(
        after.lookup("term").and_then(JsonValue::as_integer),
        Some(2)
    );
    assert_eq!(
        after.lookup("pendingCount").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        after
            .lookup("pendingOperationIds")
            .and_then(JsonValue::as_array)
            .map(|items| items.len()),
        Some(1)
    );
    assert_coordination_security(&after);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn lap_elect_and_recover_require_explicit_coordination_only() {
    let root = temp_state_root("flags");
    let dir_a = root.join("a");
    let dir_b = root.join("b");
    let mk_init = |dir: &Path, node: &str| -> Vec<String> {
        vec![
            "lap".to_string(),
            "init".to_string(),
            "--state-dir".to_string(),
            path_text(dir),
            "--issuer-id".to_string(),
            "issuer.lap.test".to_string(),
            "--account-id".to_string(),
            "acct-lap".to_string(),
            "--node-id".to_string(),
            node.to_string(),
        ]
    };
    let status_a = run_kitx(&mk_init(&dir_a, "node-a"));
    assert_coordination_security(&status_a);
    let status_b = run_kitx(&mk_init(&dir_b, "node-b"));
    assert_coordination_security(&status_b);

    // elect 缺 --coordination-only：必须 exit2，并说明不是安全选举；state 不变（term 仍 0）。
    let elect_args = vec![
        "lap".to_string(),
        "elect".to_string(),
        "--state-dir".to_string(),
        path_text(&dir_a),
        "--term".to_string(),
        "1".to_string(),
        "--members".to_string(),
        "node-a".to_string(),
        "--vote".to_string(),
        "node-a=node-a".to_string(),
    ];
    let elect_out = kitx_output(&elect_args);
    assert_eq!(elect_out.status.code(), Some(2));
    let elect_stderr = String::from_utf8_lossy(&elect_out.stderr).to_string();
    assert!(
        elect_stderr.contains("--coordination-only"),
        "missing --coordination-only message: {elect_stderr}"
    );
    assert!(
        elect_stderr.contains("secure election"),
        "must say this is not a secure election: {elect_stderr}"
    );
    let unchanged = run_kitx(&[
        "lap".to_string(),
        "status".to_string(),
        "--state-dir".to_string(),
        path_text(&dir_a),
    ]);
    assert_eq!(
        unchanged.lookup("term").and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_coordination_security(&unchanged);

    // recover 缺 --coordination-only：同样 exit2 / 不当成安全选举。
    let recover_args = vec![
        "lap".to_string(),
        "recover".to_string(),
        "--state-dir".to_string(),
        path_text(&dir_b),
        "--from".to_string(),
        path_text(&dir_a),
        "--term".to_string(),
        "2".to_string(),
    ];
    let recover_out = kitx_output(&recover_args);
    assert_eq!(recover_out.status.code(), Some(2));
    let recover_stderr = String::from_utf8_lossy(&recover_out.stderr).to_string();
    assert!(
        recover_stderr.contains("--coordination-only"),
        "missing --coordination-only message: {recover_stderr}"
    );
    assert!(recover_stderr.contains("secure election"));

    let _ = std::fs::remove_dir_all(&root);
}
