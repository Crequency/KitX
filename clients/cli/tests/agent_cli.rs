//! M4: kitx agent run —— AgentRuntime 经 Node 适配到真实 Kernel / capability-index / model gateway。
//!
//! 走 CARGO_BIN_EXE_kitx 子进程：assembly 真实 Node + GovernanceAuthorizer + system.info Provider。
//! 默认模型 client 是 DeterministicMockBackend（simulated）。round34 的 gateway e2e 显式启用
//! 真实 CLI 的 OpenAI-compatible 适配器，但只连本测试线程绑定的 127.0.0.1 mock Chat Completions（无外网）。

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kitx_standard::json::{parse_json, to_json_string, JsonValue};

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

fn run_kitx_with_env(args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kitx"));
    command
        .args(args)
        .current_dir(repo_root())
        .env("KITX_STANDARD", repo_root().join("standard"));
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("run kitx with env")
}

fn run_kitx_with_stdin(args: &[&str], stdin_text: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_kitx"))
        .args(args)
        .current_dir(repo_root())
        .env("KITX_STANDARD", repo_root().join("standard"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn kitx");
    child
        .stdin
        .as_mut()
        .expect("child stdin")
        .write_all(stdin_text.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait kitx")
}

fn stdout_json(output: &Output) -> JsonValue {
    let text = String::from_utf8_lossy(&output.stdout);
    parse_json(text.trim()).unwrap_or_else(|error| panic!("stdout not JSON: {error}: {text}"))
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn trace_events(payload: &JsonValue) -> Vec<JsonValue> {
    payload
        .lookup("trace")
        .and_then(|trace| trace.lookup("envelopes"))
        .and_then(JsonValue::as_array)
        .expect("trace.envelopes")
        .iter()
        .map(|envelope| {
            assert_eq!(
                envelope.lookup("schema").and_then(JsonValue::as_str),
                Some("kitx.trace/v1")
            );
            envelope
                .lookup("payload")
                .cloned()
                .expect("envelope.payload")
        })
        .collect()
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
        "--approve-approval",
        "apr-0001",
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&output)
    );
    let stderr = stderr_text(&output);
    assert!(stderr.contains("approvalId=apr-0001"), "{stderr}");
    assert!(stderr.contains("inputDigest: sha256:"), "{stderr}");
    assert!(stderr.contains("permissions:"), "{stderr}");
    assert!(stderr.contains("effects: pure"), "{stderr}");
    assert!(stderr.contains("resources:"), "{stderr}");
    assert!(
        stderr.contains(
            "baseline: signature=not_applicable sourceRevocation=not_applicable platform=pass permissions=pass clear=true"
        ),
        "{stderr}"
    );
    let payload = stdout_json(&output);
    let trace_document = payload.lookup("trace").expect("trace document");
    assert_eq!(
        trace_document.lookup("schema").and_then(JsonValue::as_str),
        Some("kitx.trace/v1")
    );
    assert_eq!(
        trace_document.lookup("kind").and_then(JsonValue::as_str),
        Some("agent.trace")
    );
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
    let finished = find_event(&events, "tool_call_finished");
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

    let model_turn = find_event(&events, "model_turn");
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
    let approval = find_event(&events, "approval_resolved");
    assert_eq!(
        approval.lookup("approved").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert!(!has_event(&events, "tool_call_started"));
    assert!(!has_event(&events, "tool_call_finished"));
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
    assert!(!has_event(&events, "approval_requested"));
    assert!(!has_event(&events, "tool_call_finished"));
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
        "--approve-approval",
        "apr-0001",
        "--json",
    ]);
    // AgentRuntime 的自主性审批被批准了，但 Kernel 的 Governance 没有任何 Grant ->
    // ToolOutcome 是 permission.* 失败观察，不会成功，也不可能绕到 Provider。
    // 第四波：AgentRuntime status 仍是 completed（工具失败是 observation），但 CLI exit 必须非零，
    // 并显式写 completedWithFailures / toolFailures。
    assert_eq!(
        output.status.code(),
        Some(8),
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
            .lookup("completedWithFailures")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(payload
        .lookup("toolFailures")
        .and_then(JsonValue::as_array)
        .map(|failures| !failures.is_empty())
        .unwrap_or(false));
    assert_eq!(
        payload
            .lookup("state")
            .and_then(|state| state.lookup("toolCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    let events = trace_events(&payload);
    let finished = find_event(&events, "tool_call_finished");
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

#[test]
fn agent_run_requires_exact_card_approval_id_not_only_action_class() {
    let path = temp_file("wrong-id", CALL_TWICE_SCRIPT);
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
        "--approve-action",
        "read_only_tool",
        "--approve-approval",
        "apr-9999",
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
    let approval = find_event(&events, "approval_resolved");
    assert_eq!(
        approval.lookup("approved").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert!(!has_event(&events, "tool_call_started"));
}

#[test]
fn agent_run_approves_first_card_and_denies_second_card_individually() {
    let path = temp_file("per-card", CALL_TWICE_SCRIPT);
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
        "--approve-action",
        "read_only_tool",
        "--approve-approval",
        "apr-0001",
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
        payload
            .lookup("state")
            .and_then(|state| state.lookup("toolCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    let events = trace_events(&payload);
    let approvals: Vec<&JsonValue> = events
        .iter()
        .filter(|event| {
            event.lookup("kind").and_then(JsonValue::as_str) == Some("approval_resolved")
        })
        .collect();
    assert_eq!(approvals.len(), 2, "two distinct approval cards expected");
    assert_eq!(
        approvals[0]
            .lookup("approvalId")
            .and_then(JsonValue::as_str),
        Some("apr-0001")
    );
    assert_eq!(
        approvals[0].lookup("approved").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        approvals[1]
            .lookup("approvalId")
            .and_then(JsonValue::as_str),
        Some("apr-0002")
    );
    assert_eq!(
        approvals[1].lookup("approved").and_then(JsonValue::as_bool),
        Some(false)
    );
    let finished: Vec<&JsonValue> = events
        .iter()
        .filter(|event| {
            event.lookup("kind").and_then(JsonValue::as_str) == Some("tool_call_finished")
        })
        .collect();
    assert_eq!(finished.len(), 1);
    assert_eq!(
        finished[0].lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    let stderr = stderr_text(&output);
    assert!(stderr.contains("approvalId=apr-0001"), "{stderr}");
    assert!(stderr.contains("approvalId=apr-0002"), "{stderr}");
}

#[test]
fn agent_run_interactive_prompts_each_card_and_accepts_only_yes() {
    let path = temp_file("interactive-two", CALL_TWICE_SCRIPT);
    let path_str = path.to_str().expect("path");
    let output = run_kitx_with_stdin(
        &[
            "agent",
            "run",
            "--goal",
            "查看本机系统信息",
            "--identity",
            "tester",
            "--script",
            path_str,
            "--approve-action",
            "read_only_tool",
            "--approval-interactive",
            "--json",
        ],
        "yes\nno\n",
    );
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
    let approvals: Vec<&JsonValue> = events
        .iter()
        .filter(|event| {
            event.lookup("kind").and_then(JsonValue::as_str) == Some("approval_resolved")
        })
        .collect();
    assert_eq!(approvals.len(), 2);
    assert_eq!(
        approvals[0].lookup("approved").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        approvals[1].lookup("approved").and_then(JsonValue::as_bool),
        Some(false)
    );
    let stderr = stderr_text(&output);
    assert!(stderr.contains("approvalId=apr-0001"), "{stderr}");
    assert!(stderr.contains("approvalId=apr-0002"), "{stderr}");
    assert!(stderr.contains("inputDigest: sha256:"), "{stderr}");
    assert!(
        stderr.contains("inputSummary: object(keys=includeProcess)"),
        "{stderr}"
    );
    assert!(stderr.contains("permissions:"), "{stderr}");
    assert!(stderr.contains("effects: pure"), "{stderr}");
    assert!(stderr.contains("resources:"), "{stderr}");
}

#[test]
fn agent_run_trace_out_is_kitx_trace_v1_jsonl() {
    let trace_out = temp_file("agent-trace-out", "");
    let trace_out_str = trace_out.to_str().expect("trace-out path");
    let output = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "查看本机系统信息",
        "--identity",
        "tester",
        "--approve-action",
        "read_only_tool",
        "--approve-approval",
        "apr-0001",
        "--trace-out",
        trace_out_str,
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&output)
    );
    let text = fs::read_to_string(&trace_out).expect("trace-out file");
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert!(!lines.is_empty(), "trace-out must contain envelopes");
    for line in &lines {
        let envelope = parse_json(line).expect("trace-out line JSON");
        assert_eq!(
            envelope.lookup("schema").and_then(JsonValue::as_str),
            Some("kitx.trace/v1")
        );
        assert!(envelope
            .lookup("kind")
            .and_then(JsonValue::as_str)
            .is_some());
        assert!(envelope.lookup("payload").is_some());
    }
    let payload = stdout_json(&output);
    assert_eq!(
        payload
            .lookup("traceOutEnvelopes")
            .and_then(JsonValue::as_integer),
        Some(lines.len() as i128)
    );
}

#[test]
fn agent_cli_redacts_secret_tool_input_from_stdout_and_trace_out() {
    let secret = "SECRET-AGENT-TOKEN-123456";
    let script = format!(
        r#"[
  {{"kind":"search_capabilities","query":"system info 系统信息","reason":"search"}},
  {{"kind":"call_tool","capability":"kitx.system.info","major":1,"input":{{"includeProcess":true,"token":"token={secret}"}},"reason":"call with sensitive input"}},
  {{"kind":"finish","summary":"done","result":{{"simulated":true}}}}
]"#
    );
    let path = temp_file("secret-input", &script);
    let path_str = path.to_str().expect("path");
    let trace_out = temp_file("agent-secret-trace-out", "");
    let trace_out_str = trace_out.to_str().expect("trace-out path");
    let output = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "查看本机系统信息",
        "--identity",
        "tester",
        "--script",
        path_str,
        "--approve-action",
        "read_only_tool",
        "--approve-approval",
        "apr-0001",
        "--trace-out",
        trace_out_str,
        "--json",
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        !stdout.contains(secret),
        "sanitized CLI JSON leaked secret input: {stdout}"
    );
    let payload = stdout_json(&output);
    assert_eq!(
        payload
            .lookup("completedWithFailures")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_ne!(output.status.code(), Some(0));
    let trace_text = fs::read_to_string(&trace_out).expect("trace-out file");
    assert!(!trace_text.is_empty());
    assert!(
        !trace_text.contains(secret),
        "trace-out JSONL leaked secret input"
    );
    let events = trace_events(&payload);
    let started = find_event(&events, "tool_call_started");
    assert!(
        started
            .lookup("input")
            .map(|input| !format!("{input:?}").contains(secret))
            .unwrap_or(false),
        "tool_call_started must carry a redacted input"
    );
}

// ---- AI-G2 / round34：真实 CLI（子进程）经循环回环 mock OpenAI Chat Completions ----

const GATEWAY_TEST_MODEL: &str = "test-gateway-model";
const GATEWAY_TOKEN_ENV: &str = "KITX_CLI_GATEWAY_E2E_TOKEN";
const GATEWAY_DUMMY_TOKEN: &str = "sk-round34-cli-dummy-token";

struct GatewayMockServer {
    addr: SocketAddr,
    requests: Arc<AtomicUsize>,
    observed: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl GatewayMockServer {
    fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    fn request_count(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    fn observed_requests(&self) -> Vec<String> {
        self.observed
            .lock()
            .expect("gateway mock observed lock")
            .clone()
    }
}

impl Drop for GatewayMockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_gateway_http_request(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..position]).to_ascii_lowercase();
            let content_length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if bytes.len() >= position + 4 + content_length {
                break;
            }
        }
        if bytes.len() > 1_048_576 {
            break;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn gateway_chat_response(content: &str) -> Vec<u8> {
    let template = r#"{"id":"chatcmpl-agent-cli-gateway","object":"chat.completion","model":__MODEL__,"choices":[{"index":0,"message":{"role":"assistant","content":__CONTENT__},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":4,"total_tokens":7}}"#;
    let body = template
        .replace(
            "__MODEL__",
            &to_json_string(&JsonValue::String(GATEWAY_TEST_MODEL.to_string())),
        )
        .replace(
            "__CONTENT__",
            &to_json_string(&JsonValue::String(content.to_string())),
        );
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .into_bytes()
}

/// 只绑定 127.0.0.1；循环回放 contents（顺序）直到 Drop。记录原始请求（含 Authorization）供断言。
fn spawn_gateway_mock(contents: Vec<String>) -> GatewayMockServer {
    assert!(
        !contents.is_empty(),
        "mock gateway needs at least one content"
    );
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind gateway mock on loopback");
    listener
        .set_nonblocking(true)
        .expect("set mock listener nonblocking");
    let addr = listener.local_addr().expect("mock gateway addr");
    let requests = Arc::new(AtomicUsize::new(0));
    let request_counter = Arc::clone(&requests);
    let observed = Arc::new(Mutex::new(Vec::new()));
    let observed_requests = Arc::clone(&observed);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        let mut index = 0usize;
        while !stop_flag.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // listener 为非阻塞；Windows 上 accept 的 stream 可能继承非阻塞。
                    // 先切回阻塞再设置宽松读超时，避免 CI 负载下读到空请求。
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                    let raw = read_gateway_http_request(&mut stream);
                    request_counter.fetch_add(1, Ordering::SeqCst);
                    observed_requests
                        .lock()
                        .expect("gateway mock observed lock")
                        .push(raw);
                    let body = gateway_chat_response(&contents[index % contents.len()]);
                    let _ = stream.write_all(&body);
                    let _ = stream.flush();
                    index += 1;
                }
                Err(ref error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    GatewayMockServer {
        addr,
        requests,
        observed,
        stop,
        handle: Some(handle),
    }
}

#[test]
fn agent_cli_gateway_model_system_info_loopback_success() {
    let decisions = vec![
        r#"{"kind":"search_capabilities","query":"system info","reason":"round34 CLI gateway search"}"#.to_string(),
        r#"{"kind":"call_tool","capability":"kitx.system.info","major":1,"input":{"includeProcess":true},"reason":"round34 CLI gateway call"}"#.to_string(),
        r#"{"kind":"finish","summary":"round34 CLI gateway finished","result":{}}"#.to_string(),
    ];
    let server = spawn_gateway_mock(decisions);
    let base_url = server.base_url();
    let args = vec![
        "agent".to_string(),
        "run".to_string(),
        "--goal".to_string(),
        "用真实 loopback 模型查看本机系统信息".to_string(),
        "--identity".to_string(),
        "tester".to_string(),
        "--approve-action".to_string(),
        "read_only_tool".to_string(),
        "--approve-approval".to_string(),
        "apr-0001".to_string(),
        "--gateway-base-url".to_string(),
        base_url,
        "--gateway-model".to_string(),
        GATEWAY_TEST_MODEL.to_string(),
        "--gateway-api-key-env".to_string(),
        GATEWAY_TOKEN_ENV.to_string(),
        "--gateway-timeout-ms".to_string(),
        "30000".to_string(),
        "--json".to_string(),
    ];
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = run_kitx_with_env(&arg_refs, &[(GATEWAY_TOKEN_ENV, GATEWAY_DUMMY_TOKEN)]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}\nstdout: {}",
        stderr_text(&output),
        String::from_utf8_lossy(&output.stdout)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = stderr_text(&output);
    assert!(
        !stdout.contains(GATEWAY_DUMMY_TOKEN),
        "stdout leaked api key: {stdout}"
    );
    assert!(
        !stderr.contains(GATEWAY_DUMMY_TOKEN),
        "stderr leaked api key: {stderr}"
    );

    let payload = stdout_json(&output);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("completed")
    );
    assert_eq!(
        payload.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(
        payload
            .lookup("simulatedModel")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    let summary = payload.lookup("model").expect("gateway model summary");
    assert_eq!(
        summary.lookup("simulated").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        summary.lookup("mode").and_then(JsonValue::as_str),
        Some("openai-compat-gateway")
    );
    assert_eq!(
        summary.lookup("providerId").and_then(JsonValue::as_str),
        Some("kitx.openai-compat")
    );
    assert_eq!(
        summary.lookup("modelId").and_then(JsonValue::as_str),
        Some(GATEWAY_TEST_MODEL)
    );
    assert_eq!(
        summary.lookup("gatewayId").and_then(JsonValue::as_str),
        Some("kitx.agent.gateway-decision")
    );
    assert_eq!(
        summary.lookup("locality").and_then(JsonValue::as_str),
        Some("local")
    );
    assert_eq!(
        payload
            .lookup("state")
            .and_then(|s| s.lookup("toolCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );

    let events = trace_events(&payload);
    let finished = find_event(&events, "tool_call_finished");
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
            .and_then(|o| o.lookup("os"))
            .and_then(JsonValue::as_str)
            .is_some(),
        "{finished:?}"
    );

    let model_turns: Vec<&JsonValue> = events
        .iter()
        .filter(|event| event.lookup("kind").and_then(JsonValue::as_str) == Some("model_turn"))
        .collect();
    assert_eq!(
        model_turns.len(),
        3,
        "expected 3 model turns (search/call/finish)"
    );
    for turn in &model_turns {
        let location = turn.lookup("location").expect("model_turn.location");
        assert_eq!(
            location.lookup("gateway").and_then(JsonValue::as_str),
            Some("kitx.agent.gateway-decision")
        );
        assert_eq!(
            location.lookup("model").and_then(JsonValue::as_str),
            Some(GATEWAY_TEST_MODEL)
        );
        assert_eq!(
            location.lookup("locality").and_then(JsonValue::as_str),
            Some("local")
        );
        assert!(location
            .lookup("node")
            .and_then(JsonValue::as_str)
            .map(|n| !n.is_empty())
            .unwrap_or(false));
        let evidence = location.lookup("evidence").expect("location evidence");
        assert_eq!(
            evidence.lookup("source").and_then(JsonValue::as_str),
            Some("execution")
        );
        assert_eq!(
            evidence.lookup("provider").and_then(JsonValue::as_str),
            Some("kitx.openai-compat")
        );
        assert_eq!(
            evidence.lookup("model").and_then(JsonValue::as_str),
            Some(GATEWAY_TEST_MODEL)
        );
        assert_eq!(
            evidence.lookup("locality").and_then(JsonValue::as_str),
            Some("local")
        );
        let usage = turn.lookup("usage").expect("model_turn.usage");
        assert_eq!(
            usage.lookup("inputTokens").and_then(JsonValue::as_integer),
            Some(3)
        );
        assert_eq!(
            usage.lookup("outputTokens").and_then(JsonValue::as_integer),
            Some(4)
        );
    }

    assert_eq!(
        server.request_count(),
        3,
        "mock should serve search/call/finish turns exactly once each"
    );
    let observed = server.observed_requests();
    assert_eq!(observed.len(), 3);
    for raw in &observed {
        let first = raw.lines().next().unwrap_or("");
        assert_eq!(
            first, "POST /v1/chat/completions HTTP/1.1",
            "gateway request line: {first}"
        );
        let lower = raw.to_ascii_lowercase();
        assert!(
            lower.contains(&format!(
                "authorization: bearer {}",
                GATEWAY_DUMMY_TOKEN.to_ascii_lowercase()
            )),
            "loopback mock must receive Bearer from env-only key: {raw}"
        );
    }
}

#[test]
fn agent_cli_gateway_model_invalid_json_fails_closed() {
    let server = spawn_gateway_mock(vec!["this is not a JSON decision".to_string()]);
    let base_url = server.base_url();
    let args = vec![
        "agent".to_string(),
        "run".to_string(),
        "--goal".to_string(),
        "invalid gateway decision".to_string(),
        "--identity".to_string(),
        "tester".to_string(),
        "--approve-action".to_string(),
        "read_only_tool".to_string(),
        "--approve-approval".to_string(),
        "apr-0001".to_string(),
        "--gateway-base-url".to_string(),
        base_url,
        "--gateway-model".to_string(),
        GATEWAY_TEST_MODEL.to_string(),
        "--gateway-api-key-env".to_string(),
        GATEWAY_TOKEN_ENV.to_string(),
        "--gateway-timeout-ms".to_string(),
        "30000".to_string(),
        "--json".to_string(),
    ];
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = run_kitx_with_env(&arg_refs, &[(GATEWAY_TOKEN_ENV, GATEWAY_DUMMY_TOKEN)]);
    assert_ne!(
        output.status.code(),
        Some(0),
        "invalid model JSON must fail closed"
    );
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = stderr_text(&output);
    assert!(
        !stdout.contains(GATEWAY_DUMMY_TOKEN),
        "stdout leaked api key: {stdout}"
    );
    assert!(
        !stderr.contains(GATEWAY_DUMMY_TOKEN),
        "stderr leaked api key: {stderr}"
    );
    let payload = stdout_json(&output);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    assert_eq!(
        payload
            .lookup("simulatedModel")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        payload
            .lookup("state")
            .and_then(|s| s.lookup("toolCalls"))
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    let events = trace_events(&payload);
    assert!(
        !has_event(&events, "tool_call_finished"),
        "invalid JSON must not yield a tool call"
    );
    assert_eq!(
        server.request_count(),
        1,
        "invalid JSON should fail after the first model response"
    );
}

#[test]
fn agent_cli_gateway_flags_validate_and_reject_script() {
    // base 单独给出 / model 单独给出 → 都不启动，CLI invalid_argument。
    let base_only = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "bad gateway flags",
        "--identity",
        "tester",
        "--gateway-base-url",
        "http://127.0.0.1:9/v1",
        "--json",
    ]);
    assert_eq!(base_only.status.code(), Some(2));
    let payload = stdout_json(&base_only);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
    assert!(payload
        .lookup("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .contains("--gateway-model"));

    let model_only = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "bad gateway flags",
        "--identity",
        "tester",
        "--gateway-model",
        GATEWAY_TEST_MODEL,
        "--json",
    ]);
    assert_eq!(model_only.status.code(), Some(2));
    let payload = stdout_json(&model_only);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
    assert!(payload
        .lookup("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .contains("--gateway-base-url"));

    // non-loopback：config.validate() 在 Session/网络前拒绝。
    let non_loopback = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "remote model is not allowed",
        "--identity",
        "tester",
        "--gateway-base-url",
        "http://example.com/v1",
        "--gateway-model",
        GATEWAY_TEST_MODEL,
        "--json",
    ]);
    assert_eq!(non_loopback.status.code(), Some(2));
    let payload = stdout_json(&non_loopback);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
    let message = payload
        .lookup("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert!(
        message.contains("loopback"),
        "non-loopback validation message: {message}"
    );

    // 辅助 flag 单独出现也会被拒（不得静默当 default scripted 跑）。
    let aux_only = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "aux only",
        "--identity",
        "tester",
        "--gateway-timeout-ms",
        "5000",
        "--json",
    ]);
    assert_eq!(aux_only.status.code(), Some(2));
    let payload = stdout_json(&aux_only);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );

    // gateway flags + 非空 --script → agent.script_invalid；不应发出任何 gateway 请求。
    let server = spawn_gateway_mock(vec![
        r#"{"kind":"finish","summary":"must not run","result":{}}"#.to_string(),
    ]);
    let base_url = server.base_url();
    let script = temp_file("gateway-script-guard", CALL_TWICE_SCRIPT);
    let script_str = script.to_str().expect("script path");
    let output = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "script plus gateway",
        "--identity",
        "tester",
        "--script",
        script_str,
        "--gateway-base-url",
        base_url.as_str(),
        "--gateway-model",
        GATEWAY_TEST_MODEL,
        "--json",
    ]);
    assert_ne!(output.status.code(), Some(0));
    let payload = stdout_json(&output);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("agent.script_invalid")
    );
    assert!(payload
        .lookup("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .contains("script"));
    assert_eq!(
        server.request_count(),
        0,
        "script guard must reject before any model request"
    );
}
