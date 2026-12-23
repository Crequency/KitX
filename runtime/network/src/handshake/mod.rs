//! KSH-1 握手：三消息、双向证书认证、临时 X25519 ECDHE、HKDF-SHA256、AEAD Finished。
//!
//! 消息顺序（字段表见 SESSION-PROTOCOL.md）：
//!
//! ```text
//!     client                                              server
//!       ---- ClientHello(版本/套件/临时公钥/NodeId/证书/签名) --->
//!       <--- ServerHello(选定套件/临时公钥/NodeId/证书/签名/Finished) ----
//!       ---- ClientFinished(Finished) ------------------------>
//! ```
//!
//! 安全属性（详见 SESSION-PROTOCOL.md）：
//! - 双向认证：双方交换 issuer 签发的设备证书，并用证书内的 Ed25519 公钥对 transcript 签名
//!   （域 kitx.session.auth.v1），证明持有对应私钥；
//! - 前向保密：会话密钥只来自本次握手的临时 X25519，私钥在握手结束时丢弃；
//! - 降级/MITM 防护：transcript 覆盖版本、套件、双方 nonce、临时公钥、NodeId、完整证书字节
//!   （签名原文**不**进 transcript，各自对 th1/th2 验签；见 SESSION-PROTOCOL §4 的精确范围），
//!   任何替换都会让签名或 Finished 校验失败；
//! - 防重放：32 字节随机 nonce 进入 transcript；会话层再用计数器 nonce 拒绝帧重放。
//!
//! 本轮未做：NAT 穿透、中继、mDNS、证书吊销的在线刷新（由 kitx-identity 的 oracle 决定）、
//! 0-RTT、会话票据恢复、后量子套件。

pub(crate) mod keys;
pub(crate) mod message;

use std::sync::Arc;
use std::time::Duration;

use crate::clock::{Clock, Deadline};
use crate::crypto::{nonce_for, CryptoSuite, SuiteId};
use crate::error::{ErrorCode, NetworkError, Result};
use crate::identity::{
    signature_input, DeviceTrustState, IdentityProvider, LocalIdentity, PeerIdentity, PeerPolicy,
    DOMAIN_SESSION_AUTH,
};
use crate::session::{
    ActiveSession, CloseReason, InFrame, OutFrame, RekeyOutcome, RekeyPolicy, SessionId,
    SessionInfo, SessionReceiver, SessionRole, SessionSender, SessionShared, DEFAULT_FRAME_LIMIT,
};
use crate::transport::Connection;
use crate::wire::MAX_CERTIFICATE_LEN;

/// 握手协议版本（KSH-1）。
pub const PROTOCOL_VERSION: u16 = 1;

const NONCE_LEN: usize = 32;
const SERVER_FINISHED_MARK: &[u8] = b"kitx/ksh1/finished/server";
const CLIENT_FINISHED_MARK: &[u8] = b"kitx/ksh1/finished/client";

/// 握手配置。默认值面向生产（同账户、拒绝测试套件、10s 握手、10min 会话）。
#[derive(Clone, Debug)]
pub struct HandshakeConfig {
    pub peer_policy: PeerPolicy,
    /// 客户端愿意提供的套件；空表示只提供本地后端的套件。
    pub suites: Vec<SuiteId>,
    /// 握手的总时限。会落成 transport 的读/写硬超时（见 arm_deadline），超时返回 net.deadline.exceeded。
    pub handshake_timeout_ms: i64,
    /// 会话寿命上限；实际取 min(本值, 双方证书到期)。
    pub session_ttl_ms: i64,
    /// 空闲超时；None 表示不额外限制（仍受会话绝对期限约束）。
    pub idle_timeout_ms: Option<i64>,
    pub rekey: RekeyPolicy,
    pub max_frame_len: usize,
    /// 是否允许非生产套件（INSECURE_TEST）；生产必须为 false。
    pub allow_insecure_suite: bool,
}

impl Default for HandshakeConfig {
    fn default() -> Self {
        HandshakeConfig {
            peer_policy: PeerPolicy::SameAccountOnly,
            suites: Vec::new(),
            handshake_timeout_ms: 10_000,
            session_ttl_ms: 600_000,
            idle_timeout_ms: None,
            rekey: RekeyPolicy::default(),
            max_frame_len: DEFAULT_FRAME_LIMIT,
            allow_insecure_suite: false,
        }
    }
}

