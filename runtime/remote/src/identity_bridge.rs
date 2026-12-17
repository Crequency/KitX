//! 远程信封的 Ed25519 签名/验签，以及会话期信任重验 — 统一复用 `kitx_network::IdentityAdapter`。
//!
//! 第二轮评审 R2P1-02：不再保留第二份 IdentityProvider adapter。`kitx-identity ↔ kitx-network`
//! 的证书验证、issuer pin、skew、吊销、blocked/shared 策略只由 `kitx_network::IdentityAdapter`
//! 一份实现负责（握手/发现/连接）。本模块只做两件 remote 专属的事：
//!
//! 1. `IdentityAdapterEnvelopeSigner`：把 `IdentityAdapter::sign(domain, payload)`（同一设备
//!    长期 Ed25519 密钥、同一域分离）作为远程信封 `EnvelopeSigner`，签名字节与握手签名一致；
//!    `IdentityEnvelopeVerifier`：用会话层验证过并随 `SessionView.peer.signing_public_key`
//!    下发的公钥验签（绝不取信封自称）。
//! 2. `IdentityAdapterTrustCheck`：`RemoteService` 每次 Call/Cancel/ResourceRead 前调用
//!    `SessionTrustCheck`，用同一个 IdentityAdapter 的 `is_blocked` + 同一个吊销 oracle
//!    （必须与构造 IdentityAdapter 时传入的是同一 `Arc`）复查 peer 的 NodeId/certId/issuer，
//!    读取 NotRevoked 的 `checked_at_ms` 新鲜度。设备在第一轮握手后被吊销/blocked，下一次调用
//!    就会被拒（R2P1-01），不依赖会话 TTL。
//!
//! 不再有 `IdentityBridge` 之类的第二份 IdentityProvider 实现。

use std::sync::Arc;

use kitx_identity::{CertId, IssuerId, RevocationKey, RevocationOracle, RevocationStatus};
use kitx_network::{IdentityAdapter, IdentityProvider};

use crate::error::RemoteError;
use crate::network_bridge::map_network_error;
use crate::session::VerifiedPeer;
use crate::signing::{EnvelopeSigner, EnvelopeVerifier, ENVELOPE_SIGNING_DOMAIN};

/// 远程信封 Ed25519 签名的域（kitx-identity 统一域分离 `kitx-signature-v1\0…`）。
pub const ED25519_SIGNATURE_DOMAIN: &str = ENVELOPE_SIGNING_DOMAIN;
/// 远程信封 Ed25519 签名算法名。
pub const ED25519_ALGORITHM: &str = "ed25519";

/// 设备长期 Ed25519 密钥（经 `kitx_network::IdentityAdapter`）→ 远程信封签名器。
pub struct IdentityAdapterEnvelopeSigner {
    adapter: Arc<IdentityAdapter>,
    node_id: String,
}

impl IdentityAdapterEnvelopeSigner {
    pub fn new(adapter: Arc<IdentityAdapter>) -> Result<Self, RemoteError> {
        let local = adapter
            .local_identity()
            .map_err(|error| map_network_error(&error))?;
        let node_id = local.view.node_id.to_text();
        Ok(Self { adapter, node_id })
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }
}

impl EnvelopeSigner for IdentityAdapterEnvelopeSigner {
    fn node_id(&self) -> &str {
        &self.node_id
    }

