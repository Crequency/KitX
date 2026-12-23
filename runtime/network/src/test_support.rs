//! 测试与示例辅助（feature test-support 或 cfg(test) 下编译）。
//!
//! 提供两类东西，**都不可进生产**：
//! - 不安全密码学后端与测试身份（re-export 自 crypto::test_support）；
//! - loopback TCP 上的握手对，便于上层（runtime/remote、Node 集成测试）直接拿到两条会话。

pub use crate::crypto::test_support::{InsecureTestCrypto, TestIdentity};

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use crate::clock::{Clock, ManualClock, SystemClock};
use crate::error::Result;
use crate::handshake::{
    handshake_as_client, handshake_as_server, HandshakeConfig, HandshakeOutcome,
};
use crate::transport::{accept_tcp, bind_tcp, Connection, TcpFrameParts};

/// 测试用握手配置：允许 INSECURE_TEST 套件，准入策略放宽到 AnyVerified。
pub fn insecure_config() -> HandshakeConfig {
    HandshakeConfig::insecure_for_tests()
}

/// 建立一条 loopback TCP 双向连接（不跑握手），用于测试帧层或自定义握手。
pub fn loopback_connections(max_frame_len: usize) -> Result<(Connection, Connection)> {
    let listener = bind_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    let addr = listener
        .local_addr()
        .map_err(|_| crate::error::NetworkError::io("loopback listener has no local addr"))?;

    let dialer = std::thread::spawn(move || {
        TcpFrameParts::connect(addr, Duration::from_secs(5), max_frame_len)
            .map(|parts| parts.into_connection())
    });
    let (accepted, _peer) = accept_tcp(&listener, max_frame_len)?;
    let dialed = dialer
        .join()
        .map_err(|_| crate::error::NetworkError::io("loopback dialer thread panicked"))??;
    Ok((dialed, accepted))
}

/// 在 loopback 上跑一次完整握手，返回 (客户端会话, 服务端会话)。
pub fn loopback_handshake(
    client_identity: TestIdentity,
    server_identity: TestIdentity,
    clock: Arc<dyn Clock>,
    config: HandshakeConfig,
) -> Result<(HandshakeOutcome, HandshakeOutcome)> {
    let listener = bind_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    let addr = listener
        .local_addr()
        .map_err(|_| crate::error::NetworkError::io("loopback listener has no local addr"))?;
    let crypto = Arc::new(InsecureTestCrypto::new());

    let server_clock = clock.clone();
    let server_crypto = crypto.clone();
    let server_config = config.clone();
    let server = std::thread::spawn(move || {
        let (connection, _peer) = accept_tcp(&listener, 8192)?;
        handshake_as_server(
            connection,
            &server_identity,
            server_crypto,
            server_clock,
            &server_config,
        )
    });

    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), 8192)?;
    let client = handshake_as_client(
        parts.into_connection(),
        &client_identity,
        crypto,
        clock,
        &config,
    );
    let server = server
        .join()
        .map_err(|_| crate::error::NetworkError::io("loopback handshake thread panicked"))?;

    Ok((client?, server?))
}

/// 用系统时钟与默认证书有效期造一对同账户测试身份（seed 不同即不同节点）。
pub fn test_identities(client_seed: u8, server_seed: u8) -> (TestIdentity, TestIdentity) {
    let now = SystemClock.now_unix_ms();
    let params = (now - 60_000, now + 3_600_000);
    (
        TestIdentity::from_byte(client_seed, "issuer.test", "account-1", params.0, params.1),
        TestIdentity::from_byte(server_seed, "issuer.test", "account-1", params.0, params.1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;

    #[test]
    fn loopback_handshake_gives_two_matching_sessions() {
        let now = 1_700_000_000_000;
        let clock = Arc::new(ManualClock::new(now));
        // 与 ManualClock 同一时间基，避免 SystemClock(2026) 的证书在固定 2023 时钟下过期。
        let client_identity = TestIdentity::from_byte(
            21,
            "issuer.test",
            "account-1",
            now - 60_000,
            now + 3_600_000,
        );
        let server_identity = TestIdentity::from_byte(
            22,
            "issuer.test",
            "account-1",
            now - 60_000,
            now + 3_600_000,
        );
        let (client, server) =
            loopback_handshake(client_identity, server_identity, clock, insecure_config()).unwrap();
        assert_eq!(client.info().session_id, server.info().session_id);
        assert!(client.info().is_valid_at(1_700_000_000_000));
    }

    #[test]
    fn raw_loopback_connection_carries_frames() {
        let (mut client, mut server) = loopback_connections(4096).unwrap();
        client.send_frame(b"ping").unwrap();
        assert_eq!(server.recv_frame().unwrap().unwrap(), b"ping");
    }
}
