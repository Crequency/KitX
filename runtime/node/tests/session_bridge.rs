//! SessionStore ↔ Agent 持久化适配器集成测试：完整一轮 Agent 运行落盘/重启恢复/脱敏/租约释放，
//! 以及持租约期间双写者 / 抢占租约 / 跨 host 接管的 fail-closed 冲突。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_agent_runtime::{
    ActionClass, ActionRequest, ApprovalRequest, ApprovalScope, ModelDecision, ModelLocation,
    ModelPurpose, ModelUsage, ToolStatus, TraceEvent, TraceEventKind, TraceLog,
};
use kitx_agent_session::{
    kinds, AppendRequest, Clock, CreateSessionRequest, ManualClock, SessionError, SessionStore,
    SessionStoreConfig, REDACTED, SESSION_META_FILE, TRANSCRIPT_FILE,
};
use kitx_node::session_bridge::{
    load_session_context_window, record_agent_run_to_session, AgentSessionRecorder,
};
use kitx_standard::json::{parse_json, JsonValue};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "kitx-node-session-bridge-{tag}-{}-{nanos}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn open_store(dir: &TempDir, clock: Arc<ManualClock>) -> SessionStore {
    let clock: Arc<dyn Clock> = clock;
    let config = SessionStoreConfig::default().with_clock(clock);
    SessionStore::open_with_config(dir.path().join("sessions"), config).expect("open store")
}

fn json(text: &str) -> JsonValue {
    parse_json(text).expect("valid json fixture")
}

