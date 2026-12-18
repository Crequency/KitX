//! M4：kitx workflow validate / run 的真实 Node 链路 CLI 测试。
//!
//! 走 CARGO_BIN_EXE_kitx 子进程：组合根（assembly）→ 真实 Kernel + GovernanceAuthorizer
//! + 内建 system.info Provider → kitx-capability-index → kitx_workflow::Engine。
//! 不是内存 fake：每节点调用经 kernel_adapter::KernelInvoker 进 Kernel::invoke。
//!
//! 另有 capabilities search 走 capability-index 的确定性检索。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_standard::json::{parse_json, JsonValue};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn temp_workflow(name: &str, content: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "kitx-cli-workflow-{}-{}-{}",
        std::process::id(),
        name,
        stamp
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("workflow.json");
    fs::write(&path, content).expect("write workflow fixture");
    path
}

fn run_kitx(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kitx"))
        .args(args)
        .current_dir(repo_root())
        .env("KITX_STANDARD", repo_root().join("standard"))
        .output()
        .expect("run kitx")
}

fn stdout_json(output: &Output) -> JsonValue {
    let text = String::from_utf8_lossy(&output.stdout);
    parse_json(text.trim()).unwrap_or_else(|error| panic!("stdout not JSON: {error}: {text}"))
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn find_node<'a>(nodes: &'a [JsonValue], node_id: &str) -> Option<&'a JsonValue> {
    nodes
        .iter()
        .find(|node| node.lookup("nodeId").and_then(JsonValue::as_str) == Some(node_id))
}

/// 两节点真实链路：输入 includeProcess → system.info → 依赖比较 → 条件分支 → 再调一次 system.info。
/// 输出声明用 Json（Kernel 契约字段带约束；这里只验证类型可赋值，不复制契约类型）。
const SYSTEM_INFO_WORKFLOW: &str = include_str!("fixtures/system-info-workflow.json");

