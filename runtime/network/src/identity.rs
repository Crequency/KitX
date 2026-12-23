//! 设备身份视图与 NodeId：与 runtime/identity（crate kitx-identity）对齐的**只读视图**。
//!
//! 本 crate 不持有密钥、不解析证书签名、不判断吊销。它只定义：
//!
//! - [NodeId]：Ed25519 公钥指纹，公式与 kitx-identity 完全一致
//!   （base64url_nopad(SHA-256(b"kitx-node-v1" || pk32))，43 字符）；
//! - [PeerIdentity]：证书验证后的最小视图（kitx-identity 的 VerifiedDevice 映射而来）；
//! - [IdentityProvider]：握手需要的三个动作（本机证书、设备签名、验证对端证书）。
//!   由 M3 集成 owner 用 kitx-identity 写 adapter 实现，本 crate 不依赖 kitx-identity。
//!
//! 签名域前缀（与 kitx-identity 一致）：Ed25519 输入 =
//! b"kitx-signature-v1\0" || u16be(domain.len()) || domain || payload。
//! kitx-identity 的 sign() 内部套前缀；本 crate 的 [signature_input] 供**验签侧**构造同样字节。

use std::fmt;

use kitx_standard::sha256;

use crate::error::{ErrorCode, NetworkError, Result};

/// NodeId 指纹前缀（与 kitx-identity 一致）。
pub const NODE_ID_PREFIX: &[u8] = b"kitx-node-v1";
/// 统一签名域前缀。
pub const SIGNATURE_PREFIX: &[u8] = b"kitx-signature-v1\0";

/// 握手认证签名域（kitx-identity 常量同名）。
pub const DOMAIN_SESSION_AUTH: &str = "kitx.session.auth.v1";
/// 发现公告签名域。
pub const DOMAIN_NODE_ANNOUNCE: &str = "kitx.node-announce.v1";

pub const NODE_ID_BYTES: usize = 32;
pub const ED25519_PUBLIC_KEY_BYTES: usize = 32;
pub const X25519_PUBLIC_KEY_BYTES: usize = 32;
pub const ED25519_SIGNATURE_BYTES: usize = 64;

/// NodeId = Ed25519 公钥指纹。不是 MAC、IP、设备名，也不能由对端自选。
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId([u8; NODE_ID_BYTES]);

impl NodeId {
    pub fn from_signing_public_key(public_key: &[u8; ED25519_PUBLIC_KEY_BYTES]) -> Self {
        let mut input = Vec::with_capacity(NODE_ID_PREFIX.len() + public_key.len());
        input.extend_from_slice(NODE_ID_PREFIX);
        input.extend_from_slice(public_key);
        NodeId(sha256::sha256(&input))
    }

    pub fn from_bytes(bytes: [u8; NODE_ID_BYTES]) -> Self {
        NodeId(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; NODE_ID_BYTES] {
        &self.0
    }

    /// 43 字符 base64url（无填充）文本形式。
    pub fn to_text(self) -> String {
        crate::b64::encode(&self.0)
    }

    pub fn parse(text: &str) -> Result<Self> {
        let bytes = crate::b64::decode_array::<NODE_ID_BYTES>(text)
            .map_err(|reason| NetworkError::new(ErrorCode::HandshakeCertificate, reason))?;
        Ok(NodeId(bytes))
    }

    /// 该公钥是否就是本 NodeId 对应的签名公钥。
    pub fn verify_public_key(&self, public_key: &[u8; ED25519_PUBLIC_KEY_BYTES]) -> bool {
        NodeId::from_signing_public_key(public_key) == *self
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_text())
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeId({})", self.to_text())
    }
}

/// (issuerId, accountId)：issuer 即信任域，同名账户跨 issuer 不可混淆。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AccountKey {
    pub issuer_id: String,
    pub account_id: String,
}

impl AccountKey {
    pub fn new(issuer_id: impl Into<String>, account_id: impl Into<String>) -> Self {
        AccountKey {
            issuer_id: issuer_id.into(),
            account_id: account_id.into(),
        }
    }
}

