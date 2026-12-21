//! round39/40 P1 follow-up：Console approval 的真实 stdio NDJSON 往返 e2e。
//!
//! 不是直调 Node 方法：测试用内存全双工 pipe 把真正的 kitx_node::server::serve_stdio_io
//! 跑在服务器线程里，所有操作经 JSON NDJSON 帧（protocol/id/method/params）发送；
//! 响应逐条断言 protocol=1、id 匹配、ControlResult/ErrorFrame 信封。
//! wiring 仍由真实 build_assembled 提供（RecorderRegistry + dispatcher + AgentRunHost 等）。

use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_cli::assembly::{build_assembled, HeadlessOptions};
use kitx_governance::{Authorizer, GrantStore, IsolatedIdentity, Principal as GovernancePrincipal};
use kitx_node::server::serve_stdio_io;
use kitx_node::{wire, Node, NodeError};
use kitx_standard::json::{parse_json, to_json_string, JsonValue};

const SYSTEM_INFO: &str = "kitx.system.info";
const SYSTEM_INFO_PATTERN: &str = "kitx.system.info@1";

// round24 WP-A：inline workflow fixture（经 stdio NDJSON 直接传 JSON 对象）。
const SYSTEM_INFO_WORKFLOW_JSON: &str = include_str!("fixtures/system-info-workflow.json");
const SCENARIO_WALLPAPER_WORKFLOW_JSON: &str =
    include_str!("fixtures/scenario-wallpaper-workflow.json");
// round27：同一 scenario，但 wallpaper gate 带 retry → workflow_scope 不可派生单卡授权（not eligible）。
const SCENARIO_WALLPAPER_WORKFLOW_RETRY_JSON: &str =
    include_str!("fixtures/scenario-wallpaper-workflow-retry.json");

const ONE_CALL_SCRIPT: &str = r#"[
  {"kind":"search_capabilities","query":"system info 系统信息","reason":"find system info"},
  {"kind":"call_tool","capability":"kitx.system.info","major":1,
   "input":{"includeProcess":true},
   "reason":"stdio approval e2e"},
  {"kind":"finish","summary":"stdio approval e2e done","result":{"ok":true}}
]"#;

const CALL_TWICE_SCRIPT: &str = r#"[
  {"kind":"search_capabilities","query":"system info 系统信息","reason":"find system info"},
  {"kind":"call_tool","capability":"kitx.system.info","major":1,
   "input":{"includeProcess":true},
   "reason":"stdio approval e2e first attempt"},
  {"kind":"call_tool","capability":"kitx.system.info","major":1,
   "input":{"includeProcess":true},
   "reason":"stdio approval e2e second attempt (remembered denial)"},
  {"kind":"finish","summary":"should not execute","result":{"ok":false}}
]"#;

// ---------- 内存全双工 pipe，让真实 serve_stdio_io 跑在内存流上 ----------

struct ChannelReader {
    rx: Receiver<Vec<u8>>,
    pending: Cursor<Vec<u8>>,
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let read = self.pending.read(buf)?;
            if read > 0 {
                return Ok(read);
            }
            match self.rx.recv() {
                Ok(chunk) => self.pending = Cursor::new(chunk),
                Err(_) => return Ok(0), // 发送端关闭 = EOF
            }
        }
    }
}

struct ChannelWriter {
    tx: Sender<Vec<u8>>,
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tx
            .send(buf.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "stdio e2e reader closed"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct StdioServer {
    input: Option<Sender<Vec<u8>>>,
    from_server: Receiver<Vec<u8>>,
    buffered: Vec<u8>,
    next_id: u64,
    thread: Option<JoinHandle<Result<(), NodeError>>>,
}

impl StdioServer {
    fn start(node: Node) -> Self {
        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();
        let (output_tx, output_rx) = mpsc::channel::<Vec<u8>>();
        let reader = ChannelReader {
            rx: input_rx,
            pending: Cursor::new(Vec::new()),
        };
        let writer = ChannelWriter { tx: output_tx };
        let thread = thread::Builder::new()
            .name("kitx-console-stdio-e2e-server".to_string())
            .spawn(move || serve_stdio_io(node, reader, writer))
            .expect("spawn stdio server thread");

        let mut server = Self {
            input: Some(input_tx),
            from_server: output_rx,
            buffered: Vec::new(),
            next_id: 0,
            thread: Some(thread),
        };
        let ready = server.next_frame();
        assert_eq!(
            ready.lookup("protocol").and_then(JsonValue::as_integer),
            Some(1),
            "ready frame protocol: {ready:?}"
        );
        assert_eq!(
            ready.lookup("event").and_then(JsonValue::as_str),
            Some("ready"),
            "first server frame must be ready: {ready:?}"
        );
        server
    }

    fn next_frame(&mut self) -> JsonValue {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(position) = self.buffered.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.buffered.drain(..=position).collect();
                let text = std::str::from_utf8(&line).expect("server stdout must be UTF-8");
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                return parse_json(trimmed)
                    .unwrap_or_else(|error| panic!("server stdout not JSON: {error}: {trimmed}"));
            }
            let now = Instant::now();
            if now >= deadline {
                panic!("timeout waiting for a stdio response line");
            }
            match self.from_server.recv_timeout(deadline - now) {
                Ok(chunk) => self.buffered.extend_from_slice(&chunk),
                Err(RecvTimeoutError::Timeout) => {
                    panic!("timeout waiting for a stdio response line")
                }
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("stdio server closed stdout before sending a response")
                }
            }
        }
    }

    fn send_line(&mut self, line: &str) {
        let sender = self.input.as_ref().expect("stdio input is still open");
        sender
            .send(line.as_bytes().to_vec())
            .expect("send NDJSON line to server");
    }

    /// 发送一帧真实请求，按 id 等对应响应；同时检查 protocol=1 与 id 匹配。
    fn request_raw(&mut self, method: &str, params: Option<JsonValue>) -> JsonValue {
        self.next_id += 1;
        let id = format!("stdio-e2e-{}", self.next_id);
        let mut pairs: Vec<(&str, JsonValue)> = vec![
            ("protocol", wire::number(1)),
            ("id", wire::string(&id)),
            ("method", wire::string(method)),
        ];
        if let Some(params) = params {
            pairs.push(("params", params));
        }
        let mut line = to_json_string(&wire::object(pairs));
        line.push('\n');
        self.send_line(&line);

        let frame = self.next_frame();
        assert_eq!(
            frame.lookup("protocol").and_then(JsonValue::as_integer),
            Some(1),
            "response must be protocol 1: {frame:?}"
        );
        assert_eq!(
            frame.lookup("id").and_then(JsonValue::as_str),
            Some(id.as_str()),
            "response id must match request id (no event/no out-of-order here): {frame:?}"
        );
        frame
    }

    fn request_ok(&mut self, method: &str, params: Option<JsonValue>) -> JsonValue {
        let frame = self.request_raw(method, params);
        assert!(
            frame.lookup("error").is_none(),
            "unexpected ErrorFrame for {method}: {frame:?}"
        );
        frame
            .lookup("result")
            .cloned()
            .unwrap_or_else(|| panic!("expected ControlResult.result for {method}: {frame:?}"))
    }

    fn request_error(&mut self, method: &str, params: Option<JsonValue>) -> JsonValue {
        let frame = self.request_raw(method, params);
        assert!(
            frame.lookup("result").is_none(),
            "expected ErrorFrame (no result) for {method}: {frame:?}"
        );
        frame
            .lookup("error")
            .cloned()
            .unwrap_or_else(|| panic!("expected ErrorFrame.error for {method}: {frame:?}"))
    }

    /// 等待服务器线程自然结束（read EOF / frame_too_large 后的 shutdown 收尾）。
    fn wait_closed(&mut self) {
        let Some(handle) = self.thread.take() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !handle.is_finished() {
            if Instant::now() >= deadline {
                panic!("stdio server did not close within timeout");
            }
            thread::sleep(Duration::from_millis(20));
        }
        handle
            .join()
            .expect("stdio server thread panicked")
            .expect("serve_stdio_io returned Err");
        self.input.take();
    }

    fn shutdown(&mut self) {
        if self.thread.is_none() {
            return;
        }
        let frame = self.request_raw("shutdown", None);
        assert!(
            frame.lookup("error").is_none(),
            "shutdown ErrorFrame: {frame:?}"
        );
        assert_eq!(
            frame
                .lookup("result")
                .and_then(|result| result.lookup("shuttingDown"))
                .and_then(JsonValue::as_bool),
            Some(true),
            "shutdown ControlResult: {frame:?}"
        );
        let handle = self.thread.take().expect("server thread handle");
        handle
            .join()
            .expect("stdio server thread panicked")
            .expect("serve_stdio_io returned Err");
        self.input.take();
    }
}