fn sample_run_events() -> Vec<TraceEvent> {
    let mut action = ActionRequest::new(ActionClass::SideEffectTool, "调用图像处理工具");
    action.input = Some(json(
        r#"{"apiKey":"tool-input-api-key-value","headers":{"Authorization":"Bearer tool-input-authorization-value"}}"#,
    ));
    vec![
        TraceEvent {
            at_ms: 1_000,
            step: 0,
            kind: TraceEventKind::GoalAccepted {
                goal_id: "goal-1".to_string(),
                goal_summary: "把照片做成水彩画".to_string(),
                principal: json(r#"{"kind":"user","id":"u-1"}"#),
            },
        },
        TraceEvent {
            at_ms: 1_001,
            step: 1,
            kind: TraceEventKind::ModelTurn {
                purpose: ModelPurpose::Plan,
                location: ModelLocation::new("gateway-local", "node-a", "scripted-model", true),
                decision: ModelDecision::CallTool {
                    capability: "kitx.image.resize".to_string(),
                    major: 1,
                    input: json(
                        r#"{"prompt":"watercolor","apiKey":"model-decision-api-key-value"}"#,
                    ),
                    reason: "需要调用图像缩放能力".to_string(),
                },
                usage: ModelUsage {
                    input_tokens: 12,
                    output_tokens: 8,
                    cost_units: 1,
                },
            },
        },
        TraceEvent {
            at_ms: 1_002,
            step: 1,
            kind: TraceEventKind::ToolCallStarted {
                capability: "kitx.image.resize@1".to_string(),
                input: json(
                    r#"{"prompt":"watercolor","apiKey":"tool-start-api-key-value","headers":{"Authorization":"Bearer tool-start-authorization-value"}}"#,
                ),
            },
        },
        TraceEvent {
            at_ms: 1_003,
            step: 1,
            kind: TraceEventKind::ApprovalRequested {
                request: ApprovalRequest {
                    approval_id: "apr-1".to_string(),
                    action,
                    reason: "副作用工具需要用户批准".to_string(),
                    requested_at_ms: 1_003,
                },
            },
        },
        TraceEvent {
            at_ms: 1_004,
            step: 1,
            kind: TraceEventKind::ApprovalResolved {
                approval_id: "apr-1".to_string(),
                approved: true,
                scope: Some(ApprovalScope::Once),
                reason: "用户批准一次".to_string(),
            },
        },
        TraceEvent {
            at_ms: 1_005,
            step: 1,
            kind: TraceEventKind::ToolCallFinished {
                invocation_id: "inv-1".to_string(),
                capability: "kitx.image.resize@1".to_string(),
                status: ToolStatus::Succeeded,
                output: Some(json(
                    r#"{"artifactId":"a-1","accessToken":"tool-output-access-token-value","note":"ok"}"#,
                )),
                failure: None,
                binding: None,
                evidence: None,
                duration_ms: 12,
            },
        },
        TraceEvent {
            at_ms: 1_006,
            step: 2,
            kind: TraceEventKind::RunFinished {
                status: "completed".to_string(),
                summary: "水彩画生成完成".to_string(),
                output: Some(json(
                    r#"{"result":"ok","password":"run-output-password-value"}"#,
                )),
                model_location: None,
                steps: 2,
                tool_calls: 1,
                model_calls: 1,
                cost_units: 1,
            },
        },
    ]
}

#[test]
fn agent_run_persists_redacted_transcript_and_cleanly_releases_lease() {
    let dir = TempDir::new("run-persist");
    let clock = Arc::new(ManualClock::new(10_000));
    let store = open_store(&dir, clock.clone());

    let mut recorder = AgentSessionRecorder::create(
        &store,
        CreateSessionRequest::new()
            .with_title("水彩画会话")
            .with_host_node_id("node-a"),
        "node-a",
        Some("run-1"),
        60_000,
    )
    .expect("create recorder with lease");
    let session_id = recorder.session_id().clone();
    assert_eq!(recorder.expected_revision(), 0);
    let lease_id = recorder
        .lease()
        .map(|lease| lease.lease_id.clone())
        .expect("lease present");
    assert_eq!(recorder.lease().map(|lease| lease.turn_seq), Some(1));

    let events = sample_run_events();
    let mut kinds_recorded: Vec<String> = Vec::new();
    for event in &events {
        let entry = recorder.record_event(event).expect("record event");
        kinds_recorded.push(entry.kind);
    }
    assert_eq!(
        kinds_recorded,
        vec![
            kinds::USER,
            kinds::ASSISTANT,
            kinds::TOOL_CALL,
            kinds::APPROVAL,
            kinds::APPROVAL,
            kinds::TOOL_RESULT,
            kinds::ASSISTANT,
        ]
    );
    assert_eq!(recorder.expected_revision(), events.len() as u64);

    recorder.finish().expect("finish releases lease");
    assert!(recorder.lease().is_none());
    drop(recorder);

    // 重启：重新打开 SessionStore 与写者句柄，校验 transcript / 租约 / 脱敏。
    drop(store);
    let reopened_store = open_store(&dir, clock);
    let snapshot = reopened_store
        .load_snapshot(&session_id)
        .expect("snapshot after restart");
    assert_eq!(snapshot.revision(), events.len() as u64);
    assert_eq!(snapshot.entries.len(), 7);
    assert!(snapshot.meta.active_turn_lease.is_none());
    assert_eq!(snapshot.meta.title.as_deref(), Some("水彩画会话"));
    for (index, entry) in snapshot.entries.iter().enumerate() {
        assert_eq!(entry.seq, index as u64 + 1);
        assert_eq!(
            entry
                .payload
                .lookup("sessionEventSchema")
                .and_then(JsonValue::as_str),
            Some(kitx_node::session_bridge::SESSION_EVENT_SCHEMA)
        );
    }

    let writer = reopened_store
        .open_session(&session_id)
        .expect("reopen writer after lease release");
    assert!(writer.active_turn_lease().is_none());
    assert_eq!(writer.revision(), 7);

    let transcript_path = reopened_store
        .session_dir(&session_id)
        .join(TRANSCRIPT_FILE);
    let transcript_text = fs::read_to_string(&transcript_path).expect("read transcript");
    for leaked in [
        "tool-input-api-key-value",
        "tool-input-authorization-value",
        "model-decision-api-key-value",
        "tool-start-api-key-value",
        "tool-start-authorization-value",
        "tool-output-access-token-value",
        "run-output-password-value",
    ] {
        assert!(
            !transcript_text.contains(leaked),
            "raw secret leaked to transcript: {leaked}"
        );
    }

    // 工具输入/输出原始载荷默认只保留白名单安全元字段，非白名单字段不落盘。
    let model_turn = &snapshot.entries[1];
    assert!(model_turn
        .payload
        .lookup("decision")
        .and_then(|decision| decision.lookup("input"))
        .is_none());

    let tool_started = &snapshot.entries[2];
    let tool_input = tool_started
        .payload
        .lookup("input")
        .expect("tool input summary");
    assert!(tool_input.lookup("apiKey").is_none());
    assert!(tool_input.lookup("headers").is_none());
    assert!(tool_input.lookup("prompt").is_none());

    let approval = &snapshot.entries[3];
    let approval_action_input = approval
        .payload
        .lookup("request")
        .and_then(|request| request.lookup("action"))
        .and_then(|action| action.lookup("input"));
    assert!(approval_action_input
        .map(|input| input.lookup("apiKey").is_none() && input.lookup("headers").is_none())
        .unwrap_or(false));

    let tool_finished = &snapshot.entries[5];
    let tool_output = tool_finished
        .payload
        .lookup("output")
        .expect("tool output summary");
    assert!(tool_output.lookup("accessToken").is_none());
    assert!(tool_output.lookup("artifactId").is_none());

    let run_finished = &snapshot.entries[6];
    let run_output = run_finished
        .payload
        .lookup("output")
        .expect("run output summary");
    assert!(run_output.lookup("password").is_none());
    assert!(run_output.lookup("result").is_none());

    let meta_text = fs::read_to_string(
        reopened_store
            .session_dir(&session_id)
            .join(SESSION_META_FILE),
    )
    .expect("read session.json");
    assert!(!meta_text.contains("activeTurnLease"));
    assert!(!meta_text.contains(&lease_id));

    // 只读上下文窗口：最近 max_entries 条并受 max_tokens 约束。
    let window = load_session_context_window(&reopened_store, session_id.as_str(), 3, 100_000)
        .expect("load context window");
    assert_eq!(window.entries.len(), 3);
    assert_eq!(window.included_seqs(), vec![5, 6, 7]);
    assert_eq!(window.omitted_count, 0);
    assert!(window.used_tokens > 0);
    assert!(window.used_tokens <= window.budget_tokens);
    assert!(!window.over_budget);

    let small_window = load_session_context_window(&reopened_store, session_id.as_str(), 0, 1)
        .expect("small context window");
    assert_eq!(small_window.budget_tokens, 1);
    assert!(small_window.entries.is_empty());
    assert_eq!(small_window.omitted_seqs, vec![1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(small_window.omitted_count, 7);
    assert_eq!(small_window.used_tokens, 0);
    assert!(!small_window.over_budget);
}

#[test]
fn record_agent_run_helper_persists_trace_and_releases_lease() {
    let dir = TempDir::new("helper");
    let clock = Arc::new(ManualClock::new(20_000));
    let store = open_store(&dir, clock);
    let session = store
        .create_session(CreateSessionRequest::new().with_host_node_id("node-helper"))
        .expect("create session");
    let session_id = session.id().clone();
    drop(session);

    let mut trace = TraceLog::new("trace-helper-1");
    for event in sample_run_events() {
        trace.record(event);
    }
    let report = record_agent_run_to_session(
        &store,
        &session_id,
        "node-helper",
        Some("trace-helper-1"),
        &trace,
        30_000,
    )
    .expect("record run to session");
    assert_eq!(report.session_id, session_id);
    assert_eq!(report.turn_seq, 1);
    assert_eq!(report.entries_recorded, 7);
    assert_eq!(report.revision, 7);
    assert!(!report.lease_id.is_empty());

    let snapshot = store.load_snapshot(&session_id).expect("snapshot");
    assert_eq!(snapshot.entries.len(), 7);
    assert!(snapshot.meta.active_turn_lease.is_none());
}

#[test]
fn second_writer_and_lease_preemption_are_rejected_fail_closed() {
    let dir = TempDir::new("conflict");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = open_store(&dir, clock.clone());

    let mut holder = store
        .create_session(CreateSessionRequest::new().with_host_node_id("node-a"))
        .expect("create");
    let session_id = holder.id().clone();
    let first = holder
        .acquire_turn_lease("node-a", Some("run-a"), 1_000, Some(0))
        .expect("first lease");
    holder
        .append_with_lease(
            &first.lease_id,
            0,
            kitx_agent_session::AppendRequest::new(kinds::USER, json(r#"{"text":"first turn"}"#)),
        )
        .expect("append with lease");

    // 同一会话的第二个写者句柄被单写者锁拒绝。
    let locked = match store.open_session(&session_id) {
        Ok(_) => panic!("second writer must be rejected"),
        Err(error) => error,
    };
    assert_eq!(locked.code(), "session.locked");

    // 模拟进程崩溃 / 交接：写者句柄 Drop 释放 OS 锁，但 session.json 中的未过期租约仍在。
    drop(holder);
    let mut contender = store
        .open_session(&session_id)
        .expect("reopen after lock drop");
    assert_eq!(contender.active_turn_lease(), Some(&first));
    let conflict = contender
        .acquire_turn_lease("node-b", Some("run-b"), 1_000, None)
        .expect_err("unexpired lease blocks preemption");
    assert_eq!(conflict.code(), "session.turn_lease_conflict");
    assert!(matches!(conflict, SessionError::TurnLeaseConflict { .. }));
    // 租约仍归原持有者，且错误租约不能追加。
    assert_eq!(contender.active_turn_lease(), Some(&first));
    let wrong_append = contender
        .append_with_lease(
            "lease_not_mine",
            1,
            kitx_agent_session::AppendRequest::new(kinds::USER, json(r#"{"text":"x"}"#)),
        )
        .expect_err("wrong lease append");
    assert_eq!(wrong_append.code(), "session.turn_lease_conflict");
    drop(contender);

    // AgentSessionRecorder 抢占同一未过期租约同样 fail-closed。
    let recorder_conflict =
        AgentSessionRecorder::open(&store, &session_id, "node-b", Some("run-b"), 1_000, None)
            .expect_err("recorder cannot steal active lease");
    assert_eq!(recorder_conflict.code(), "session.turn_lease_conflict");

    // 过期后跨 host 接管也被拒绝（单宿主所有权，不允许静默跨 host 接管）。
    clock.advance(1_000);
    let cross_host =
        AgentSessionRecorder::open(&store, &session_id, "node-b", Some("run-b"), 1_000, Some(1))
            .expect_err("cross-host takeover after expiry must be rejected");
    assert_eq!(cross_host.code(), "session.turn_lease_conflict");

    // 同一 host 的新持有者接管并递增 turn_seq。
    let mut recorder =
        AgentSessionRecorder::open(&store, &session_id, "node-a", Some("run-b"), 1_000, Some(1))
            .expect("same-host takeover expired lease");
    let lease = recorder.lease().expect("new lease");
    assert_eq!(lease.turn_seq, 2);
    assert_eq!(lease.owner_host_node_id, "node-a");
    let entry = recorder
        .record_event(&TraceEvent {
            at_ms: 2_000,
            step: 1,
            kind: TraceEventKind::RunFinished {
                status: "completed".to_string(),
                summary: "接管完成".to_string(),
                output: None,
                model_location: None,
                steps: 1,
                tool_calls: 0,
                model_calls: 1,
                cost_units: 0,
            },
        })
        .expect("record after takeover");
    assert_eq!(entry.seq, 2);
    recorder.finish().expect("finish new lease");
    assert!(store
        .load_snapshot(&session_id)
        .expect("final snapshot")
        .meta
        .active_turn_lease
        .is_none());
}

#[test]
fn free_text_secrets_are_redacted_for_all_recorder_writes() {
    let dir = TempDir::new("free-text-redaction");
    let clock = Arc::new(ManualClock::new(40_000));
    let store = open_store(&dir, clock);
    let mut recorder = AgentSessionRecorder::create(
        &store,
        CreateSessionRequest::new().with_host_node_id("node-a"),
        "node-a",
        Some("run-secret"),
        60_000,
    )
    .expect("create recorder");
    let session_id = recorder.session_id().clone();

    let closed = [
        "Bearer tok_live_0123456789abcdef",
        "sk-proj-abcDEF1234567890_xyz",
        "password: hunter2pass",
        "token=resetToken98765",
        "secret: topsecretvalue",
        "api_key: sk_live_apikey998877",
        "PASSWORD = upperSecret9000",
        "API-KEY=anotherApiKeyValue",
    ];
    let free_text = closed.join(" and ");
    let payload = JsonValue::Object(vec![
        ("note".to_string(), JsonValue::String(free_text.clone())),
        (
            "goal".to_string(),
            JsonValue::String("Bearer goalBearerToken123456789".to_string()),
        ),
        (
            "reason".to_string(),
            JsonValue::String("password: reasonPassword7788".to_string()),
        ),
    ]);
    recorder
        .append(AppendRequest::new(kinds::NOTE, payload))
        .expect("append note through redaction pipeline");

    // 工具输入原始载荷：只保留白名单安全元字段，值级遮密 + 长度封顶；原始大载荷省略。
    let huge_blob = "A".repeat(10_000);
    let tool_input = JsonValue::Object(vec![
        (
            "capability".to_string(),
            JsonValue::String("kitx.demo.tool@1".to_string()),
        ),
        (
            "summary".to_string(),
            JsonValue::String(format!(
                "tool says password: toolPassword4455 {}",
                huge_blob
            )),
        ),
        ("succeeded".to_string(), JsonValue::Bool(true)),
        ("code".to_string(), JsonValue::String("ok".to_string())),
        (
            "apiKey".to_string(),
            JsonValue::String("sk-proj-rawToolApiKey123456".to_string()),
        ),
        ("blob".to_string(), JsonValue::String(huge_blob.clone())),
    ]);
    recorder
        .record_event(&TraceEvent {
            at_ms: 40_001,
            step: 1,
            kind: TraceEventKind::ToolCallStarted {
                capability: "kitx.demo.tool@1".to_string(),
                input: tool_input,
            },
        })
        .expect("record tool call started");

    recorder
        .record_event(&TraceEvent {
            at_ms: 40_002,
            step: 1,
            kind: TraceEventKind::RunFinished {
                status: "completed".to_string(),
                summary: "done Bearer runBearerToken55667788".to_string(),
                output: Some(JsonValue::Object(vec![
                    ("succeeded".to_string(), JsonValue::Bool(true)),
                    (
                        "summary".to_string(),
                        JsonValue::String("token=runOutputToken123".to_string()),
                    ),
                    (
                        "rawSecret".to_string(),
                        JsonValue::String("sk-proj-runOutputSecret12345".to_string()),
                    ),
                ])),
                model_location: None,
                steps: 1,
                tool_calls: 1,
                model_calls: 1,
                cost_units: 0,
            },
        })
        .expect("record run finished");

    recorder.finish().expect("finish");

    let snapshot = store.load_snapshot(&session_id).expect("snapshot");
    let transcript_path = store.session_dir(&session_id).join(TRANSCRIPT_FILE);
    let transcript_text = fs::read_to_string(&transcript_path).expect("read transcript");

    for leaked in [
        "tok_live_0123456789abcdef",
        "sk-proj-abcDEF1234567890_xyz",
        "hunter2pass",
        "resetToken98765",
        "topsecretvalue",
        "sk_live_apikey998877",
        "upperSecret9000",
        "anotherApiKeyValue",
        "goalBearerToken123456789",
        "reasonPassword7788",
        "toolPassword4455",
        "sk-proj-rawToolApiKey123456",
        "runBearerToken55667788",
        "runOutputToken123",
        "sk-proj-runOutputSecret12345",
    ] {
        assert!(
            !transcript_text.contains(leaked),
            "raw secret leaked to transcript: {leaked}"
        );
    }
    assert!(transcript_text.contains(REDACTED));
    assert!(!transcript_text.contains(&huge_blob));

    let note_entry = &snapshot.entries[0];
    for field in ["note", "goal", "reason"] {
        let value = note_entry
            .payload
            .lookup(field)
            .and_then(JsonValue::as_str)
            .expect("redacted text field present");
        assert!(
            value.contains(REDACTED),
            "field {field} should be redacted: {value}"
        );
    }

    let tool_entry = &snapshot.entries[1];
    let stored_input = tool_entry
        .payload
        .lookup("input")
        .expect("tool input summary present");
    assert_eq!(
        stored_input
            .lookup("capability")
            .and_then(JsonValue::as_str),
        Some("kitx.demo.tool@1")
    );
    assert_eq!(
        stored_input
            .lookup("succeeded")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        stored_input.lookup("code").and_then(JsonValue::as_str),
        Some("ok")
    );
    assert!(stored_input.lookup("apiKey").is_none());
    assert!(stored_input.lookup("blob").is_none());
    let summary = stored_input
        .lookup("summary")
        .and_then(JsonValue::as_str)
        .expect("summary kept");
    assert!(summary.contains(REDACTED));
    assert!(
        summary.chars().count() <= 560,
        "summary should be length capped, got {} chars",
        summary.chars().count()
    );

    let run_entry = &snapshot.entries[2];
    assert!(run_entry
        .payload
        .lookup("summary")
        .and_then(JsonValue::as_str)
        .map(|summary| summary.contains(REDACTED))
        .unwrap_or(false));
    let run_output = run_entry
        .payload
        .lookup("output")
        .expect("run output summary present");
    assert_eq!(
        run_output.lookup("succeeded").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(run_output
        .lookup("summary")
        .and_then(JsonValue::as_str)
        .map(|summary| summary.contains(REDACTED))
        .unwrap_or(false));
    assert!(run_output.lookup("rawSecret").is_none());
}

#[test]
fn recorder_drop_without_finish_releases_turn_lease() {
    let dir = TempDir::new("drop-release");
    let clock = Arc::new(ManualClock::new(50_000));
    let store = open_store(&dir, clock);
    let mut recorder = AgentSessionRecorder::create(
        &store,
        CreateSessionRequest::new().with_host_node_id("node-drop"),
        "node-drop",
        Some("run-drop"),
        60_000,
    )
    .expect("create recorder");
    let session_id = recorder.session_id().clone();
    let lease_id = recorder
        .lease()
        .map(|lease| lease.lease_id.clone())
        .expect("lease present");
    recorder
        .record_event(&TraceEvent {
            at_ms: 50_001,
            step: 1,
            kind: TraceEventKind::Observation {
                summary: "没有调用 finish".to_string(),
                succeeded: true,
            },
        })
        .expect("record event");

    // 不调用 finish()，直接 Drop。
    drop(recorder);

    let snapshot = store
        .load_snapshot(&session_id)
        .expect("snapshot after drop");
    assert!(snapshot.meta.active_turn_lease.is_none());
    let meta_text = fs::read_to_string(store.session_dir(&session_id).join(SESSION_META_FILE))
        .expect("read session.json");
    assert!(!meta_text.contains("activeTurnLease"));
    assert!(!meta_text.contains(&lease_id));

    let mut reopened = store.open_session(&session_id).expect("reopen after drop");
    assert!(reopened.active_turn_lease().is_none());
    assert_eq!(reopened.revision(), 1);
    let next_lease = reopened
        .acquire_turn_lease("node-drop", Some("run-next"), 60_000, Some(1))
        .expect("acquire after drop release");
    assert_eq!(next_lease.turn_seq, 2);
}

#[test]
fn context_window_truncates_by_whole_groups_and_respects_budget() {
    let dir = TempDir::new("context-groups");
    let clock = Arc::new(ManualClock::new(60_000));
    let store = open_store(&dir, clock);
    let mut recorder = AgentSessionRecorder::create(
        &store,
        CreateSessionRequest::new().with_host_node_id("node-g"),
        "node-g",
        Some("run-g"),
        60_000,
    )
    .expect("create recorder");
    let session_id = recorder.session_id().clone();

    let entries = [
        (Some("g0"), 5u32),
        (Some("g1"), 10u32),
        (Some("g1"), 10u32),
        (Some("g1"), 10u32),
        (None, 10u32),
    ];
    for (index, (group, tokens)) in entries.iter().enumerate() {
        let mut request = AppendRequest::new(
            kinds::USER,
            json(&format!(r#"{{"text":"entry-{}"}}"#, index + 1)),
        )
        .with_token_estimate(*tokens);
        if let Some(group) = group {
            request = request.with_group(*group);
        }
        recorder.append(request).expect("append grouped entry");
    }
    recorder.finish().expect("finish");

    // max_entries = 2 落在 g1 组中间时向前补全整组，且不拆散同一 group。
    let window = load_session_context_window(&store, session_id.as_str(), 2, 100)
        .expect("load group window");
    assert_eq!(window.included_seqs(), vec![2, 3, 4, 5]);
    assert!(window.omitted_seqs.is_empty());
    assert_eq!(window.omitted_count, 0);
    assert_eq!(window.used_tokens, 40);
    assert_eq!(window.budget_tokens, 100);
    assert!(!window.over_budget);

    // 预算只能容纳最新一条（10）时，g1 整组（30）放不下，不能拆开取部分 g1 条目。
    let tight = load_session_context_window(&store, session_id.as_str(), 2, 25)
        .expect("load tight group window");
    assert_eq!(tight.included_seqs(), vec![5]);
    assert_eq!(tight.omitted_seqs, vec![2, 3, 4]);
    assert_eq!(tight.omitted_count, 3);
    assert_eq!(tight.used_tokens, 10);
    assert_eq!(tight.budget_tokens, 25);
    assert!(!tight.over_budget);
}