impl HandshakeConfig {
    /// 测试配置：允许不安全套件、放宽到任意已验证设备。
    pub fn insecure_for_tests() -> Self {
        HandshakeConfig {
            peer_policy: PeerPolicy::AnyVerified,
            allow_insecure_suite: true,
            ..HandshakeConfig::default()
        }
    }

    fn offered_suites(&self, local_suite: SuiteId) -> Vec<SuiteId> {
        if self.suites.is_empty() {
            vec![local_suite]
        } else {
            self.suites.clone()
        }
    }

    fn ensure_suite_allowed(&self, suite: SuiteId) -> Result<()> {
        if !suite.is_production() && !self.allow_insecure_suite {
            return Err(NetworkError::new(
                ErrorCode::HandshakeSuite,
                "insecure test suite is disabled in this configuration",
            ));
        }
        Ok(())
    }
}

/// 握手结果：只能通过握手构造，内部持有已认证的会话。
pub struct HandshakeOutcome {
    pub session: ActiveSession,
}

impl HandshakeOutcome {
    pub fn info(&self) -> &Arc<SessionInfo> {
        self.session.info()
    }

    /// 以下为对 `ActiveSession` 的薄转发：握手完成后调用方可直接在 HandshakeOutcome 上收发。
    pub fn send(&mut self, frame: OutFrame) -> Result<()> {
        self.session.send(frame)
    }

    pub fn recv(&mut self) -> Result<Option<InFrame>> {
        self.session.recv()
    }

    pub fn rekey(&mut self) -> Result<u32> {
        self.session.rekey()
    }

    pub fn rekey_if_due(&mut self) -> Result<RekeyOutcome> {
        self.session.rekey_if_due()
    }

    pub fn close(&mut self, reason: CloseReason) -> Result<()> {
        self.session.close(reason)
    }

    pub fn into_split(self) -> (SessionSender, SessionReceiver) {
        self.session.into_split()
    }

    pub fn check_alive(&self) -> Result<()> {
        self.session.check_alive()
    }
}

impl std::fmt::Debug for HandshakeOutcome {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HandshakeOutcome")
            .finish_non_exhaustive()
    }
}