impl fmt::Display for AccountKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.issuer_id, self.account_id)
    }
}

/// 设备信任状态（network.md §2.3）。发现只产生 Discovered，握手验证后才可能 Verified/Shared。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeviceTrustState {
    /// 只收到过公告/线索，未验证。
    Discovered,
    /// 证书与持有证明通过（同账户或仅身份已验证）。
    Verified,
    /// 跨账户但已有显式分享授权。
    Shared,
    Blocked,
    Revoked,
}

impl DeviceTrustState {
    pub fn is_acceptable(self) -> bool {
        matches!(self, DeviceTrustState::Verified | DeviceTrustState::Shared)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DeviceTrustState::Discovered => "discovered",
            DeviceTrustState::Verified => "verified",
            DeviceTrustState::Shared => "shared",
            DeviceTrustState::Blocked => "blocked",
            DeviceTrustState::Revoked => "revoked",
        }
    }
}

/// 对端设备证书验证后的视图。全部字段来自 kitx-identity 的验证结果，不接受对端信封自称。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    pub node_id: NodeId,
    pub issuer_id: String,
    pub account_id: String,
    pub cert_id: String,
    pub signing_public_key: [u8; ED25519_PUBLIC_KEY_BYTES],
    pub key_agreement_public_key: [u8; X25519_PUBLIC_KEY_BYTES],
    pub issued_at_unix_ms: i64,
    pub expires_at_unix_ms: i64,
    pub trust: DeviceTrustState,
    /// 与 kitx-identity 验证器一致的时钟偏差容限（毫秒，>= 0）。
    /// 生效规则与 identity 相同：签发起点允许 `now + clock_skew >= issuedAt`，到期严格 `now < expiresAt`（skew 不延长到期）。
    pub clock_skew_ms: i64,
}

impl PeerIdentity {
    pub fn account(&self) -> AccountKey {
        AccountKey::new(self.issuer_id.clone(), self.account_id.clone())
    }

    /// 与 kitx-identity 的 `verify_device_certificate` 同口径：
    /// `now + clock_skew >= issued_at` 且 `now < expires_at`（clock_skew 只放宽签发起点，不延长到期）。
    pub fn is_valid_at(&self, now_unix_ms: i64) -> bool {
        let skew = self.clock_skew_ms.max(0);
        now_unix_ms.saturating_add(skew) >= self.issued_at_unix_ms
            && now_unix_ms < self.expires_at_unix_ms
    }

    /// 自检：NodeId 必须是 signingPublicKey 的指纹。
    pub fn node_id_matches_keys(&self) -> bool {
        self.node_id.verify_public_key(&self.signing_public_key)
    }
}

/// 本机身份（证书原始字节 + 自身视图）。证书字节作为 transcript 的哈希输入原样使用。
#[derive(Clone, Debug)]
pub struct LocalIdentity {
    pub certificate: Vec<u8>,
    pub view: PeerIdentity,
}

/// 握手与公告需要的身份接缝。生产实现：[crate::identity_adapter::IdentityAdapter]（over kitx-identity）；
/// 测试实现：[crate::crypto::test_support::TestIdentity]（仅测试，默认构建不启用）。
pub trait IdentityProvider: Send + Sync {
    fn local_identity(&self) -> Result<LocalIdentity>;

    /// 设备私钥签名。实现必须套上统一签名域前缀（kitx-signature-v1\0 || ...）。
    fn sign(&self, domain: &str, payload: &[u8]) -> Result<Vec<u8>>;

    /// 验证对端证书（根、结构、有效期、NodeId 派生，可选吊销）并返回视图。
    fn verify_peer_certificate(&self, certificate: &[u8], now_unix_ms: i64)
        -> Result<PeerIdentity>;
}

/// 部署侧的对端准入策略。证书验过 ≠ 允许连接：跨账户必须显式分享（Shared）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerPolicy {
    /// 只接受同 issuer + 同 account 的设备。
    SameAccountOnly,
    /// 同账户，或已有显式分享授权的跨账户设备。
    SameOrShared,
    /// 任何证书验证通过且未 Blocked/Revoked 的设备（运维/测试用）。
    AnyVerified,
}

