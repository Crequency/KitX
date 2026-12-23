//! M4 第四波：kitx workflow run 的 CLI JSON 脱敏与 --trace-out JSONL 统一信封。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_standard::json::{parse_json, JsonValue};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn temp_file(name: &str, content: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "kitx-cli-trace-{}-{}-{}",
        std::process::id(),
        name,
        stamp
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("file.json");
    fs::write(&path, content).expect("write temp file");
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

const REDACTION_WORKFLOW: &str = r#"{
  "schema": "kitx.workflow/1",
  "id": "wf-cli-redaction",
  "title": "CLI 脱敏：输入 secret + constant 输出 email",
  "revision": 1,
  "inputs": [
    { "name": "secret", "type": { "kind": "json" }, "required": true }
  ],
  "nodes": [
    {
      "id": "compare",
      "kind": "compare",
      "op": "equals",
      "left": { "kind": "input", "name": "secret" },
      "right": { "kind": "literal", "value": "alice@example.com" }
    },
    {
      "id": "leak",
      "kind": "constant",
      "value": "alice@example.com"
    }
  ],
  "outputs": [
    { "name": "email", "type": { "kind": "json" }, "fromNode": "leak", "fromPort": "value" },
    { "name": "token", "type": { "kind": "json" }, "fromNode": "compare", "fromPort": "result" }
  ]
}"#;

#[test]
fn workflow_cli_json_and_trace_out_redact_sensitive_input_and_output() {
    let workflow = temp_file("workflow", REDACTION_WORKFLOW);
    let trace_out = temp_file("trace-out", "");
    let workflow_str = workflow.to_str().expect("workflow path");
    let trace_out_str = trace_out.to_str().expect("trace path");
    let secret = "alice@example.com";
    let input = format!(r#"{{"secret":"{secret}"}}"#);
    let output = run_kitx(&[
        "workflow",
        "run",
        workflow_str,
        "--identity",
        "tester",
        "--json",
        "--input",
        input.as_str(),
        "--trace-out",
        trace_out_str,
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&output)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        !stdout.contains(secret),
        "sanitized workflow CLI JSON leaked sensitive input/output: {stdout}"
    );
    let payload = stdout_json(&output);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    let outputs = payload.lookup("outputs").expect("outputs");
    assert_eq!(
        outputs.lookup("email").and_then(JsonValue::as_str),
        Some("[REDACTED]")
    );
    assert_eq!(
        outputs.lookup("token").and_then(JsonValue::as_str),
        Some("[REDACTED]")
    );
    let redaction = payload.lookup("redaction").expect("redaction report");
    assert!(
        redaction
            .lookup("fields")
            .and_then(JsonValue::as_array)
            .map(|fields| !fields.is_empty())
            .unwrap_or(false),
        "redaction.fields should record masked paths: {redaction:?}"
    );
    assert!(payload.lookup("traceOutEnvelopes").is_some());

    let trace_text = fs::read_to_string(&trace_out).expect("trace-out file");
    assert!(!trace_text.contains(secret), "trace-out leaked secret");
    let lines: Vec<&str> = trace_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert!(!lines.is_empty());
    let mut saw_run_envelope = false;
    for line in &lines {
        let envelope = parse_json(line).expect("trace-out line JSON");
        assert_eq!(
            envelope.lookup("schema").and_then(JsonValue::as_str),
            Some("kitx.trace/v1")
        );
        assert!(envelope.lookup("payload").is_some());
        if envelope.lookup("kind").and_then(JsonValue::as_str) == Some("workflow.run") {
            saw_run_envelope = true;
        }
    }
    assert!(saw_run_envelope, "aggregate workflow.run envelope missing");
    assert_eq!(
        payload
            .lookup("traceOutEnvelopes")
            .and_then(JsonValue::as_integer),
        Some(lines.len() as i128)
    );
}