/// 客户端发起的握手（拨号方）。
pub fn handshake_as_client(
    connection: Connection,
    identity: &dyn IdentityProvider,
    crypto: Arc<dyn CryptoSuite>,
    clock: Arc<dyn Clock>,
    config: &HandshakeConfig,
) -> Result<HandshakeOutcome> {
    let mut connection = connection;
    connection.set_max_frame_len(handshake_frame_limit());
    let deadline = Deadline::after(clock.as_ref(), config.handshake_timeout_ms);

    let local = identity.local_identity()?;
    let suite = crypto.suite_id();
    config.ensure_suite_allowed(suite)?;
    let suites = config.offered_suites(suite);
    if !suites.contains(&suite) {
        return Err(NetworkError::new(
            ErrorCode::HandshakeSuite,
            "local suite is not offered by configuration",
        ));
    }
    let now = clock.now_unix_ms();
    if !local.view.is_valid_at(now) {
        return Err(NetworkError::new(
            ErrorCode::HandshakeExpired,
            "local device certificate is not valid now",
        ));
    }

    let ephemeral = crypto.generate_key_pair()?;
    let nonce = random_array::<NONCE_LEN>(crypto.as_ref())?;
    let mut hello = message::ClientHello {
        version: PROTOCOL_VERSION,
        suites,
        nonce,
        ephemeral_public: ephemeral.public_key(),
        node_id: local.view.node_id,
        certificate: local.certificate.clone(),
        signature: Vec::new(),
    };
    let prefix1 = hello.encode_prefix()?;
    let th1 = keys::hash_parts(&[message::LABEL_CLIENT_HELLO, &prefix1]);
    hello.signature = identity.sign(DOMAIN_SESSION_AUTH, &th1)?;
    arm_deadline(&mut connection, deadline, clock.as_ref())?;
    connection.send_frame(&hello.encode()?)?;

    arm_deadline(&mut connection, deadline, clock.as_ref())?;
    let frame = recv_required(&mut connection)?;
    let (reply, prefix2) = message::ServerHello::decode(&frame)?;
    if reply.version != PROTOCOL_VERSION {
        return Err(NetworkError::new(
            ErrorCode::HandshakeVersion,
            format!("unsupported handshake version {}", reply.version),
        ));
    }
    if reply.suite != suite {
        return Err(NetworkError::new(
            ErrorCode::HandshakeSuite,
            format!("server selected suite 0x{:04x}", reply.suite.as_u16()),
        ));
    }
    if reply.node_id == local.view.node_id {
        return Err(NetworkError::new(
            ErrorCode::HandshakeSelfConnect,
            "server reports this node's own id",
        ));
    }

    let now = clock.now_unix_ms();
    let peer = verify_peer(
        identity,
        &reply.certificate,
        &reply.node_id,
        config,
        &local,
        now,
    )?;
    let th2 = keys::hash_parts(&[message::LABEL_SERVER_HELLO, &th1, &prefix2]);
    let sig_input = signature_input(DOMAIN_SESSION_AUTH, &th2)?;
    if !crypto.ed25519_verify(&peer.signing_public_key, &sig_input, &reply.signature)? {
        return Err(NetworkError::new(
            ErrorCode::HandshakeSignature,
            "server hello signature verification failed",
        ));
    }

    let shared = crypto.diffie_hellman(ephemeral.secret(), &reply.ephemeral_public)?;
    let secrets = keys::derive_traffic_secrets(&shared, &th2, suite)?;

    let s2c_key = keys::epoch_key(&secrets.s2c, 0)?;
    let server_finished = crypto
        .aead_open(&s2c_key, &nonce_for(0, 0), &th2, &reply.finished)
        .map_err(|_| {
            NetworkError::new(
                ErrorCode::HandshakeFinished,
                "server finished verification failed",
            )
        })?;
    if server_finished != SERVER_FINISHED_MARK {
        return Err(NetworkError::new(
            ErrorCode::HandshakeFinished,
            "server finished marker mismatch",
        ));
    }

    let th3 = keys::hash_parts(&[message::LABEL_CLIENT_FINISHED, &th2, &reply.finished]);
    let c2s_key = keys::epoch_key(&secrets.c2s, 0)?;
    let client_finished =
        crypto.aead_seal(&c2s_key, &nonce_for(0, 0), &th3, CLIENT_FINISHED_MARK)?;
    arm_deadline(&mut connection, deadline, clock.as_ref())?;
    connection.send_frame(&message::encode_client_finished(&client_finished)?)?;

    let transcript_digest = keys::hash_parts(&[keys::LABEL_TRANSCRIPT, &th3, &client_finished]);
    build_session(
        connection,
        SessionRole::Client,
        suite,
        peer,
        secrets,
        transcript_digest,
        now,
        clock,
        crypto,
        config,
        &local,
    )
}

