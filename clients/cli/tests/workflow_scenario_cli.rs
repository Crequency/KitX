//! M4：场景 Provider opt-in + 可注入 ApprovalBroker 的 CLI 集成测试（P1-R4-C）。
//!
//! 走真实二进制（CARGO_BIN_EXE_kitx）：--with-scenario-providers 显式注册
//! testOnly 模拟 Provider（gallery/style-transfer/set-wallpaper 正式 ID）；
//! 默认 DenyAllBroker 拒绝审批，只有显式 opt-in 的 allowlist / script / env /
//! interactive 才可能批准。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_standard::json::{parse_json, JsonValue};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

const SCENARIO_WORKFLOW: &str = include_str!("fixtures/scenario-wallpaper-workflow.json");

fn temp_file(name: &str, content: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "kitx-cli-scenario-{}-{}-{}",
        std::process::id(),
        name,
        stamp
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join(name);
    fs::write(&path, content).expect("write temp file");
    path
}

fn command<S: AsRef<str>>(args: &[S]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kitx"));
    for arg in args {
        let text: &str = arg.as_ref();
        command.arg(text);
    }
    command
        .current_dir(repo_root())
        .env("KITX_STANDARD", repo_root().join("standard"));
    command
}

fn run_kitx<S: AsRef<str>>(args: &[S]) -> Output {
    command(args).output().expect("run kitx")
}

fn run_kitx_with_env<S: AsRef<str>>(args: &[S], envs: &[(&str, &str)]) -> Output {
    let mut cmd = command(args);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.output().expect("run kitx")
}

fn run_kitx_with_stdin<S: AsRef<str>>(args: &[S], input: &str) -> Output {
    let mut child = command(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn kitx");
    child
        .stdin
        .as_mut()
        .expect("child stdin")
        .write_all(input.as_bytes())
        .expect("write child stdin");
    child.wait_with_output().expect("wait kitx")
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

fn records(output: &Output) -> (JsonValue, Vec<JsonValue>) {
    let payload = stdout_json(output);
    let nodes = payload
        .lookup("record")
        .and_then(|record| record.lookup("nodes"))
        .and_then(JsonValue::as_array)
        .cloned()
        .expect("record.nodes");
    (payload, nodes)
}

fn trace_events<'a>(payload: &'a JsonValue) -> &'a Vec<JsonValue> {
    payload
        .lookup("record")
        .and_then(|record| record.lookup("trace"))
        .and_then(JsonValue::as_array)
        .expect("record.trace")
}

fn scenario_run_args(path: &str, extra: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = [
        "workflow",
        "run",
        path,
        "--identity",
        "tester",
        "--with-scenario-providers",
        "--grant-resource",
        "media:image/*",
        "--json",
    ]
    .iter()
    .map(|value| value.to_string())
    .collect();
    args.extend(extra.iter().map(|value| value.to_string()));
    args
}

#[test]
fn scenario_providers_are_explicit_opt_in_for_search() {
    let default_search = run_kitx(&[
        "capabilities",
        "search",
        "wallpaper",
        "--identity",
        "tester",
        "--json",
    ]);
    assert_eq!(
        default_search.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&default_search)
    );
    let default_payload = stdout_json(&default_search);
    let default_matches = default_payload
        .lookup("matches")
        .and_then(JsonValue::as_array)
        .expect("matches");
    assert!(
        !default_matches.iter().any(|item| {
            item.lookup("capabilityId").and_then(JsonValue::as_str)
                == Some("kitx.desktop.set-wallpaper@1")
        }),
        "testOnly scenario provider must not be visible without opt-in"
    );

    let opted_in = run_kitx(&[
        "capabilities",
        "search",
        "wallpaper",
        "--identity",
        "tester",
        "--with-scenario-providers",
        "--json",
    ]);
    assert_eq!(
        opted_in.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&opted_in)
    );
    let payload = stdout_json(&opted_in);
    let matches = payload
        .lookup("matches")
        .and_then(JsonValue::as_array)
        .expect("matches");
    let found = matches
        .iter()
        .find(|item| {
            item.lookup("capabilityId").and_then(JsonValue::as_str)
                == Some("kitx.desktop.set-wallpaper@1")
        })
        .expect("scenario wallpaper capability should be searchable after opt-in");
    assert_eq!(
        found.lookup("available").and_then(JsonValue::as_bool),
        Some(true)
    );
    let providers = found
        .lookup("providers")
        .and_then(JsonValue::as_array)
        .expect("providers");
    assert!(
        providers.iter().any(|provider| {
            provider
                .as_str()
                .map(|name| name.starts_with("kitx.scenario.simulated"))
                .unwrap_or(false)
        }),
        "providers: {providers:?}"
    );
}

