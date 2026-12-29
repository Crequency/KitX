//! 线程化发现驱动：把 [DiscoveryService] + 真实 [UdpDiscoverySocket] 跑成一个后台循环。
//!
//! Node/CLI 只需调用 [spawn_discovery_runner]：线程内周期 `build_announce` → 对引导 peer / 组播组
//! `send_to` → `recv_from`（带读超时轮询）→ `handle_datagram` → `tick` 驱逐过期记录；
//! 每个可观察事件通过回调 [DiscoveryNotice] 交给调用方（CLI 打 stderr，测试断言）。
//!
//! 这里**没有**内存 socket 替身：`spawn_discovery_runner` 内部一定是 `UdpDiscoverySocket::bind`
//! 绑定真实 UDP 端口（loopback 或 LAN 地址）。测试用真实 loopback UDP 跑两个 runner 互相发现。
//!
//! 发现只产生 `Discovered`/`Updated` 线索；`Verified` 只能由握手成功后另调
//! `DiscoveryService::mark_session_verified` 产生（不在本循环内）。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::clock::Clock;
use crate::crypto::CryptoSuite;
use crate::error::{ErrorCode, NetworkError, Result};
use crate::identity::{AccountKey, DeviceTrustState, IdentityProvider, NodeId, PeerIdentity};

use super::announce::{ANNOUNCE_MAX_BYTES, MAX_ANNOUNCE_ENDPOINTS};
use super::socket::{DiscoverySocket, UdpDiscoverySocket};
use super::{DiscoveryOutcome, DiscoveryService, IgnoreReason, PeerRecord};

pub const DEFAULT_ANNOUNCE_INTERVAL_MS: u64 = 1_000;
pub const DEFAULT_TABLE_TTL_MS: i64 = 7_000;
pub const DEFAULT_POLL_TIMEOUT_MS: u64 = 100;

/// 一个发现循环的配置。
#[derive(Clone, Debug)]
pub struct DiscoveryRunnerConfig {
    /// UDP 绑定地址（`127.0.0.1:0` 由 OS 取临时端口；双进程指针式演示用固定端口）。
    pub bind_addr: SocketAddr,
    /// 放进 Announce 的本机 TCP 端点（通常就是 NodeListener 的 `local_addr`）。
    pub advertised_endpoints: Vec<SocketAddr>,
    /// 引导 peer：每个公告周期都向这些 UDP 地址发送 Announce。
    pub bootstrap_peers: Vec<SocketAddr>,
    /// 可选 IPv4 组播组（同时作为目的地址发送；绑定时会 join）。
    pub multicast_group: Option<SocketAddr>,
    pub announce_interval_ms: u64,
    pub table_ttl_ms: i64,
    pub poll_timeout_ms: u64,
    /// 每个循环最多 drain 的数据报数（防止单次 tick 被洪泛拖住）。
    pub max_drain_per_tick: usize,
}

impl Default for DiscoveryRunnerConfig {
    fn default() -> Self {
        DiscoveryRunnerConfig {
            bind_addr: SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
            advertised_endpoints: Vec::new(),
            bootstrap_peers: Vec::new(),
            multicast_group: None,
            announce_interval_ms: DEFAULT_ANNOUNCE_INTERVAL_MS,
            table_ttl_ms: DEFAULT_TABLE_TTL_MS,
            poll_timeout_ms: DEFAULT_POLL_TIMEOUT_MS,
            max_drain_per_tick: 64,
        }
    }
}

/// 发现表的只读快照条目：拨号方用 `snapshot()` 取候选。
/// **endpoints 只是线索** —— 必须真握手 + 证书验证后才可信；trust=Discovered 不等于已认证。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerSnapshot {
    pub node_id: NodeId,
    pub endpoints: Vec<SocketAddr>,
    pub trust: DeviceTrustState,
    pub seq: u64,
    pub last_announced_unix_ms: i64,
    /// 该发现条目按 TTL 过期的时间 = `last_announced_unix_ms + table_ttl_ms`。
    pub expires_at_unix_ms: i64,
    pub certificate_expires_at_unix_ms: Option<i64>,
    pub account: Option<AccountKey>,
}