/// 服务端处理的握手（监听方）。
pub fn handshake_as_server(
    connection: Connection,
    identity: &dyn IdentityProvider,
    crypto: Arc<dyn CryptoSuite>,
    clock: Arc<dyn Clock>,
    config: &HandshakeConfig,
) -> Result<HandshakeOutcome> {
    let mut connection = connection;
    connection.set_max_frame_len(handshake_frame_limit());
    let deadline = Deadline::after(clock.as_ref(), config.handshake_timeout_ms);

    let local = identity.local_identity()?;
    let suite = crypto.suite_id();
    config.ensure_suite_allowed(suite)?;
    let now = clock.now_unix_ms();
    if !local.view.is_valid_at(now) {
        return Err(NetworkError::new(
            ErrorCode::HandshakeExpired,
            "local device certificate is not valid now",
        ));
    }

    arm_deadline(&mut connection, deadline, clock.as_ref())?;
    let frame = recv_required(&mut connection)?;
    let (hello, prefix1) = message::ClientHello::decode(&frame)?;
    if hello.version != PROTOCOL_VERSION {
        return Err(NetworkError::new(
            ErrorCode::HandshakeVersion,
            format!("unsupported handshake version {}", hello.version),
        ));
    }
    if !hello.suites.contains(&suite) {
        return Err(NetworkError::new(
            ErrorCode::HandshakeSuite,
            "client did not offer the local suite",
        ));
    }
    if hello.node_id == local.view.node_id {
        return Err(NetworkError::new(
            ErrorCode::HandshakeSelfConnect,
            "client reports this node's own id",
        ));
    }

    let now = clock.now_unix_ms();
    let peer = verify_peer(
        identity,
        &hello.certificate,
        &hello.node_id,
        config,
        &local,
        now,
    )?;
    let th1 = keys::hash_parts(&[message::LABEL_CLIENT_HELLO, &prefix1]);
    let sig_input = signature_input(DOMAIN_SESSION_AUTH, &th1)?;
    if !crypto.ed25519_verify(&peer.signing_public_key, &sig_input, &hello.signature)? {
        return Err(NetworkError::new(
            ErrorCode::HandshakeSignature,
            "client hello signature verification failed",
        ));
    }

    let ephemeral = crypto.generate_key_pair()?;
    let nonce = random_array::<NONCE_LEN>(crypto.as_ref())?;
    let mut reply = message::ServerHello {
        version: PROTOCOL_VERSION,
        suite,
        nonce,
        ephemeral_public: ephemeral.public_key(),
        node_id: local.view.node_id,
        certificate: local.certificate.clone(),
        signature: Vec::new(),
        finished: Vec::new(),
    };
    let prefix2 = reply.encode_prefix()?;
    let th2 = keys::hash_parts(&[message::LABEL_SERVER_HELLO, &th1, &prefix2]);
    reply.signature = identity.sign(DOMAIN_SESSION_AUTH, &th2)?;

    let shared = crypto.diffie_hellman(ephemeral.secret(), &hello.ephemeral_public)?;
    let secrets = keys::derive_traffic_secrets(&shared, &th2, suite)?;
    let s2c_key = keys::epoch_key(&secrets.s2c, 0)?;
    reply.finished = crypto.aead_seal(&s2c_key, &nonce_for(0, 0), &th2, SERVER_FINISHED_MARK)?;
    arm_deadline(&mut connection, deadline, clock.as_ref())?;
    connection.send_frame(&reply.encode()?)?;

    arm_deadline(&mut connection, deadline, clock.as_ref())?;
    let frame = recv_required(&mut connection)?;
    let client_finished = message::decode_client_finished(&frame)?;
    let th3 = keys::hash_parts(&[message::LABEL_CLIENT_FINISHED, &th2, &reply.finished]);
    let c2s_key = keys::epoch_key(&secrets.c2s, 0)?;
    let opened = crypto
        .aead_open(&c2s_key, &nonce_for(0, 0), &th3, &client_finished)
        .map_err(|_| {
            NetworkError::new(
                ErrorCode::HandshakeFinished,
                "client finished verification failed",
            )
        })?;
    if opened != CLIENT_FINISHED_MARK {
        return Err(NetworkError::new(
            ErrorCode::HandshakeFinished,
            "client finished marker mismatch",
        ));
    }

    let transcript_digest = keys::hash_parts(&[keys::LABEL_TRANSCRIPT, &th3, &client_finished]);
    build_session(
        connection,
        SessionRole::Server,
        suite,
        peer,
        secrets,
        transcript_digest,
        now,
        clock,
        crypto,
        config,
        &local,
    )
}

fn verify_peer(
    identity: &dyn IdentityProvider,
    certificate: &[u8],
    claimed_node_id: &crate::identity::NodeId,
    config: &HandshakeConfig,
    local: &LocalIdentity,
    now_unix_ms: i64,
) -> Result<PeerIdentity> {
    let peer = identity.verify_peer_certificate(certificate, now_unix_ms)?;
    if peer.node_id != *claimed_node_id {
        return Err(NetworkError::new(
            ErrorCode::HandshakeCertificate,
            "certificate node id does not match the id claimed in the hello message",
        ));
    }
    if !peer.node_id_matches_keys() {
        return Err(NetworkError::new(
            ErrorCode::HandshakeCertificate,
            "certificate node id is not the fingerprint of its signing key",
        ));
    }
    if !peer.is_valid_at(now_unix_ms) {
        return Err(NetworkError::new(
            ErrorCode::HandshakeExpired,
            "peer device certificate is not valid now",
        ));
    }
    if peer.trust == DeviceTrustState::Blocked || peer.trust == DeviceTrustState::Revoked {
        return Err(NetworkError::new(
            ErrorCode::HandshakePeerPolicy,
            "peer is blocked or revoked",
        ));
    }
    config.peer_policy.accept(&local.view.account(), &peer)?;
    Ok(peer)
}