impl PeerPolicy {
    pub fn accept(&self, local: &AccountKey, peer: &PeerIdentity) -> Result<()> {
        if !peer.trust.is_acceptable() {
            return Err(NetworkError::new(
                ErrorCode::HandshakePeerPolicy,
                format!("peer trust state is {}", peer.trust.as_str()),
            ));
        }
        if !peer.node_id_matches_keys() {
            return Err(NetworkError::new(
                ErrorCode::HandshakeCertificate,
                "certificate node id does not match its signing key",
            ));
        }
        let same_account = peer.issuer_id == local.issuer_id && peer.account_id == local.account_id;
        let accepted = match self {
            PeerPolicy::SameAccountOnly => same_account,
            PeerPolicy::SameOrShared => same_account || peer.trust == DeviceTrustState::Shared,
            PeerPolicy::AnyVerified => true,
        };
        if accepted {
            Ok(())
        } else {
            Err(NetworkError::new(
                ErrorCode::HandshakePeerPolicy,
                format!("peer {} is outside policy {:?}", peer.account(), self),
            ))
        }
    }
}

/// 校验签名域形状：ascii 小写、点分、以 v<数字> 结尾（kitx-identity 同规则）。
pub fn validate_signature_domain(domain: &str) -> Result<()> {
    if domain.is_empty() || domain.len() > 128 {
        return Err(NetworkError::new(
            ErrorCode::HandshakeSignature,
            "signature domain length out of range",
        ));
    }
    if !domain
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
    {
        return Err(NetworkError::new(
            ErrorCode::HandshakeSignature,
            "signature domain must be ascii lowercase",
        ));
    }
    let (head, tail) = match domain.rsplit_once('v') {
        Some((head, tail)) if head.ends_with('.') => (head, tail),
        _ => {
            return Err(NetworkError::new(
                ErrorCode::HandshakeSignature,
                "signature domain must end with .v<digits>",
            ))
        }
    };
    if head.is_empty() || tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit()) {
        return Err(NetworkError::new(
            ErrorCode::HandshakeSignature,
            "signature domain must end with .v<digits>",
        ));
    }
    if domain.starts_with('.') || domain.ends_with('.') || domain.contains("..") {
        return Err(NetworkError::new(
            ErrorCode::HandshakeSignature,
            "signature domain must be dot separated",
        ));
    }
    Ok(())
}

