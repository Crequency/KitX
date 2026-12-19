//! M4 第四波：kitx draft 的 pending 展示 → 一次性 ConfirmationCredential → verify/consume，
//! 以及确认后可重跑 workflow；伪造/重放必须被 session 确认门禁拒绝。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_standard::json::{parse_json, JsonValue};

const SCENARIO_WORKFLOW: &str = include_str!("fixtures/scenario-wallpaper-workflow.json");

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn temp_dir(name: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "kitx-cli-draft-{}-{}-{}",
        std::process::id(),
        name,
        stamp
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn temp_file(name: &str, content: &str) -> PathBuf {
    let dir = temp_dir(name);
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

fn draft_state(draft: &JsonValue) -> &str {
    draft
        .lookup("confirmation")
        .and_then(|confirmation| confirmation.lookup("state"))
        .and_then(JsonValue::as_str)
        .expect("draft confirmation state")
}

fn create_draft(memory_dir: &str, workflow: &str, draft_id: &str) -> Output {
    run_kitx(&[
        "draft",
        "create",
        workflow,
        "--draft-id",
        draft_id,
        "--title",
        "换照片验收草稿",
        "--memory-dir",
        memory_dir,
        "--json",
    ])
}

#[test]
fn draft_cli_confirm_shows_pending_draft_and_keeps_it_runnable() {
    let workflow = temp_file("workflow", SCENARIO_WORKFLOW);
    let workflow_str = workflow.to_str().expect("workflow path");
    let memory = temp_dir("memory");
    let memory_str = memory.to_str().expect("memory path");
    let created = create_draft(memory_str, workflow_str, "draft-photo-1");
    assert_eq!(
        created.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&created)
    );
    let created_payload = stdout_json(&created);
    assert_eq!(
        created_payload
            .lookup("created")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let draft = created_payload.lookup("draft").expect("created draft");
    assert_eq!(
        draft.lookup("draftId").and_then(JsonValue::as_str),
        Some("draft-photo-1")
    );
    assert_eq!(draft_state(draft), "pending");

    let listed = run_kitx(&[
        "draft",
        "list",
        "--status",
        "pending",
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(listed.status.code(), Some(0));
    let list_payload = stdout_json(&listed);
    assert_eq!(
        list_payload.lookup("count").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        list_payload
            .lookup("drafts")
            .and_then(JsonValue::as_array)
            .and_then(|drafts| drafts.first())
            .and_then(|draft| draft.lookup("draftId"))
            .and_then(JsonValue::as_str),
        Some("draft-photo-1")
    );

    let shown = run_kitx(&[
        "draft",
        "show",
        "draft-photo-1",
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(shown.status.code(), Some(0));
    let shown_payload = stdout_json(&shown);
    assert_eq!(draft_state(&shown_payload), "pending");
    assert_eq!(
        shown_payload.lookup("title").and_then(JsonValue::as_str),
        Some("换照片验收草稿")
    );

    let out = temp_dir("confirmed-out").join("confirmed-workflow.json");
    let out_str = out.to_str().expect("out path");
    let confirmed = run_kitx_with_stdin(
        &[
            "draft",
            "confirm",
            "draft-photo-1",
            "--principal",
            "user:m4-reviewer",
            "--note",
            "reviewed pending draft, confirmed",
            "--out",
            out_str,
            "--memory-dir",
            memory_str,
            "--json",
        ],
        "y\n",
    );
    assert_eq!(
        confirmed.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&confirmed)
    );
    let stderr = stderr_text(&confirmed);
    assert!(stderr.contains("pending draft confirmation"), "{stderr}");
    assert!(stderr.contains("draftId: draft-photo-1"), "{stderr}");
    assert!(stderr.contains("displayDigest: sha256:"), "{stderr}");
    assert!(stderr.contains("workflow:"), "{stderr}");
    let payload = stdout_json(&confirmed);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("confirmed")
    );
    assert_eq!(
        payload.lookup("principal").and_then(JsonValue::as_str),
        Some("user:m4-reviewer")
    );
    let confirmed_draft = payload.lookup("draft").expect("confirmed draft");
    assert_eq!(draft_state(confirmed_draft), "confirmed");
    assert_eq!(
        confirmed_draft
            .lookup("confirmation")
            .and_then(|confirmation| confirmation.lookup("evidence"))
            .and_then(|evidence| evidence.lookup("kind"))
            .and_then(JsonValue::as_str),
        Some("credential")
    );

    let workflow_out = fs::read_to_string(&out).expect("confirmed workflow out file");
    let workflow_value = parse_json(workflow_out.trim()).expect("confirmed workflow JSON");
    assert_eq!(
        workflow_value.lookup("schema").and_then(JsonValue::as_str),
        Some("kitx.workflow/1")
    );

    // 确认后的草稿输出可以重新作为 workflow 运行（同一 scenario fixture，新的 runId）。
    let rerun = run_kitx(&[
        "workflow",
        "run",
        out_str,
        "--identity",
        "tester",
        "--with-scenario-providers",
        "--grant-resource",
        "media:image/*",
        "--approve-node",
        "approve",
        "--json",
    ]);
    assert_eq!(
        rerun.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&rerun)
    );
    let rerun_payload = stdout_json(&rerun);
    assert_eq!(
        rerun_payload.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert_eq!(
        rerun_payload
            .lookup("outputs")
            .and_then(|outputs| outputs.lookup("applied"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
}

#[test]
fn draft_cli_forged_and_replayed_credentials_are_rejected_without_consuming_state() {
    let workflow = temp_file("workflow", SCENARIO_WORKFLOW);
    let workflow_str = workflow.to_str().expect("workflow path");
    let memory = temp_dir("memory");
    let memory_str = memory.to_str().expect("memory path");
    let created = create_draft(memory_str, workflow_str, "draft-photo-2");
    assert_eq!(
        created.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&created)
    );

    let challenge = run_kitx(&[
        "draft",
        "challenge",
        "draft-photo-2",
        "--principal",
        "user:m4-reviewer",
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(
        challenge.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&challenge)
    );
    let challenge_text = String::from_utf8_lossy(&challenge.stdout).into_owned();
    let challenge_value = stdout_json(&challenge);
    let token = challenge_value
        .lookup("token")
        .and_then(JsonValue::as_str)
        .expect("challenge token");
    let mut forged_token = token.to_string();
    let last = forged_token.pop().expect("token char");
    forged_token.push(if last == '0' { '1' } else { '0' });
    assert_ne!(forged_token, token);
    let forged_text = challenge_text.replacen(token, &forged_token, 1);
    let forged_file = temp_file("forged-credential", &forged_text);
    let forged_str = forged_file.to_str().expect("forged path");

    let forged = run_kitx(&[
        "draft",
        "confirm",
        "draft-photo-2",
        "--credential-file",
        forged_str,
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(
        forged.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&forged)
    );
    let forged_payload = stdout_json(&forged);
    assert_eq!(
        forged_payload.lookup("code").and_then(JsonValue::as_str),
        Some("session.confirmation_rejected")
    );
    assert_eq!(
        forged_payload
            .lookup("details")
            .and_then(|details| details.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("forged")
    );

    let still_pending = run_kitx(&[
        "draft",
        "show",
        "draft-photo-2",
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(still_pending.status.code(), Some(0));
    assert_eq!(draft_state(&stdout_json(&still_pending)), "pending");

    let credential_file = temp_file("valid-credential", &challenge_text);
    let credential_str = credential_file.to_str().expect("credential path");
    let confirmed = run_kitx(&[
        "draft",
        "confirm",
        "draft-photo-2",
        "--credential-file",
        credential_str,
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(
        confirmed.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&confirmed)
    );
    assert_eq!(
        stdout_json(&confirmed)
            .lookup("status")
            .and_then(JsonValue::as_str),
        Some("confirmed")
    );

    let replayed = run_kitx(&[
        "draft",
        "confirm",
        "draft-photo-2",
        "--credential-file",
        credential_str,
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(
        replayed.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&replayed)
    );
    let replay_payload = stdout_json(&replayed);
    assert_eq!(
        replay_payload.lookup("code").and_then(JsonValue::as_str),
        Some("session.confirmation_rejected")
    );
    assert_eq!(
        replay_payload
            .lookup("details")
            .and_then(|details| details.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("replayed")
    );
}

#[test]
fn draft_cli_interactive_decline_leaves_draft_pending() {
    let workflow = temp_file("workflow", SCENARIO_WORKFLOW);
    let workflow_str = workflow.to_str().expect("workflow path");
    let memory = temp_dir("memory");
    let memory_str = memory.to_str().expect("memory path");
    let created = create_draft(memory_str, workflow_str, "draft-photo-3");
    assert_eq!(
        created.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&created)
    );
    let declined = run_kitx_with_stdin(
        &[
            "draft",
            "confirm",
            "draft-photo-3",
            "--principal",
            "user:m4-reviewer",
            "--memory-dir",
            memory_str,
            "--json",
        ],
        "no\n",
    );
    assert_ne!(declined.status.code(), Some(0));
    assert!(stderr_text(&declined).contains("pending draft confirmation"));
    let still_pending = run_kitx(&[
        "draft",
        "show",
        "draft-photo-3",
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(still_pending.status.code(), Some(0));
    assert_eq!(draft_state(&stdout_json(&still_pending)), "pending");
}

const SYSTEM_INFO_WORKFLOW: &str = include_str!("fixtures/system-info-workflow.json");

#[test]
fn draft_cli_extract_from_real_workflow_run_json_and_trace_out_then_confirm_rerun() {
    let workflow = temp_file("extract-workflow", SYSTEM_INFO_WORKFLOW);
    let workflow_str = workflow.to_str().expect("workflow path");
    let memory = temp_dir("extract-memory");
    let memory_str = memory.to_str().expect("memory path");
    let out_dir = temp_dir("extract-run-files");
    let run_path = out_dir.join("run.json");
    let trace_path = out_dir.join("trace.jsonl");
    let trace_str = trace_path.to_str().expect("trace path");

    let run = run_kitx(&[
        "workflow",
        "run",
        workflow_str,
        "--identity",
        "tester",
        "--json",
        "--input",
        r#"{"includeProcess":true}"#,
        "--trace-out",
        trace_str,
    ]);
    assert_eq!(run.status.code(), Some(0), "stderr: {}", stderr_text(&run));
    let run_payload = stdout_json(&run);
    assert_eq!(
        run_payload.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert!(
        run_payload.lookup("workflowDefinition").is_some(),
        "workflow run --json should embed the redacted workflow definition"
    );
    fs::write(&run_path, run.stdout.as_slice()).expect("write run.json");
    assert!(fs::read_to_string(&trace_path)
        .expect("trace-out file")
        .contains("workflow.run"));
    let run_str = run_path.to_str().expect("run path");

    let from_run_json = run_kitx(&[
        "draft",
        "extract",
        run_str,
        "--memory-dir",
        memory_str,
        "--draft-id",
        "draft-extract-run",
        "--json",
    ]);
    assert_eq!(
        from_run_json.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&from_run_json)
    );
    let extracted = stdout_json(&from_run_json);
    assert_eq!(
        extracted.lookup("extracted").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        extracted.lookup("draftId").and_then(JsonValue::as_str),
        Some("draft-extract-run")
    );
    assert_eq!(
        extracted.lookup("status").and_then(JsonValue::as_str),
        Some("pending")
    );
    assert_eq!(
        extracted.lookup("blocking").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        extracted
            .lookup("diagnostics")
            .and_then(JsonValue::as_array)
            .map(|diagnostics| diagnostics.iter().all(|diagnostic| diagnostic
                .lookup("blocking")
                .and_then(JsonValue::as_bool)
                != Some(true))),
        Some(true)
    );
    assert!(
        extracted
            .lookup("nodeCount")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0)
            >= 1
    );
    assert!(extracted
        .lookup("title")
        .and_then(JsonValue::as_str)
        .map(|title| !title.is_empty())
        .unwrap_or(false));
    assert!(
        extracted
            .lookup("import")
            .and_then(|import| import.lookup("capabilitySpans"))
            .and_then(JsonValue::as_integer)
            .unwrap_or(0)
            >= 1
    );

    let from_trace_out = run_kitx(&[
        "draft",
        "extract",
        trace_str,
        "--workflow",
        workflow_str,
        "--memory-dir",
        memory_str,
        "--draft-id",
        "draft-extract-trace",
        "--json",
    ]);
    assert_eq!(
        from_trace_out.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&from_trace_out)
    );
    assert_eq!(
        stdout_json(&from_trace_out)
            .lookup("draftId")
            .and_then(JsonValue::as_str),
        Some("draft-extract-trace")
    );

    let listed = run_kitx(&[
        "draft",
        "list",
        "--status",
        "pending",
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(listed.status.code(), Some(0));
    let listed_payload = stdout_json(&listed);
    assert_eq!(
        listed_payload
            .lookup("count")
            .and_then(JsonValue::as_integer),
        Some(2)
    );
    assert_eq!(
        listed_payload
            .lookup("drafts")
            .and_then(JsonValue::as_array)
            .map(|drafts| drafts
                .iter()
                .filter_map(|draft| draft.lookup("draftId").and_then(JsonValue::as_str))
                .collect::<Vec<_>>()),
        Some(vec!["draft-extract-run", "draft-extract-trace"])
    );

    let shown = run_kitx(&[
        "draft",
        "show",
        "draft-extract-run",
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(shown.status.code(), Some(0));
    let shown_payload = stdout_json(&shown);
    assert_eq!(draft_state(&shown_payload), "pending");
    assert_eq!(
        shown_payload
            .lookup("workflow")
            .and_then(|workflow| workflow.lookup("schema"))
            .and_then(JsonValue::as_str),
        Some("kitx.workflow/1")
    );

    let confirmed_out = temp_dir("extract-confirmed").join("confirmed-workflow.json");
    let confirmed_out_str = confirmed_out.to_str().expect("confirmed out path");
    let confirmed = run_kitx_with_stdin(
        &[
            "draft",
            "confirm",
            "draft-extract-run",
            "--principal",
            "user:m4-reviewer",
            "--out",
            confirmed_out_str,
            "--memory-dir",
            memory_str,
            "--json",
        ],
        "y\n",
    );
    assert_eq!(
        confirmed.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&confirmed)
    );
    let confirmed_payload = stdout_json(&confirmed);
    assert_eq!(
        confirmed_payload
            .lookup("status")
            .and_then(JsonValue::as_str),
        Some("confirmed")
    );
    assert_eq!(
        draft_state(confirmed_payload.lookup("draft").expect("confirmed draft")),
        "confirmed"
    );

    let run_out = fs::read_to_string(&confirmed_out).expect("confirmed workflow out");
    assert!(run_out.contains("\"schema\""));
    assert!(parse_json(run_out.trim()).is_ok());

    // 真实 trace 提取的草稿确认后用 --out 重新运行（同一 system-info fixture；不涉及换图）。
    let rerun = run_kitx(&[
        "workflow",
        "run",
        confirmed_out_str,
        "--identity",
        "tester",
        "--json",
        "--input",
        r#"{"includeProcess":true}"#,
    ]);
    assert_eq!(
        rerun.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&rerun)
    );
    assert_eq!(
        stdout_json(&rerun)
            .lookup("status")
            .and_then(JsonValue::as_str),
        Some("succeeded")
    );
}

#[test]
fn draft_cli_extract_rejects_invalid_json_and_traceless_input() {
    let memory = temp_dir("extract-invalid-memory");
    let memory_str = memory.to_str().expect("memory path");
    let invalid = temp_file("extract-invalid-json", "{ this is not json");
    let invalid_out = run_kitx(&[
        "draft",
        "extract",
        invalid.to_str().expect("invalid path"),
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(invalid_out.status.code(), Some(2));
    let invalid_payload = stdout_json(&invalid_out);
    assert_eq!(
        invalid_payload.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
    let invalid_message = invalid_payload
        .lookup("message")
        .and_then(JsonValue::as_str)
        .expect("invalid json message");
    assert!(invalid_message.contains("无法解析"), "{invalid_message}");
    assert!(invalid_message.contains("trace"), "{invalid_message}");

    let traceless = temp_file("extract-traceless", r#"{"hello":"world"}"#);
    let traceless_out = run_kitx(&[
        "draft",
        "extract",
        traceless.to_str().expect("traceless path"),
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(traceless_out.status.code(), Some(2));
    let traceless_payload = stdout_json(&traceless_out);
    assert_eq!(
        traceless_payload.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
    let traceless_message = traceless_payload
        .lookup("message")
        .and_then(JsonValue::as_str)
        .expect("traceless message");
    assert!(
        traceless_message.contains("workflow.run"),
        "{traceless_message}"
    );
    assert!(traceless_message.contains("trace"), "{traceless_message}");

    let listed = run_kitx(&["draft", "list", "--memory-dir", memory_str, "--json"]);
    assert_eq!(listed.status.code(), Some(0));
    assert_eq!(
        stdout_json(&listed)
            .lookup("count")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
}

const SCENARIO_SELECT_WORKFLOW: &str = include_str!("fixtures/scenario-select-workflow.json");

fn approval_node_id(shown_payload: &JsonValue) -> String {
    shown_payload
        .lookup("workflow")
        .and_then(|workflow| workflow.lookup("nodes"))
        .and_then(JsonValue::as_array)
        .expect("shown draft workflow.nodes")
        .iter()
        .find(|node| node.lookup("kind").and_then(JsonValue::as_str) == Some("approval"))
        .and_then(|node| node.lookup("id"))
        .and_then(JsonValue::as_str)
        .expect("approval node id")
        .to_string()
}

#[test]
fn draft_cli_extract_scenario_wallpaper_with_select_approval_then_confirm_rerun() {
    let workflow = temp_file("scenario-select-workflow", SCENARIO_SELECT_WORKFLOW);
    let workflow_str = workflow.to_str().expect("workflow path");
    let memory = temp_dir("scenario-select-memory");
    let memory_str = memory.to_str().expect("memory path");
    let out_dir = temp_dir("scenario-select-files");
    let run_path = out_dir.join("wallpaper-run.json");
    let trace_path = out_dir.join("wallpaper-trace.jsonl");
    let trace_str = trace_path.to_str().expect("trace path");

    let run = run_kitx(&[
        "workflow",
        "run",
        workflow_str,
        "--identity",
        "tester",
        "--with-scenario-providers",
        "--grant-resource",
        "media:image/*",
        "--approve-node",
        "approve",
        "--json",
        "--trace-out",
        trace_str,
    ]);
    assert_eq!(run.status.code(), Some(0), "stderr: {}", stderr_text(&run));
    let run_payload = stdout_json(&run);
    assert_eq!(
        run_payload.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert!(run_payload.lookup("workflowDefinition").is_some());
    fs::write(&run_path, run.stdout.as_slice()).expect("write wallpaper run.json");
    let run_str = run_path.to_str().expect("run path");

    let from_run_json = run_kitx(&[
        "draft",
        "extract",
        run_str,
        "--with-scenario-providers",
        "--memory-dir",
        memory_str,
        "--draft-id",
        "draft-wallpaper-run",
        "--json",
    ]);
    assert_eq!(
        from_run_json.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&from_run_json)
    );
    let extracted = stdout_json(&from_run_json);
    assert_eq!(
        extracted.lookup("extracted").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        extracted.lookup("blocking").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        extracted
            .lookup("nodeCount")
            .and_then(JsonValue::as_integer),
        Some(3)
    );
    assert_eq!(
        extracted
            .lookup("stats")
            .and_then(|stats| stats.lookup("keptNodes"))
            .and_then(JsonValue::as_integer),
        Some(3)
    );
    assert_eq!(
        extracted
            .lookup("stats")
            .and_then(|stats| stats.lookup("redactions"))
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(
        extracted
            .lookup("import")
            .and_then(|import| import.lookup("capabilitySpans"))
            .and_then(JsonValue::as_integer),
        Some(3)
    );
    assert_eq!(
        extracted
            .lookup("import")
            .and_then(|import| import.lookup("controlSpans"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        extracted
            .lookup("import")
            .and_then(|import| import.lookup("approvals"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        extracted
            .lookup("import")
            .and_then(|import| import.lookup("redactedValues"))
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    // 安全摘要不 dump 节点参数原文（参数值只存在 session 草稿的 workflow 里）。
    let extracted_text = String::from_utf8_lossy(&from_run_json.stdout);
    assert!(!extracted_text.contains("watercolor"), "{extracted_text}");
    assert!(!extracted_text.contains("0.6"), "{extracted_text}");

    let from_trace_out = run_kitx(&[
        "draft",
        "extract",
        trace_str,
        "--with-scenario-providers",
        "--memory-dir",
        memory_str,
        "--draft-id",
        "draft-wallpaper-trace",
        "--json",
    ]);
    assert_eq!(
        from_trace_out.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&from_trace_out)
    );
    let extracted_trace = stdout_json(&from_trace_out);
    assert_eq!(
        extracted_trace
            .lookup("draftId")
            .and_then(JsonValue::as_str),
        Some("draft-wallpaper-trace")
    );
    assert_eq!(
        extracted_trace
            .lookup("nodeCount")
            .and_then(JsonValue::as_integer),
        Some(3)
    );

    let listed = run_kitx(&[
        "draft",
        "list",
        "--status",
        "pending",
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(listed.status.code(), Some(0));
    let listed_payload = stdout_json(&listed);
    let mut listed_ids: Vec<&str> = listed_payload
        .lookup("drafts")
        .and_then(JsonValue::as_array)
        .expect("listed drafts")
        .iter()
        .filter_map(|draft| draft.lookup("draftId").and_then(JsonValue::as_str))
        .collect();
    listed_ids.sort_unstable();
    assert_eq!(
        listed_ids,
        vec!["draft-wallpaper-run", "draft-wallpaper-trace"]
    );

    let shown_run = run_kitx(&[
        "draft",
        "show",
        "draft-wallpaper-run",
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(shown_run.status.code(), Some(0));
    let shown_run_payload = stdout_json(&shown_run);
    assert_eq!(draft_state(&shown_run_payload), "pending");
    let approval_id = approval_node_id(&shown_run_payload);
    let kinds: Vec<&str> = shown_run_payload
        .lookup("workflow")
        .and_then(|workflow| workflow.lookup("nodes"))
        .and_then(JsonValue::as_array)
        .expect("shown draft workflow.nodes")
        .iter()
        .filter_map(|node| node.lookup("kind").and_then(JsonValue::as_str))
        .collect();
    assert_eq!(
        kinds.iter().filter(|kind| **kind == "capability").count(),
        3
    );
    assert_eq!(kinds.iter().filter(|kind| **kind == "approval").count(), 1);
    assert_eq!(kinds.iter().filter(|kind| **kind == "select").count(), 1);
    let shown_run_text = String::from_utf8_lossy(&shown_run.stdout);
    assert!(
        shown_run_text.contains("\"value\":\"watercolor\""),
        "{shown_run_text}"
    );
    assert!(shown_run_text.contains("\"value\":0.6"), "{shown_run_text}");
    assert!(
        !shown_run_text.to_ascii_lowercase().contains("redacted"),
        "safe scenario draft must not contain a redacted placeholder: {shown_run_text}"
    );

    let shown_trace = run_kitx(&[
        "draft",
        "show",
        "draft-wallpaper-trace",
        "--memory-dir",
        memory_str,
        "--json",
    ]);
    assert_eq!(shown_trace.status.code(), Some(0));
    assert_eq!(draft_state(&stdout_json(&shown_trace)), "pending");

    for (draft_id, file_name) in [
        ("draft-wallpaper-run", "wallpaper-run-confirmed.json"),
        ("draft-wallpaper-trace", "wallpaper-trace-confirmed.json"),
    ] {
        let confirmed_path = out_dir.join(file_name);
        let confirmed_str = confirmed_path.to_str().expect("confirmed out path");
        let confirmed = run_kitx_with_stdin(
            &[
                "draft",
                "confirm",
                draft_id,
                "--principal",
                "user:m4-reviewer",
                "--out",
                confirmed_str,
                "--memory-dir",
                memory_str,
                "--json",
            ],
            "y\n",
        );
        assert_eq!(
            confirmed.status.code(),
            Some(0),
            "stderr: {}",
            stderr_text(&confirmed)
        );
        let confirmed_payload = stdout_json(&confirmed);
        assert_eq!(
            confirmed_payload
                .lookup("status")
                .and_then(JsonValue::as_str),
            Some("confirmed")
        );
        assert!(parse_json(
            fs::read_to_string(&confirmed_path)
                .expect("confirmed workflow out")
                .trim()
        )
        .is_ok());

        let rerun = run_kitx(&[
            "workflow",
            "run",
            confirmed_str,
            "--identity",
            "tester",
            "--with-scenario-providers",
            "--grant-resource",
            "media:image/*",
            "--approve-node",
            approval_id.as_str(),
            "--json",
        ]);
        assert_eq!(
            rerun.status.code(),
            Some(0),
            "stderr: {}",
            stderr_text(&rerun)
        );
        let rerun_payload = stdout_json(&rerun);
        assert_eq!(
            rerun_payload.lookup("status").and_then(JsonValue::as_str),
            Some("succeeded")
        );
        assert_eq!(
            rerun_payload
                .lookup("outputs")
                .and_then(|outputs| outputs.lookup("applied"))
                .and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            rerun_payload
                .lookup("record")
                .and_then(|record| record.lookup("usage"))
                .and_then(|usage| usage.lookup("calls"))
                .and_then(JsonValue::as_integer),
            Some(3)
        );
        let node_statuses: Vec<&str> = rerun_payload
            .lookup("record")
            .and_then(|record| record.lookup("nodes"))
            .and_then(JsonValue::as_array)
            .expect("rerun record.nodes")
            .iter()
            .filter_map(|node| node.lookup("status").and_then(JsonValue::as_str))
            .collect();
        assert!(!node_statuses.is_empty());
        assert!(node_statuses.iter().all(|status| *status == "succeeded"));
    }

    // 第七波 R10-P2-1：在确认后的 select 图上用 --input 提供第二个（不同的）ResourceRef，
    // 验证显式照片走 if_true（gallery 被 when=gate.else 跳过）。
    let original_image = run_payload
        .lookup("outputs")
        .and_then(|outputs| outputs.lookup("image"))
        .expect("initial scenario outputs.image")
        .clone();
    let original_digest = original_image
        .lookup("digest")
        .and_then(JsonValue::as_str)
        .expect("initial image digest")
        .to_string();
    let second_digest = format!(
        "sha256:{}",
        kitx_standard::sha256::sha256_hex(b"kitx.scenario.simulated/second-photo/v1")
    );
    assert_ne!(second_digest, original_digest);
    let mut second_image = original_image.clone();
    *json_member_mut(&mut second_image, "fileId").expect("image.fileId") =
        JsonValue::String("6f0c6f8e-2b6e-4b61-9e0a-2f4a4f5c00aa".to_string());
    *json_member_mut(&mut second_image, "revision").expect("image.revision") =
        JsonValue::String("2".to_string());
    *json_member_mut(&mut second_image, "digest").expect("image.digest") =
        JsonValue::String(second_digest.clone());
    *json_member_mut(&mut second_image, "size").expect("image.size") =
        JsonValue::String("24576".to_string());
    let input_text = format!(
        r#"{{"image":{}}}"#,
        kitx_standard::json::to_json_string(&second_image)
    );
    let explicit_confirmed = out_dir.join("wallpaper-trace-confirmed.json");
    let explicit_confirmed_str = explicit_confirmed
        .to_str()
        .expect("explicit confirmed path");
    let explicit = run_kitx(&[
        "workflow",
        "run",
        explicit_confirmed_str,
        "--identity",
        "tester",
        "--with-scenario-providers",
        "--grant-resource",
        "media:image/*",
        "--approve-node",
        approval_id.as_str(),
        "--json",
        "--input",
        input_text.as_str(),
    ]);
    assert_eq!(
        explicit.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&explicit)
    );
    let explicit_payload = stdout_json(&explicit);
    assert_eq!(
        explicit_payload
            .lookup("status")
            .and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert_eq!(
        explicit_payload
            .lookup("outputs")
            .and_then(|outputs| outputs.lookup("applied"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        explicit_payload
            .lookup("record")
            .and_then(|record| record.lookup("usage"))
            .and_then(|usage| usage.lookup("calls"))
            .and_then(JsonValue::as_integer),
        Some(2)
    );
    assert_eq!(
        explicit_payload
            .lookup("record")
            .and_then(|record| record.lookup("usage"))
            .and_then(|usage| usage.lookup("nodes"))
            .and_then(JsonValue::as_integer),
        Some(6)
    );
    assert!(explicit_payload.lookup("error").is_none());
    let explicit_record = explicit_payload
        .lookup("record")
        .expect("explicit rerun record");
    let explicit_nodes = explicit_record
        .lookup("nodes")
        .and_then(JsonValue::as_array)
        .expect("explicit rerun record.nodes");
    let n1 = explicit_nodes
        .iter()
        .find(|node| node.lookup("nodeId").and_then(JsonValue::as_str) == Some("n1"))
        .expect("gallery node n1");
    assert_eq!(
        n1.lookup("status").and_then(JsonValue::as_str),
        Some("skipped")
    );
    assert_eq!(
        n1.lookup("skippedReason").and_then(JsonValue::as_str),
        Some("condition_false")
    );
    assert!(
        n1.lookup("invocationId").is_none(),
        "skipped gallery must not have an invocation: {n1:?}"
    );
    let n2 = explicit_nodes
        .iter()
        .find(|node| node.lookup("nodeId").and_then(JsonValue::as_str) == Some("n2"))
        .expect("style node n2");
    assert_eq!(
        n2.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    let style_image = n2
        .lookup("inputs")
        .and_then(|inputs| inputs.lookup("image"));
    assert_eq!(
        style_image
            .and_then(|image| image.lookup("digest"))
            .and_then(JsonValue::as_str),
        Some(second_digest.as_str())
    );
    assert_eq!(
        style_image
            .and_then(|image| image.lookup("fileId"))
            .and_then(JsonValue::as_str),
        Some("6f0c6f8e-2b6e-4b61-9e0a-2f4a4f5c00aa")
    );
    let explicit_trace = explicit_record
        .lookup("trace")
        .and_then(JsonValue::as_array)
        .expect("explicit rerun record.trace");
    let skipped_event = explicit_trace
        .iter()
        .find(|event| {
            event.lookup("kind").and_then(JsonValue::as_str) == Some("node.skipped")
                && event.lookup("nodeId").and_then(JsonValue::as_str) == Some("n1")
        })
        .expect("node.skipped event for gallery");
    assert_eq!(
        skipped_event
            .lookup("detail")
            .and_then(|detail| detail.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("condition_false")
    );
    let pick_event = explicit_trace
        .iter()
        .find(|event| {
            event.lookup("kind").and_then(JsonValue::as_str) == Some("node.succeeded")
                && event.lookup("nodeId").and_then(JsonValue::as_str) == Some("n1__pick")
        })
        .expect("node.succeeded event for pick");
    assert_eq!(
        pick_event
            .lookup("detail")
            .and_then(|detail| detail.lookup("selected"))
            .and_then(JsonValue::as_str),
        Some("if_true")
    );
    assert!(
        !explicit_trace.iter().any(|event| {
            event.lookup("kind").and_then(JsonValue::as_str) == Some("node.succeeded")
                && event.lookup("nodeId").and_then(JsonValue::as_str) == Some("n1")
        }),
        "gallery must not succeed on the explicit-image path"
    );
    let non_gallery_statuses: Vec<&str> = explicit_nodes
        .iter()
        .filter(|node| node.lookup("nodeId").and_then(JsonValue::as_str) != Some("n1"))
        .filter_map(|node| node.lookup("status").and_then(JsonValue::as_str))
        .collect();
    assert!(non_gallery_statuses
        .iter()
        .all(|status| *status == "succeeded"));
}

fn json_member_mut<'a>(value: &'a mut JsonValue, name: &str) -> Option<&'a mut JsonValue> {
    if let JsonValue::Object(pairs) = value {
        for (key, item) in pairs.iter_mut() {
            if key == name {
                return Some(item);
            }
        }
    }
    None
}

#[test]
fn draft_cli_extract_rejects_redacted_scenario_param_as_blocking() {
    let workflow = temp_file(
        "scenario-select-redacted-workflow",
        SCENARIO_SELECT_WORKFLOW,
    );
    let workflow_str = workflow.to_str().expect("workflow path");
    let files = temp_dir("scenario-select-redacted-files");
    let run = run_kitx(&[
        "workflow",
        "run",
        workflow_str,
        "--identity",
        "tester",
        "--with-scenario-providers",
        "--grant-resource",
        "media:image/*",
        "--approve-node",
        "approve",
        "--json",
    ]);
    assert_eq!(run.status.code(), Some(0), "stderr: {}", stderr_text(&run));
    let mut tampered = stdout_json(&run);

    // 模拟 sanitized trace：记录中原本的 style 参数已被脱敏为 [REDACTED:...]。
    // 实际 CLI 的 --json/--trace-out 会把敏感值打成这种占位；import 会映射成 Value::Redacted。
    let record = json_member_mut(&mut tampered, "record").expect("record");
    let nodes = json_member_mut(record, "nodes").expect("record.nodes");
    let JsonValue::Array(nodes) = nodes else {
        panic!("record.nodes must be an array");
    };
    let style_node = nodes
        .iter_mut()
        .find(|node| node.lookup("nodeId").and_then(JsonValue::as_str) == Some("style"))
        .expect("style node");
    let inputs = json_member_mut(style_node, "inputs").expect("style.inputs");
    let style_param = json_member_mut(inputs, "style").expect("style.inputs.style");
    *style_param = JsonValue::String("[REDACTED:personal-data]".to_string());

    let redacted_run = files.join("scenario-wallpaper-redacted-run.json");
    fs::write(
        &redacted_run,
        kitx_standard::json::to_json_string(&tampered),
    )
    .expect("write redacted run.json");
    let memory = temp_dir("scenario-select-redacted-memory");
    let memory_str = memory.to_str().expect("memory path");
    let extracted = run_kitx(&[
        "draft",
        "extract",
        redacted_run.to_str().expect("redacted run path"),
        "--with-scenario-providers",
        "--memory-dir",
        memory_str,
        "--draft-id",
        "draft-wallpaper-redacted",
        "--json",
    ]);
    assert_eq!(extracted.status.code(), Some(2));
    let payload = stdout_json(&extracted);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
    let message = payload
        .lookup("message")
        .and_then(JsonValue::as_str)
        .expect("redacted extract message");
    assert!(message.contains("脱敏"), "{message}");
    assert!(message.contains("blocking"), "{message}");
    assert!(message.contains("redacted-value"), "{message}");

    // 被拒绝的 Redacted 草稿不得落进 MemoryStore。
    let listed = run_kitx(&["draft", "list", "--memory-dir", memory_str, "--json"]);
    assert_eq!(listed.status.code(), Some(0));
    assert_eq!(
        stdout_json(&listed)
            .lookup("count")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
}