#[allow(clippy::too_many_arguments)]
fn build_session(
    connection: Connection,
    role: SessionRole,
    suite: SuiteId,
    peer: PeerIdentity,
    secrets: keys::TrafficSecrets,
    transcript_digest: [u8; 32],
    established_at_unix_ms: i64,
    clock: Arc<dyn Clock>,
    crypto: Arc<dyn CryptoSuite>,
    config: &HandshakeConfig,
    local: &LocalIdentity,
) -> Result<HandshakeOutcome> {
    let expires_at_unix_ms = established_at_unix_ms
        .saturating_add(config.session_ttl_ms)
        .min(peer.expires_at_unix_ms)
        .min(local.view.expires_at_unix_ms);
    if expires_at_unix_ms <= established_at_unix_ms {
        return Err(NetworkError::new(
            ErrorCode::HandshakeExpired,
            "negotiated session would expire immediately",
        ));
    }

    let session_id = SessionId::derive(&transcript_digest);
    let info = Arc::new(SessionInfo {
        session_id,
        role,
        suite,
        local_node_id: local.view.node_id,
        peer,
        established_at_unix_ms,
        expires_at_unix_ms,
        transcript_digest,
    });
    let shared = SessionShared::new(
        crypto,
        info,
        clock,
        config.rekey,
        config.max_frame_len,
        config.idle_timeout_ms,
    );

    let (mut reader, writer) = connection.into_parts();
    reader.set_max_frame_len(config.max_frame_len);

    let (outgoing, incoming) = match role {
        SessionRole::Client => (secrets.c2s, secrets.s2c),
        SessionRole::Server => (secrets.s2c, secrets.c2s),
    };
    let sender = SessionSender::new(writer, outgoing, shared.clone());
    let receiver = SessionReceiver::new(reader, incoming, shared.clone());
    Ok(HandshakeOutcome {
        session: ActiveSession::new(sender, receiver, shared),
    })
}

fn handshake_frame_limit() -> usize {
    MAX_CERTIFICATE_LEN + 1024
}

fn random_array<const N: usize>(crypto: &dyn CryptoSuite) -> Result<[u8; N]> {
    let bytes = crypto.random_bytes(N)?;
    let mut out = [0u8; N];
    out.copy_from_slice(&bytes);
    Ok(out)
}

fn recv_required(connection: &mut Connection) -> Result<Vec<u8>> {
    connection
        .recv_frame()?
        .ok_or_else(|| NetworkError::closed("peer closed the connection during handshake"))
}