#[test]
fn scenario_workflow_validates_and_requires_opt_in_provider() {
    let path = temp_file("scenario.json", SCENARIO_WORKFLOW);
    let path_str = path.to_str().expect("path");
    let validate = run_kitx(&["workflow", "validate", path_str, "--json"]);
    assert_eq!(
        validate.status.code(),
        Some(0),
        "stderr: {}",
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

    // 不给 --with-scenario-providers：契约在但无可用 offer，Kernel 报 capability_unavailable。
    let without = run_kitx(&[
        "workflow",
        "run",
        path_str,
        "--identity",
        "tester",
        "--grant-resource",
        "media:image/*",
        "--approve-node",
        "approve",
        "--json",
    ]);
    assert_eq!(
        without.status.code(),
        Some(3),
        "stderr: {}",
        stderr_text(&without)
    );
    let payload = stdout_json(&without);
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
fn scenario_wallpaper_succeeds_with_explicit_approval_and_scenario_grant() {
    let path = temp_file("scenario.json", SCENARIO_WORKFLOW);
    let path_str = path.to_str().expect("path");
    let args = scenario_run_args(path_str, &["--approve-node", "approve"]);
    let output = run_kitx(&args);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&output)
    );
    let (payload, nodes) = records(&output);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    let outputs = payload.lookup("outputs").expect("outputs");
    assert_eq!(
        outputs.lookup("applied").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(outputs.lookup("image").is_some());

    let gallery = find_node(&nodes, "gallery").expect("gallery record");
    let style = find_node(&nodes, "style").expect("style record");
    let approve = find_node(&nodes, "approve").expect("approve record");
    let wallpaper = find_node(&nodes, "wallpaper").expect("wallpaper record");
    for node in [gallery, style, wallpaper] {
        assert_eq!(
            node.lookup("status").and_then(JsonValue::as_str),
            Some("succeeded")
        );
        assert_eq!(
            node.lookup("binding")
                .and_then(|binding| binding.lookup("providerId"))
                .and_then(JsonValue::as_str),
            Some("kitx.scenario.simulated")
        );
        assert!(
            node.lookup("invocationId")
                .and_then(JsonValue::as_str)
                .map(|id| id.starts_with("inv-"))
                .unwrap_or(false),
            "scenario node should carry a real Kernel invocationId"
        );
    }
    assert_eq!(
        approve.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );

    let trace = trace_events(&payload);
    let decided = trace
        .iter()
        .find(|event| event.lookup("kind").and_then(JsonValue::as_str) == Some("approval.decided"))
        .expect("approval.decided trace event");
    let detail = decided.lookup("detail").expect("approval detail");
    assert_eq!(
        detail.lookup("decision").and_then(JsonValue::as_str),
        Some("approved")
    );
    assert!(detail
        .lookup("reason")
        .and_then(JsonValue::as_str)
        .map(|reason| reason.contains("allowlist"))
        .unwrap_or(false));
}

#[test]
fn scenario_wallpaper_defaults_to_deny_and_never_invokes_wallpaper() {
    let path = temp_file("scenario.json", SCENARIO_WORKFLOW);
    let path_str = path.to_str().expect("path");
    let args = scenario_run_args(path_str, &[]);
    let output = run_kitx(&args);
    assert_eq!(
        output.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&output)
    );
    let (payload, nodes) = records(&output);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    assert_eq!(
        payload
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("workflow.approval_denied")
    );
    let gallery = find_node(&nodes, "gallery").expect("gallery record");
    let style = find_node(&nodes, "style").expect("style record");
    let approve = find_node(&nodes, "approve").expect("approve record");
    let wallpaper = find_node(&nodes, "wallpaper").expect("wallpaper record");
    assert_eq!(
        gallery.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert_eq!(
        style.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert_eq!(
        approve.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    assert_ne!(
        wallpaper.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert!(
        wallpaper.lookup("invocationId").is_none(),
        "denied approval must not produce a Kernel invocation for wallpaper"
    );
    let trace = trace_events(&payload);
    assert!(
        !trace.iter().any(|event| {
            event.lookup("nodeId").and_then(JsonValue::as_str) == Some("wallpaper")
                && event.lookup("kind").and_then(JsonValue::as_str) == Some("node.started")
        }),
        "denied approval must not start the wallpaper node"
    );
    let decided = trace
        .iter()
        .find(|event| event.lookup("kind").and_then(JsonValue::as_str) == Some("approval.decided"))
        .expect("approval.decided trace event");
    assert_eq!(
        decided
            .lookup("detail")
            .and_then(|detail| detail.lookup("decision"))
            .and_then(JsonValue::as_str),
        Some("denied")
    );
}

#[test]
fn scripted_and_env_gated_approval_are_explicit() {
    let path = temp_file("scenario.json", SCENARIO_WORKFLOW);
    let path_str = path.to_str().expect("path");

    let approve_script = temp_file(
        "approve.json",
        r#"{"default":"deny","nodes":{"approve":"approve"}}"#,
    );
    let script_args = scenario_run_args(
        path_str,
        &[
            "--approval-script",
            approve_script.to_str().expect("script path"),
        ],
    );
    let allowed = run_kitx(&script_args);
    assert_eq!(
        allowed.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&allowed)
    );

    let deny_script = temp_file(
        "deny.json",
        r#"{"default":"deny","nodes":{"approve":"deny"}}"#,
    );
    let deny_args = scenario_run_args(
        path_str,
        &[
            "--approval-script",
            deny_script.to_str().expect("script path"),
        ],
    );
    let denied = run_kitx(&deny_args);
    assert_eq!(
        denied.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&denied)
    );

    let env_json = r#"{"default":"deny","nodes":{"approve":"approve"}}"#;
    let env_name = "KITX_TEST_WORKFLOW_APPROVAL_JSON";
    // 环境里有值但 CLI 没给 --approval-env：仍是默认 DenyAll（不能隐式自动批准）。
    let implicit = run_kitx_with_env(&scenario_run_args(path_str, &[]), &[(env_name, env_json)]);
    assert_eq!(
        implicit.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&implicit)
    );

    let env_args = scenario_run_args(path_str, &["--approval-env", env_name]);
    let gated = run_kitx_with_env(&env_args, &[(env_name, env_json)]);
    assert_eq!(
        gated.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&gated)
    );
}

