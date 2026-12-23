//! 与 m3-session 的传输接缝（trait）与内存双设备模拟。
//!
//! 真实适配（由集成 owner 在 runtime/network 加 thin adapter；本 crate 不依赖 kitx-network）：
//! - 用 `kitx_network::ActiveSession`（或 `SessionTransport`）发送应用帧；
//! - 应用帧使用自定义 `FrameKind = 0x10`（0x10..0x7F 为 remote 预留）；
//!   payload = `RemoteFrame::to_json()` 的 UTF-8 JSON 字节（含 `kind` 字段做多路复用分发）；
//! - `stream_id` 用自增 >= 1；同一 stream 上请求/响应配对；响应按 requestId/nonce 校验；
//! - 每次 send/recv 前检查 `SessionInfo::is_valid_at(now_ms)`；`SessionInfo` → `SessionView`
//!   映射见 `session.rs` 顶部注释；不可从 wire 内容覆盖 peer 身份。

use std::sync::Arc;

use crate::envelope::RemoteFrame;
use crate::error::RemoteError;
use crate::service::RemoteService;
use crate::session::{SessionView, VerifiedPeer};

/// 一条已认证会话上的一问一答（request/response）传输。
///
/// 实现必须：
/// 1. `session()` 返回由 m3-session 握手结果构造的只读视图（不可被对端影响）；
/// 2. `exchange` 只把帧发给 `session().peer` 且用当前会话发送；不跨会话重定向；
/// 3. 帧内容不修改（尤其是签名）。
pub trait RemoteTransport: Send + Sync {
    fn session(&self) -> &SessionView;
    fn exchange(&self, frame: RemoteFrame, now_ms: i64) -> Result<RemoteFrame, RemoteError>;
}

/// 模拟用设备身份字段（node/issuer/account/cert）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimulatedIdentity {
    pub node_id: String,
    pub issuer_id: String,
    pub account_id: String,
    pub cert_id: String,
}

impl SimulatedIdentity {
    pub fn new(
        node_id: impl Into<String>,
        issuer_id: impl Into<String>,
        account_id: impl Into<String>,
        cert_id: impl Into<String>,
    ) -> Self {
        Self {
            node_id: node_id.into(),
            issuer_id: issuer_id.into(),
            account_id: account_id.into(),
            cert_id: cert_id.into(),
        }
    }
}

/// 模拟身份用的确定性 32 字节“签名公钥”（仅占位；`SimulatedVerifier` 不用它）。
pub fn simulated_signing_public_key(node_id: &str) -> [u8; 32] {
    kitx_standard::sha256::sha256(format!("kitx-remote-simulated-signing-key|{node_id}").as_bytes())
}

/// 生成一对互为镜像的 SessionView（模拟握手成功后的两个端点视图）。
pub fn simulated_session_pair(
    session_id: &str,
    transcript_digest: &str,
    expires_at_ms: i64,
    left: &SimulatedIdentity,
    right: &SimulatedIdentity,
) -> (SessionView, SessionView) {
    let left_peer = VerifiedPeer::new(
        session_id,
        left.node_id.clone(),
        left.issuer_id.clone(),
        left.account_id.clone(),
        left.cert_id.clone(),
        simulated_signing_public_key(&left.node_id),
        expires_at_ms,
        transcript_digest,
    );
    let right_peer = VerifiedPeer::new(
        session_id,
        right.node_id.clone(),
        right.issuer_id.clone(),
        right.account_id.clone(),
        right.cert_id.clone(),
        simulated_signing_public_key(&right.node_id),
        expires_at_ms,
        transcript_digest,
    );
    (
        SessionView::new(left.node_id.clone(), right_peer, expires_at_ms),
        SessionView::new(right.node_id.clone(), left_peer, expires_at_ms),
    )
}

/// 内存模拟传输：调用方视图（outbound）→ 对端 `RemoteService`；入站用镜像视图（inbound）。
///
/// 仅用于本 crate 的双设备模拟与单测。它不加密、不排队、不并发；真实会话与重放保护由
/// m3-session 提供（envelope 的 session/transcript 绑定仍按真实值校验）。
pub struct SimulatedLink {
    outbound_session: SessionView,
    inbound_session: SessionView,
    peer: Arc<RemoteService>,
}

impl SimulatedLink {
    pub fn new(
        outbound_session: SessionView,
        inbound_session: SessionView,
        peer: Arc<RemoteService>,
    ) -> Self {
        Self {
            outbound_session,
            inbound_session,
            peer,
        }
    }

    pub fn peer_service(&self) -> &Arc<RemoteService> {
        &self.peer
    }
}

impl RemoteTransport for SimulatedLink {
    fn session(&self) -> &SessionView {
        &self.outbound_session
    }

    fn exchange(&self, frame: RemoteFrame, now_ms: i64) -> Result<RemoteFrame, RemoteError> {
        self.peer.handle(frame, &self.inbound_session, now_ms)
    }
}
