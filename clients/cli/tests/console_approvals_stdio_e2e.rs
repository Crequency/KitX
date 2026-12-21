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