#[test]
fn interactive_approval_reads_one_answer_from_stdin() {
    let path = temp_file("scenario.json", SCENARIO_WORKFLOW);
    let path_str = path.to_str().expect("path");

    let approve_args = scenario_run_args(path_str, &["--approval-interactive"]);
    let approved = run_kitx_with_stdin(&approve_args, "y\n");
    assert_eq!(
        approved.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&approved)
    );
    let card = stderr_text(&approved);
    assert!(card.contains("approval required: approvalId="), "{card}");
    assert!(card.contains("gates: wallpaper"), "{card}");
    assert!(card.contains("permissions:"), "{card}");
    assert!(card.contains("effects: writes"), "{card}");
    assert!(card.contains("input "), "{card}");
    assert!(card.contains("resource "), "{card}");
    assert!(card.contains("materialDigest: sha256:"), "{card}");

    let deny_args = scenario_run_args(path_str, &["--approval-interactive"]);
    let denied = run_kitx_with_stdin(&deny_args, "n\n");
    assert_eq!(
        denied.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&denied)
    );
}

#[test]
fn workflow_approval_flags_are_mutually_exclusive() {
    let path = temp_file("scenario.json", SCENARIO_WORKFLOW);
    let path_str = path.to_str().expect("path");
    let args = scenario_run_args(
        path_str,
        &["--approve-node", "approve", "--approval-interactive"],
    );
    let output = run_kitx(&args);
    assert_eq!(output.status.code(), Some(2));
    // scenario_run_args 带 --json：错误对象在 stdout，stderr 为空；
    // 非 --json 才走 stderr。两路都接受，只断言诊断文本不丢失。
    let diagnostic = format!(
        "{}{}",
        stderr_text(&output),
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(diagnostic.contains("只能选一种"), "{diagnostic}");
}

#[test]
fn grant_resource_requires_a_test_identity_grant() {
    let path = temp_file("scenario.json", SCENARIO_WORKFLOW);
    let path_str = path.to_str().expect("path");
    let output = run_kitx(&[
        "workflow",
        "run",
        path_str,
        "--grant-resource",
        "media:image/*",
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "stderr: {}",
        stderr_text(&output)
    );
    let payload = stdout_json(&output);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
}

const UNREACHABLE_FAKE_APPROVAL_WORKFLOW: &str =
    include_str!("fixtures/scenario-unreachable-fake-approval.json");
const DENIED_FAKE_APPROVAL_WORKFLOW: &str =
    include_str!("fixtures/scenario-denied-fake-approval.json");

/// 当前 workflow validate 是否仍接受「approvalCapability 精确对应未校验」的攻击图。
///
/// R5-A 负向用例的前提：旧 validation 只要求「存在任意 Approval 祖先」。若 m4-workflow-engine
/// 随后补了 approvalCapability 精确校验，这些攻击图会在 validate 就被拒（同样安全，且不再进入
/// 运行时 ledger 路径）——本 helper 让负向测试对这一安全收紧兼容，但只接受 approval 相关错误。
fn validation_allows_attack_fixture(path_str: &str) -> bool {
    let validate = run_kitx(&["workflow", "validate", path_str, "--json"]);
    if validate.status.code() == Some(0) {
        let report = stdout_json(&validate);
        assert_eq!(
            report.lookup("valid").and_then(JsonValue::as_bool),
            Some(true)
        );
        true
    } else {
        let report = stdout_json(&validate);
        assert_eq!(
            report.lookup("valid").and_then(JsonValue::as_bool),
            Some(false),
            "unexpected validation failure: {}",
            stderr_text(&validate)
        );
        let text = kitx_standard::json::to_json_string(&report);
        assert!(
            text.contains("approval") || text.contains("审批"),
            "unexpected (non-approval) validation failure: {text}"
        );
        false
    }
}

#[test]
fn unreachable_fake_approval_capability_does_not_grant_governance_approval() {
    let path = temp_file("unreachable-fake.json", UNREACHABLE_FAKE_APPROVAL_WORKFLOW);
    let path_str = path.to_str().expect("path");
    if !validation_allows_attack_fixture(path_str) {
        // validate 已被 approvalCapability 精确校验收紧：攻击图在 validate 就被拒（安全）。
        return;
    }

    // approve 是真的、被 --approve-node 批准的节点（声明的 capability 是 gallery）；
    // fake 不可达（when=false）却声明 wallpaper —— 旧静态 allow-list 会把它加入治理批准，
    // 新版只认 RecordingApprovalBroker 实际 Approved 的 capability，所以 wallpaper 的
    // governance challenge 必须被拒（permission.approval_denied），不能落盘 applied。
    let args = scenario_run_args(path_str, &["--approve-node", "approve"]);
    let output = run_kitx(&args);
    assert_eq!(
        output.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&output)
    );
    let (payload, nodes) = records(&output);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    assert_eq!(
        payload
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("permission.approval_denied")
    );

    let approve = find_node(&nodes, "approve").expect("approve record");
    assert_eq!(
        approve.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    let fake = find_node(&nodes, "fake").expect("fake record");
    assert_ne!(
        fake.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    let wallpaper = find_node(&nodes, "wallpaper").expect("wallpaper record");
    assert_eq!(
        wallpaper.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    assert_eq!(
        wallpaper
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("permission.approval_denied")
    );
    let trace = trace_events(&payload);
    assert!(
        trace.iter().any(|event| {
            event.lookup("nodeId").and_then(JsonValue::as_str) == Some("fake")
                && event.lookup("kind").and_then(JsonValue::as_str) == Some("node.skipped")
        }),
        "unreachable fake approval should be skipped, not decided"
    );
    assert!(
        !trace.iter().any(|event| {
            event.lookup("nodeId").and_then(JsonValue::as_str) == Some("fake")
                && event.lookup("kind").and_then(JsonValue::as_str) == Some("approval.decided")
        }),
        "unreachable fake approval must never be decided"
    );
}

#[test]
fn denied_fake_approval_capability_does_not_grant_governance_approval() {
    let path = temp_file("denied-fake.json", DENIED_FAKE_APPROVAL_WORKFLOW);
    let path_str = path.to_str().expect("path");
    if !validation_allows_attack_fixture(path_str) {
        // validate 已被 approvalCapability 精确校验收紧：攻击图在 validate 就被拒（安全）。
        return;
    }

    // fake 在拓扑序最前执行并被 broker 拒绝（onError=continue 让流程继续）；
    // 它声明的 wallpaper capability 不进入 recorder → approve 之后的 wallpaper 调用的
    // governance challenge 仍被拒（permission.approval_denied）。
    let args = scenario_run_args(path_str, &["--approve-node", "approve"]);
    let output = run_kitx(&args);
    assert_eq!(
        output.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&output)
    );
    let (payload, nodes) = records(&output);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    assert_eq!(
        payload
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("permission.approval_denied")
    );

    let approve = find_node(&nodes, "approve").expect("approve record");
    assert_eq!(
        approve.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    let fake = find_node(&nodes, "fake").expect("fake record");
    assert_eq!(
        fake.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    let wallpaper = find_node(&nodes, "wallpaper").expect("wallpaper record");
    assert_eq!(
        wallpaper.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    let trace = trace_events(&payload);
    let fake_decided = trace
        .iter()
        .find(|event| {
            event.lookup("nodeId").and_then(JsonValue::as_str) == Some("fake")
                && event.lookup("kind").and_then(JsonValue::as_str) == Some("approval.decided")
        })
        .expect("denied fake approval.decided trace event");
    assert_eq!(
        fake_decided
            .lookup("detail")
            .and_then(|detail| detail.lookup("decision"))
            .and_then(JsonValue::as_str),
        Some("denied")
    );
}
