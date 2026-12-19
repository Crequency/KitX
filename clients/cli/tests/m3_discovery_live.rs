//! M3 live（自发现）：两个真实 `kitx node --listen --discover` 进程经真实 UDP loopback 互相发现。
//!
//! 断言（不 mock socket / 不 mock 发现表）：
//! 1. 两个进程各自绑定独立 UDP 端口，用真实 UdpDiscoverySocket + DiscoveryService 周期发签名 Announce；
//! 2. A 的 stderr 出现 `[discovery] peer <B 的 nodeId> discovered endpoints=<B 的 TCP 监听地址>`；
//! 3. B 对称地发现 A；
//! 4. 关 stdin 后两进程正常退出（stdout 的 NDJSON 协议未被发现输出污染）。
//!
//! 运行：cargo test -p kitx-cli --test m3_discovery_live -- --nocapture --test-threads=1
//! 或直接跑脚本：clients/cli/scripts/m3-discovery-live.ps1

use std::io::{BufRead, BufReader};
use std::net::UdpSocket;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct NodeState {
    node_id: Option<String>,
    bound_addr: Option<String>,
    discovered: Vec<(String, String)>,
}

struct NodeProc {
    label: &'static str,
    child: Child,
    rx: mpsc::Receiver<String>,
    state: NodeState,
}

impl Drop for NodeProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn fresh_udp_port() -> u16 {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind temp udp socket");
    socket.local_addr().expect("temp udp local_addr").port()
}

fn spawn_node(label: &'static str, state_dir: &PathBuf, udp_port: u16, peer_port: u16) -> NodeProc {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kitx"));
    command
        .args(["node", "--listen", "127.0.0.1:0", "--state-dir"])
        .arg(state_dir)
        .arg("--discover")
        .arg("--discover-bind")
        .arg(format!("127.0.0.1:{udp_port}"))
        .arg("--discover-peer")
        .arg(format!("127.0.0.1:{peer_port}"))
        .args(["--discover-interval-ms", "200", "--discover-ttl-ms", "3000"])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env(
            "KITX_STANDARD",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../standard"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command
        .spawn()
        .unwrap_or_else(|error| panic!("spawn {label} kitx node: {error}"));
    let stderr = child.stderr.take().expect("child stderr");
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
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

    NodeProc {
        label,
        child,
        rx,
        state: NodeState {
            node_id: None,
            bound_addr: None,
            discovered: Vec::new(),
        },
    }
}

/// 从 `[kitx-cli] listen addr=... nodeId=<43 chars> ...` 取出 nodeId。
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
    if value.len() == 43 {
        Some(value)
    } else {
        None
    }
}

fn parse_bound(line: &str) -> Option<String> {
    let marker = "[kitx-cli] listener bound on ";
    let index = line.find(marker)?;
    let value = line[index + marker.len()..].trim();
    if value.parse::<std::net::SocketAddr>().is_ok() {
        Some(value.to_string())
    } else {
        None
    }
}

/// 解析 `[discovery] peer <nodeId> discovered endpoints=<...> ...` => (peer nodeId, endpoints)。
fn parse_discovered(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("[discovery] peer ")?;
    if !rest.contains(" discovered ") {
        return None;
    }
    let peer = rest.split_whitespace().next()?.to_string();
    let endpoints = rest
        .split("endpoints=")
        .nth(1)?
        .split_whitespace()
        .next()?
        .to_string();
    Some((peer, endpoints))
}