/// 把握手 deadline 落成 socket 的读/写硬超时：剩余 0 → DeadlineExceeded。
/// 阻塞读一旦超时，transport 返回 net.deadline.exceeded，握手直接失败（不会无限占住线程）。
fn arm_deadline(connection: &mut Connection, deadline: Deadline, clock: &dyn Clock) -> Result<()> {
    let remaining_ms = deadline.remaining_ms(clock);
    if remaining_ms <= 0 {
        return Err(NetworkError::new(
            ErrorCode::DeadlineExceeded,
            "handshake deadline exceeded",
        ));
    }
    let budget = Duration::from_millis(remaining_ms as u64);
    connection.set_read_timeout(Some(budget))?;
    connection.set_write_timeout(Some(budget))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::crypto::test_support::{InsecureTestCrypto, TestIdentity};
    use crate::crypto::SuiteId;
    use crate::session::{CloseReason, FrameKind, OutFrame};
    use crate::transport::{accept_tcp, bind_tcp, TcpFrameParts};
    use std::net::{Ipv4Addr, SocketAddr};
    use std::time::Duration;

    const NOW: i64 = 1_700_000_000_000;

    fn identities() -> (TestIdentity, TestIdentity) {
        (
            TestIdentity::from_byte(1, "issuer.test", "account-1", NOW - 60_000, NOW + 3_600_000),
            TestIdentity::from_byte(2, "issuer.test", "account-1", NOW - 60_000, NOW + 3_600_000),
        )
    }

    /// 在 loopback TCP 上跑一次完整握手；返回 (客户端, 服务端, 共享时钟)。
    fn pair(
        config: &HandshakeConfig,
        client_config: Option<&HandshakeConfig>,
    ) -> (HandshakeOutcome, HandshakeOutcome, Arc<ManualClock>) {
        let listener = bind_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let addr = listener.local_addr().unwrap();
        let shared_clock = Arc::new(ManualClock::new(NOW));
        let crypto = Arc::new(InsecureTestCrypto::new());
        let (client_identity, server_identity) = identities();

        let server_clock = shared_clock.clone();
        let server_crypto = crypto.clone();
        let server_config = config.clone();
        let server = std::thread::spawn(move || {
            let (connection, _peer) = accept_tcp(&listener, 8192).unwrap();
            handshake_as_server(
                connection,
                &server_identity,
                server_crypto,
                server_clock,
                &server_config,
            )
        });

        let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), 8192).unwrap();
        let client_result = handshake_as_client(
            parts.into_connection(),
            &client_identity,
            crypto,
            shared_clock.clone(),
            client_config.unwrap_or(config),
        );
        let server_result = server.join().unwrap();
        (client_result.unwrap(), server_result.unwrap(), shared_clock)
    }

    #[test]
    fn loopback_handshake_agrees_on_session_material() {
        let config = HandshakeConfig::insecure_for_tests();
        let (client, server, _clock) = pair(&config, None);

        assert_eq!(client.info().session_id, server.info().session_id);
        assert_eq!(
            client.info().transcript_digest,
            server.info().transcript_digest
        );
        assert_eq!(client.info().peer.node_id, server.info().local_node_id);
        assert_eq!(server.info().peer.node_id, client.info().local_node_id);
        assert_eq!(client.info().suite, SuiteId::INSECURE_TEST);
        assert_eq!(client.info().role, SessionRole::Client);
        assert_eq!(server.info().role, SessionRole::Server);
        // 会话期限 = min(ttl, 双方证书到期)。
        assert_eq!(client.info().expires_at_unix_ms, NOW + 600_000);
        assert_eq!(server.info().expires_at_unix_ms, NOW + 600_000);
        assert_eq!(
            client.info().peer_account().to_string(),
            "issuer.test/account-1"
        );
        assert!(client
            .info()
            .transcript_digest_text()
            .starts_with("sha256:"));
        assert_eq!(client.info().transcript_digest_text().len(), 71);
    }

    #[test]
    fn frames_and_rekey_work_across_the_session() {
        let config = HandshakeConfig::insecure_for_tests();
        let (mut client, mut server, _clock) = pair(&config, None);

        client
            .send(OutFrame::new(1, FrameKind::Request, b"hello".to_vec()))
            .unwrap();
        let received = server.recv().unwrap().unwrap();
        assert_eq!(received.stream_id, 1);
        assert_eq!(received.kind, FrameKind::Request);
        assert_eq!(received.payload, b"hello");

        let epoch = client.rekey().unwrap();
        assert_eq!(epoch, 1);
        client
            .send(OutFrame::new(
                2,
                FrameKind::Response,
                b"after-rekey".to_vec(),
            ))
            .unwrap();
        let received = server.recv().unwrap().unwrap();
        assert_eq!(received.payload, b"after-rekey");

        let (sender, _receiver) = client.into_split();
        assert_eq!(sender.epoch(), 1);
    }

    #[test]
    fn peer_receives_close_as_clean_eof() {
        let config = HandshakeConfig::insecure_for_tests();
        let (mut client, mut server, _clock) = pair(&config, None);
        client.close(CloseReason::Normal).unwrap();
        assert!(server.recv().unwrap().is_none());
        let err = client
            .send(OutFrame::new(1, FrameKind::Request, b"x".to_vec()))
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::SessionClosed);
    }

    #[test]
    fn application_cannot_forge_control_frames() {
        let config = HandshakeConfig::insecure_for_tests();
        let (mut client, _server, _clock) = pair(&config, None);
        let err = client
            .send(OutFrame::new(0, FrameKind::Control, vec![1, 0]))
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unsupported);
    }

    #[test]
    fn policy_rejects_cross_account_peer() {
        let config = HandshakeConfig::insecure_for_tests(); // 服务端策略：SameAccountOnly 由下面覆盖
        let mut server_config = config.clone();
        server_config.peer_policy = PeerPolicy::SameAccountOnly;

        let listener = bind_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let addr = listener.local_addr().unwrap();
        let shared_clock = Arc::new(ManualClock::new(NOW));
        let crypto = Arc::new(InsecureTestCrypto::new());
        let (_client_identity, server_identity) = identities();
        let client_identity =
            TestIdentity::from_byte(3, "issuer.test", "account-2", NOW - 60_000, NOW + 3_600_000);

        let server_clock = shared_clock.clone();
        let server_crypto = crypto.clone();
        let server = std::thread::spawn(move || {
            let (connection, _peer) = accept_tcp(&listener, 8192).unwrap();
            handshake_as_server(
                connection,
                &server_identity,
                server_crypto,
                server_clock,
                &server_config,
            )
        });

        let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), 8192).unwrap();
        let client_result = handshake_as_client(
            parts.into_connection(),
            &client_identity,
            crypto,
            shared_clock,
            &config,
        );
        let server_error = server.join().unwrap().unwrap_err();
        assert_eq!(server_error.code(), ErrorCode::HandshakePeerPolicy);
        assert!(client_result.is_err());
    }

    #[test]
    fn expired_peer_certificate_is_rejected() {
        let config = HandshakeConfig::insecure_for_tests();

        let listener = bind_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let addr = listener.local_addr().unwrap();
        let shared_clock = Arc::new(ManualClock::new(NOW));
        let crypto = Arc::new(InsecureTestCrypto::new());
        let (_client_identity, server_identity) = identities();
        let expired_client =
            TestIdentity::from_byte(4, "issuer.test", "account-1", NOW - 120_000, NOW - 1_000);

        let server_clock = shared_clock.clone();
        let server_crypto = crypto.clone();
        let server_config = config.clone();
        let server = std::thread::spawn(move || {
            let (connection, _peer) = accept_tcp(&listener, 8192).unwrap();
            handshake_as_server(
                connection,
                &server_identity,
                server_crypto,
                server_clock,
                &server_config,
            )
        });

        let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), 8192).unwrap();
        let client_result = handshake_as_client(
            parts.into_connection(),
            &expired_client,
            crypto,
            shared_clock,
            &config,
        );
        // 客户端在发第一帧前就发现本机证书过期（local pre-check），因此服务端只会看到连接关闭。
        let client_error = client_result.unwrap_err();
        assert_eq!(client_error.code(), ErrorCode::HandshakeExpired);
        let server_error = server.join().unwrap().unwrap_err();
        assert!(matches!(
            server_error.code(),
            ErrorCode::HandshakeExpired
                | ErrorCode::HandshakeCertificate
                | ErrorCode::TransportClosed
                | ErrorCode::TransportIo
        ));
    }

    #[test]
    fn session_expiry_is_enforced_on_every_operation() {
        let config = HandshakeConfig::insecure_for_tests();
        let (mut client, _server, clock) = pair(&config, None);
        assert!(client
            .send(OutFrame::new(1, FrameKind::Request, vec![]))
            .is_ok());

        clock.set(NOW + 600_000);
        let err = client
            .send(OutFrame::new(1, FrameKind::Request, vec![]))
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::SessionExpired);
        assert_eq!(
            client.check_alive().unwrap_err().code(),
            ErrorCode::SessionExpired
        );
    }

    #[test]
    fn idle_timeout_is_enforced() {
        let mut config = HandshakeConfig::insecure_for_tests();
        config.idle_timeout_ms = Some(5_000);
        let (mut client, _server, clock) = pair(&config, None);
        clock.advance(6_000);
        let err = client
            .send(OutFrame::new(1, FrameKind::Request, vec![]))
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::SessionClosed);
    }

    #[test]
    fn tampered_server_hello_is_rejected() {
        // 用中间人改写 ServerHello 的一个字节：客户端验证必须失败。
        let listener = bind_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let addr = listener.local_addr().unwrap();
        let clock = Arc::new(ManualClock::new(NOW));
        let crypto = Arc::new(InsecureTestCrypto::new());
        let (client_identity, server_identity) = identities();
        let config = HandshakeConfig::insecure_for_tests();

        let server_clock = clock.clone();
        let server_crypto = crypto.clone();
        let server_config = config.clone();
        let server = std::thread::spawn(move || {
            let (mut connection, _peer) = accept_tcp(&listener, 8192).unwrap();
            // 读掉 ClientHello，再把改写过的 ServerHello 发回去：不跑真正的服务端握手。
            let _ = connection.recv_frame().unwrap();
            let mut fake = message::ServerHello {
                version: PROTOCOL_VERSION,
                suite: SuiteId::INSECURE_TEST,
                nonce: [0u8; NONCE_LEN],
                ephemeral_public: [0u8; 32],
                node_id: server_identity.view().node_id,
                certificate: server_identity.local_identity().unwrap().certificate,
                signature: vec![0u8; 64],
                finished: vec![0u8; 41],
            };
            fake.signature[0] = 0xFF;
            let _ = connection.send_frame(&fake.encode().unwrap());
            let _ = server_crypto;
            let _ = server_clock;
            let _ = server_config;
        });

        let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), 8192).unwrap();
        let result = handshake_as_client(
            parts.into_connection(),
            &client_identity,
            crypto,
            clock,
            &config,
        );
        server.join().unwrap();
        assert!(result.is_err());
    }

    #[test]
    fn handshake_times_out_a_silent_peer() {
        use std::io::Write;
        let listener = bind_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let addr = listener.local_addr().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);
        let crypto = Arc::new(InsecureTestCrypto::new());
        let (_client_identity, server_identity) = crate::test_support::test_identities(41, 42);
        let mut config = HandshakeConfig::insecure_for_tests();
        config.handshake_timeout_ms = 200;

        let server_clock = clock.clone();
        let server_crypto = crypto.clone();
        let server = std::thread::spawn(move || {
            let (connection, _peer) = accept_tcp(&listener, 8192).unwrap();
            handshake_as_server(
                connection,
                &server_identity,
                server_crypto,
                server_clock,
                &config,
            )
        });

        // 只发 3 个字节（半个长度前缀）然后挂起：阻塞读必须被超时打断。
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream.write_all(&[0u8, 0, 0]).unwrap();
        let started = std::time::Instant::now();
        let err = server.join().unwrap().unwrap_err();
        assert_eq!(err.code(), ErrorCode::DeadlineExceeded);
        assert!(started.elapsed() < Duration::from_secs(3));
        drop(stream);
    }

    #[test]
    fn idle_timeout_interrupts_blocking_recv() {
        use crate::clock::SystemClock;
        use crate::test_support::{loopback_handshake, test_identities};
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let mut config = HandshakeConfig::insecure_for_tests();
        config.idle_timeout_ms = Some(150);
        let (client_identity, server_identity) = test_identities(51, 52);
        let (client, mut server) =
            loopback_handshake(client_identity, server_identity, clock, config).unwrap();

        let started = std::time::Instant::now();
        let err = server.session.recv().unwrap_err();
        assert_eq!(err.code(), ErrorCode::SessionClosed);
        assert!(started.elapsed() >= Duration::from_millis(80));
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(client);
    }

    #[test]
    fn session_expiry_interrupts_blocking_recv() {
        use crate::clock::SystemClock;
        use crate::test_support::{loopback_handshake, test_identities};
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let mut config = HandshakeConfig::insecure_for_tests();
        config.session_ttl_ms = 150;
        let (client_identity, server_identity) = test_identities(61, 62);
        let (client, mut server) =
            loopback_handshake(client_identity, server_identity, clock, config).unwrap();

        let started = std::time::Instant::now();
        let err = server.session.recv().unwrap_err();
        assert_eq!(err.code(), ErrorCode::SessionExpired);
        assert!(started.elapsed() >= Duration::from_millis(80));
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(client);
    }
}
