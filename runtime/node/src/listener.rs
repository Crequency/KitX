//! M3 Node 监听入口：TcpListener accept → KSH-1 握手 → kitx_remote::NetworkTransport → RemoteService。
//!
//! R3P1-03 修复（shutdown 竞态 / 会话泄漏）：
//! - 会话表用 Weak<NetworkTransport>；snapshot() 会 prune 已结束（strong_count==0）的会话。
//! - shutdown：置 stop → join accept 线程 → 等待 active_handshakes == 0（Condvar，带超时）→
//!   关闭全部仍存活会话。stop 后完成的握手在 NetworkTransport::start 之前被丢弃（并 close）。
//! - ListenerReport.pending_handshakes 暴露等待超时后仍在握手的线程数（正常应为 0）。

use std::fmt;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kitx_network::{
    handshake_as_server, Clock, CloseReason, CryptoSuite, HandshakeConfig, IdentityProvider,
    TcpFrameParts,
};
use kitx_remote::{NetworkTransport, RemoteService};

#[derive(Debug)]
pub enum ListenerError {
    Io(io::Error),
    Network(String),
    Thread(String),
}

impl fmt::Display for ListenerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ListenerError::Io(error) => write!(formatter, "listener io error: {error}"),
            ListenerError::Network(message) => {
                write!(formatter, "listener network error: {message}")
            }
            ListenerError::Thread(message) => write!(formatter, "listener thread error: {message}"),
        }
    }
}

impl std::error::Error for ListenerError {}

impl From<io::Error> for ListenerError {
    fn from(error: io::Error) -> Self {
        ListenerError::Io(error)
    }
}

/// 监听配置。bind 可用 127.0.0.1:0 让 OS 分配临时端口（测试用），实际端口从 local_addr() 取。
#[derive(Clone, Debug)]
pub struct ListenerConfig {
    pub bind: SocketAddr,
    /// KSH-1 握手 / 会话参数（peer policy、套件、时限、帧上限）。
    pub handshake: HandshakeConfig,
    /// 同时进行握手的连接上限（accept 后超过即丢弃并计数；防半开连接耗尽线程）。
    pub max_handshakes: usize,
    /// 非阻塞 accept 的轮询间隔（毫秒）。
    pub accept_poll_ms: u64,
}

impl ListenerConfig {
    pub fn new(bind: SocketAddr) -> Self {
        Self {
            bind,
            handshake: HandshakeConfig::default(),
            max_handshakes: 16,
            accept_poll_ms: 10,
        }
    }

    pub fn with_handshake(mut self, handshake: HandshakeConfig) -> Self {
        self.handshake = handshake;
        self
    }

