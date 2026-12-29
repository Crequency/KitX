//! discovery.list CLI 生命周期测试：
//! 1. 未传 --discover 的 node → 成功 ControlResult available:false / discovery_not_enabled；
//! 2. 两个真实 kitx node --listen --discover 进程互相发现后，经 stdio discovery.list 读到真实 snapshot。

use std::io::{BufRead, BufReader, Write};
use std::net::UdpSocket;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_standard::json::{parse_json, JsonValue};

fn fresh_udp_port() -> u16 {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind temp udp socket");
    socket.local_addr().expect("temp udp local_addr").port()
}

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "kitx-cli-discovery-list-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_simple(args: &[&str], requests: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_kitx"))
        .args(args)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env(
            "KITX_STANDARD",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn kitx node");
    child
        .stdin
        .as_mut()
        .expect("child stdin")
        .write_all(requests.as_bytes())
        .expect("write requests");
    child.wait_with_output().expect("wait kitx node")
}

fn frames(output: &Output) -> Vec<JsonValue> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| parse_json(line).expect("stdout line is JSON"))
        .collect()
}

#[test]
fn kitx_node_without_discover_returns_unavailable_discovery_list() {
    let dir = fresh_temp_dir("unavailable");
    let state_dir = dir.join("state");
    let output = run_simple(
        &[
            "node",
            "--stdio",
            "--state-dir",
            state_dir.to_str().expect("state dir utf8"),
        ],
        "{\"protocol\":1,\"id\":\"dl-1\",\"method\":\"discovery.list\"}\n",
    );
    assert!(
        output.status.success(),
        "kitx node exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed = frames(&output);
    assert_eq!(
        parsed[0].lookup("event").and_then(JsonValue::as_str),
        Some("ready")
    );
    let frame = parsed
        .iter()
        .find(|frame| frame.lookup("id").and_then(JsonValue::as_str) == Some("dl-1"))
        .expect("discovery.list response frame");
    assert!(
        frame.lookup("error").is_none(),
        "must not be an ErrorFrame: {frame:?}"
    );
    let result = frame.lookup("result").expect("ControlResult.result");
    assert_eq!(
        result.lookup("available").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        result.lookup("source").and_then(JsonValue::as_str),
        Some("network_discovery")
    );
    assert_eq!(result.lookup("selfNodeId"), Some(&JsonValue::Null));
    assert_eq!(result.lookup("tableTtlMs"), Some(&JsonValue::Null));
    assert_eq!(
        result
            .lookup("peers")
            .and_then(JsonValue::as_array)
            .map(Vec::len),
        Some(0)
    );
    assert_eq!(
        result
            .lookup("unavailableReason")
            .and_then(JsonValue::as_str),
        Some("discovery_not_enabled")
    );
    assert!(result
        .lookup("nowUnixMs")
        .and_then(JsonValue::as_integer)
        .is_some());
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("[discovery] started"),
        "no discovery runner should be started without --discover"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

struct ChildProc {
    label: &'static str,
    child: Child,
    stdin: ChildStdin,
    stdout_rx: Receiver<String>,
    stderr_rx: Receiver<String>,
    node_id: Option<String>,
    bound_addr: Option<String>,
    discovered_peer: Option<String>,
}

impl Drop for ChildProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn reader_thread<R: std::io::Read + Send + 'static>(reader: R) -> Receiver<String> {
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(reader).lines() {
            match line {
                Ok(text) => {
                    if tx.send(text).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    rx
}

fn spawn_node(
    label: &'static str,
    state_dir: &PathBuf,
    udp_port: u16,
    peer_port: u16,
) -> ChildProc {
    let mut child = Command::new(env!("CARGO_BIN_EXE_kitx"))
        .args(["node", "--listen", "127.0.0.1:0", "--state-dir"])
        .arg(state_dir)
        .arg("--discover")
        .arg("--discover-bind")
        .arg(format!("127.0.0.1:{udp_port}"))
        .arg("--discover-peer")
        .arg(format!("127.0.0.1:{peer_port}"))
        .args(["--discover-interval-ms", "100", "--discover-ttl-ms", "5000"])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env(
            "KITX_STANDARD",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("spawn {label} kitx node: {error}"));
    let stdout_rx = reader_thread(child.stdout.take().expect("child stdout"));
    let stderr_rx = reader_thread(child.stderr.take().expect("child stderr"));
    let stdin = child.stdin.take().expect("child stdin");
    ChildProc {
        label,
        child,
        stdin,
        stdout_rx,
        stderr_rx,
        node_id: None,
        bound_addr: None,
        discovered_peer: None,
    }
}

fn parse_node_id(line: &str) -> Option<String> {
    if !line.starts_with("[kitx-cli] listen ") {
        return None;
    }
    let marker = "nodeId=";
    let index = line.find(marker)?;
    let value: String = line[index + marker.len()..]
        .chars()
        .take_while(|ch| !ch.is_whitespace())
        .collect();
    (value.len() == 43).then_some(value)
}

fn parse_bound(line: &str) -> Option<String> {
    let marker = "[kitx-cli] listener bound on ";
    let index = line.find(marker)?;
    let value = line[index + marker.len()..].trim();
    value
        .parse::<std::net::SocketAddr>()
        .ok()
        .map(|_| value.to_string())
}

fn parse_discovered(line: &str) -> Option<String> {
    let rest = line.strip_prefix("[discovery] peer ")?;
    if !rest.contains(" discovered ") {
        return None;
    }
    rest.split_whitespace().next().map(str::to_string)
}

impl ChildProc {
    fn drain_stderr(&mut self) {
        loop {
            match self.stderr_rx.try_recv() {
                Ok(line) => {
                    if let Some(node_id) = parse_node_id(&line) {
                        self.node_id = Some(node_id);
                    }
                    if let Some(bound) = parse_bound(&line) {
                        self.bound_addr = Some(bound);
                    }
                    if let Some(peer) = parse_discovered(&line) {
                        self.discovered_peer = Some(peer);
                    }
                }
                Err(_) => break,
            }
        }
    }

    fn wait_for_response(&self, id: &str, timeout: Duration) -> JsonValue {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!("{}: no response frame with id {id}", self.label);
            }
            match self.stdout_rx.recv_timeout(remaining) {
                Ok(line) => {
                    let frame = parse_json(&line).expect("stdout line is JSON");
                    if frame.lookup("id").and_then(JsonValue::as_str) == Some(id) {
                        return frame;
                    }
                }
                Err(_) => panic!("{}: no response frame with id {id}", self.label),
            }
        }
    }
}

fn wait_exit(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {}
            Err(_) => return None,
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn cli_node_discovery_list_returns_live_runner_snapshot_after_udp_discovery() {
    let root = fresh_temp_dir("live");
    let state_a = root.join("a");
    let state_b = root.join("b");
    let _ = std::fs::create_dir_all(&state_a);
    let _ = std::fs::create_dir_all(&state_b);
    let udp_a = fresh_udp_port();
    let udp_b = fresh_udp_port();
    assert_ne!(udp_a, udp_b);

    let mut a = spawn_node("A", &state_a, udp_a, udp_b);
    let mut b = spawn_node("B", &state_b, udp_b, udp_a);

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        a.drain_stderr();
        b.drain_stderr();
        let a_ready = a.node_id.is_some() && a.bound_addr.is_some() && a.discovered_peer.is_some();
        let b_ready = b.node_id.is_some() && b.bound_addr.is_some() && b.discovered_peer.is_some();
        if a_ready && b_ready {
            break;
        }
        if Instant::now() >= deadline {
            panic!(
                "both nodes must discover each other over real UDP (A node_id={:?} peer={:?}, B node_id={:?} peer={:?})",
                a.node_id, a.discovered_peer, b.node_id, b.discovered_peer
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    a.stdin
        .write_all(b"{\"protocol\":1,\"id\":\"dl-a\",\"method\":\"discovery.list\"}\n")
        .expect("write A discovery.list");
    a.stdin.flush().expect("flush A stdin");
    b.stdin
        .write_all(b"{\"protocol\":1,\"id\":\"dl-b\",\"method\":\"discovery.list\"}\n")
        .expect("write B discovery.list");
    b.stdin.flush().expect("flush B stdin");

    let frame_a = a.wait_for_response("dl-a", Duration::from_secs(10));
    let frame_b = b.wait_for_response("dl-b", Duration::from_secs(10));
    for (frame, self_proc, other_proc) in [(&frame_a, &a, &b), (&frame_b, &b, &a)] {
        assert!(
            frame.lookup("error").is_none(),
            "must be a ControlResult: {frame:?}"
        );
        let result = frame.lookup("result").expect("ControlResult.result");
        assert_eq!(
            result.lookup("available").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            result.lookup("source").and_then(JsonValue::as_str),
            Some("network_discovery")
        );
        assert_eq!(
            result.lookup("selfNodeId").and_then(JsonValue::as_str),
            self_proc.node_id.as_deref(),
            "selfNodeId must be the listener identity nodeId"
        );
        assert_eq!(
            result.lookup("tableTtlMs").and_then(JsonValue::as_integer),
            Some(5000)
        );
        assert_eq!(result.lookup("unavailableReason"), Some(&JsonValue::Null));
        let now = result
            .lookup("nowUnixMs")
            .and_then(JsonValue::as_integer)
            .expect("nowUnixMs") as i64;
        let peers = result
            .lookup("peers")
            .and_then(JsonValue::as_array)
            .expect("peers array");
        let peer = peers
            .iter()
            .find(|peer| {
                peer.lookup("nodeId").and_then(JsonValue::as_str) == other_proc.node_id.as_deref()
            })
            .unwrap_or_else(|| {
                panic!(
                    "{}: discovery.list must include the other live node (peers={peers:?})",
                    self_proc.label
                )
            });
        assert_eq!(
            peer.lookup("trust").and_then(JsonValue::as_str),
            Some("discovered")
        );
        assert_eq!(
            peer.lookup("fresh").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            peer.lookup("dialable").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            peer.lookup("certificateExpiresAtUnixMs"),
            Some(&JsonValue::Null)
        );
        assert_eq!(peer.lookup("account"), Some(&JsonValue::Null));
        assert!(peer.lookup("lastSource").is_none());
        let last_announced = peer
            .lookup("lastAnnouncedUnixMs")
            .and_then(JsonValue::as_integer)
            .expect("lastAnnouncedUnixMs") as i64;
        let expires = peer
            .lookup("expiresAtUnixMs")
            .and_then(JsonValue::as_integer)
            .expect("expiresAtUnixMs") as i64;
        assert_eq!(
            expires,
            last_announced + 5000,
            "expiresAtUnixMs = sender timestamp + table TTL"
        );
        assert!(
            now < expires,
            "fresh entry must not be expired at nowUnixMs"
        );
        assert!(
            peer.lookup("seq")
                .and_then(JsonValue::as_integer)
                .unwrap_or(0)
                >= 1,
            "announce seq is positive"
        );
        let endpoints = peer
            .lookup("endpoints")
            .and_then(JsonValue::as_array)
            .expect("endpoints array");
        let other_bound = other_proc.bound_addr.as_deref().expect("other bound addr");
        assert!(
            endpoints
                .iter()
                .any(|endpoint| endpoint.as_str() == Some(other_bound)),
            "{}: endpoints must include the other listener's advertised endpoint {other_bound}: {endpoints:?}",
            self_proc.label
        );
    }

    let _ = a
        .stdin
        .write_all(b"{\"protocol\":1,\"id\":\"s-a\",\"method\":\"shutdown\"}\n");
    let _ = b
        .stdin
        .write_all(b"{\"protocol\":1,\"id\":\"s-b\",\"method\":\"shutdown\"}\n");
    let a_status = wait_exit(&mut a.child, Duration::from_secs(15));
    let b_status = wait_exit(&mut b.child, Duration::from_secs(15));
    assert!(
        a_status.map(|status| status.success()).unwrap_or(false),
        "A should exit cleanly: {a_status:?}"
    );
    assert!(
        b_status.map(|status| status.success()).unwrap_or(false),
        "B should exit cleanly: {b_status:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}