    fn algorithm(&self) -> &str {
        ED25519_ALGORITHM
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, RemoteError> {
        // 与握手/公告相同的设备密钥与 kitx-identity 域分离；不引入另一套密钥。
        self.adapter
            .sign(ED25519_SIGNATURE_DOMAIN, message)
            .map_err(|error| map_network_error(&error))
    }
}

/// 真实 Ed25519 信封验签器：只用调用方给的**会话已验证公钥**，不信任信封自称的 key。
#[derive(Clone, Copy, Debug, Default)]
pub struct IdentityEnvelopeVerifier;

impl EnvelopeVerifier for IdentityEnvelopeVerifier {
    fn verify(
        &self,
        signer_node_id: &str,
        signing_public_key: &[u8; 32],
        algorithm: &str,
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), RemoteError> {
        if algorithm != ED25519_ALGORITHM {
            return Err(RemoteError::permission_denied(
                "unsupported_signature_algorithm",
                "the envelope does not use the ed25519 signature algorithm",
            ));
        }
        let public_key =
            kitx_identity::Ed25519PublicKey::from_bytes(*signing_public_key).map_err(|_| {
                RemoteError::permission_denied(
                    "invalid_signing_public_key",
                    "the session-verified signing public key is not a valid Ed25519 key",
                )
            })?;
        // 该公钥必须真的是 signerNodeId 的指纹（会话层已经核对过，再硬校验一次）。
        if kitx_identity::node_id_for_public_key(&public_key).as_str() != signer_node_id {
            return Err(RemoteError::permission_denied(
                "signer_key_node_mismatch",
                "envelope signer node id is not the fingerprint of the signing public key",
            ));
        }
        if signature.len() != 64 {
            return Err(RemoteError::permission_denied(
                "envelope_signature_invalid",
                "Ed25519 envelope signature must be 64 bytes",
            ));
        }
        let mut raw = [0u8; 64];
        raw.copy_from_slice(signature);
        let signature = kitx_identity::Ed25519Signature::from_bytes(raw);
        public_key
            .verify(ED25519_SIGNATURE_DOMAIN, message, &signature)
            .map_err(|_| {
                RemoteError::permission_denied(
                    "envelope_signature_invalid",
                    "Ed25519 envelope signature verification failed",
                )
            })?;
        Ok(())
    }
}

/// `RemoteService` 每次处理 Call / Cancel / ResourceRead 前，对已认证会话的 peer 做重验。
/// 注入实现由 Node 选择；生产应使用 `IdentityAdapterTrustCheck`。
pub trait SessionTrustCheck: Send + Sync {
    fn check_session_peer(&self, peer: &VerifiedPeer, now_ms: i64) -> Result<(), RemoteError>;
}

/// 会话期信任检查：复用 network `IdentityAdapter` 的本地 blocked 名单 + 同一吊销 oracle。
/// 注意：`oracle` 必须是构造 `IdentityAdapter` 时传入的那一个（同一 `Arc`）；且
/// `max_revocation_age_ms` 应与 `IdentityAdapterConfig.max_revocation_age_ms` 相同。
pub struct IdentityAdapterTrustCheck {
    adapter: Arc<IdentityAdapter>,
    oracle: Arc<dyn RevocationOracle + Send + Sync>,
    max_revocation_age_ms: i64,
}

impl IdentityAdapterTrustCheck {
    pub fn new(
        adapter: Arc<IdentityAdapter>,
        oracle: Arc<dyn RevocationOracle + Send + Sync>,
        max_revocation_age_ms: i64,
    ) -> Self {
        Self {
            adapter,
            oracle,
            max_revocation_age_ms,
        }
    }
}

impl SessionTrustCheck for IdentityAdapterTrustCheck {
    fn check_session_peer(&self, peer: &VerifiedPeer, now_ms: i64) -> Result<(), RemoteError> {
        // NodeId 形态（只是 parse；真正的指纹绑定已在握手时由 IdentityAdapter 验证）。
        let node_id = kitx_network::NodeId::parse(&peer.node_id).map_err(|_| {
            RemoteError::permission_denied(
                "peer_identity_invalid",
                "the session peer node id is not a valid NodeId",
            )
        })?;
        if self.adapter.is_blocked(&node_id) {
            return Err(RemoteError::permission_denied(
                "peer_blocked",
                "the session peer is on the local blocked list",
            ));
        }
        if self.adapter.trusted_issuer().issuer_id.as_str() != peer.issuer_id {
            return Err(RemoteError::permission_denied(
                "peer_issuer_mismatch",
                "the session peer issuer does not match the pinned trusted issuer",
            ));
        }
        let issuer_id = IssuerId::parse(&peer.issuer_id).map_err(|_| {
            RemoteError::permission_denied(
                "peer_identity_invalid",
                "session peer issuer id is invalid",
            )
        })?;
        let cert_id = CertId::parse(&peer.cert_id).map_err(|_| {
            RemoteError::permission_denied(
                "peer_identity_invalid",
                "session peer cert id is invalid",
            )
        })?;
        let key = RevocationKey { issuer_id, cert_id };
        match self.oracle.status(&key) {
            RevocationStatus::NotRevoked { checked_at_ms } => {
                if checked_at_ms > now_ms
                    || now_ms.saturating_sub(checked_at_ms) > self.max_revocation_age_ms
                {
                    return Err(RemoteError::permission_denied(
                        "peer_revocation_stale",
                        "the revocation observation for the session peer is stale or from the future",
                    ));
                }
                Ok(())
            }
            RevocationStatus::Revoked { .. } => Err(RemoteError::new(
                kitx_kernel::ErrorCode::PERMISSION_REVOKED,
                "the session peer device certificate has been revoked",
            )
            .with_reason("peer_revoked")),
            RevocationStatus::Unknown { .. } => Err(RemoteError::permission_denied(
                "peer_revocation_unknown",
                "the revocation status of the session peer is unknown",
            )),
        }
    }
}