impl PeerSnapshot {
    fn from_record(record: &PeerRecord, table_ttl_ms: i64) -> Self {
        PeerSnapshot {
            node_id: record.node_id,
            endpoints: record.endpoints.clone(),
            trust: record.trust,
            seq: record.seq,
            last_announced_unix_ms: record.last_announced_unix_ms,
            expires_at_unix_ms: record.last_announced_unix_ms.saturating_add(table_ttl_ms),
            certificate_expires_at_unix_ms: record.certificate_expires_at_unix_ms,
            account: record.account.clone(),
        }
    }

    /// 发现条目在 `now_unix_ms` 时是否仍在 TTL 内（不等于可信，也不等于可达）。
    pub fn is_fresh(&self, now_unix_ms: i64) -> bool {
        now_unix_ms < self.expires_at_unix_ms
    }

    /// 是否具备拨号候选资格：未 Blocked/Revoked 且至少有一个通告 endpoint。
    /// 仍需真正握手并用证书验证身份；调用方不能因为 trust=Discovered 就跳过身份校验。
    pub fn is_dialable(&self) -> bool {
        matches!(
            self.trust,
            DeviceTrustState::Discovered | DeviceTrustState::Verified | DeviceTrustState::Shared
        ) && !self.endpoints.is_empty()
    }
}

/// 发现循环里可观察的事件。`to_line()` 给出稳定的单行文本（CLI 写 stderr，测试可解析）。
#[derive(Clone, Debug)]
pub enum DiscoveryNotice {
    Started {
        node_id: NodeId,
        udp_local_addr: SocketAddr,
        destinations: Vec<SocketAddr>,
    },
    /// 首次见到该 NodeId（trus t 一定是 Discovered）。
    Discovered(PeerRecord),
    /// 已见 NodeId 的地址/序号更新。
    Updated(PeerRecord),
    /// 合法但不采信（重放/自我/被阻断）。
    Ignored {
        reason: IgnoreReason,
        source: SocketAddr,
    },
    /// TTL 驱逐。
    Expired(NodeId),
    /// 收到但被拒（验签失败、格式错、时间窗外等）。
    Rejected {
        source: SocketAddr,
        code: ErrorCode,
        message: String,
    },
    /// 发送 Announce 失败（例如目标地址不可达）。
    SendFailed {
        destination: SocketAddr,
        code: ErrorCode,
        message: String,
    },
    Stopped,
}

fn ignore_reason_text(reason: IgnoreReason) -> &'static str {
    match reason {
        IgnoreReason::DuplicateSequence => "duplicate-sequence",
        IgnoreReason::SelfAnnounce => "self",
        IgnoreReason::BlockedPeer => "blocked-peer",
    }
}