#[test]
fn workflow_cli_parses_subcommands_and_missing_arguments() {
    let missing_sub = run_kitx(&["workflow"]);
    assert_eq!(missing_sub.status.code(), Some(2));
    assert!(stderr_text(&missing_sub).contains("缺少 workflow 子命令"));

    let missing_file = run_kitx(&["workflow", "validate"]);
    assert_eq!(missing_file.status.code(), Some(2));
    assert!(stderr_text(&missing_file).contains("缺少 workflow 文件路径"));

    let bad_sub = run_kitx(&["workflow", "nope"]);
    assert_eq!(bad_sub.status.code(), Some(2));
    assert!(stderr_text(&bad_sub).contains("未知 workflow 子命令"));

    let help = run_kitx(&["workflow", "--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("workflow validate"));

    let unknown_flag = run_kitx(&["workflow", "validate", "--nope"]);
    assert_eq!(unknown_flag.status.code(), Some(2));
    assert!(stderr_text(&unknown_flag).contains("未知选项"));
}

#[test]
fn workflow_validate_reports_unknown_capability_as_json_error() {
    let bad = r#"{"schema":"kitx.workflow/1","id":"wf-bad-cap","title":"bad","revision":1,"nodes":[{"id":"n1","kind":"capability","capability":"kitx.no.such.capability@1"}],"outputs":[]}"#;
    let path = temp_workflow("bad-cap", bad);
    let output = run_kitx(&["workflow", "validate", path.to_str().unwrap(), "--json"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "stderr: {}",
        stderr_text(&output)
    );
    let payload = stdout_json(&output);
    assert_eq!(
        payload.lookup("valid").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert!(
        payload
            .lookup("errorCount")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0)
            >= 1
    );
    let issues = payload
        .lookup("issues")
        .and_then(JsonValue::as_array)
        .expect("issues");
    let codes: Vec<&str> = issues
        .iter()
        .filter_map(|issue| issue.lookup("code").and_then(JsonValue::as_str))
        .collect();
    assert!(codes.contains(&"capability.unknown"), "issues: {codes:?}");
    assert_eq!(
        payload
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("workflow.invalid")
    );
}

#[test]
fn workflow_validate_rejects_malformed_ir_with_invalid_argument() {
    let path = temp_workflow("malformed", "{ not json");
    let output = run_kitx(&["workflow", "validate", path.to_str().unwrap(), "--json"]);
    assert_eq!(output.status.code(), Some(2));
    let payload = stdout_json(&output);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
}

#[test]
fn workflow_validate_and_run_system_info_through_real_kernel() {
    let path = temp_workflow("system-info", SYSTEM_INFO_WORKFLOW);

    let validate = run_kitx(&["workflow", "validate", path.to_str().unwrap(), "--json"]);
    assert_eq!(
        validate.status.code(),
        Some(0),
        "validate stderr: {}",
        stderr_text(&validate)
    );
    let report = stdout_json(&validate);
    assert_eq!(
        report.lookup("valid").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        report.lookup("errorCount").and_then(JsonValue::as_integer),
        Some(0)
    );
    let order: Vec<&str> = report
        .lookup("order")
        .and_then(JsonValue::as_array)
        .expect("order")
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    let info_pos = order
        .iter()
        .position(|id| *id == "info")
        .expect("info in order");
    let compare_pos = order
        .iter()
        .position(|id| *id == "has_cpu")
        .expect("has_cpu in order");
    assert!(info_pos < compare_pos, "order: {order:?}");
    let requirements = report.lookup("requirements").expect("requirements");
    let capabilities: Vec<&str> = requirements
        .lookup("capabilities")
        .and_then(JsonValue::as_array)
        .expect("requirements.capabilities")
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert!(capabilities.contains(&"kitx.system.info@1"));
    assert_eq!(
        requirements
            .lookup("unresolved")
            .and_then(JsonValue::as_array)
            .map(|items| items.len()),
        Some(0)
    );

    let output = run_kitx(&[
        "workflow",
        "run",
        path.to_str().unwrap(),
        "--identity",
        "tester",
        "--json",
        "--input",
        r#"{"includeProcess": true}"#,
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "run stderr: {}",
        stderr_text(&output)
    );
    let payload = stdout_json(&output);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    let outputs = payload.lookup("outputs").expect("outputs");
    assert_eq!(
        outputs.lookup("os").and_then(JsonValue::as_str),
        Some(std::env::consts::OS)
    );
    assert_eq!(
        outputs.lookup("hasCpu").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(
        outputs
            .lookup("cpuCount")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0)
            >= 1
    );
    assert!(
        outputs
            .lookup("pid")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0)
            > 0
    );

    let nodes = payload
        .lookup("record")
        .and_then(|record| record.lookup("nodes"))
        .and_then(JsonValue::as_array)
        .expect("record.nodes");
    let info = find_node(nodes, "info").expect("info node record");
    assert_eq!(
        info.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert_eq!(
        info.lookup("inputs")
            .and_then(|inputs| inputs.lookup("includeProcess"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(
        info.lookup("invocationId")
            .and_then(JsonValue::as_str)
            .map(|id| id.starts_with("inv-"))
            .unwrap_or(false),
        "info should carry a real Kernel invocationId"
    );
    assert!(
        info.lookup("binding")
            .and_then(|binding| binding.lookup("providerId"))
            .and_then(JsonValue::as_str)
            .is_some(),
        "info should carry the real Kernel binding"
    );
    let again = find_node(nodes, "info_again").expect("info_again node record");
    assert_eq!(
        again.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    let trace = payload
        .lookup("record")
        .and_then(|record| record.lookup("trace"))
        .and_then(JsonValue::as_array)
        .expect("record.trace");
    let succeeded_nodes: Vec<&str> = trace
        .iter()
        .filter(|event| event.lookup("kind").and_then(JsonValue::as_str) == Some("node.succeeded"))
        .filter_map(|event| event.lookup("nodeId").and_then(JsonValue::as_str))
        .collect();
    assert!(succeeded_nodes.contains(&"info"));
    assert!(succeeded_nodes.contains(&"info_again"));
}

#[test]
fn workflow_run_is_denied_by_kernel_governance_without_grant() {
    let path = temp_workflow("system-info-denied", SYSTEM_INFO_WORKFLOW);
    let denied = run_kitx(&[
        "workflow",
        "run",
        path.to_str().unwrap(),
        "--identity",
        "tester",
        "--grant",
        "none",
        "--json",
        "--input",
        r#"{"includeProcess": false}"#,
    ]);
    assert_eq!(
        denied.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&denied)
    );
    let payload = stdout_json(&denied);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    assert_eq!(
        payload
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("permission.denied")
    );
    let nodes = payload
        .lookup("record")
        .and_then(|record| record.lookup("nodes"))
        .and_then(JsonValue::as_array)
        .expect("record.nodes");
    assert!(nodes
        .iter()
        .all(|node| { node.lookup("status").and_then(JsonValue::as_str) != Some("succeeded") }));
}

#[test]
fn workflow_run_without_provider_reports_capability_unavailable() {
    let path = temp_workflow("system-info-no-provider", SYSTEM_INFO_WORKFLOW);
    let output = run_kitx(&[
        "workflow",
        "run",
        path.to_str().unwrap(),
        "--identity",
        "tester",
        "--without-provider",
        "--json",
        "--input",
        r#"{"includeProcess": false}"#,
    ]);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stderr: {}",
        stderr_text(&output)
    );
    let payload = stdout_json(&output);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    assert_eq!(
        payload
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("capability_unavailable")
    );
}

#[test]
fn capabilities_search_uses_capability_index() {
    let output = run_kitx(&[
        "capabilities",
        "search",
        "system",
        "--identity",
        "tester",
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&output)
    );
    let payload = stdout_json(&output);
    let matches = payload
        .lookup("matches")
        .and_then(JsonValue::as_array)
        .expect("matches");
    let found = matches.iter().any(|item| {
        item.lookup("capabilityId").and_then(JsonValue::as_str) == Some("kitx.system.info@1")
    });
    assert!(found, "matches: {}", wire_compact(&payload));
}

fn wire_compact(value: &JsonValue) -> String {
    kitx_standard::json::to_json_string(value)
}
