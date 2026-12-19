//! M4: kitx agent run —— AgentRuntime 经 Node 适配到真实 Kernel / capability-index / model gateway。
//!
//! 走 CARGO_BIN_EXE_kitx 子进程：assembly 真实 Node + GovernanceAuthorizer + system.info Provider。
//! 模型 client 是 kitx-model-gateway 的 DeterministicMockBackend（simulated；不是真实 LLM）。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_standard::json::{parse_json, JsonValue};

const CALL_TWICE_SCRIPT: &str = include_str!("fixtures/agent-call-twice-script.json");

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn temp_file(name: &str, content: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "kitx-cli-agent-{}-{}-{}",
        std::process::id(),
        name,
        stamp
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("script.json");
    fs::write(&path, content).expect("write agent script fixture");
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

fn trace_events(payload: &JsonValue) -> &Vec<JsonValue> {
    payload
        .lookup("trace")
        .and_then(|trace| trace.lookup("events"))
        .and_then(JsonValue::as_array)
        .expect("trace.events")
}

fn find_event<'a>(events: &'a [JsonValue], kind: &str) -> &'a JsonValue {
    events
        .iter()
        .find(|event| event.lookup("kind").and_then(JsonValue::as_str) == Some(kind))
        .unwrap_or_else(|| panic!("missing trace event {kind}"))
}

fn has_event(events: &[JsonValue], kind: &str) -> bool {
    events
        .iter()
        .any(|event| event.lookup("kind").and_then(JsonValue::as_str) == Some(kind))
}

#[test]
fn agent_cli_parses_subcommands_and_missing_arguments() {
    let missing_sub = run_kitx(&["agent"]);
    assert_eq!(missing_sub.status.code(), Some(2));
    assert!(stderr_text(&missing_sub).contains("缺少 agent 子命令"));

    let bad_sub = run_kitx(&["agent", "nope"]);
    assert_eq!(bad_sub.status.code(), Some(2));
    assert!(stderr_text(&bad_sub).contains("未知 agent 子命令"));

    let help = run_kitx(&["agent", "--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("agent run"));

    let missing_goal = run_kitx(&["agent", "run", "--json"]);
    assert_eq!(missing_goal.status.code(), Some(2));
    let payload = stdout_json(&missing_goal);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );

    let unknown_action = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "test",
        "--identity",
        "tester",
        "--approve-action",
        "read_only",
    ]);
    assert_eq!(unknown_action.status.code(), Some(2));
    assert!(stderr_text(&unknown_action).contains("未知的 --approve-action"));
}

#[test]
fn agent_run_system_info_with_explicit_readonly_approval_completes() {
    let output = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "查看本机系统信息",
        "--identity",
        "tester",
        "--approve-action",
        "read_only_tool",
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&output)
    );
    let payload = stdout_json(&output);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("completed")
    );
    assert_eq!(
        payload
            .lookup("simulatedModel")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        payload
            .lookup("model")
            .and_then(|model| model.lookup("simulated"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        payload
            .lookup("state")
            .and_then(|state| state.lookup("toolCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );

    let events = trace_events(&payload);
    let finished = find_event(events, "tool_call_finished");
    assert_eq!(
        finished.lookup("capability").and_then(JsonValue::as_str),
        Some("kitx.system.info@1")
    );
    assert_eq!(
        finished.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert!(
        finished
            .lookup("output")
            .and_then(|output| output.lookup("os"))
            .and_then(JsonValue::as_str)
            .is_some(),
        "real Kernel output must carry os: {finished:?}"
    );
    assert!(finished
        .lookup("invocationId")
        .and_then(JsonValue::as_str)
        .map(|id| !id.is_empty())
        .unwrap_or(false));
    let binding = finished.lookup("binding").expect("kernel binding");
    assert!(binding
        .lookup("providerId")
        .and_then(JsonValue::as_str)
        .map(|id| !id.is_empty())
        .unwrap_or(false));

    let approval = events
        .iter()
        .find(|event| event.lookup("kind").and_then(JsonValue::as_str) == Some("approval_resolved"))
        .expect("approval_resolved");
    assert_eq!(
        approval.lookup("approved").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        approval.lookup("scope").and_then(JsonValue::as_str),
        Some("once")
    );

    let model_turn = find_event(events, "model_turn");
    let location = model_turn.lookup("location").expect("model location");
    assert_eq!(
        location.lookup("model").and_then(JsonValue::as_str),
        Some("kitx.agent.scripted-decision.mock")
    );
    assert_eq!(
        location
            .lookup("evidence")
            .and_then(|evidence| evidence.lookup("source"))
            .and_then(JsonValue::as_str),
        Some("execution")
    );
}

#[test]
fn agent_run_default_denies_approval_and_remembers_the_denial() {
    let path = temp_file("call-twice", CALL_TWICE_SCRIPT);
    let path_str = path.to_str().expect("path");
    let output = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "查看本机系统信息",
        "--identity",
        "tester",
        "--script",
        path_str,
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&output)
    );
    let payload = stdout_json(&output);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("blocked_by_policy")
    );
    assert_eq!(
        payload
            .lookup("blocked")
            .and_then(|blocked| blocked.lookup("source"))
            .and_then(JsonValue::as_str),
        Some("user_denial")
    );
    assert_eq!(
        payload
            .lookup("state")
            .and_then(|state| state.lookup("toolCalls"))
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    let events = trace_events(&payload);
    let approval = find_event(events, "approval_resolved");
    assert_eq!(
        approval.lookup("approved").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert!(!has_event(events, "tool_call_started"));
    assert!(!has_event(events, "tool_call_finished"));
}

#[test]
fn agent_run_policy_forbidden_blocks_before_any_approval_or_tool_call() {
    let output = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "查看本机系统信息",
        "--identity",
        "tester",
        "--approve-action",
        "read_only_tool",
        "--autonomy",
        "read_only_tool=forbidden",
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&output)
    );
    let payload = stdout_json(&output);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("blocked_by_policy")
    );
    assert_eq!(
        payload
            .lookup("blocked")
            .and_then(|blocked| blocked.lookup("source"))
            .and_then(JsonValue::as_str),
        Some("policy")
    );
    let events = trace_events(&payload);
    assert!(!has_event(events, "approval_requested"));
    assert!(!has_event(events, "tool_call_finished"));
}

#[test]
fn agent_run_kernel_governance_denial_is_observed_and_not_bypassed() {
    let output = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "查看本机系统信息",
        "--identity",
        "tester",
        "--grant",
        "none",
        "--approve-action",
        "read_only_tool",
        "--json",
    ]);
    // AgentRuntime 的自主性审批被批准了，但 Kernel 的 Governance 没有任何 Grant ->
    // ToolOutcome 是 permission.* 失败观察，不会成功，也不可能绕到 Provider。
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&output)
    );
    let payload = stdout_json(&output);
    assert_eq!(
        payload
            .lookup("state")
            .and_then(|state| state.lookup("toolCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    let events = trace_events(&payload);
    let finished = find_event(events, "tool_call_finished");
    assert_eq!(
        finished.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    let code = finished
        .lookup("failure")
        .and_then(|failure| failure.lookup("code"))
        .and_then(JsonValue::as_str)
        .expect("kernel failure code");
    assert!(
        code.starts_with("permission."),
        "expected a governance denial, got {code}"
    );
    assert!(finished.lookup("output").is_none());
    assert!(finished.lookup("binding").is_some());
}