    pub fn with_max_handshakes(mut self, max_handshakes: usize) -> Self {
        self.max_handshakes = max_handshakes.max(1);
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct ListenerSnapshot {
    pub bound_addr: Option<SocketAddr>,
    pub accepted_sessions: usize,
    pub handshake_failures: usize,
    pub rejected_over_limit: usize,
    /// 当前仍存活（Weak 仍可升级）的会话数；snapshot() 会先 prune 已结束的。
    pub held_sessions: usize,
    pub active_handshakes: usize,
    pub running: bool,
}

#[derive(Clone, Debug)]
pub struct ListenerReport {
    pub bound_addr: SocketAddr,
    pub accepted_sessions: usize,
    pub handshake_failures: usize,
    pub rejected_over_limit: usize,
    pub closed_sessions: usize,
    pub accept_thread_joined: bool,
    /// 等待超时后仍未完成的握手线程数（正常应为 0）。
    pub pending_handshakes: usize,
}

struct ListenerShared {
    stop: AtomicBool,
    accepted_sessions: AtomicUsize,
    handshake_failures: AtomicUsize,
    rejected_over_limit: AtomicUsize,
    active_handshakes: AtomicUsize,
    handshake_done: Mutex<()>,
    handshake_done_signal: Condvar,
    /// 仅 Weak：会话结束（reader 线程退出）后 strong_count 归零，可在 snapshot/shutdown 时 prune。
    sessions: Mutex<Vec<Weak<NetworkTransport>>>,
}

impl ListenerShared {
    fn handshake_finished(&self) {
        self.active_handshakes.fetch_sub(1, Ordering::SeqCst);
        let _guard = self
            .handshake_done
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.handshake_done_signal.notify_all();
    }

    fn prune_sessions(&self) -> usize {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sessions.retain(|session| session.strong_count() > 0);
        sessions.len()
    }

    fn take_live_sessions(&self) -> Vec<Arc<NetworkTransport>> {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let weaks: Vec<Weak<NetworkTransport>> = std::mem::take(&mut *sessions);
        weaks
            .into_iter()
            .filter_map(|weak| weak.upgrade())
            .collect()
    }
}

/// 正在运行的 Node TCP 监听器。Drop 时若尚未 shutdown 会 stop + join accept 线程。
pub struct NodeListener {
    bound_addr: SocketAddr,
    shared: Arc<ListenerShared>,
    accept_thread: Option<JoinHandle<()>>,
    running: bool,
}

impl NodeListener {
    /// 绑定并启动 accept 线程。service 会交给每条通过握手的会话作为入站 RemoteService。
    pub fn start(
        config: ListenerConfig,
        service: Arc<RemoteService>,
        identity: Arc<dyn IdentityProvider>,
        crypto: Arc<dyn CryptoSuite>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ListenerError> {
        let listener = TcpListener::bind(config.bind)?;
        listener.set_nonblocking(true)?;
        let bound_addr = listener.local_addr()?;
        let shared = Arc::new(ListenerShared {
            stop: AtomicBool::new(false),
            accepted_sessions: AtomicUsize::new(0),
            handshake_failures: AtomicUsize::new(0),
            rejected_over_limit: AtomicUsize::new(0),
            active_handshakes: AtomicUsize::new(0),
            handshake_done: Mutex::new(()),
            handshake_done_signal: Condvar::new(),
            sessions: Mutex::new(Vec::new()),
        });
        let thread_shared = Arc::clone(&shared);
        let thread_config = config.clone();
        let name = format!("kitx-node-listener-{bound_addr}");
        let handle = thread::Builder::new()
            .name(name)
            .spawn(move || {
                accept_loop(
                    listener,
                    thread_shared,
                    thread_config,
                    service,
                    identity,
                    crypto,
                    clock,
                );
            })
            .map_err(|error| ListenerError::Thread(error.to_string()))?;
        Ok(Self {
            bound_addr,
            shared,
            accept_thread: Some(handle),
            running: true,
        })
    }

    /// 实际监听地址（bind 端口为 0 时由 OS 分配）。
    pub fn local_addr(&self) -> SocketAddr {
        self.bound_addr
    }

    pub fn is_running(&self) -> bool {
        self.running && !self.shared.stop.load(Ordering::SeqCst)
    }

    pub fn snapshot(&self) -> ListenerSnapshot {
        let held_sessions = self.shared.prune_sessions();
        ListenerSnapshot {
            bound_addr: Some(self.bound_addr),
            accepted_sessions: self.shared.accepted_sessions.load(Ordering::Relaxed),
            handshake_failures: self.shared.handshake_failures.load(Ordering::Relaxed),
            rejected_over_limit: self.shared.rejected_over_limit.load(Ordering::Relaxed),
            held_sessions,
            active_handshakes: self.shared.active_handshakes.load(Ordering::SeqCst),
            running: self.is_running(),
        }
    }

    /// 停止 accept、等待握手线程结束、关闭已建立会话。幂等。
    pub fn shutdown(&mut self) -> ListenerReport {
        self.shutdown_with_timeout(Duration::from_secs(15))
    }

    /// 同 shutdown，但等待握手线程的上限可指定（默认 shutdown 15s，大于默认 handshake_timeout 10s）。
    pub fn shutdown_with_timeout(&mut self, wait: Duration) -> ListenerReport {
        if !self.running {
            return ListenerReport {
                bound_addr: self.bound_addr,
                accepted_sessions: self.shared.accepted_sessions.load(Ordering::Relaxed),
                handshake_failures: self.shared.handshake_failures.load(Ordering::Relaxed),
                rejected_over_limit: self.shared.rejected_over_limit.load(Ordering::Relaxed),
                closed_sessions: 0,
                accept_thread_joined: false,
                pending_handshakes: self.shared.active_handshakes.load(Ordering::SeqCst),
            };
        }
        self.shared.stop.store(true, Ordering::SeqCst);
        let accept_thread_joined = match self.accept_thread.take() {
            Some(handle) => handle.join().is_ok(),
            None => false,
        };
        // R3P1-03：等所有 in-flight 握手结束（它们会看到 stop 并放弃建 transport）。
        let deadline = Instant::now() + wait;
        {
            let mut guard = self
                .shared
                .handshake_done
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while self.shared.active_handshakes.load(Ordering::SeqCst) > 0 {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (next, _) = self
                    .shared
                    .handshake_done_signal
                    .wait_timeout(guard, deadline - now)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard = next;
            }
        }
        let pending_handshakes = self.shared.active_handshakes.load(Ordering::SeqCst);
        let sessions = self.shared.take_live_sessions();
        let closed_sessions = sessions.len();
        for transport in sessions {
            transport.close();
        }
        self.running = false;
        ListenerReport {
            bound_addr: self.bound_addr,
            accepted_sessions: self.shared.accepted_sessions.load(Ordering::Relaxed),
            handshake_failures: self.shared.handshake_failures.load(Ordering::Relaxed),
            rejected_over_limit: self.shared.rejected_over_limit.load(Ordering::Relaxed),
            closed_sessions,
            accept_thread_joined,
            pending_handshakes,
        }
    }
}

impl Drop for NodeListener {
    fn drop(&mut self) {
        if self.running {
            let _ = self.shutdown();
        }
    }
}

fn accept_loop(
    listener: TcpListener,
    shared: Arc<ListenerShared>,
    config: ListenerConfig,
    service: Arc<RemoteService>,
    identity: Arc<dyn IdentityProvider>,
    crypto: Arc<dyn CryptoSuite>,
    clock: Arc<dyn Clock>,
) {
    let poll = Duration::from_millis(config.accept_poll_ms.max(1));
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _peer)) => {
                let active = shared.active_handshakes.fetch_add(1, Ordering::SeqCst) + 1;
                if active > config.max_handshakes {
                    shared.active_handshakes.fetch_sub(1, Ordering::SeqCst);
                    shared.rejected_over_limit.fetch_add(1, Ordering::Relaxed);
                    drop(stream);
                    continue;
                }
                let thread_service = Arc::clone(&service);
                let thread_identity = Arc::clone(&identity);
                let thread_crypto = Arc::clone(&crypto);
                let thread_clock = Arc::clone(&clock);
                let thread_shared = Arc::clone(&shared);
                let handshake = config.handshake.clone();
                let spawned = thread::Builder::new()
                    .name("kitx-node-session".to_string())
                    .spawn(move || {
                        handle_connection(
                            stream,
                            handshake,
                            thread_service,
                            thread_identity,
                            thread_crypto,
                            thread_clock,
                            &thread_shared,
                        );
                        thread_shared.handshake_finished();
                    });
                if spawned.is_err() {
                    shared.handshake_failures.fetch_add(1, Ordering::Relaxed);
                    shared.handshake_finished();
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(poll),
            Err(_) => {
                if shared.stop.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn handle_connection(
    stream: TcpStream,
    handshake: HandshakeConfig,
    service: Arc<RemoteService>,
    identity: Arc<dyn IdentityProvider>,
    crypto: Arc<dyn CryptoSuite>,
    clock: Arc<dyn Clock>,
    shared: &ListenerShared,
) {
    if stream.set_nonblocking(false).is_err() {
        shared.handshake_failures.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let _ = stream.set_nodelay(true);
    let parts = match TcpFrameParts::from_stream(stream, handshake.max_frame_len) {
        Ok(parts) => parts,
        Err(_) => {
            shared.handshake_failures.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    let connection = parts.into_connection();
    let mut outcome = match handshake_as_server(
        connection,
        identity.as_ref(),
        crypto,
        Arc::clone(&clock),
        &handshake,
    ) {
        Ok(outcome) => outcome,
        Err(_) => {
            shared.handshake_failures.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    // R3P1-03：shutdown 可能在握手期间发生；stop 后绝不登记新会话（主动 close 会话）。
    if shared.stop.load(Ordering::SeqCst) {
        let _ = outcome.session.close(CloseReason::Normal);
        return;
    }
    shared.accepted_sessions.fetch_add(1, Ordering::Relaxed);
    // NetworkTransport::start 内部起 reader 线程：入站 Call/Cancel/ResourceRead 交给 RemoteService::handle。
    let transport = NetworkTransport::start(outcome.session, Some(service), clock);
    if let Ok(mut sessions) = shared.sessions.lock() {
        sessions.push(Arc::downgrade(&transport));
    }
    // transport 的 Arc 在 reader 线程结束时释放；此处局部 Arc 离开作用域后只剩 weak 可探测结束。
    drop(transport);
}