/// 构造统一签名输入（验签侧使用；sign 侧由 kitx-identity 内部构造同样字节）。
pub fn signature_input(domain: &str, payload: &[u8]) -> Result<Vec<u8>> {
    validate_signature_domain(domain)?;
    let domain_bytes = domain.as_bytes();
    let mut input =
        Vec::with_capacity(SIGNATURE_PREFIX.len() + 2 + domain_bytes.len() + payload.len());
    input.extend_from_slice(SIGNATURE_PREFIX);
    input.extend_from_slice(&(domain_bytes.len() as u16).to_be_bytes());
    input.extend_from_slice(domain_bytes);
    input.extend_from_slice(payload);
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(
        node_public_key: [u8; 32],
        issuer: &str,
        account: &str,
        trust: DeviceTrustState,
    ) -> PeerIdentity {
        PeerIdentity {
            node_id: NodeId::from_signing_public_key(&node_public_key),
            issuer_id: issuer.to_string(),
            account_id: account.to_string(),
            cert_id: "cert-1".to_string(),
            signing_public_key: node_public_key,
            key_agreement_public_key: [9u8; 32],
            issued_at_unix_ms: 1_000,
            expires_at_unix_ms: 2_000,
            trust,
            clock_skew_ms: 0,
        }
    }

    #[test]
    fn node_id_is_a_43_char_fingerprint() {
        let key = [3u8; 32];
        let id = NodeId::from_signing_public_key(&key);
        let text = id.to_text();
        assert_eq!(text.len(), 43);
        assert_eq!(NodeId::parse(&text).unwrap(), id);
        assert!(id.verify_public_key(&key));
        assert!(!id.verify_public_key(&[4u8; 32]));
        // 公式独立复算：SHA-256("kitx-node-v1" || pk)。
        let mut input = NODE_ID_PREFIX.to_vec();
        input.extend_from_slice(&key);
        assert_eq!(id.as_bytes(), &sha256::sha256(&input));
    }

    #[test]
    fn node_id_parse_rejects_bad_text() {
        assert!(NodeId::parse("").is_err());
        assert!(NodeId::parse("not base64!").is_err());
        assert!(NodeId::parse(&"A".repeat(42)).is_err());
    }

    #[test]
    fn policy_enforces_account_and_trust() {
        let local = AccountKey::new("issuer-a", "account-1");
        let same = peer(
            [1u8; 32],
            "issuer-a",
            "account-1",
            DeviceTrustState::Verified,
        );
        assert!(PeerPolicy::SameAccountOnly.accept(&local, &same).is_ok());
        assert!(PeerPolicy::SameOrShared.accept(&local, &same).is_ok());

        let other = peer(
            [2u8; 32],
            "issuer-a",
            "account-2",
            DeviceTrustState::Verified,
        );
        assert!(PeerPolicy::SameAccountOnly.accept(&local, &other).is_err());
        assert!(PeerPolicy::SameOrShared.accept(&local, &other).is_err());
        assert!(PeerPolicy::AnyVerified.accept(&local, &other).is_ok());

        let shared = peer([2u8; 32], "issuer-b", "account-9", DeviceTrustState::Shared);
        assert!(PeerPolicy::SameOrShared.accept(&local, &shared).is_ok());

        let revoked = peer(
            [1u8; 32],
            "issuer-a",
            "account-1",
            DeviceTrustState::Revoked,
        );
        assert!(PeerPolicy::SameAccountOnly
            .accept(&local, &revoked)
            .is_err());
        assert!(PeerPolicy::AnyVerified.accept(&local, &revoked).is_err());
    }

    #[test]
    fn peer_view_checks_validity_window_and_keys() {
        let peer = peer(
            [5u8; 32],
            "issuer-a",
            "account-1",
            DeviceTrustState::Verified,
        );
        assert!(peer.is_valid_at(1_000));
        assert!(peer.is_valid_at(1_999));
        assert!(!peer.is_valid_at(2_000)); // 半开区间
        assert!(!peer.is_valid_at(999));
        assert!(peer.node_id_matches_keys());

        let mut mismatched = peer.clone();
        mismatched.signing_public_key = [6u8; 32];
        assert!(!mismatched.node_id_matches_keys());
        assert!(PeerPolicy::SameAccountOnly
            .accept(&AccountKey::new("issuer-a", "account-1"), &mismatched)
            .is_err());
    }

    #[test]
    fn signature_input_layout_matches_identity_contract() {
        let input = signature_input(DOMAIN_SESSION_AUTH, b"payload").unwrap();
        assert!(input.starts_with(SIGNATURE_PREFIX));
        let prefix_len = SIGNATURE_PREFIX.len();
        assert_eq!(
            &input[prefix_len..prefix_len + 2],
            &(DOMAIN_SESSION_AUTH.len() as u16).to_be_bytes()
        );
        assert_eq!(
            &input[prefix_len + 2..prefix_len + 2 + DOMAIN_SESSION_AUTH.len()],
            DOMAIN_SESSION_AUTH.as_bytes()
        );
        assert_eq!(
            &input[prefix_len + 2 + DOMAIN_SESSION_AUTH.len()..],
            b"payload"
        );
    }

    #[test]
    fn signature_domain_shape_is_enforced() {
        assert!(validate_signature_domain("kitx.session.auth.v1").is_ok());
        assert!(validate_signature_domain("kitx.node-announce.v1").is_ok());
        assert!(validate_signature_domain("Kitx.Session.V1").is_err());
        assert!(validate_signature_domain("kitx.session.auth").is_err());
        assert!(validate_signature_domain("kitx..auth.v1").is_err());
        assert!(validate_signature_domain(".kitx.v1").is_err());
        assert!(validate_signature_domain("kitx.vx").is_err());
    }
}
