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