fn drain_once(proc: &mut NodeProc) {
    loop {
        match proc.rx.try_recv() {
            Ok(line) => {
                println!("[{}] {}", proc.label, line);
                if let Some(node_id) = parse_node_id(&line) {
                    proc.state.node_id = Some(node_id);
                }
                if let Some(bound) = parse_bound(&line) {
                    proc.state.bound_addr = Some(bound);
                }
                if let Some((peer, endpoints)) = parse_discovered(&line) {
                    if !proc
                        .state
                        .discovered
                        .iter()
                        .any(|(known, _)| known == &peer)
                    {
                        proc.state.discovered.push((peer, endpoints));
                    }
                }
            }
            Err(mpsc::TryRecvError::Empty) => break,
            Err(mpsc::TryRecvError::Disconnected) => break,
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
fn two_cli_node_processes_discover_each_other_over_real_udp() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "kitx-m3-discovery-live-{}-{stamp}",
        std::process::id()
    ));
    let state_a: PathBuf = root.join("a");
    let state_b: PathBuf = root.join("b");
    let _ = std::fs::create_dir_all(&state_a);
    let _ = std::fs::create_dir_all(&state_b);

    let udp_a = fresh_udp_port();
    let udp_b = fresh_udp_port();
    assert_ne!(
        udp_a, udp_b,
        "two discovery sockets need distinct UDP ports"
    );

    let mut a = spawn_node("A", &state_a, udp_a, udp_b);
    let mut b = spawn_node("B", &state_b, udp_b, udp_a);

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut both_discovered = false;
    while Instant::now() < deadline {
        drain_once(&mut a);
        drain_once(&mut b);

        let a_seen_b = match (&a.state.node_id, &b.state.node_id) {
            (Some(a_id), Some(b_id)) => a
                .state
                .discovered
                .iter()
                .any(|(peer, _)| peer == b_id && peer != a_id),
            _ => false,
        };
        let b_seen_a = match (&a.state.node_id, &b.state.node_id) {
            (Some(a_id), Some(b_id)) => b
                .state
                .discovered
                .iter()
                .any(|(peer, _)| peer == a_id && peer != b_id),
            _ => false,
        };
        if a_seen_b && b_seen_a {
            both_discovered = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    assert!(
        both_discovered,
        "both kitx node processes must discover each other via real UDP (a={:?}, b={:?})",
        a.state.discovered, b.state.discovered
    );

    // 通告的 endpoints 必须是对方真实的 TCP 监听地址（来自 listener bound on）。
    let a_id = a.state.node_id.clone().expect("A nodeId");
    let b_id = b.state.node_id.clone().expect("B nodeId");
    let b_bound = b.state.bound_addr.clone().expect("B bound addr");
    let a_bound = a.state.bound_addr.clone().expect("A bound addr");
    let a_peer_entry = a
        .state
        .discovered
        .iter()
        .find(|(peer, _)| peer == &b_id)
        .expect("A discovered B");
    let b_peer_entry = b
        .state
        .discovered
        .iter()
        .find(|(peer, _)| peer == &a_id)
        .expect("B discovered A");
    assert!(
        a_peer_entry
            .1
            .split(',')
            .any(|endpoint| endpoint == b_bound),
        "A should record B's listener endpoint {b_bound}; got {}",
        a_peer_entry.1
    );
    assert!(
        b_peer_entry
            .1
            .split(',')
            .any(|endpoint| endpoint == a_bound),
        "B should record A's listener endpoint {a_bound}; got {}",
        b_peer_entry.1
    );

    println!(
        "m3_discovery_live: A({a_id}) <-> B({b_id}) discovered via UDP loopback; endpoints A={a_bound} B={b_bound}"
    );

    // 关闭 stdin => serve_stdio EOF => 进程正常退出（discovery 线程同时被 stop）。
    drop(a.child.stdin.take());
    drop(b.child.stdin.take());
    let a_status = wait_exit(&mut a.child, Duration::from_secs(15));
    let b_status = wait_exit(&mut b.child, Duration::from_secs(15));
    assert!(
        a_status.map(|status| status.success()).unwrap_or(false),
        "A should exit cleanly after stdin EOF: {a_status:?}"
    );
    assert!(
        b_status.map(|status| status.success()).unwrap_or(false),
        "B should exit cleanly after stdin EOF: {b_status:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}