fn endpoints_text(endpoints: &[SocketAddr]) -> String {
    endpoints
        .iter()
        .map(|addr| addr.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

impl DiscoveryNotice {
    /// 稳定的一行文本；不含换行（错误 message 里若有换行会被替换为空格）。
    pub fn to_line(&self) -> String {
        let sanitize = |text: &str| text.replace('\r', " ").replace('\n', " ");
        match self {
            DiscoveryNotice::Started {
                node_id,
                udp_local_addr,
                destinations,
            } => format!(
                "[discovery] started nodeId={} udp={} destinations={}",
                node_id,
                udp_local_addr,
                endpoints_text(destinations)
            ),
            DiscoveryNotice::Discovered(record) => format!(
                "[discovery] peer {} discovered endpoints={} source={} seq={} trust={}",
                record.node_id,
                endpoints_text(&record.endpoints),
                record.last_source,
                record.seq,
                record.trust.as_str()
            ),
            DiscoveryNotice::Updated(record) => format!(
                "[discovery] peer {} updated endpoints={} source={} seq={} trust={}",
                record.node_id,
                endpoints_text(&record.endpoints),
                record.last_source,
                record.seq,
                record.trust.as_str()
            ),
            DiscoveryNotice::Ignored { reason, source } => format!(
                "[discovery] ignored reason={} source={}",
                ignore_reason_text(*reason),
                source
            ),
            DiscoveryNotice::Expired(node_id) => format!("[discovery] peer {} expired", node_id),
            DiscoveryNotice::Rejected {
                source,
                code,
                message,
            } => format!(
                "[discovery] rejected code={} source={} message={}",
                code.as_str(),
                source,
                sanitize(message)
            ),
            DiscoveryNotice::SendFailed {
                destination,
                code,
                message,
            } => format!(
                "[discovery] send-failed code={} destination={} message={}",
                code.as_str(),
                destination,
                sanitize(message)
            ),
            DiscoveryNotice::Stopped => "[discovery] stopped".to_string(),
        }
    }
}

/// 正在运行的发现循环句柄；drop 或 [DiscoveryRunner::stop] 会发出停止并 join 线程。
///
/// 除事件回调外，还提供**发现结果查询**（[DiscoveryRunner::snapshot] / [DiscoveryRunner::peer]）：
/// 拨号方应使用 snapshot 里的 endpoint 建立 KSH-1 会话，而不是从别处拿静态地址。
/// 循环本身**不会**调用 mark_session_verified —— trust 保持 Discovered，直到调用方在握手成功后
/// 显式调用 [DiscoveryRunner::mark_session_verified]。
pub struct DiscoveryRunner {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    service: Arc<Mutex<DiscoveryService>>,
    table_ttl_ms: i64,
}

fn lock_service(service: &Arc<Mutex<DiscoveryService>>) -> MutexGuard<'_, DiscoveryService> {
    service
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl DiscoveryRunner {
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }

    pub fn is_running(&self) -> bool {
        self.join
            .as_ref()
            .map(|join| !join.is_finished())
            .unwrap_or(false)
    }

    pub fn table_ttl_ms(&self) -> i64 {
        self.table_ttl_ms
    }

    /// 本机发现身份 NodeId（来自本地 identity 的证书视图）。
    pub fn local_node_id(&self) -> NodeId {
        lock_service(&self.service).local_node_id()
    }

    /// 发现表的只读、可克隆句柄：只暴露 snapshot/local_node_id/table_ttl_ms，
    /// 不暴露 stop/mark_* 等写操作。组合根可把它注入只读消费者（如 Node 的 `discovery.list`），
    /// 同时继续由自己持有 runner 并负责停止。
    pub fn view(&self) -> DiscoveryView {
        DiscoveryView {
            service: Arc::clone(&self.service),
            table_ttl_ms: self.table_ttl_ms,
        }
    }

    /// 发现表当前快照（按 NodeId 升序）。空表示尚无发现。
    pub fn snapshot(&self) -> Vec<PeerSnapshot> {
        self.view().snapshot()
    }

    /// 按 NodeId 取一个发现条目（含 endpoints / trust / expiry）。
    pub fn peer(&self, node_id: &NodeId) -> Option<PeerSnapshot> {
        self.view().peer(node_id)
    }

    /// 握手成功后由拨号方显式调用：把对端从 Discovered 提升为 Verified（并记录账户/证书到期）。
    /// 循环本身不会调用它；握手前 trust 仍是 Discovered。
    pub fn mark_session_verified(&self, peer: &PeerIdentity, now_unix_ms: i64) -> Result<()> {
        lock_service(&self.service).mark_session_verified(peer, now_unix_ms)
    }

    /// 标记对端已吊销（不可再被 mark_session_verified 升回 Verified）。
    pub fn mark_revoked(&self, node_id: NodeId) -> bool {
        lock_service(&self.service).mark_revoked(node_id)
    }
}

impl Drop for DiscoveryRunner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 发现表的只读句柄（`DiscoveryRunner::view()`）。clone 共享同一个发现表，
/// 不拥有线程生命周期；runner 被 stop/drop 后句柄仍可读取最后快照（不再更新）。
#[derive(Clone)]
pub struct DiscoveryView {
    service: Arc<Mutex<DiscoveryService>>,
    table_ttl_ms: i64,
}

impl DiscoveryView {
    pub fn table_ttl_ms(&self) -> i64 {
        self.table_ttl_ms
    }

    /// 本机发现身份 NodeId（来自 DiscoveryService 的本地证书视图）。
    pub fn local_node_id(&self) -> NodeId {
        lock_service(&self.service).local_node_id()
    }

    /// 发现表当前快照（按 NodeId 升序，与 `DiscoveryRunner::snapshot()` 同口径）。
    pub fn snapshot(&self) -> Vec<PeerSnapshot> {
        let service = lock_service(&self.service);
        service
            .table()
            .records()
            .map(|record| PeerSnapshot::from_record(record, self.table_ttl_ms))
            .collect()
    }

    /// 按 NodeId 取一个发现条目（含 endpoints / trust / expiry）。
    pub fn peer(&self, node_id: &NodeId) -> Option<PeerSnapshot> {
        let service = lock_service(&self.service);
        service
            .table()
            .get(node_id)
            .map(|record| PeerSnapshot::from_record(record, self.table_ttl_ms))
    }
}

/// 绑定真实 UDP socket、启动发现线程。返回句柄；`Started` 事件在返回前已同步回调一次。
pub fn spawn_discovery_runner(
    config: DiscoveryRunnerConfig,
    crypto: Arc<dyn CryptoSuite>,
    identity: Arc<dyn IdentityProvider>,
    clock: Arc<dyn Clock>,
    on_notice: Box<dyn Fn(DiscoveryNotice) + Send + 'static>,
) -> Result<DiscoveryRunner> {
    if config.announce_interval_ms == 0 {
        return Err(NetworkError::new(
            ErrorCode::Unsupported,
            "discovery announce_interval_ms must be > 0",
        ));
    }
    if config.table_ttl_ms <= 0 {
        return Err(NetworkError::new(
            ErrorCode::Unsupported,
            "discovery table_ttl_ms must be > 0",
        ));
    }
    // 空 advertised_endpoints = 被动模式（只收公告/验签/tick，不发送 Announce）。
    if config.advertised_endpoints.len() > MAX_ANNOUNCE_ENDPOINTS {
        return Err(NetworkError::new(
            ErrorCode::AnnounceMalformed,
            "discovery advertised_endpoints must be <= MAX_ANNOUNCE_ENDPOINTS",
        ));
    }

    let multicast_ipv4: Option<Ipv4Addr> = match &config.multicast_group {
        Some(group) => match group.ip() {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => {
                return Err(NetworkError::new(
                    ErrorCode::Unsupported,
                    "discovery multicast group must be IPv4",
                ))
            }
        },
        None => None,
    };

    let socket = UdpDiscoverySocket::bind(config.bind_addr, multicast_ipv4)?;
    spawn_discovery_runner_with_socket(config, socket, crypto, identity, clock, on_notice)
}

/// 内部接缝：调用方提供已绑定的 socket（生产由 `spawn_discovery_runner` 直接 bind）。
/// 测试用 OS 实际分配的端口构造 runner，避免 `bind(0) → drop → 重绑` 的 TOCTOU 窗口。
fn spawn_discovery_runner_with_socket(
    config: DiscoveryRunnerConfig,
    mut socket: UdpDiscoverySocket,
    crypto: Arc<dyn CryptoSuite>,
    identity: Arc<dyn IdentityProvider>,
    clock: Arc<dyn Clock>,
    on_notice: Box<dyn Fn(DiscoveryNotice) + Send + 'static>,
) -> Result<DiscoveryRunner> {
    socket.set_read_timeout(Some(Duration::from_millis(config.poll_timeout_ms.max(1))))?;
    let udp_local_addr = socket.local_addr()?;

    let mut destinations = config.bootstrap_peers.clone();
    if let Some(group) = config.multicast_group {
        if !destinations.contains(&group) {
            destinations.push(group);
        }
    }

    let service = Arc::new(Mutex::new(DiscoveryService::new(
        config.table_ttl_ms,
        crypto,
        identity,
    )?));
    let local_node_id = lock_service(&service).local_node_id();
    on_notice(DiscoveryNotice::Started {
        node_id: local_node_id,
        udp_local_addr,
        destinations: destinations.clone(),
    });

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let service_for_thread = Arc::clone(&service);
    // 记录 TTL 要在 `config` 被闭包 move 之前取出（下面 Ok(...) 里还要用）。
    let table_ttl_ms = config.table_ttl_ms;
    let join = std::thread::Builder::new()
        .name("kitx-discovery".to_string())
        .spawn(move || {
            run_discovery_loop(
                &config,
                &destinations,
                &mut socket,
                &service_for_thread,
                clock.as_ref(),
                &stop_flag,
                on_notice.as_ref(),
            );
            on_notice(DiscoveryNotice::Stopped);
        })
        .map_err(|error| NetworkError::io(format!("spawn discovery thread failed: {}", error)))?;

    Ok(DiscoveryRunner {
        stop,
        join: Some(join),
        service,
        table_ttl_ms,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_discovery_loop(
    config: &DiscoveryRunnerConfig,
    destinations: &[SocketAddr],
    socket: &mut UdpDiscoverySocket,
    service: &Arc<Mutex<DiscoveryService>>,
    clock: &dyn Clock,
    stop: &AtomicBool,
    on_notice: &(dyn Fn(DiscoveryNotice) + Send),
) {
    let advertise = !config.advertised_endpoints.is_empty();
    let mut last_announce_ms: i64 = i64::MIN / 2;
    let mut buffer = vec![0u8; ANNOUNCE_MAX_BYTES];

    while !stop.load(Ordering::SeqCst) {
        let now = clock.now_unix_ms();
        if advertise && now.saturating_sub(last_announce_ms) >= config.announce_interval_ms as i64 {
            last_announce_ms = now;
            // 锁只在读写发现表时持有；回调 / 发送都在锁外进行（回调里可安全调用 snapshot()）。
            let announce =
                lock_service(service).build_announce(config.advertised_endpoints.clone(), now);
            match announce {
                Ok(datagram) => {
                    for destination in destinations {
                        if let Err(error) = socket.send_to(&datagram, *destination) {
                            on_notice(DiscoveryNotice::SendFailed {
                                destination: *destination,
                                code: error.code(),
                                message: error.message().to_string(),
                            });
                        }
                    }
                }
                Err(error) => on_notice(DiscoveryNotice::Rejected {
                    source: config.bind_addr,
                    code: error.code(),
                    message: error.message().to_string(),
                }),
            }
        }

        for _ in 0..config.max_drain_per_tick.max(1) {
            match socket.recv_from(&mut buffer) {
                Ok(Some((len, source))) => {
                    let now = clock.now_unix_ms();
                    let outcome =
                        lock_service(service).handle_datagram(&buffer[..len], source, now);
                    match outcome {
                        Ok(DiscoveryOutcome::Discovered(node_id)) => {
                            emit_record(service, node_id, true, on_notice)
                        }
                        Ok(DiscoveryOutcome::Updated(node_id)) => {
                            emit_record(service, node_id, false, on_notice)
                        }
                        Ok(DiscoveryOutcome::Ignored(reason)) => {
                            on_notice(DiscoveryNotice::Ignored { reason, source })
                        }
                        Err(error) => on_notice(DiscoveryNotice::Rejected {
                            source,
                            code: error.code(),
                            message: error.message().to_string(),
                        }),
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    on_notice(DiscoveryNotice::Rejected {
                        source: config.bind_addr,
                        code: error.code(),
                        message: error.message().to_string(),
                    });
                    break;
                }
            }
        }

        if !stop.load(Ordering::SeqCst) {
            let now = clock.now_unix_ms();
            let expired = lock_service(service).tick(now);
            for node_id in expired {
                on_notice(DiscoveryNotice::Expired(node_id));
            }
        }
    }
}

fn emit_record(
    service: &Arc<Mutex<DiscoveryService>>,
    node_id: NodeId,
    discovered: bool,
    on_notice: &(dyn Fn(DiscoveryNotice) + Send),
) {
    let record = lock_service(service).table().get(&node_id).cloned();
    if let Some(record) = record {
        on_notice(if discovered {
            DiscoveryNotice::Discovered(record)
        } else {
            DiscoveryNotice::Updated(record)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::SystemClock;
    use crate::crypto::test_support::{InsecureTestCrypto, TestIdentity};
    use std::sync::mpsc;
    use std::time::Instant;

    /// 绑定后一直持有同一 socket（不 drop 后按端口重绑），把 OS 实际分配的端口
    /// 直接交给 runner。这样两个测试并行或其它 ephemeral bind 都不会偷走该端口。
    fn bound_loopback_udp_socket() -> (UdpDiscoverySocket, SocketAddr) {
        let socket = UdpDiscoverySocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), None)
            .expect("bind ephemeral loopback UDP socket");
        let addr = socket
            .local_addr()
            .expect("ephemeral UDP socket local_addr");
        (socket, addr)
    }

    #[test]
    fn two_runners_discover_each_other_over_real_loopback_udp() {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let crypto: Arc<dyn CryptoSuite> = Arc::new(InsecureTestCrypto::new());
        let now = clock.now_unix_ms();
        let identity_a = Arc::new(TestIdentity::from_byte(
            71,
            "issuer.test",
            "account-1",
            now - 60_000,
            now + 3_600_000,
        ));
        let identity_b = Arc::new(TestIdentity::from_byte(
            72,
            "issuer.test",
            "account-1",
            now - 60_000,
            now + 3_600_000,
        ));
        let node_a = identity_a.local_identity().unwrap().view.node_id;
        let node_b = identity_b.local_identity().unwrap().view.node_id;

        let (socket_a, udp_a) = bound_loopback_udp_socket();
        let (socket_b, udp_b) = bound_loopback_udp_socket();

        let (tx, rx) = mpsc::channel::<DiscoveryNotice>();
        let tx_a = tx.clone();
        let tx_b = tx.clone();
        let runner_a = spawn_discovery_runner_with_socket(
            DiscoveryRunnerConfig {
                bind_addr: udp_a,
                advertised_endpoints: vec![udp_a],
                bootstrap_peers: vec![udp_b],
                announce_interval_ms: 50,
                table_ttl_ms: 2_000,
                poll_timeout_ms: 20,
                ..DiscoveryRunnerConfig::default()
            },
            socket_a,
            crypto.clone(),
            identity_a.clone(),
            clock.clone(),
            Box::new(move |notice| {
                let _ = tx_a.send(notice);
            }),
        )
        .unwrap();
        let runner_b = spawn_discovery_runner_with_socket(
            DiscoveryRunnerConfig {
                bind_addr: udp_b,
                advertised_endpoints: vec![udp_b],
                bootstrap_peers: vec![udp_a],
                announce_interval_ms: 50,
                table_ttl_ms: 2_000,
                poll_timeout_ms: 20,
                ..DiscoveryRunnerConfig::default()
            },
            socket_b,
            crypto,
            identity_b.clone(),
            clock,
            Box::new(move |notice| {
                let _ = tx_b.send(notice);
            }),
        )
        .unwrap();

        let mut seen_from_a = false;
        let mut seen_from_b = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !(seen_from_a && seen_from_b) {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(DiscoveryNotice::Discovered(record)) => {
                    if record.node_id == node_b {
                        seen_from_a = true;
                    }
                    if record.node_id == node_a {
                        seen_from_b = true;
                    }
                }
                Ok(_) => {}
                Err(_) => {}
            }
        }

        let mut runner_a = runner_a;
        let mut runner_b = runner_b;
        runner_a.stop();
        runner_b.stop();

        assert!(seen_from_a, "runner A must discover B over real UDP");
        assert!(seen_from_b, "runner B must discover A over real UDP");
    }

    #[test]
    fn notice_lines_are_single_line_and_stable() {
        let record = PeerRecord {
            node_id: NodeId::from_signing_public_key(&[7u8; 32]),
            endpoints: vec!["127.0.0.1:24040".parse().unwrap()],
            last_source: "127.0.0.1:24041".parse().unwrap(),
            seq: 3,
            last_announced_unix_ms: 1_000,
            trust: crate::identity::DeviceTrustState::Discovered,
            account: None,
            certificate_expires_at_unix_ms: None,
        };
        let line = DiscoveryNotice::Discovered(record).to_line();
        assert!(line.starts_with("[discovery] peer "));
        assert!(line.contains(" discovered endpoints=127.0.0.1:24040"));
        assert!(line.contains("seq=3"));
        assert!(!line.contains('\n'));
        assert_eq!(DiscoveryNotice::Stopped.to_line(), "[discovery] stopped");
    }

    #[test]
    fn snapshot_exposes_discovered_endpoint_and_trust_stays_discovered_until_marked() {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let crypto: Arc<dyn CryptoSuite> = Arc::new(InsecureTestCrypto::new());
        let now = clock.now_unix_ms();
        let identity_a = Arc::new(TestIdentity::from_byte(
            73,
            "issuer.test",
            "account-1",
            now - 60_000,
            now + 3_600_000,
        ));
        let identity_b = Arc::new(TestIdentity::from_byte(
            74,
            "issuer.test",
            "account-1",
            now - 60_000,
            now + 3_600_000,
        ));
        let node_a = identity_a.local_identity().unwrap().view.node_id;

        let (socket_a, udp_a) = bound_loopback_udp_socket();
        let (socket_b, udp_b) = bound_loopback_udp_socket();

        // A 主动（向 B 的 UDP 地址发 Announce，advertised endpoint = udp_a）。
        let mut runner_a = spawn_discovery_runner_with_socket(
            DiscoveryRunnerConfig {
                bind_addr: udp_a,
                advertised_endpoints: vec![udp_a],
                bootstrap_peers: vec![udp_b],
                announce_interval_ms: 50,
                table_ttl_ms: 2_000,
                poll_timeout_ms: 20,
                ..DiscoveryRunnerConfig::default()
            },
            socket_a,
            crypto.clone(),
            identity_a.clone(),
            clock.clone(),
            Box::new(|_| {}),
        )
        .unwrap();
        // B 被动：advertised_endpoints 为空（只收公告/验签/tick，不发送 Announce）。
        let mut runner_b = spawn_discovery_runner_with_socket(
            DiscoveryRunnerConfig {
                bind_addr: udp_b,
                advertised_endpoints: vec![],
                bootstrap_peers: vec![],
                announce_interval_ms: 50,
                table_ttl_ms: 2_000,
                poll_timeout_ms: 20,
                ..DiscoveryRunnerConfig::default()
            },
            socket_b,
            crypto,
            identity_b.clone(),
            clock.clone(),
            Box::new(|_| {}),
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut found: Option<PeerSnapshot> = None;
        while Instant::now() < deadline {
            if let Some(snapshot) = runner_b.peer(&node_a) {
                found = Some(snapshot);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let snapshot = found.expect("passive runner B must discover A's announce via snapshot()");
        assert_eq!(snapshot.trust, DeviceTrustState::Discovered);
        assert_eq!(snapshot.endpoints, vec![udp_a]);
        assert!(snapshot.is_dialable());
        assert!(snapshot.is_fresh(clock.now_unix_ms()));
        assert_eq!(
            snapshot.expires_at_unix_ms,
            snapshot.last_announced_unix_ms + 2_000
        );
        assert_eq!(runner_b.table_ttl_ms(), 2_000);
        // B 被动不发 Announce，所以 A 的发现表里没有 B。
        assert!(runner_a.snapshot().is_empty());

        // 握手成功后才显式 mark_session_verified —— 之后 snapshot 才变成 Verified。
        let peer_view = identity_a.local_identity().unwrap().view;
        runner_b
            .mark_session_verified(&peer_view, clock.now_unix_ms())
            .unwrap();
        let after = runner_b.peer(&node_a).unwrap();
        assert_eq!(after.trust, DeviceTrustState::Verified);
        assert!(after.is_dialable());

        // Revoked 优先：不可再被 mark_session_verified 升回。
        assert!(runner_b.mark_revoked(node_a));
        assert_eq!(
            runner_b.peer(&node_a).unwrap().trust,
            DeviceTrustState::Revoked
        );
        assert!(runner_b
            .mark_session_verified(&peer_view, clock.now_unix_ms())
            .is_err());

        runner_a.stop();
        runner_b.stop();
    }

    #[test]
    fn view_shares_runner_snapshot_identity_and_ttl() {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let crypto: Arc<dyn CryptoSuite> = Arc::new(InsecureTestCrypto::new());
        let now = clock.now_unix_ms();
        let identity = Arc::new(TestIdentity::from_byte(
            75,
            "issuer.test",
            "account-1",
            now - 60_000,
            now + 3_600_000,
        ));
        let node_id = identity.local_identity().unwrap().view.node_id;
        let (socket, udp) = bound_loopback_udp_socket();
        let mut runner = spawn_discovery_runner_with_socket(
            DiscoveryRunnerConfig {
                bind_addr: udp,
                advertised_endpoints: vec![],
                table_ttl_ms: 4_321,
                poll_timeout_ms: 20,
                ..DiscoveryRunnerConfig::default()
            },
            socket,
            crypto,
            identity,
            clock,
            Box::new(|_| {}),
        )
        .unwrap();
        let view = runner.view();
        assert_eq!(view.table_ttl_ms(), 4_321);
        assert_eq!(runner.table_ttl_ms(), view.table_ttl_ms());
        assert_eq!(view.local_node_id(), node_id);
        assert_eq!(runner.local_node_id(), node_id);
        assert_eq!(view.snapshot(), runner.snapshot());
        assert_eq!(view.peer(&node_id), runner.peer(&node_id));
        runner.stop();
        // 只读句柄不拥有线程；停止后仍可读取最后快照。
        assert_eq!(view.snapshot(), runner.snapshot());
    }

    #[test]
    fn peer_snapshot_fresh_is_strictly_before_expiry() {
        let snapshot = PeerSnapshot {
            node_id: NodeId::from_signing_public_key(&[9u8; 32]),
            endpoints: vec![],
            trust: crate::identity::DeviceTrustState::Discovered,
            seq: 1,
            last_announced_unix_ms: 1_000,
            expires_at_unix_ms: 2_000,
            certificate_expires_at_unix_ms: None,
            account: None,
        };
        assert!(snapshot.is_fresh(1_999));
        assert!(!snapshot.is_fresh(2_000));
        assert!(!snapshot.is_fresh(2_001));
        assert!(!snapshot.is_dialable(), "no endpoints means not dialable");
    }
}