impl Drop for StdioServer {
    fn drop(&mut self) {
        // EOF: drop the input sender; server loop breaks, calls node.shutdown (cancels pending).
        self.input.take();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

// ---------- 真实 build_assembled wiring 的 harness ----------

struct World {
    node: Option<Node>,
    governance: Arc<Authorizer>,
    store: Arc<GrantStore>,
    identity: GovernancePrincipal,
    state_dir: PathBuf,
}

impl Drop for World {
    fn drop(&mut self) {
        if let Some(node) = self.node.take() {
            let _ = node.shutdown(Duration::from_millis(500));
        }
        let _ = fs::remove_dir_all(&self.state_dir);
    }
}

fn assembly_world(label: &str) -> World {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let state_dir = std::env::temp_dir().join(format!(
        "kitx-cli-console-stdio-e2e-{}-{label}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&state_dir).expect("create isolated state dir");

    let mut options = HeadlessOptions::default();
    options.identity = Some(label.to_string());
    options.grant_patterns = vec!["none".to_string()];
    options.state_dir = Some(state_dir.clone());

    let assembled = build_assembled(&options).expect("build_assembled (real Console wiring)");
    let governance = Arc::clone(&assembled.governance);
    let store = Arc::clone(governance.store());
    let identity = IsolatedIdentity::new(label).principal().clone();
    let mut node = assembled.node;
    node.start().expect("start assembled node");
    World {
        node: Some(node),
        governance,
        store,
        identity,
        state_dir,
    }
}

/// round24 WP-A：显式 dev-test identity（隔离身份；wildcard capability Grant）用于 workflow 运行成功例。
/// 这不是生产授权成功；u-local 没 Grant 仍会 fail closed（另见文档/负例）。
/// with_scenario_providers=true 时才显式注册 testOnly 场景 Provider，并加 --grant-resource media:image/* 测试身份资源 Grant。
fn workflow_dev_world(label: &str, with_scenario_providers: bool) -> World {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let state_dir = std::env::temp_dir().join(format!(
        "kitx-cli-console-workflow-stdio-e2e-{}-{label}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&state_dir).expect("create isolated state dir");

    let mut options = HeadlessOptions::default();
    options.identity = Some(label.to_string());
    // 空 grant_patterns → 隔离测试身份默认 wildcard Grant（dev-test identity）；绝不用于生产。
    options.with_scenario_providers = with_scenario_providers;
    if with_scenario_providers {
        options.grant_resources = vec!["media:image/*".to_string()];
    }
    options.state_dir = Some(state_dir.clone());

    let assembled = build_assembled(&options).expect("build_assembled (real Console wiring)");
    let governance = Arc::clone(&assembled.governance);
    let store = Arc::clone(governance.store());
    let identity = IsolatedIdentity::new(label).principal().clone();
    let mut node = assembled.node;
    node.start().expect("start assembled node");
    World {
        node: Some(node),
        governance,
        store,
        identity,
        state_dir,
    }
}

/// round27：production 默认身份 u-local（不设 --identity；无测试 identity wildcard / grant_resource），
/// 但显式 opt-in scenario testOnly Provider。GrantStore 初始为空：workflow plan/card 授权必须显式发生。
fn workflow_production_world(label: &str) -> World {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let state_dir = std::env::temp_dir().join(format!(
        "kitx-cli-console-workflow-production-stdio-e2e-{}-{label}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&state_dir).expect("create isolated state dir");

    let mut options = HeadlessOptions::default();
    // 不设置 identity/grant_patterns/grant_resources：默认 u-local，initial GrantStore 空。
    options.with_scenario_providers = true;
    options.state_dir = Some(state_dir.clone());

    let assembled = build_assembled(&options).expect("build_assembled (production u-local wiring)");
    let governance = Arc::clone(&assembled.governance);
    let store = Arc::clone(governance.store());
    let identity = GovernancePrincipal::local_user("u-local");
    let mut node = assembled.node;
    node.start().expect("start assembled node");
    World {
        node: Some(node),
        governance,
        store,
        identity,
        state_dir,
    }
}

fn workflow_plan_digest(validation: &JsonValue) -> String {
    validation
        .lookup("authorizationPlan")
        .and_then(|plan| plan.lookup("planDigest"))
        .and_then(JsonValue::as_str)
        .expect("workflow.validate authorizationPlan.planDigest")
        .to_string()
}

fn find_grant<'a>(grants: &'a [JsonValue], grant_id: &str) -> &'a JsonValue {
    grants
        .iter()
        .find(|grant| grant.lookup("grantId").and_then(JsonValue::as_str) == Some(grant_id))
        .unwrap_or_else(|| panic!("grant {grant_id} in grants.list: {grants:?}"))
}

fn grants_list_stdio(server: &mut StdioServer) -> Vec<JsonValue> {
    server
        .request_ok("grants.list", None)
        .lookup("grants")
        .and_then(JsonValue::as_array)
        .cloned()
        .expect("grants.list grants array")
}

fn start_stdio_server(world: &mut World) -> StdioServer {
    let node = world
        .node
        .take()
        .expect("world node (started, not yet served)");
    StdioServer::start(node)
}

fn script(source: &str) -> JsonValue {
    parse_json(source).expect("script is valid JSON array")
}

fn run_start_stdio(server: &mut StdioServer, trace_id: &str, source: &str) -> String {
    let started = server.request_ok(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("agent")),
            ("goal", wire::string("stdio approval e2e")),
            ("traceId", wire::string(trace_id)),
            ("script", script(source)),
        ])),
    );
    assert_eq!(
        started.lookup("status").and_then(JsonValue::as_str),
        Some("running"),
        "run.start ControlResult: {started:?}"
    );
    started
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .expect("run.start result.runId")
        .to_string()
}

fn approvals_list_stdio(server: &mut StdioServer, run_id: &str, status: Option<&str>) -> JsonValue {
    let mut pairs: Vec<(&str, JsonValue)> = vec![
        ("runId", wire::string(run_id)),
        ("limit", wire::number(50)),
        ("offset", wire::number(0)),
    ];
    if let Some(status) = status {
        pairs.push(("status", wire::string(status)));
    }
    server.request_ok("approvals.list", Some(wire::object(pairs)))
}

fn wait_for_pending_stdio(server: &mut StdioServer, run_id: &str) -> JsonValue {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let page = approvals_list_stdio(server, run_id, None);
        if let Some(card) = page
            .lookup("approvals")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .cloned()
        {
            return card;
        }
        let status = server.request_ok(
            "run.status",
            Some(wire::object(vec![("runId", wire::string(run_id))])),
        );
        let state = status
            .lookup("status")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown");
        if state != "running" {
            panic!("run {run_id} ended as {state} before pending approval: {status:?}");
        }
        if Instant::now() >= deadline {
            panic!("timeout waiting for pending approval via stdio: {page:?}");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_terminal_stdio(server: &mut StdioServer, run_id: &str) -> JsonValue {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let status = server.request_ok(
            "run.status",
            Some(wire::object(vec![("runId", wire::string(run_id))])),
        );
        let state = status
            .lookup("status")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown");
        let exit_code = status.lookup("exitCode").and_then(JsonValue::as_integer);
        if state != "running" || exit_code.is_some() {
            return status;
        }
        if Instant::now() >= deadline {
            panic!("timeout waiting for run terminal via stdio: {status:?}");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn find_approval<'a>(items: &'a [JsonValue], approval_id: &str) -> &'a JsonValue {
    items
        .iter()
        .find(|item| item.lookup("approvalId").and_then(JsonValue::as_str) == Some(approval_id))
        .expect("approvalId in approvals.list")
}

fn audit_records_for_system_info_via_stdio(server: &mut StdioServer) -> Vec<JsonValue> {
    let audit = server.request_ok(
        "audit.list",
        Some(wire::object(vec![
            ("limit", wire::number(200)),
            ("offset", wire::number(0)),
        ])),
    );
    audit
        .lookup("records")
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|record| {
            record.lookup("capability").and_then(JsonValue::as_str) == Some(SYSTEM_INFO)
        })
        .collect()
}

fn audit_records_for_capability_via_stdio(
    server: &mut StdioServer,
    capability: &str,
) -> Vec<JsonValue> {
    let audit = server.request_ok(
        "audit.list",
        Some(wire::object(vec![
            ("limit", wire::number(200)),
            ("offset", wire::number(0)),
        ])),
    );
    audit
        .lookup("records")
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|record| {
            record.lookup("capability").and_then(JsonValue::as_str) == Some(capability)
        })
        .collect()
}

#[test]
fn stdio_ndjson_approval_success_executes_tool() {
    let mut world = assembly_world("stdio-approval-success");
    let mut server = start_stdio_server(&mut world);

    // ping 证明服务器循环响应真实 NDJSON ControlResult 帧。
    let pong = server.request_ok("ping", None);
    assert_eq!(pong.lookup("pong").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(
        pong.lookup("state").and_then(JsonValue::as_str),
        Some("ready")
    );

    let trace_id = "trace-stdio-approval-success";
    let run_id = run_start_stdio(&mut server, trace_id, ONE_CALL_SCRIPT);
    assert!(run_id.starts_with("run-"));

    let card = wait_for_pending_stdio(&mut server, &run_id);
    let approval_id = card
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("approvalId")
        .to_string();
    assert!(approval_id.starts_with("apr-"), "approvalId: {approval_id}");
    assert_eq!(
        card.lookup("requestId").and_then(JsonValue::as_str),
        Some(approval_id.as_str())
    );
    assert_eq!(
        card.lookup("runId").and_then(JsonValue::as_str),
        Some(run_id.as_str())
    );
    assert_eq!(
        card.lookup("status").and_then(JsonValue::as_str),
        Some("pending")
    );
    let digest = card
        .lookup("cardDigest")
        .and_then(JsonValue::as_str)
        .expect("cardDigest")
        .to_string();
    assert!(digest.starts_with("sha256:"), "cardDigest: {digest}");

    // 卡面脱敏：无 input / action.input / includeProcess 原文（input 是 closed schema 的合法字段，
    // 会进 inputDigest，但绝不能以原文出现在响应中）。
    let card_text = to_json_string(&card);
    assert!(card.lookup("input").is_none());
    assert!(card
        .lookup("action")
        .and_then(|action| action.lookup("input"))
        .is_none());
    assert!(
        !card_text.contains("\"input\":"),
        "approval response leaked raw input: {card_text}"
    );
    assert!(
        !card_text.contains("includeProcess"),
        "approval response leaked input field name/value: {card_text}"
    );

    // 关键：worker 在等审批时，stdio 主循环仍能处理 ping（非阻塞）。
    let still_pong = server.request_ok("ping", None);
    assert_eq!(
        still_pong.lookup("pong").and_then(JsonValue::as_bool),
        Some(true)
    );

    // authorizationScope 是 server 派生只读 hint（不入 digest）；形状来自 pending card。
    let scope = card
        .lookup("authorizationScope")
        .expect("pending eligible tool card authorizationScope hint");
    assert_eq!(
        scope.lookup("eligible").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        scope
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .and_then(JsonValue::as_str),
        Some(SYSTEM_INFO_PATTERN)
    );
    assert_eq!(
        scope.lookup("maxCalls").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        scope
            .lookup("resources")
            .and_then(JsonValue::as_array)
            .map(|items| items.len()),
        Some(0)
    );

    // 真实 NDJSON run.authorize：严格三字段 params → ControlResult 窄 Grant 摘要。
    let authorize_params = || {
        wire::object(vec![
            ("runId", wire::string(&run_id)),
            ("approvalId", wire::string(&approval_id)),
            ("expectedCardDigest", wire::string(&digest)),
        ])
    };
    let authorized = server.request_ok("run.authorize", Some(authorize_params()));
    assert_eq!(
        authorized.lookup("runId").and_then(JsonValue::as_str),
        Some(run_id.as_str())
    );
    assert_eq!(
        authorized.lookup("approvalId").and_then(JsonValue::as_str),
        Some(approval_id.as_str())
    );
    let grant_id = authorized
        .lookup("grantId")
        .and_then(JsonValue::as_str)
        .expect("run.authorize grantId")
        .to_string();
    assert!(grant_id.starts_with("grant-"), "grantId: {grant_id}");
    assert_eq!(
        authorized.lookup("reused").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        authorized
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .and_then(JsonValue::as_str),
        Some(SYSTEM_INFO_PATTERN)
    );
    assert_eq!(
        authorized
            .lookup("resources")
            .and_then(JsonValue::as_array)
            .map(|items| items.len()),
        Some(0)
    );
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("maxCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("requireApproval"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("expiresAtMs"))
            .and_then(JsonValue::as_integer),
        card.lookup("expiresAtMs").and_then(JsonValue::as_integer)
    );
    assert_eq!(
        authorized
            .lookup("issuer")
            .and_then(|issuer| issuer.lookup("id"))
            .and_then(JsonValue::as_str),
        Some(world.identity.id.as_str())
    );
    assert_eq!(
        authorized
            .lookup("subject")
            .and_then(|subject| subject.lookup("kind"))
            .and_then(JsonValue::as_str),
        Some("agent_session")
    );
    assert_eq!(
        authorized
            .lookup("subject")
            .and_then(|subject| subject.lookup("id"))
            .and_then(JsonValue::as_str),
        Some(run_id.as_str())
    );
    assert_eq!(
        authorized
            .lookup("subject")
            .and_then(|subject| subject.lookup("onBehalfOf"))
            .and_then(|parent| parent.lookup("id"))
            .and_then(JsonValue::as_str),
        Some(world.identity.id.as_str())
    );

    // 同 pending card + digest 的 run.authorize 幂等：reused=true、同 grantId。
    let authorized_again = server.request_ok("run.authorize", Some(authorize_params()));
    assert_eq!(
        authorized_again
            .lookup("reused")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        authorized_again
            .lookup("grantId")
            .and_then(JsonValue::as_str),
        Some(grant_id.as_str())
    );
    // grants.list 真实帧显示该窄 grant：maxCalls1 / requireApproval / usage0 / 未撤销。
    let grants_after_authorize = server.request_ok("grants.list", None);
    let grants = grants_after_authorize
        .lookup("grants")
        .and_then(JsonValue::as_array)
        .expect("grants array");
    assert_eq!(grants.len(), 1, "one run-bound Grant after run.authorize");
    let grant_view = grants
        .iter()
        .find(|grant| {
            grant.lookup("grantId").and_then(JsonValue::as_str) == Some(grant_id.as_str())
        })
        .expect("grantId in grants.list");
    assert_eq!(
        grant_view
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("maxCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        grant_view
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("requireApproval"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        grant_view
            .lookup("usage")
            .and_then(|usage| usage.lookup("callsUsed"))
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(grant_view.lookup("revokedAt"), Some(&JsonValue::Null));

    let resolved = server.request_ok(
        "approvals.resolve",
        Some(wire::object(vec![
            ("approvalId", wire::string(&approval_id)),
            ("decision", wire::string("approve")),
            ("reason", wire::string("round39 stdio approval e2e")),
            ("expectedCardDigest", wire::string(&digest)),
        ])),
    );
    assert_eq!(
        resolved.lookup("status").and_then(JsonValue::as_str),
        Some("approved")
    );
    assert_eq!(
        resolved.lookup("decision").and_then(JsonValue::as_str),
        Some("approve")
    );
    assert_eq!(
        resolved.lookup("scope").and_then(JsonValue::as_str),
        Some("once")
    );
    assert_eq!(
        resolved.lookup("resolvedBy").and_then(JsonValue::as_str),
        Some("local-stdio")
    );
    assert_eq!(
        resolved
            .lookup("alreadyResolved")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let terminal = wait_for_terminal_stdio(&mut server, &run_id);
    assert_eq!(
        terminal.lookup("status").and_then(JsonValue::as_str),
        Some("completed"),
        "run.status via stdio: {terminal:?}"
    );
    assert_eq!(
        terminal.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(0),
        "exit0 means no completedWithFailures: {terminal:?}"
    );
    assert_eq!(terminal.lookup("error"), Some(&JsonValue::Null));
    assert_eq!(
        terminal
            .lookup("pendingApprovals")
            .and_then(JsonValue::as_integer),
        Some(0)
    );

    // round21：invocations.list 真实 NDJSON 帧能看到 AgentRunHost 的 kernel tool call（observer→同一 ring）。
    let invocations_response = server.request_ok(
        "invocations.list",
        Some(wire::object(vec![
            ("limit", wire::number(200)),
            ("agentRunId", wire::string(&run_id)),
        ])),
    );
    let all_invocations = invocations_response
        .lookup("invocations")
        .and_then(JsonValue::as_array)
        .expect("invocations array");
    let agent_invocations: Vec<&JsonValue> = all_invocations
        .iter()
        .filter(|entry| {
            entry.lookup("agentRunId").and_then(JsonValue::as_str) == Some(run_id.as_str())
        })
        .collect();
    assert_eq!(
        invocations_response
            .lookup("total")
            .and_then(JsonValue::as_integer),
        Some(1),
        "agentRunId filter must narrow total to this run's one invocation: {invocations_response:?}"
    );
    assert_eq!(
        agent_invocations.len(),
        1,
        "expected exactly one agent system.info invocation: {all_invocations:?}"
    );
    let agent_invocation = agent_invocations[0];
    assert_eq!(
        agent_invocation
            .lookup("capability")
            .and_then(JsonValue::as_str),
        Some(SYSTEM_INFO)
    );
    assert_eq!(
        agent_invocation
            .lookup("major")
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        agent_invocation
            .lookup("status")
            .and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert_eq!(
        agent_invocation
            .lookup("traceId")
            .and_then(JsonValue::as_str),
        Some(trace_id)
    );
    assert!(
        agent_invocation
            .lookup("startedAtUnixMs")
            .and_then(JsonValue::as_integer)
            .is_some(),
        "agent invocation must expose startedAtUnixMs: {agent_invocation:?}"
    );
    assert!(
        agent_invocation
            .lookup("timing")
            .and_then(|timing| timing.lookup("durationMs"))
            .and_then(JsonValue::as_integer)
            .is_some(),
        "agent invocation must expose timing.durationMs: {agent_invocation:?}"
    );
    let invocation_principal = agent_invocation
        .lookup("principal")
        .expect("agent invocation principal");
    assert_eq!(
        invocation_principal
            .lookup("kind")
            .and_then(JsonValue::as_str),
        Some("agent_session")
    );
    assert_eq!(
        invocation_principal
            .lookup("id")
            .and_then(JsonValue::as_str),
        Some(run_id.as_str())
    );
    assert_eq!(
        invocation_principal
            .lookup("onBehalfOf")
            .and_then(|parent| parent.lookup("id"))
            .and_then(JsonValue::as_str),
        Some(world.identity.id.as_str())
    );
    assert!(agent_invocation.lookup("errorCode").is_none());
    assert!(agent_invocation.lookup("input").is_none());
    assert!(agent_invocation.lookup("output").is_none());
    let invocation_text = to_json_string(agent_invocation);
    assert!(
        !invocation_text.contains("includeProcess"),
        "agent invocation summary must not leak input/output: {invocation_text}"
    );

    // audit.list 真实帧：system.info 的 allow 记录来自 this-run narrow grant；usage.calls_used>=1。
    let audit_records = audit_records_for_system_info_via_stdio(&mut server);
    let allowed: Vec<&JsonValue> = audit_records
        .iter()
        .filter(|record| record.lookup("decision").and_then(JsonValue::as_str) == Some("allow"))
        .collect();
    assert_eq!(allowed.len(), 1, "audit records: {audit_records:?}");
    assert_eq!(
        allowed[0].lookup("grantId").and_then(JsonValue::as_str),
        Some(grant_id.as_str())
    );
    let usage = world
        .store
        .usage(&grant_id)
        .expect("grant usage after stdio success");
    assert_eq!(
        usage.calls_used, 1,
        "maxCalls=1 run.authorize grant consumed exactly once: {usage:?}"
    );
    // terminal 自动 revoke：grants.list 仍是真实 NDJSON response，revokedAt 已设。
    let grants_after_terminal = server.request_ok("grants.list", None);
    let terminal_grant = grants_after_terminal
        .lookup("grants")
        .and_then(JsonValue::as_array)
        .and_then(|grants| {
            grants.iter().find(|grant| {
                grant.lookup("grantId").and_then(JsonValue::as_str) == Some(grant_id.as_str())
            })
        })
        .expect("grant in grants.list after run terminal");
    assert!(
        terminal_grant
            .lookup("revokedAt")
            .and_then(JsonValue::as_integer)
            .is_some(),
        "run terminal must revoke run.authorize grant: {terminal_grant:?}"
    );

    // status=all 的终态 approval 走真实 approvals.list response。
    let all_page = approvals_list_stdio(&mut server, &run_id, Some("all"));
    let all = all_page
        .lookup("approvals")
        .and_then(JsonValue::as_array)
        .expect("approvals array");
    assert_eq!(all.len(), 1);
    let view = find_approval(all, &approval_id);
    assert_eq!(
        view.lookup("status").and_then(JsonValue::as_str),
        Some("approved")
    );
    let resolution = view.lookup("resolution").expect("resolution view");
    assert_eq!(
        resolution.lookup("resolvedBy").and_then(JsonValue::as_str),
        Some("local-stdio")
    );
    assert_eq!(
        resolution.lookup("scope").and_then(JsonValue::as_str),
        Some("once")
    );
    assert_eq!(
        view.lookup("cardDigest").and_then(JsonValue::as_str),
        Some(digest.as_str())
    );
    assert_eq!(
        approvals_list_stdio(&mut server, &run_id, None)
            .lookup("total")
            .and_then(JsonValue::as_integer),
        Some(0)
    );

    // 真实 ErrorFrame（非 invoke 信封）：未知 approvalId → approval.not_found + details.reason。
    let error = server.request_error(
        "approvals.resolve",
        Some(wire::object(vec![
            ("approvalId", wire::string("apr-stdio-e2e-does-not-exist")),
            ("decision", wire::string("approve")),
        ])),
    );
    assert_eq!(
        error.lookup("code").and_then(JsonValue::as_str),
        Some("approval.not_found")
    );
    assert_eq!(
        error
            .lookup("details")
            .and_then(|details| details.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("approval.not_found")
    );

    server.shutdown();
}

#[test]
fn stdio_ndjson_deny_and_cancel_never_execute_tool() {
    for mode in ["deny", "cancel"] {
        let mut world = assembly_world(&format!("stdio-approval-{mode}"));
        let mut server = start_stdio_server(&mut world);
        let trace_id = format!("trace-stdio-approval-{mode}");
        let run_id = run_start_stdio(&mut server, &trace_id, CALL_TWICE_SCRIPT);

        let card = wait_for_pending_stdio(&mut server, &run_id);
        let approval_id = card
            .lookup("approvalId")
            .and_then(JsonValue::as_str)
            .expect("approvalId")
            .to_string();
        let digest = card
            .lookup("cardDigest")
            .and_then(JsonValue::as_str)
            .expect("cardDigest")
            .to_string();

        if mode == "deny" {
            let resolved = server.request_ok(
                "approvals.resolve",
                Some(wire::object(vec![
                    ("approvalId", wire::string(&approval_id)),
                    ("decision", wire::string("deny")),
                    ("reason", wire::string("round39 stdio deny e2e")),
                    ("expectedCardDigest", wire::string(&digest)),
                ])),
            );
            assert_eq!(
                resolved.lookup("status").and_then(JsonValue::as_str),
                Some("denied")
            );
            assert_eq!(
                resolved.lookup("decision").and_then(JsonValue::as_str),
                Some("deny")
            );
            assert_eq!(
                resolved.lookup("resolvedBy").and_then(JsonValue::as_str),
                Some("local-stdio")
            );
        } else {
            let cancelled = server.request_ok(
                "run.cancel",
                Some(wire::object(vec![("runId", wire::string(&run_id))])),
            );
            assert_eq!(
                cancelled
                    .lookup("cancelRequested")
                    .and_then(JsonValue::as_bool),
                Some(true)
            );
            assert_eq!(
                cancelled
                    .lookup("pendingApprovalsCancelled")
                    .and_then(JsonValue::as_integer),
                Some(1)
            );
        }

        let terminal = wait_for_terminal_stdio(&mut server, &run_id);
        assert_ne!(
            terminal.lookup("status").and_then(JsonValue::as_str),
            Some("completed"),
            "({mode}) run must not complete successfully: {terminal:?}"
        );
        assert_ne!(
            terminal.lookup("exitCode").and_then(JsonValue::as_integer),
            Some(0),
            "({mode}) run must not exit 0: {terminal:?}"
        );

        // 连 Deny audit 都没有：说明 deny/cancel 发生在 kernel authorize 之前，工具没有被执行尝试。
        let audit_records = audit_records_for_system_info_via_stdio(&mut server);
        assert!(
            audit_records.is_empty(),
            "({mode}) denied/cancelled approval must not reach governance: {audit_records:?}"
        );
        assert!(
            world.store.list().is_empty(),
            "({mode}) no Grant may be issued"
        );
        let invocations = server.request_ok(
            "invocations.list",
            Some(wire::object(vec![
                ("limit", wire::number(200)),
                ("agentRunId", wire::string(&run_id)),
            ])),
        );
        assert_eq!(
            invocations
                .lookup("total")
                .and_then(JsonValue::as_integer),
            Some(0),
            "({mode}) agentRunId filter must return an empty result before kernel invoke: {invocations:?}"
        );
        assert_eq!(
            invocations
                .lookup("invocations")
                .and_then(JsonValue::as_array)
                .map(|entries| entries.len()),
            Some(0),
            "({mode}) approval denied/cancelled before kernel invoke must not fabricate an agent invocation summary: {invocations:?}"
        );

        let all_page = approvals_list_stdio(&mut server, &run_id, Some("all"));
        let all = all_page
            .lookup("approvals")
            .and_then(JsonValue::as_array)
            .expect("approvals array");
        let view = find_approval(all, &approval_id);
        if mode == "deny" {
            assert_eq!(
                view.lookup("status").and_then(JsonValue::as_str),
                Some("denied")
            );
            assert_eq!(
                view.lookup("resolution")
                    .and_then(|resolution| resolution.lookup("decision"))
                    .and_then(JsonValue::as_str),
                Some("deny")
            );
        } else {
            assert_eq!(
                view.lookup("status").and_then(JsonValue::as_str),
                Some("cancelled")
            );
            assert_eq!(
                view.lookup("resolution")
                    .and_then(|resolution| resolution.lookup("reason"))
                    .and_then(JsonValue::as_str),
                Some("run_cancelled")
            );
        }
        assert_eq!(
            approvals_list_stdio(&mut server, &run_id, None)
                .lookup("total")
                .and_then(JsonValue::as_integer),
            Some(0)
        );

        server.shutdown();
    }
}

#[test]
fn stdio_oversize_input_line_returns_frame_too_large_and_closes() {
    let mut world = assembly_world("stdio-frame-too-large");
    let mut server = start_stdio_server(&mut world);

    let filler = "x".repeat(wire::MAX_FRAME_BYTES + 1);
    let huge =
        format!("{{\"protocol\":1,\"id\":\"huge\",\"method\":\"ping\",\"pad\":\"{filler}\"}}\n");
    assert!(huge.len() > wire::MAX_FRAME_BYTES);
    server.send_line(&huge);

    let frame = server.next_frame();
    assert!(
        frame.lookup("result").is_none(),
        "oversize must be an ErrorFrame, not ControlResult: {frame:?}"
    );
    let error = frame.lookup("error").expect("frame_too_large error object");
    assert_eq!(
        error.lookup("code").and_then(JsonValue::as_str),
        Some("protocol.frame_too_large")
    );
    assert_eq!(
        error.lookup("layer").and_then(JsonValue::as_str),
        Some("protocol")
    );
    // 未解析超长行，id 未知所以省略（旧路径也没有 id）。
    assert!(frame.lookup("id").is_none());

    // 读完错误后服务器必须自己结束（不再继续读余下行），不会 panic。
    server.wait_closed();
}

#[test]
fn stdio_bounded_reader_accepts_exact_boundary_and_eof_still_works() {
    let mut world = assembly_world("stdio-frame-boundary");
    let mut server = start_stdio_server(&mut world);

    // 恰好 4 MiB payload（不含 CRLF）必须被接受：证明行结束符未计入上限。
    let prefix = "{\"protocol\":1,\"id\":\"frame-boundary\",\"method\":\"ping\",\"pad\":\"";
    let suffix = "\"}";
    let pad_len = wire::MAX_FRAME_BYTES - prefix.len() - suffix.len();
    let mut boundary = String::with_capacity(wire::MAX_FRAME_BYTES + 2);
    boundary.push_str(prefix);
    boundary.extend(std::iter::repeat('a').take(pad_len));
    boundary.push_str(suffix);
    boundary.push_str("\r\n");
    assert_eq!(boundary.len(), wire::MAX_FRAME_BYTES + 2);
    server.send_line(&boundary);

    let frame = server.next_frame();
    assert_eq!(
        frame.lookup("id").and_then(JsonValue::as_str),
        Some("frame-boundary")
    );
    assert_eq!(
        frame
            .lookup("result")
            .and_then(|result| result.lookup("pong"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    // 普通小行仍工作。
    let pong = server.request_ok("ping", None);
    assert_eq!(pong.lookup("pong").and_then(JsonValue::as_bool), Some(true));

    // stdin EOF（drop input sender）仍走正常收尾：server 线程结束且 serve_stdio_io 返回 Ok。
    server.input.take();
    server.wait_closed();
}

// round24 WP-A：workflow.validate → run.start kind=workflow → steps → run.trace（真实 stdio NDJSON）。
// 用显式隔离 dev-test identity（wildcard 测试 Grant）驱动确定 system-info workflow；不是生产授权成功。
#[test]
fn stdio_workflow_system_info_validate_run_status_and_trace() {
    let mut world = workflow_dev_world("stdio-workflow-system-info", false);
    let mut server = start_stdio_server(&mut world);
    let workflow = parse_json(SYSTEM_INFO_WORKFLOW_JSON).expect("system-info workflow fixture");

    let validation = server.request_ok(
        "workflow.validate",
        Some(wire::object(vec![("workflow", workflow.clone())])),
    );
    assert_eq!(
        validation.lookup("valid").and_then(JsonValue::as_bool),
        Some(true),
        "workflow.validate: {validation:?}"
    );
    assert_eq!(
        validation.lookup("workflowId").and_then(JsonValue::as_str),
        Some("wf-cli-system-info")
    );
    assert_eq!(
        validation
            .lookup("workflowRevision")
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        validation
            .lookup("errorCount")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(
        validation.lookup("runnable").and_then(JsonValue::as_bool),
        Some(true)
    );
    let order = validation
        .lookup("order")
        .and_then(JsonValue::as_array)
        .expect("validation.order");
    assert!(order.iter().any(|item| item.as_str() == Some("info")));
    let availability = validation
        .lookup("availability")
        .and_then(JsonValue::as_array)
        .expect("validation.availability");
    let info_availability = availability
        .iter()
        .find(|entry| {
            entry.lookup("capability").and_then(JsonValue::as_str) == Some(SYSTEM_INFO_PATTERN)
        })
        .expect("system.info availability");
    assert_eq!(
        info_availability
            .lookup("available")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        info_availability
            .lookup("testOnly")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert!(validation
        .lookup("requirements")
        .and_then(JsonValue::as_object)
        .is_some());

    let run_id = "run-wf-stdio-system-info";
    let trace_id = "trace-wf-stdio-system-info";
    let started = server.request_ok(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("workflow", workflow),
            (
                "inputs",
                wire::object(vec![("includeProcess", JsonValue::Bool(true))]),
            ),
            ("runId", wire::string(run_id)),
            ("traceId", wire::string(trace_id)),
        ])),
    );
    assert_eq!(
        started.lookup("runId").and_then(JsonValue::as_str),
        Some(run_id)
    );
    assert_eq!(
        started.lookup("traceId").and_then(JsonValue::as_str),
        Some(trace_id)
    );
    assert_eq!(
        started.lookup("status").and_then(JsonValue::as_str),
        Some("running")
    );
    assert_eq!(
        started.lookup("workflowId").and_then(JsonValue::as_str),
        Some("wf-cli-system-info")
    );
    assert_eq!(
        started
            .lookup("workflowRevision")
            .and_then(JsonValue::as_integer),
        Some(1)
    );

    let terminal = wait_for_terminal_stdio(&mut server, run_id);
    assert_eq!(
        terminal.lookup("kind").and_then(JsonValue::as_str),
        Some("workflow")
    );
    assert_eq!(
        terminal.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded"),
        "workflow run.status: {terminal:?}"
    );
    assert_eq!(
        terminal.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(terminal.lookup("error"), Some(&JsonValue::Null));
    assert_eq!(
        terminal
            .lookup("pendingApprovals")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(
        terminal
            .lookup("cancelRequested")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        terminal.lookup("workflowId").and_then(JsonValue::as_str),
        Some("wf-cli-system-info")
    );
    let steps = terminal
        .lookup("steps")
        .and_then(JsonValue::as_array)
        .expect("workflow status.steps");
    assert_eq!(
        terminal.lookup("stepCount").and_then(JsonValue::as_integer),
        Some(steps.len() as i128)
    );
    assert!(steps.len() >= 4, "system-info workflow steps: {steps:?}");
    let info_step = steps
        .iter()
        .find(|step| step.lookup("nodeId").and_then(JsonValue::as_str) == Some("info"))
        .expect("info step summary");
    assert_eq!(
        info_step.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert_eq!(
        info_step.lookup("capability").and_then(JsonValue::as_str),
        Some(SYSTEM_INFO_PATTERN)
    );
    assert!(info_step
        .lookup("durationMs")
        .and_then(JsonValue::as_integer)
        .is_some());
    // status 不带 giant trace/output。
    assert!(terminal.lookup("trace").is_none());
    assert!(terminal.lookup("outputs").is_none());

    let trace = server.request_ok(
        "run.trace",
        Some(wire::object(vec![("runId", wire::string(run_id))])),
    );
    assert_eq!(
        trace.lookup("runId").and_then(JsonValue::as_str),
        Some(run_id)
    );
    assert_eq!(
        trace.lookup("traceId").and_then(JsonValue::as_str),
        Some(trace_id)
    );
    assert_eq!(
        trace.lookup("available").and_then(JsonValue::as_bool),
        Some(true)
    );
    let events = trace
        .lookup("events")
        .and_then(JsonValue::as_array)
        .expect("trace.events");
    assert!(!events.is_empty());
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|event| event.lookup("kind").and_then(JsonValue::as_str))
        .collect();
    for required in ["run.started", "node.succeeded", "run.finished"] {
        assert!(
            kinds.contains(&required),
            "trace should contain {required}: {kinds:?}"
        );
    }
    assert!(
        trace
            .lookup("redaction")
            .and_then(JsonValue::as_object)
            .is_some(),
        "run.trace must return sanitized view with redaction report: {trace:?}"
    );
    let returned = trace
        .lookup("returned")
        .and_then(JsonValue::as_integer)
        .expect("trace.returned");
    let total = trace
        .lookup("total")
        .and_then(JsonValue::as_integer)
        .expect("trace.total");
    assert_eq!(returned, events.len() as i128);
    assert!(total >= returned);
    assert_eq!(
        trace.lookup("truncated").and_then(JsonValue::as_bool),
        Some(false)
    );

    // host 支持 afterSeq/limit 分页（protocol parser 也接受可选 afterSeq/limit）。
    let page = server.request_ok(
        "run.trace",
        Some(wire::object(vec![
            ("runId", wire::string(run_id)),
            ("limit", wire::number(2)),
        ])),
    );
    let page_events = page
        .lookup("events")
        .and_then(JsonValue::as_array)
        .expect("trace page events");
    assert_eq!(page_events.len(), 2);
    assert_eq!(
        page.lookup("returned").and_then(JsonValue::as_integer),
        Some(2)
    );
    assert_eq!(
        page.lookup("truncated").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        page.lookup("total").and_then(JsonValue::as_integer),
        Some(total)
    );

    server.shutdown();
}

// round24 WP-A：scenario-wallpaper workflow → workflow approval card → source=workflow filter → approve → 执行成功。
// dev-test identity + with_scenario_providers + grant_resources media:image/*（显式测试配置，不是生产授权）。
#[test]
fn stdio_workflow_scenario_wallpaper_approve_executes_via_workflow_card() {
    let mut world = workflow_dev_world("stdio-workflow-wallpaper-approve", true);
    let mut server = start_stdio_server(&mut world);
    let workflow =
        parse_json(SCENARIO_WALLPAPER_WORKFLOW_JSON).expect("wallpaper workflow fixture");

    let validation = server.request_ok(
        "workflow.validate",
        Some(wire::object(vec![("workflow", workflow.clone())])),
    );
    assert_eq!(
        validation.lookup("valid").and_then(JsonValue::as_bool),
        Some(true),
        "scenario workflow validate: {validation:?}"
    );
    assert_eq!(
        validation.lookup("runnable").and_then(JsonValue::as_bool),
        Some(true),
        "explicit scenario opt-in should make testOnly capabilities available: {validation:?}"
    );
    let availability = validation
        .lookup("availability")
        .and_then(JsonValue::as_array)
        .expect("validation.availability");
    for capability in [
        "kitx.gallery.latest-image@1",
        "kitx.image.style-transfer@1",
        "kitx.desktop.set-wallpaper@1",
    ] {
        let entry = availability
            .iter()
            .find(|entry| {
                entry.lookup("capability").and_then(JsonValue::as_str) == Some(capability)
            })
            .unwrap_or_else(|| panic!("missing availability for {capability}: {availability:?}"));
        assert_eq!(
            entry.lookup("available").and_then(JsonValue::as_bool),
            Some(true),
            "{capability} should be available with with_scenario_providers=true"
        );
        assert_eq!(
            entry.lookup("testOnly").and_then(JsonValue::as_bool),
            Some(true),
            "{capability} is testOnly"
        );
    }

    // 显式 runId + 自定义 traceId：验证 workflow 批准 recorder 按 challenge.trace_id 路由
    // （Node GovernanceAuthorizer 不 with_run_id；dispatcher 的 view.run_id=traceId，m4 host
    // 也按 traceId 记录 ApprovedCapability，因此 traceId != runId 也必须成功）。
    let run_id_chosen = "run-wf-stdio-wallpaper-approve";
    let trace_id = "trace-wf-stdio-wallpaper-approve";
    let started = server.request_ok(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("workflow", workflow),
            ("runId", wire::string(run_id_chosen)),
            ("traceId", wire::string(trace_id)),
        ])),
    );
    let run_id = started
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .expect("started runId")
        .to_string();
    assert_eq!(run_id, run_id_chosen);
    assert_eq!(
        started.lookup("traceId").and_then(JsonValue::as_str),
        Some(trace_id),
        "explicit workflow traceId"
    );
    assert_eq!(
        started.lookup("status").and_then(JsonValue::as_str),
        Some("running")
    );
    assert_eq!(
        started.lookup("workflowId").and_then(JsonValue::as_str),
        Some("wf-cli-scenario-wallpaper")
    );

    let card = wait_for_pending_stdio(&mut server, &run_id);
    let approval_id = card
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("workflow approvalId")
        .to_string();
    assert!(
        approval_id.ends_with("/approve"),
        "workflow approvalId should be <runId>/<nodeId>: {approval_id}"
    );
    assert_eq!(
        card.lookup("source").and_then(JsonValue::as_str),
        Some("workflow")
    );
    assert_eq!(
        card.lookup("kind").and_then(JsonValue::as_str),
        Some("workflow_approval")
    );
    assert_eq!(
        card.lookup("status").and_then(JsonValue::as_str),
        Some("pending")
    );
    assert_eq!(
        card.lookup("runId").and_then(JsonValue::as_str),
        Some(run_id.as_str())
    );
    assert_eq!(
        card.lookup("nodeId").and_then(JsonValue::as_str),
        Some("approve")
    );
    assert_eq!(
        card.lookup("capability").and_then(JsonValue::as_str),
        Some("kitx.desktop.set-wallpaper@1")
    );
    // round27：WorkflowRunHostConfig 已注入 shared grant_store/issuer，workflow 卡现在有 server-derived
    // authorizationScope hint（eligible 时 Console 可复用「授权本次运行并批准」）。hint 不入 cardDigest。
    let hint = card
        .lookup("authorizationScope")
        .expect("workflow authorizationScope hint");
    assert_eq!(
        hint.lookup("eligible").and_then(JsonValue::as_bool),
        Some(true),
        "workflow scope hint: {hint:?}"
    );
    assert_eq!(
        hint.lookup("capabilities")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .and_then(JsonValue::as_str),
        Some("kitx.desktop.set-wallpaper@1")
    );
    assert_eq!(
        hint.lookup("maxCalls").and_then(JsonValue::as_integer),
        Some(1)
    );
    let workflow_material = card
        .lookup("workflow")
        .and_then(JsonValue::as_object)
        .expect("workflow approval material");
    assert!(
        workflow_material
            .iter()
            .any(|(key, _)| key.as_str() == "prompt"),
        "workflow material should include prompt: {card:?}"
    );
    assert!(card
        .lookup("workflow")
        .and_then(|w| w.lookup("gates"))
        .is_some());
    assert!(card
        .lookup("workflow")
        .and_then(|w| w.lookup("inputs"))
        .is_some());
    assert!(card
        .lookup("workflow")
        .and_then(|w| w.lookup("resources"))
        .is_some());
    let digest = card
        .lookup("cardDigest")
        .and_then(JsonValue::as_str)
        .expect("workflow cardDigest")
        .to_string();

    // approvals.list source=workflow 过滤包含该 workflow 卡；source=agent 不包含它。
    let workflow_page = server.request_ok(
        "approvals.list",
        Some(wire::object(vec![
            ("runId", wire::string(&run_id)),
            ("source", wire::string("workflow")),
            ("limit", wire::number(50)),
            ("offset", wire::number(0)),
        ])),
    );
    assert_eq!(
        workflow_page
            .lookup("total")
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert!(
        workflow_page
            .lookup("approvals")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.lookup("approvalId"))
            .and_then(JsonValue::as_str)
            == Some(approval_id.as_str())
    );
    let agent_page = server.request_ok(
        "approvals.list",
        Some(wire::object(vec![
            ("runId", wire::string(&run_id)),
            ("source", wire::string("agent")),
            ("limit", wire::number(50)),
            ("offset", wire::number(0)),
        ])),
    );
    assert_eq!(
        agent_page.lookup("total").and_then(JsonValue::as_integer),
        Some(0)
    );

    let pending_status = server.request_ok(
        "run.status",
        Some(wire::object(vec![("runId", wire::string(&run_id))])),
    );
    assert_eq!(
        pending_status.lookup("status").and_then(JsonValue::as_str),
        Some("running")
    );
    assert_eq!(
        pending_status
            .lookup("pendingApprovals")
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        pending_status
            .lookup("cancelRequested")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let resolved = server.request_ok(
        "approvals.resolve",
        Some(wire::object(vec![
            ("approvalId", wire::string(&approval_id)),
            ("decision", wire::string("approve")),
            (
                "reason",
                wire::string("round24 workflow approval approve e2e"),
            ),
            ("expectedCardDigest", wire::string(&digest)),
        ])),
    );
    assert_eq!(
        resolved.lookup("status").and_then(JsonValue::as_str),
        Some("approved")
    );

    let terminal = wait_for_terminal_stdio(&mut server, &run_id);
    assert_eq!(
        terminal.lookup("kind").and_then(JsonValue::as_str),
        Some("workflow")
    );
    assert_eq!(
        terminal.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded"),
        "wallpaper workflow status: {terminal:?}"
    );
    assert_eq!(
        terminal.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(0),
        "wallpaper workflow status: {terminal:?}"
    );
    assert_eq!(terminal.lookup("error"), Some(&JsonValue::Null));
    assert_eq!(
        terminal
            .lookup("pendingApprovals")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    let steps = terminal
        .lookup("steps")
        .and_then(JsonValue::as_array)
        .expect("wallpaper workflow steps");
    let approve_step = steps
        .iter()
        .find(|step| step.lookup("nodeId").and_then(JsonValue::as_str) == Some("approve"))
        .expect("approve step summary");
    assert_eq!(
        approve_step.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );
    let wallpaper_step = steps
        .iter()
        .find(|step| step.lookup("nodeId").and_then(JsonValue::as_str) == Some("wallpaper"))
        .expect("wallpaper step summary");
    assert_eq!(
        wallpaper_step.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded"),
        "wallpaper capability node must execute after approval: {wallpaper_step:?}"
    );
    assert_eq!(
        wallpaper_step
            .lookup("capability")
            .and_then(JsonValue::as_str),
        Some("kitx.desktop.set-wallpaper@1")
    );

    // 授权的真实执行证据：governance audit 里 set-wallpaper 有 Allow。
    let audits = audit_records_for_capability_via_stdio(&mut server, "kitx.desktop.set-wallpaper");
    assert!(
        audits
            .iter()
            .any(|record| record.lookup("decision").and_then(JsonValue::as_str) == Some("allow")),
        "set-wallpaper execution should produce governance Allow: {audits:?}"
    );

    let trace = server.request_ok(
        "run.trace",
        Some(wire::object(vec![("runId", wire::string(&run_id))])),
    );
    assert_eq!(
        trace.lookup("available").and_then(JsonValue::as_bool),
        Some(true)
    );
    let events = trace
        .lookup("events")
        .and_then(JsonValue::as_array)
        .expect("wallpaper trace.events");
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|event| event.lookup("kind").and_then(JsonValue::as_str))
        .collect();
    for required in ["approval.decided", "node.succeeded", "run.finished"] {
        assert!(
            kinds.contains(&required),
            "wallpaper trace should contain {required}: {kinds:?}"
        );
    }
    assert!(events.iter().any(|event| {
        event.lookup("kind").and_then(JsonValue::as_str) == Some("node.succeeded")
            && event.lookup("nodeId").and_then(JsonValue::as_str) == Some("wallpaper")
    }));
    assert!(trace
        .lookup("redaction")
        .and_then(JsonValue::as_object)
        .is_some());

    let all_page = approvals_list_stdio(&mut server, &run_id, Some("all"));
    let all = all_page
        .lookup("approvals")
        .and_then(JsonValue::as_array)
        .expect("approvals all");
    let view = find_approval(all, &approval_id);
    assert_eq!(
        view.lookup("status").and_then(JsonValue::as_str),
        Some("approved")
    );
    assert_eq!(
        view.lookup("resolution")
            .and_then(|resolution| resolution.lookup("decision"))
            .and_then(JsonValue::as_str),
        Some("approve")
    );

    server.shutdown();
}

// round24 WP-A：scenario-wallpaper workflow → workflow approval card → deny → wallpaper 未执行、run failed。
#[test]
fn stdio_workflow_scenario_wallpaper_deny_does_not_execute() {
    let mut world = workflow_dev_world("stdio-workflow-wallpaper-deny", true);
    let mut server = start_stdio_server(&mut world);
    let workflow =
        parse_json(SCENARIO_WALLPAPER_WORKFLOW_JSON).expect("wallpaper workflow fixture");

    let started = server.request_ok(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("workflow", workflow),
        ])),
    );
    let run_id = started
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .expect("started runId")
        .to_string();
    let card = wait_for_pending_stdio(&mut server, &run_id);
    assert_eq!(
        card.lookup("source").and_then(JsonValue::as_str),
        Some("workflow")
    );
    let approval_id = card
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("approvalId")
        .to_string();
    let digest = card
        .lookup("cardDigest")
        .and_then(JsonValue::as_str)
        .expect("cardDigest")
        .to_string();

    let resolved = server.request_ok(
        "approvals.resolve",
        Some(wire::object(vec![
            ("approvalId", wire::string(&approval_id)),
            ("decision", wire::string("deny")),
            ("reason", wire::string("round24 workflow approval deny e2e")),
            ("expectedCardDigest", wire::string(&digest)),
        ])),
    );
    assert_eq!(
        resolved.lookup("status").and_then(JsonValue::as_str),
        Some("denied")
    );

    let terminal = wait_for_terminal_stdio(&mut server, &run_id);
    assert_eq!(
        terminal.lookup("status").and_then(JsonValue::as_str),
        Some("failed"),
        "denied workflow should be failed: {terminal:?}"
    );
    assert_ne!(
        terminal.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(
        terminal
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("workflow.approval_denied")
    );
    assert_eq!(
        terminal
            .lookup("pendingApprovals")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    let steps = terminal
        .lookup("steps")
        .and_then(JsonValue::as_array)
        .expect("denied workflow steps");
    let approve_step = steps
        .iter()
        .find(|step| step.lookup("nodeId").and_then(JsonValue::as_str) == Some("approve"))
        .expect("approve step summary");
    assert_eq!(
        approve_step.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    let wallpaper_step = steps
        .iter()
        .find(|step| step.lookup("nodeId").and_then(JsonValue::as_str) == Some("wallpaper"))
        .expect("wallpaper step summary");
    assert_ne!(
        wallpaper_step.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded"),
        "denied approval must not run wallpaper: {wallpaper_step:?}"
    );

    let audits = audit_records_for_capability_via_stdio(&mut server, "kitx.desktop.set-wallpaper");
    assert!(
        audits.is_empty(),
        "denied workflow must never reach set-wallpaper governance authorize: {audits:?}"
    );

    let trace = server.request_ok(
        "run.trace",
        Some(wire::object(vec![("runId", wire::string(&run_id))])),
    );
    let events = trace
        .lookup("events")
        .and_then(JsonValue::as_array)
        .expect("denied workflow trace.events");
    assert!(events.iter().any(|event| {
        event.lookup("kind").and_then(JsonValue::as_str) == Some("approval.decided")
    }));
    assert!(!events.iter().any(|event| {
        event.lookup("kind").and_then(JsonValue::as_str) == Some("node.succeeded")
            && event.lookup("nodeId").and_then(JsonValue::as_str) == Some("wallpaper")
    }));

    let all_page = approvals_list_stdio(&mut server, &run_id, Some("all"));
    let all = all_page
        .lookup("approvals")
        .and_then(JsonValue::as_array)
        .expect("approvals all");
    let view = find_approval(all, &approval_id);
    assert_eq!(
        view.lookup("status").and_then(JsonValue::as_str),
        Some("denied")
    );
    assert_eq!(
        view.lookup("resolution")
            .and_then(|resolution| resolution.lookup("decision"))
            .and_then(JsonValue::as_str),
        Some("deny")
    );

    server.shutdown();
}

// round24 WP-A：pending workflow approval 时 run.cancel → 审批 cancelled、worker 退出、run cancelled、wallpaper 未执行。
#[test]
fn stdio_workflow_scenario_wallpaper_cancel_while_pending() {
    let mut world = workflow_dev_world("stdio-workflow-wallpaper-cancel", true);
    let mut server = start_stdio_server(&mut world);
    let workflow =
        parse_json(SCENARIO_WALLPAPER_WORKFLOW_JSON).expect("wallpaper workflow fixture");

    let started = server.request_ok(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("workflow", workflow),
        ])),
    );
    let run_id = started
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .expect("started runId")
        .to_string();
    let card = wait_for_pending_stdio(&mut server, &run_id);
    assert_eq!(
        card.lookup("source").and_then(JsonValue::as_str),
        Some("workflow")
    );
    let approval_id = card
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("approvalId")
        .to_string();

    let cancelled = server.request_ok(
        "run.cancel",
        Some(wire::object(vec![("runId", wire::string(&run_id))])),
    );
    assert_eq!(
        cancelled.lookup("kind").and_then(JsonValue::as_str),
        Some("workflow")
    );
    assert_eq!(
        cancelled.lookup("cancelled").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        cancelled
            .lookup("cancelRequested")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(
        cancelled
            .lookup("pendingApprovalsCancelled")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0)
            >= 1,
        "cancel should cancel the pending workflow approval: {cancelled:?}"
    );

    let terminal = wait_for_terminal_stdio(&mut server, &run_id);
    assert_eq!(
        terminal.lookup("status").and_then(JsonValue::as_str),
        Some("cancelled"),
        "cancelled workflow status: {terminal:?}"
    );
    assert_eq!(
        terminal.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(6)
    );
    assert_eq!(
        terminal
            .lookup("pendingApprovals")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(
        terminal
            .lookup("cancelRequested")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let steps = terminal
        .lookup("steps")
        .and_then(JsonValue::as_array)
        .expect("cancelled workflow steps");
    let wallpaper_step = steps
        .iter()
        .find(|step| step.lookup("nodeId").and_then(JsonValue::as_str) == Some("wallpaper"))
        .expect("wallpaper step summary");
    assert_ne!(
        wallpaper_step.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded"),
        "cancelled workflow must not run wallpaper: {wallpaper_step:?}"
    );
    let audits = audit_records_for_capability_via_stdio(&mut server, "kitx.desktop.set-wallpaper");
    assert!(
        audits.is_empty(),
        "cancelled workflow must never reach set-wallpaper governance authorize: {audits:?}"
    );

    let all_page = approvals_list_stdio(&mut server, &run_id, Some("all"));
    let all = all_page
        .lookup("approvals")
        .and_then(JsonValue::as_array)
        .expect("approvals all");
    let view = find_approval(all, &approval_id);
    assert_eq!(
        view.lookup("status").and_then(JsonValue::as_str),
        Some("cancelled")
    );

    server.shutdown();
}

// round24 WP-A：IR 解析错误/语义 invalid/unknown input/missing/type mismatch/缺 workflow/未知 run.trace → 结构化 ErrorFrame。
#[test]
fn stdio_workflow_invalid_definition_and_input_errors_are_structured() {
    let mut world = workflow_dev_world("stdio-workflow-invalid", false);
    let mut server = start_stdio_server(&mut world);
    let workflow = parse_json(SYSTEM_INFO_WORKFLOW_JSON).expect("system-info workflow fixture");

    // IR 解析失败：workflow.validate → ErrorFrame invalid_argument + details.reason=workflow_parse_error。
    let malformed = server.request_error(
        "workflow.validate",
        Some(wire::object(vec![("workflow", wire::string("{not-json"))])),
    );
    assert_eq!(
        malformed.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
    assert_eq!(
        malformed
            .lookup("details")
            .and_then(|details| details.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("workflow_parse_error")
    );

    // 语义 invalid 的图：validate 正常 ControlResult valid=false（不是 ErrorFrame）。
    let invalid_workflow = parse_json(
        r#"{"schema":"kitx.workflow/1","id":"wf-stdio-invalid","nodes":[{"id":"missing","kind":"capability","capability":"kitx.no.such@1"}]}"#,
    )
    .expect("invalid workflow is valid JSON");
    let validation = server.request_ok(
        "workflow.validate",
        Some(wire::object(vec![("workflow", invalid_workflow.clone())])),
    );
    assert_eq!(
        validation.lookup("valid").and_then(JsonValue::as_bool),
        Some(false),
        "invalid workflow validate: {validation:?}"
    );
    assert!(
        validation
            .lookup("errorCount")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0)
            >= 1
    );
    assert!(!validation
        .lookup("issues")
        .and_then(JsonValue::as_array)
        .map(|items| items.is_empty())
        .unwrap_or(true));

    // run.start 同一 invalid 图：同步拒绝，不建 run；invalid_argument + reason=workflow_invalid + issues。
    let invalid_start = server.request_error(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("workflow", invalid_workflow),
        ])),
    );
    assert_eq!(
        invalid_start.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
    assert_eq!(
        invalid_start
            .lookup("details")
            .and_then(|details| details.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("workflow_invalid")
    );
    assert!(invalid_start
        .lookup("details")
        .and_then(|details| details.lookup("issues"))
        .and_then(JsonValue::as_array)
        .is_some());

    // unknown / missing / type mismatch inputs 都是结构化 invalid_argument。
    for (inputs, reason) in [
        (
            wire::object(vec![("unknownInput", JsonValue::Bool(true))]),
            "workflow_input_unknown",
        ),
        (wire::object(vec![]), "workflow_input_missing"),
        (
            wire::object(vec![("includeProcess", wire::string("not-bool"))]),
            "workflow_input_type_mismatch",
        ),
    ] {
        let error = server.request_error(
            "run.start",
            Some(wire::object(vec![
                ("kind", wire::string("workflow")),
                ("workflow", workflow.clone()),
                ("inputs", inputs),
            ])),
        );
        assert_eq!(
            error.lookup("code").and_then(JsonValue::as_str),
            Some("invalid_argument"),
            "expected invalid_argument for {reason}: {error:?}"
        );
        assert_eq!(
            error
                .lookup("details")
                .and_then(|details| details.lookup("reason"))
                .and_then(JsonValue::as_str),
            Some(reason),
            "reason mismatch: {error:?}"
        );
    }

    // 缺 workflow 字段 → protocol invalid_argument；不发 run 事件。
    let missing_workflow = server.request_error(
        "run.start",
        Some(wire::object(vec![("kind", wire::string("workflow"))])),
    );
    assert_eq!(
        missing_workflow.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );

    for method in ["run.trace", "run.status"] {
        let unknown = server.request_error(
            method,
            Some(wire::object(vec![(
                "runId",
                wire::string("run-workflow-does-not-exist"),
            )])),
        );
        assert_eq!(
            unknown.lookup("code").and_then(JsonValue::as_str),
            Some("run.not_found"),
            "unknown {method} run: {unknown:?}"
        );
    }

    server.shutdown();
}

// round27：production u-local（GrantStore=0，无 dev-test identity）scenario 全链路。
// workflow.validate→server-derived authorizationPlan(digest)→run.start(带 digest) 安装 ungated plan grants
// (gallery/style)→pending workflow 卡 authorizationScope eligible→run.authorize 签 gated narrow grant
// →approvals.resolve approve(ticket)→wallpaper Allow→succeeded→plan+card grants 全部 revoked。
#[test]
fn stdio_workflow_production_plan_digest_grants_scenario_success() {
    let mut world = workflow_production_world("stdio-workflow-production-plan-success");
    let mut server = start_stdio_server(&mut world);
    let workflow =
        parse_json(SCENARIO_WALLPAPER_WORKFLOW_JSON).expect("wallpaper workflow fixture");

    assert!(
        grants_list_stdio(&mut server).is_empty(),
        "production u-local world must start with zero Grants (no wildcard, no test identity)"
    );

    let validation = server.request_ok(
        "workflow.validate",
        Some(wire::object(vec![("workflow", workflow.clone())])),
    );
    assert_eq!(
        validation.lookup("valid").and_then(JsonValue::as_bool),
        Some(true),
        "production validate: {validation:?}"
    );
    assert_eq!(
        validation.lookup("runnable").and_then(JsonValue::as_bool),
        Some(true),
        "scenario providers explicitly enabled => runnable with no Grants yet (Grant check is run.start)"
    );
    let plan = validation
        .lookup("authorizationPlan")
        .expect("workflow.validate authorizationPlan");
    assert_eq!(
        plan.lookup("schema").and_then(JsonValue::as_str),
        Some("kitx.workflow-authorization-plan/1")
    );
    assert_eq!(
        plan.lookup("workflowId").and_then(JsonValue::as_str),
        Some("wf-cli-scenario-wallpaper")
    );
    assert_eq!(
        plan.lookup("workflowRevision")
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        plan.lookup("empty").and_then(JsonValue::as_bool),
        Some(false)
    );
    let plan_digest = workflow_plan_digest(&validation);
    assert!(plan_digest.starts_with("sha256:"));
    assert_eq!(plan_digest.len(), 71);
    let entries = plan
        .lookup("entries")
        .and_then(JsonValue::as_array)
        .expect("authorizationPlan.entries");
    let mut entry_caps: Vec<&str> = entries
        .iter()
        .filter_map(|entry| entry.lookup("capability").and_then(JsonValue::as_str))
        .collect();
    entry_caps.sort();
    assert_eq!(
        entry_caps,
        vec!["kitx.gallery.latest-image@1", "kitx.image.style-transfer@1"],
        "plan entries must be exactly the ungated gallery/style capabilities: {entries:?}"
    );
    for entry in entries {
        let resources = entry
            .lookup("resources")
            .and_then(JsonValue::as_array)
            .expect("plan entry resources");
        assert_eq!(resources.len(), 1, "plan entry resources: {entry:?}");
        assert_eq!(resources[0].as_str(), Some("media:image/*"));
        assert_eq!(
            entry.lookup("maxCalls").and_then(JsonValue::as_integer),
            Some(1)
        );
        assert_eq!(
            entry.lookup("requireApproval").and_then(JsonValue::as_bool),
            Some(false)
        );
    }
    let gated: Vec<&str> = plan
        .lookup("gated")
        .and_then(JsonValue::as_array)
        .expect("authorizationPlan.gated")
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert_eq!(gated, vec!["kitx.desktop.set-wallpaper@1"]);
    assert!(
        !entry_caps.contains(&"kitx.desktop.set-wallpaper@1"),
        "contract approval=required capability must stay gated (not in plan grants)"
    );

    // 负例：无 digest 照常 run.start，但不安装 plan grants → gallery 处 permission.denied（审批卡到不了）。
    let no_plan_run = "run-wf-production-no-plan";
    let no_plan_started = server.request_ok(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("workflow", workflow.clone()),
            ("runId", wire::string(no_plan_run)),
        ])),
    );
    assert_eq!(
        no_plan_started
            .lookup("authorizationGrants")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(
        no_plan_started.lookup("authorizationPlanDigest"),
        Some(&JsonValue::Null)
    );
    let no_plan_terminal = wait_for_terminal_stdio(&mut server, no_plan_run);
    assert_eq!(
        no_plan_terminal
            .lookup("status")
            .and_then(JsonValue::as_str),
        Some("failed"),
        "no-plan workflow terminal: {no_plan_terminal:?}"
    );
    assert_eq!(
        no_plan_terminal
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("permission.denied")
    );
    let no_plan_steps = no_plan_terminal
        .lookup("steps")
        .and_then(JsonValue::as_array)
        .expect("no-plan steps");
    let no_plan_gallery = no_plan_steps
        .iter()
        .find(|step| step.lookup("nodeId").and_then(JsonValue::as_str) == Some("gallery"))
        .expect("no-plan gallery step");
    assert_eq!(
        no_plan_gallery.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    assert_eq!(
        no_plan_gallery
            .lookup("errorCode")
            .and_then(JsonValue::as_str),
        Some("permission.denied")
    );
    assert!(grants_list_stdio(&mut server).is_empty());

    // 负例：digest 格式非法 / 与服务端重派生 plan 不匹配 → start 同步拒绝，不安装 grant。
    let invalid_digest = server.request_error(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("workflow", workflow.clone()),
            ("runId", wire::string("run-wf-production-digest-invalid")),
            ("authorizationPlanDigest", wire::string("sha256:abc")),
        ])),
    );
    assert_eq!(
        invalid_digest.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
    assert_eq!(
        invalid_digest
            .lookup("details")
            .and_then(|details| details.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("authorization_plan_digest_invalid")
    );
    let wrong_digest = format!("sha256:{}", "0".repeat(64));
    assert_ne!(wrong_digest, plan_digest);
    let mismatch = server.request_error(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("workflow", workflow.clone()),
            ("runId", wire::string("run-wf-production-plan-mismatch")),
            ("authorizationPlanDigest", wire::string(&wrong_digest)),
        ])),
    );
    assert_eq!(
        mismatch.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
    assert_eq!(
        mismatch
            .lookup("details")
            .and_then(|details| details.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("authorization_plan_mismatch")
    );
    assert_eq!(
        mismatch
            .lookup("details")
            .and_then(|details| details.lookup("expectedPlanDigest"))
            .and_then(JsonValue::as_str),
        Some(plan_digest.as_str())
    );
    assert!(grants_list_stdio(&mut server).is_empty());

    // 显式同意正确 digest → start 安装 2 条 narrowly-scoped plan grant（仅 gallery/style，无 wildcard）。
    let run_id = "run-wf-production-plan-success";
    let started = server.request_ok(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("workflow", workflow),
            ("runId", wire::string(run_id)),
            ("authorizationPlanDigest", wire::string(&plan_digest)),
        ])),
    );
    assert_eq!(
        started.lookup("runId").and_then(JsonValue::as_str),
        Some(run_id)
    );
    assert_eq!(
        started.lookup("traceId").and_then(JsonValue::as_str),
        Some(run_id)
    );
    assert_eq!(
        started.lookup("status").and_then(JsonValue::as_str),
        Some("running")
    );
    assert_eq!(
        started
            .lookup("authorizationPlanDigest")
            .and_then(JsonValue::as_str),
        Some(plan_digest.as_str())
    );
    assert_eq!(
        started
            .lookup("authorizationGrants")
            .and_then(JsonValue::as_integer),
        Some(2)
    );

    let card = wait_for_pending_stdio(&mut server, run_id);
    let approval_id = card
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("workflow approvalId")
        .to_string();
    let card_digest = card
        .lookup("cardDigest")
        .and_then(JsonValue::as_str)
        .expect("workflow cardDigest")
        .to_string();
    assert_eq!(
        card.lookup("source").and_then(JsonValue::as_str),
        Some("workflow")
    );
    assert_eq!(
        card.lookup("status").and_then(JsonValue::as_str),
        Some("pending")
    );

    // pending 时：只有 plan 发给 gallery/style 的 2 条；没有 wallpaper 的 grant。
    let before_authorize = grants_list_stdio(&mut server);
    assert_eq!(
        before_authorize.len(),
        2,
        "only plan grants before run.authorize: {before_authorize:?}"
    );
    let mut plan_grant_ids: Vec<String> = Vec::new();
    let mut gallery_grant_id: Option<String> = None;
    let mut style_grant_id: Option<String> = None;
    for grant in &before_authorize {
        let grant_id = grant
            .lookup("grantId")
            .and_then(JsonValue::as_str)
            .expect("plan grantId")
            .to_string();
        assert!(
            grant_id.starts_with("grant-workflow-plan-"),
            "plan grant id: {grant_id}"
        );
        plan_grant_ids.push(grant_id.clone());
        let caps = grant
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .expect("plan grant capabilities");
        assert_eq!(caps.len(), 1);
        let cap = caps[0].as_str().expect("plan grant capability");
        assert_ne!(cap, "kitx.desktop.set-wallpaper@1");
        if cap == "kitx.gallery.latest-image@1" {
            gallery_grant_id = Some(grant_id.clone());
        } else if cap == "kitx.image.style-transfer@1" {
            style_grant_id = Some(grant_id.clone());
        } else {
            panic!("unexpected plan grant capability: {cap}");
        }
        assert_eq!(
            grant.lookup("delegable").and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            grant
                .lookup("subject")
                .and_then(|s| s.lookup("kind"))
                .and_then(JsonValue::as_str),
            Some("local_user")
        );
        assert_eq!(
            grant
                .lookup("subject")
                .and_then(|s| s.lookup("id"))
                .and_then(JsonValue::as_str),
            Some("u-local")
        );
        assert_eq!(
            grant
                .lookup("issuer")
                .and_then(|s| s.lookup("id"))
                .and_then(JsonValue::as_str),
            Some("u-local")
        );
        let resources = grant
            .lookup("resources")
            .and_then(JsonValue::as_array)
            .expect("plan grant resources");
        assert_eq!(resources.len(), 1);
        assert_eq!(
            resources[0].lookup("spec").and_then(JsonValue::as_str),
            Some("media:image/*")
        );
        assert_eq!(
            grant
                .lookup("constraints")
                .and_then(|c| c.lookup("maxCalls"))
                .and_then(JsonValue::as_integer),
            Some(1)
        );
        assert_eq!(
            grant
                .lookup("constraints")
                .and_then(|c| c.lookup("requireApproval"))
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(grant.lookup("revokedAt"), Some(&JsonValue::Null));
        assert_eq!(
            grant
                .lookup("usage")
                .and_then(|u| u.lookup("callsUsed"))
                .and_then(JsonValue::as_integer),
            Some(1),
            "gallery/style each consumed exactly once before the approval pending card"
        );
    }
    assert!(gallery_grant_id.is_some() && style_grant_id.is_some());
    let gallery_grant_id = gallery_grant_id.expect("gallery plan grant");
    let style_grant_id = style_grant_id.expect("style plan grant");

    // workflow 卡的 server-derived authorizationScope hint：eligible + 仅 set-wallpaper（gated）窄 scope。
    let scope = card
        .lookup("authorizationScope")
        .expect("workflow card authorizationScope hint");
    assert_eq!(
        scope.lookup("eligible").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        scope
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .map(|c| c.len()),
        Some(1)
    );
    assert_eq!(
        scope
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .and_then(|c| c.first())
            .and_then(JsonValue::as_str),
        Some("kitx.desktop.set-wallpaper@1")
    );
    assert_eq!(
        scope.lookup("maxCalls").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        scope.lookup("expiresAtMs").and_then(JsonValue::as_integer),
        card.lookup("expiresAtMs").and_then(JsonValue::as_integer)
    );
    assert_eq!(
        scope
            .lookup("subject")
            .and_then(|s| s.lookup("kind"))
            .and_then(JsonValue::as_str),
        Some("local_user")
    );
    assert_eq!(
        scope
            .lookup("subject")
            .and_then(|s| s.lookup("id"))
            .and_then(JsonValue::as_str),
        Some("u-local")
    );
    let scope_resources = scope
        .lookup("resources")
        .and_then(JsonValue::as_array)
        .expect("scope.resources");
    assert_eq!(scope_resources.len(), 1);
    assert_eq!(
        scope_resources[0]
            .lookup("spec")
            .and_then(JsonValue::as_str),
        Some("media:image/*")
    );

    // 负例：错误 expectedCardDigest → approval.stale，不新增 grant。
    let wrong_card_digest = format!("sha256:{}", "f".repeat(64));
    let stale = server.request_error(
        "run.authorize",
        Some(wire::object(vec![
            ("runId", wire::string(run_id)),
            ("approvalId", wire::string(&approval_id)),
            ("expectedCardDigest", wire::string(&wrong_card_digest)),
        ])),
    );
    assert_eq!(
        stale.lookup("code").and_then(JsonValue::as_str),
        Some("approval.stale")
    );
    assert_eq!(grants_list_stdio(&mut server).len(), 2);

    // 正确 run.authorize：只签 gated set-wallpaper 的一张 run-bound 窄 grant（不是批准）。
    let authorize_params = || {
        wire::object(vec![
            ("runId", wire::string(run_id)),
            ("approvalId", wire::string(&approval_id)),
            ("expectedCardDigest", wire::string(&card_digest)),
        ])
    };
    let authorized = server.request_ok("run.authorize", Some(authorize_params()));
    assert_eq!(
        authorized.lookup("runId").and_then(JsonValue::as_str),
        Some(run_id)
    );
    assert_eq!(
        authorized.lookup("approvalId").and_then(JsonValue::as_str),
        Some(approval_id.as_str())
    );
    let card_grant_id = authorized
        .lookup("grantId")
        .and_then(JsonValue::as_str)
        .expect("workflow run.authorize grantId")
        .to_string();
    assert!(card_grant_id.starts_with("grant-workflow-"));
    assert!(!card_grant_id.starts_with("grant-workflow-plan-"));
    assert_eq!(
        authorized.lookup("reused").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        authorized
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .and_then(|c| c.first())
            .and_then(JsonValue::as_str),
        Some("kitx.desktop.set-wallpaper@1")
    );
    assert_eq!(
        authorized
            .lookup("resources")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.lookup("spec"))
            .and_then(JsonValue::as_str),
        Some("media:image/*")
    );
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|c| c.lookup("maxCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|c| c.lookup("requireApproval"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|c| c.lookup("expiresAtMs"))
            .and_then(JsonValue::as_integer),
        card.lookup("expiresAtMs").and_then(JsonValue::as_integer)
    );
    assert_eq!(
        authorized
            .lookup("subject")
            .and_then(|s| s.lookup("kind"))
            .and_then(JsonValue::as_str),
        Some("local_user")
    );
    assert_eq!(
        authorized
            .lookup("subject")
            .and_then(|s| s.lookup("id"))
            .and_then(JsonValue::as_str),
        Some("u-local")
    );
    assert_eq!(
        authorized
            .lookup("issuer")
            .and_then(|s| s.lookup("id"))
            .and_then(JsonValue::as_str),
        Some("u-local")
    );

    let authorized_again = server.request_ok("run.authorize", Some(authorize_params()));
    assert_eq!(
        authorized_again
            .lookup("reused")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        authorized_again
            .lookup("grantId")
            .and_then(JsonValue::as_str),
        Some(card_grant_id.as_str())
    );

    let after_authorize = grants_list_stdio(&mut server);
    assert_eq!(
        after_authorize.len(),
        3,
        "2 plan grants + 1 card grant: {after_authorize:?}"
    );
    let card_grant = find_grant(&after_authorize, &card_grant_id);
    assert_eq!(
        card_grant
            .lookup("constraints")
            .and_then(|c| c.lookup("requireApproval"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        card_grant
            .lookup("constraints")
            .and_then(|c| c.lookup("maxCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(card_grant.lookup("revokedAt"), Some(&JsonValue::Null));
    assert_eq!(
        card_grant
            .lookup("usage")
            .and_then(|u| u.lookup("callsUsed"))
            .and_then(JsonValue::as_integer),
        Some(0),
        "authorize is not approval: no wallpaper invocation before approvals.resolve"
    );

    // run.authorize 不是批准：卡仍 pending，run 仍 running；approve 之后才实际执行。
    let still_running = server.request_ok(
        "run.status",
        Some(wire::object(vec![("runId", wire::string(run_id))])),
    );
    assert_eq!(
        still_running.lookup("status").and_then(JsonValue::as_str),
        Some("running")
    );
    assert_eq!(
        still_running
            .lookup("pendingApprovals")
            .and_then(JsonValue::as_integer),
        Some(1)
    );

    let resolved = server.request_ok(
        "approvals.resolve",
        Some(wire::object(vec![
            ("approvalId", wire::string(&approval_id)),
            ("decision", wire::string("approve")),
            (
                "reason",
                wire::string("round27 production plan+card grant e2e"),
            ),
            ("expectedCardDigest", wire::string(&card_digest)),
        ])),
    );
    assert_eq!(
        resolved.lookup("status").and_then(JsonValue::as_str),
        Some("approved")
    );

    let terminal = wait_for_terminal_stdio(&mut server, run_id);
    assert_eq!(
        terminal.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded"),
        "production scenario workflow terminal: {terminal:?}"
    );
    assert_eq!(
        terminal.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(terminal.lookup("error"), Some(&JsonValue::Null));
    let steps = terminal
        .lookup("steps")
        .and_then(JsonValue::as_array)
        .expect("production scenario steps");
    for node_id in ["gallery", "style", "wallpaper"] {
        let step = steps
            .iter()
            .find(|step| step.lookup("nodeId").and_then(JsonValue::as_str) == Some(node_id))
            .unwrap_or_else(|| panic!("missing step {node_id}: {steps:?}"));
        assert_eq!(
            step.lookup("status").and_then(JsonValue::as_str),
            Some("succeeded"),
            "step {node_id}: {step:?}"
        );
    }
    assert_eq!(
        terminal
            .lookup("usage")
            .and_then(|u| u.lookup("calls"))
            .and_then(JsonValue::as_integer),
        Some(3),
        "gallery + style + wallpaper = 3 capability calls"
    );

    // governance audit: gallery/style Allow 记录引用 plan grant；wallpaper Allow 引用 card grant。
    for (capability, grant_id) in [
        ("kitx.gallery.latest-image", gallery_grant_id.as_str()),
        ("kitx.image.style-transfer", style_grant_id.as_str()),
        ("kitx.desktop.set-wallpaper", card_grant_id.as_str()),
    ] {
        let audits = audit_records_for_capability_via_stdio(&mut server, capability);
        assert!(
            audits.iter().any(|record| {
                record.lookup("decision").and_then(JsonValue::as_str) == Some("allow")
                    && record.lookup("grantId").and_then(JsonValue::as_str) == Some(grant_id)
            }),
            "{capability} Allow should cite grant {grant_id}: {audits:?}"
        );
    }

    // terminal：plan grants + card grant 全部 revoke（仍在 grants.list，revokedAt 非空）。
    let after_terminal = grants_list_stdio(&mut server);
    for grant_id in plan_grant_ids.iter().chain(std::iter::once(&card_grant_id)) {
        let grant = find_grant(&after_terminal, grant_id);
        assert!(
            grant
                .lookup("revokedAt")
                .and_then(JsonValue::as_integer)
                .is_some(),
            "terminal run must revoke grant {grant_id}: {grant:?}"
        );
    }

    // 终态后再次 run.authorize → run_not_running（workflow run 由 node 按 run 归属分发）。
    let after_terminal_authorize = server.request_error(
        "run.authorize",
        Some(wire::object(vec![
            ("runId", wire::string(run_id)),
            ("approvalId", wire::string(&approval_id)),
            ("expectedCardDigest", wire::string(&card_digest)),
        ])),
    );
    assert_eq!(
        after_terminal_authorize
            .lookup("code")
            .and_then(JsonValue::as_str),
        Some("run.authorize.run_not_running")
    );

    server.shutdown();
}

// round27 负例：plan 覆盖 gallery/style 后，若对 gated wallpaper 不做 run.authorize（只 approve），
// governance 缺匹配 Grant → permission.denied；不因卡已批准而放行。
#[test]
fn stdio_workflow_production_approve_without_card_grant_denies_wallpaper() {
    let mut world = workflow_production_world("stdio-workflow-production-approve-without-grant");
    let mut server = start_stdio_server(&mut world);
    let workflow =
        parse_json(SCENARIO_WALLPAPER_WORKFLOW_JSON).expect("wallpaper workflow fixture");
    let validation = server.request_ok(
        "workflow.validate",
        Some(wire::object(vec![("workflow", workflow.clone())])),
    );
    let plan_digest = workflow_plan_digest(&validation);
    let run_id = "run-wf-production-approve-without-card-grant";
    let started = server.request_ok(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("workflow", workflow),
            ("runId", wire::string(run_id)),
            ("authorizationPlanDigest", wire::string(&plan_digest)),
        ])),
    );
    assert_eq!(
        started
            .lookup("authorizationGrants")
            .and_then(JsonValue::as_integer),
        Some(2)
    );
    let card = wait_for_pending_stdio(&mut server, run_id);
    let approval_id = card
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("approvalId")
        .to_string();
    let card_digest = card
        .lookup("cardDigest")
        .and_then(JsonValue::as_str)
        .expect("cardDigest")
        .to_string();
    assert_eq!(
        card.lookup("authorizationScope")
            .and_then(|scope| scope.lookup("eligible"))
            .and_then(JsonValue::as_bool),
        Some(true),
        "hint is still eligible (UI could authorize), but this test intentionally skips run.authorize"
    );

    // 故意不调用 run.authorize：仅 approvals.resolve approve。
    let resolved = server.request_ok(
        "approvals.resolve",
        Some(wire::object(vec![
            ("approvalId", wire::string(&approval_id)),
            ("decision", wire::string("approve")),
            ("reason", wire::string("round27 approve without card grant")),
            ("expectedCardDigest", wire::string(&card_digest)),
        ])),
    );
    assert_eq!(
        resolved.lookup("status").and_then(JsonValue::as_str),
        Some("approved")
    );
    let terminal = wait_for_terminal_stdio(&mut server, run_id);
    assert_eq!(
        terminal.lookup("status").and_then(JsonValue::as_str),
        Some("failed"),
        "approve without card grant must not run wallpaper: {terminal:?}"
    );
    assert_eq!(
        terminal
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str),
        Some("permission.denied")
    );
    let steps = terminal
        .lookup("steps")
        .and_then(JsonValue::as_array)
        .expect("steps");
    let wallpaper = steps
        .iter()
        .find(|step| step.lookup("nodeId").and_then(JsonValue::as_str) == Some("wallpaper"))
        .expect("wallpaper step");
    assert_eq!(
        wallpaper.lookup("status").and_then(JsonValue::as_str),
        Some("failed")
    );
    assert_eq!(
        wallpaper.lookup("errorCode").and_then(JsonValue::as_str),
        Some("permission.denied")
    );
    let audits = audit_records_for_capability_via_stdio(&mut server, "kitx.desktop.set-wallpaper");
    assert!(
        !audits
            .iter()
            .any(|record| record.lookup("decision").and_then(JsonValue::as_str) == Some("allow")),
        "set-wallpaper must never be allowed without card grant: {audits:?}"
    );
    let final_grants = grants_list_stdio(&mut server);
    assert_eq!(
        final_grants.len(),
        2,
        "no card grant should have been issued: {final_grants:?}"
    );
    for grant in &final_grants {
        assert!(
            grant
                .lookup("revokedAt")
                .and_then(JsonValue::as_integer)
                .is_some(),
            "plan grants must be revoked when run ends: {grant:?}"
        );
    }
    assert!(!final_grants.iter().any(|grant| {
        grant
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .map(|caps| {
                caps.iter()
                    .any(|cap| cap.as_str() == Some("kitx.desktop.set-wallpaper@1"))
            })
            .unwrap_or(false)
    }));

    server.shutdown();
}

// round27 负例：run.authorize 只签 Grant、不是批准。先 authorize 不 resolve → 卡仍 pending、run 仍 running、
// wallpaper 未调用（不能拿 grant 绕过 workflow Approval）；随后取消，所有 grant revoked（两把钥匙，缺一不放行）。
#[test]
fn stdio_workflow_production_card_authorize_is_not_approval_and_cancel_revokes() {
    let mut world = workflow_production_world("stdio-workflow-production-authorize-not-approve");
    let mut server = start_stdio_server(&mut world);
    let workflow =
        parse_json(SCENARIO_WALLPAPER_WORKFLOW_JSON).expect("wallpaper workflow fixture");
    let validation = server.request_ok(
        "workflow.validate",
        Some(wire::object(vec![("workflow", workflow.clone())])),
    );
    let plan_digest = workflow_plan_digest(&validation);
    let run_id = "run-wf-production-authorize-not-approve";
    server.request_ok(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("workflow", workflow),
            ("runId", wire::string(run_id)),
            ("authorizationPlanDigest", wire::string(&plan_digest)),
        ])),
    );
    let card = wait_for_pending_stdio(&mut server, run_id);
    let approval_id = card
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("approvalId")
        .to_string();
    let card_digest = card
        .lookup("cardDigest")
        .and_then(JsonValue::as_str)
        .expect("cardDigest")
        .to_string();

    let authorized = server.request_ok(
        "run.authorize",
        Some(wire::object(vec![
            ("runId", wire::string(run_id)),
            ("approvalId", wire::string(&approval_id)),
            ("expectedCardDigest", wire::string(&card_digest)),
        ])),
    );
    let card_grant_id = authorized
        .lookup("grantId")
        .and_then(JsonValue::as_str)
        .expect("grantId")
        .to_string();
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|c| c.lookup("requireApproval"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    // 给 worker/审批线一个调度窗口：没有 approvals.resolve，worker 只能阻塞在 Approval broker。
    thread::sleep(Duration::from_millis(120));
    let while_waiting = server.request_ok(
        "run.status",
        Some(wire::object(vec![("runId", wire::string(run_id))])),
    );
    assert_eq!(
        while_waiting.lookup("status").and_then(JsonValue::as_str),
        Some("running"),
        "grant alone must not approve the workflow approval node: {while_waiting:?}"
    );
    assert_eq!(
        while_waiting
            .lookup("pendingApprovals")
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    // status.usage 只在 run finish 时写入（运行中为空），这里只断言 grant 尚未消耗（下）。
    let audits = audit_records_for_capability_via_stdio(&mut server, "kitx.desktop.set-wallpaper");
    assert!(
        !audits
            .iter()
            .any(|record| record.lookup("decision").and_then(JsonValue::as_str) == Some("allow")),
        "wallpaper must not execute before approvals.resolve: {audits:?}"
    );
    let grants_while_waiting = grants_list_stdio(&mut server);
    assert_eq!(grants_while_waiting.len(), 3);
    let card_grant = find_grant(&grants_while_waiting, &card_grant_id);
    assert_eq!(
        card_grant
            .lookup("usage")
            .and_then(|u| u.lookup("callsUsed"))
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(card_grant.lookup("revokedAt"), Some(&JsonValue::Null));

    let cancelled = server.request_ok(
        "run.cancel",
        Some(wire::object(vec![("runId", wire::string(run_id))])),
    );
    assert_eq!(
        cancelled.lookup("kind").and_then(JsonValue::as_str),
        Some("workflow")
    );
    assert_eq!(
        cancelled.lookup("cancelled").and_then(JsonValue::as_bool),
        Some(true)
    );
    let terminal = wait_for_terminal_stdio(&mut server, run_id);
    assert_eq!(
        terminal.lookup("status").and_then(JsonValue::as_str),
        Some("cancelled"),
        "cancel while pending after authorize: {terminal:?}"
    );
    for grant in grants_list_stdio(&mut server) {
        assert!(
            grant
                .lookup("revokedAt")
                .and_then(JsonValue::as_integer)
                .is_some(),
            "all plan + card grants must be revoked after cancel: {grant:?}"
        );
    }
    let audits_after =
        audit_records_for_capability_via_stdio(&mut server, "kitx.desktop.set-wallpaper");
    assert!(!audits_after
        .iter()
        .any(|record| record.lookup("decision").and_then(JsonValue::as_str) == Some("allow")));

    server.shutdown();
}

// round27 负例：gated capability 的 gate 带 retry → workflow_scope 不能派生唯一简单 scope；
// 卡面 hint eligible=false(reason=workflow_scope_ambiguous)，run.authorize 拒绝且不新增 Grant。
#[test]
fn stdio_workflow_production_retry_gate_card_is_not_authorize_eligible() {
    let mut world = workflow_production_world("stdio-workflow-production-retry-ineligible");
    let mut server = start_stdio_server(&mut world);
    let workflow =
        parse_json(SCENARIO_WALLPAPER_WORKFLOW_RETRY_JSON).expect("retry workflow fixture");
    let validation = server.request_ok(
        "workflow.validate",
        Some(wire::object(vec![("workflow", workflow.clone())])),
    );
    assert_eq!(
        validation.lookup("valid").and_then(JsonValue::as_bool),
        Some(true),
        "retry workflow must still be valid: {validation:?}"
    );
    let plan_digest = workflow_plan_digest(&validation);
    let run_id = "run-wf-production-retry-gate";
    server.request_ok(
        "run.start",
        Some(wire::object(vec![
            ("kind", wire::string("workflow")),
            ("workflow", workflow),
            ("runId", wire::string(run_id)),
            ("authorizationPlanDigest", wire::string(&plan_digest)),
        ])),
    );
    let card = wait_for_pending_stdio(&mut server, run_id);
    let approval_id = card
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("approvalId")
        .to_string();
    let card_digest = card
        .lookup("cardDigest")
        .and_then(JsonValue::as_str)
        .expect("cardDigest")
        .to_string();
    let scope = card
        .lookup("authorizationScope")
        .expect("authorizationScope hint (ineligible)");
    assert_eq!(
        scope.lookup("eligible").and_then(JsonValue::as_bool),
        Some(false),
        "retry gate must not be eligible for v1 workflow card authorize: {scope:?}"
    );
    assert_eq!(
        scope.lookup("reason").and_then(JsonValue::as_str),
        Some("workflow_scope_ambiguous")
    );
    assert_eq!(
        scope
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .map(|items| items.len()),
        Some(0)
    );

    let error = server.request_error(
        "run.authorize",
        Some(wire::object(vec![
            ("runId", wire::string(run_id)),
            ("approvalId", wire::string(&approval_id)),
            ("expectedCardDigest", wire::string(&card_digest)),
        ])),
    );
    assert_eq!(
        error.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument"),
        "ineligible workflow card: {error:?}"
    );
    assert_eq!(
        error
            .lookup("details")
            .and_then(|details| details.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("workflow_scope_ambiguous")
    );
    let grants = grants_list_stdio(&mut server);
    assert_eq!(
        grants.len(),
        2,
        "no card grant may be inserted for ineligible card: {grants:?}"
    );
    assert!(!grants.iter().any(|grant| {
        grant
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .map(|caps| {
                caps.iter()
                    .any(|cap| cap.as_str() == Some("kitx.desktop.set-wallpaper@1"))
            })
            .unwrap_or(false)
    }));

    let _ = server.request_ok(
        "run.cancel",
        Some(wire::object(vec![("runId", wire::string(run_id))])),
    );
    let terminal = wait_for_terminal_stdio(&mut server, run_id);
    assert_eq!(
        terminal.lookup("status").and_then(JsonValue::as_str),
        Some("cancelled")
    );
    for grant in grants_list_stdio(&mut server) {
        assert!(grant
            .lookup("revokedAt")
            .and_then(JsonValue::as_integer)
            .is_some());
    }
    server.shutdown();
}
