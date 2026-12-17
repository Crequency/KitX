//! KitX Network（M3 最小跨设备层）：签名发现公告、KSH-1 握手、加密会话与帧传输。
//!
//! 分层：
//!
//! - [discovery]：LAN/UDP 或自定义通道上的签名 Announce（**仅线索**，不产生信任）；
//! - [handshake]：KSH-1 三消息握手，双向证书认证 + 临时 X25519 ECDHE + HKDF-SHA256 + AEAD；
//! - [session]：认证加密的帧通道（计数器 nonce、防重放、单向 rekey、期限/空闲约束）；
//! - [transport]：长度前缀的分帧读写接口（本轮提供 loopback/TCP 实现）；
//! - [identity]：NodeId、设备证书视图、IdentityProvider 接缝（与 runtime/identity 对齐）；
//! - [identity_adapter]：kitx-identity 的真实 IdentityProvider 实现（生产路径；trust 由 blocked/吊销/共享名单推导）；
//! - [crypto]：密码学套件 trait、HKDF-SHA256、软件后端与测试后端。
//!
//! 设计文档：crates 目录下 README.md（模块与安全边界）与 SESSION-PROTOCOL.md（线格式与派生）。
//! 排期/验收记录在仓库外的 relaunch 记录 m3-session.md。
//!
//! 边界：本 crate 不持有设备私钥（签名经 [identity::IdentityProvider] 落到 OS 安全存储），
//! 不做 NAT 穿透 / 中继 / mDNS、不做授权（Grant）判定、不定义能力 RPC 信封（归 runtime/remote）。

#![forbid(unsafe_code)]

pub mod b64;
mod clock;
pub mod crypto;
pub mod discovery;
mod error;
pub mod handshake;
pub mod identity;
pub mod identity_adapter;
pub mod session;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod transport;
pub mod wire;

pub use clock::{Clock, Deadline, ManualClock, SystemClock};
pub use crypto::{nonce_for, CryptoSuite, KeyPair, SuiteId};
pub use error::{ErrorCode, NetworkError, Result};
pub use handshake::{
    handshake_as_client, handshake_as_server, HandshakeConfig, HandshakeOutcome,
    PROTOCOL_VERSION as HANDSHAKE_PROTOCOL_VERSION,
};
pub use identity::{
    signature_input, AccountKey, DeviceTrustState, IdentityProvider, LocalIdentity, NodeId,
    PeerIdentity, PeerPolicy, DOMAIN_NODE_ANNOUNCE, DOMAIN_SESSION_AUTH,
};
pub use identity_adapter::{IdentityAdapter, IdentityAdapterConfig};
pub use session::{
    ActiveSession, CloseReason, FrameKind, InFrame, OutFrame, RekeyOutcome, RekeyPolicy, SessionId,
    SessionInfo, SessionReceiver, SessionRole, SessionSender, SessionTransport, CONTROL_STREAM_ID,
    DEFAULT_FRAME_LIMIT,
};
pub use transport::{
    accept_tcp, accept_tcp_with_timeout, bind_tcp, Connection, FrameReader, FrameWriter,
    TcpFrameParts, TcpFrameReader, TcpFrameWriter, DEFAULT_ACCEPT_READ_TIMEOUT,
    DEFAULT_MAX_FRAME_LEN,
};

/// 本 crate 实施的会话协议版本（KSH-1）。
pub const SESSION_PROTOCOL_VERSION: u16 = handshake::PROTOCOL_VERSION;
