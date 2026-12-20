//! KitX M3 · kitx-remote：跨设备远程调用、授权衰减与资源传输（协议层 + 真实会话/身份接线 + 内存模拟）。
//!
//! 链路：能力发现/目录 → 路由 → 签名调用信封（session/transcript/nonce/deadline 绑定）
//! → 目标 Node RemoteService 校验 → Kernel（governance Authorizer）执行 → 签名结果回传。
//! 资源：拍照结果 = `ResourceRef`（digest/size/mediaType）；分块读取帧逐帧签名/授权，
//! 最终由接收方校验完整 SHA-256；任何一帧失败都不会把半截内容当成功。
//!
//! 集成接缝：
//! - m3-session：**真实适配**在 `network_bridge::NetworkTransport`（`ActiveSession` →
//!   `RemoteTransport`；`FrameKind::Reserved(0x10)`、stream_id≥1、requestId pending 路由、入站
//!   `RemoteService` 分发）；`session::VerifiedPeer` 只由 `SessionInfo`（握手+证书验证）映射。
//! - m3-identity：**唯一 IdentityProvider** 是 `kitx_network::IdentityAdapter`；本 crate 的
//!   `identity_bridge::{IdentityAdapterEnvelopeSigner, IdentityEnvelopeVerifier,
//!   IdentityAdapterTrustCheck}` 只复用该 adapter 的 Ed25519 签名做信封签名、并对已建会话
//!   逐 Call/Cancel/ResourceRead 重验 blocked/吊销；`SimulatedSigner` 仅保留给内存模拟/单测。
//! - governance/kernel：目标端仍用 Kernel 的 `GovernanceAuthorizer` 做真正授权（只计一次）；
//!   `RemoteScope` 只作为父范围上界（可转 governance `ParentScope`）做只读预检。
//!
//! 本轮为轻量设计/写码阶段：未编译/未运行测试。排期命令见 crate README 与
//! 仓库外 relaunch 记录。

#![forbid(unsafe_code)]

pub mod client;
pub mod delegation;
pub mod directory;
pub mod envelope;
pub mod error;
pub mod identity_bridge;
pub mod network_bridge;
pub mod nonce;
pub mod replay;
pub mod resources;
pub mod scenario;
pub mod scope;
pub mod service;
pub mod session;
pub mod signing;
pub mod transport;
pub mod util;

#[cfg(test)]
mod tests;

pub use client::{CallRequest, RemoteClient};
pub use delegation::DelegationLedger;
pub use directory::{RemoteCapabilityEntry, RemoteDirectory, Route, RouteQuery};
pub use envelope::{
    RemoteBudget, RemoteCall, RemoteCancel, RemoteCancelAck, RemoteFailure, RemoteFrame,
    RemoteResult, REMOTE_PROTOCOL_VERSION,
};
pub use error::RemoteError;
pub use identity_bridge::{
    IdentityAdapterEnvelopeSigner, IdentityAdapterTrustCheck, IdentityEnvelopeVerifier,
    SessionTrustCheck, ED25519_ALGORITHM, ED25519_SIGNATURE_DOMAIN,
};
pub use network_bridge::{
    session_view_from_info, NetworkTransport, REMOTE_APPLICATION_FRAME_KIND,
    REMOTE_APPLICATION_FRAME_LIMIT,
};
pub use nonce::{NonceSource, OsNonceSource};
pub use replay::{ReplayBook, ReplayWindow};
pub use resources::{
    resource_ref_from_json, resource_ref_to_json, verify_resource_bytes, ResourceBytes,
    ResourceReadRequest, ResourceReadResponse, TMPFS_READ_CAPABILITY, TMPFS_READ_MAJOR,
};
pub use scenario::{
    camera_contract_document, install_simulated_camera, install_simulated_camera_for_node,
    run_photo_scenario, run_photo_scenario_repeated, simulated_camera_owner, PhotoWorld,
    SavedPhoto, SimulatedCamera, SimulatedCameraInstall, PHOTO_CAPABILITY, PHOTO_MAJOR,
};
pub use scope::RemoteScope;
pub use service::RemoteService;
pub use session::{SessionView, VerifiedPeer};
pub use signing::{
    EnvelopeSignature, EnvelopeSigner, EnvelopeVerifier, SimulatedSigner, SimulatedVerifier,
};
pub use transport::{simulated_session_pair, RemoteTransport, SimulatedIdentity, SimulatedLink};

/// 本模块记录版本。
pub const REMOTE_MODULE_VERSION: &str = "0.1.0-m3";
