//! NodeId：Ed25519 公钥指纹（不是 MAC、IP、设备名或自选字符串）。
//!
//! `NodeId = base64url_nopad(SHA-256(b"kitx-node-v1" || ed25519_public_key_32_bytes))`
//! 共 43 个字符。NodeId 只证明「某把签名公钥的摘要」，本身不自证身份：
//! 收到 NodeId 时必须通过 issuer 签发的证书或已验证的会话 transcript 把它与公钥绑定，
//! 并用 [`NodeId::verify_public_key`] / [`NodeId::require_public_key`] 核对。

use std::fmt;
use std::str::FromStr;

use sha2::{Digest, Sha256};

use crate::encoding::{base64url_decode, base64url_encode};
use crate::error::{IdentityError, IdentityErrorKind};
use crate::keys::Ed25519PublicKey;

/// NodeId 哈希输入的域前缀（`||` 直接连接 32 字节 Ed25519 公钥，无分隔符）。
pub const NODE_ID_HASH_DOMAIN: &[u8] = b"kitx-node-v1";
/// NodeId 对应的摘要字节数。
pub const NODE_ID_BYTES: usize = 32;
/// canonical NodeId 的字符数。
pub const NODE_ID_LEN: usize = 43;

/// Ed25519 公钥指纹。内部保证是 43 字符、无填充的 canonical base64url。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(String);

impl NodeId {
    /// 由 Ed25519 签名公钥计算 NodeId。
    pub fn from_public_key(public_key: &Ed25519PublicKey) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(NODE_ID_HASH_DOMAIN);
        hasher.update(public_key.as_bytes());
        let digest = hasher.finalize();
        let mut bytes = [0u8; NODE_ID_BYTES];
        bytes.copy_from_slice(&digest[..]);
        let encoded = base64url_encode(&bytes);
        debug_assert_eq!(encoded.len(), NODE_ID_LEN);
        Self(encoded)
    }

    /// 解析并严格校验 canonical NodeId；拒绝 padding、非 base64url 字符、非 canonical 尾随位与错误长度。
    pub fn parse(value: &str) -> Result<Self, IdentityError> {
        let decoded = base64url_decode(value, IdentityErrorKind::InvalidNodeId, "nodeId")?;
        if decoded.len() != NODE_ID_BYTES {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidNodeId,
                "nodeId must decode to exactly 32 bytes",
            ));
        }
        if base64url_encode(&decoded) != value {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidNodeId,
                "nodeId is not canonical base64url",
            ));
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 该 NodeId 是否确实等于这把签名公钥的指纹。
    pub fn verify_public_key(&self, public_key: &Ed25519PublicKey) -> bool {
        &Self::from_public_key(public_key) == self
    }

    /// 不匹配时返回 `NodeIdMismatch`；用于证书/公告校验，绝不用「先信任自称的 NodeId」代替。
    pub fn require_public_key(&self, public_key: &Ed25519PublicKey) -> Result<(), IdentityError> {
        if self.verify_public_key(public_key) {
            Ok(())
        } else {
            Err(IdentityError::new(
                IdentityErrorKind::NodeIdMismatch,
                "nodeId is not the fingerprint of the supplied Ed25519 public key",
            ))
        }
    }
}

pub fn node_id_for_public_key(public_key: &Ed25519PublicKey) -> NodeId {
    NodeId::from_public_key(public_key)
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for NodeId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for NodeId {
    type Err = IdentityError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{DeviceKeyMaterial, DeviceSecretKeys};

    fn device(fill: u8) -> DeviceSecretKeys {
        DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([fill; 64]))
    }

    #[test]
    fn node_id_is_the_documented_sha256_fingerprint() {
        let keys = device(7);
        let public = keys.public_keys();
        let mut hasher = Sha256::new();
        hasher.update(b"kitx-node-v1");
        hasher.update(public.signing.as_bytes());
        let digest = hasher.finalize();
        let expected = base64url_encode(&digest[..]);
        let node_id = NodeId::from_public_key(&public.signing);
        assert_eq!(node_id.as_str(), expected.as_str());
        assert_eq!(node_id.as_str().len(), NODE_ID_LEN);
        assert!(!node_id.as_str().contains('='));
        assert_eq!(NodeId::parse(node_id.as_str()).unwrap(), node_id);
        assert!(node_id.verify_public_key(&public.signing));
        assert!(!node_id.verify_public_key(&device(8).public_keys().signing));
        assert_eq!(keys.node_id(), node_id);
    }

    #[test]
    fn node_id_parser_rejects_noncanonical_or_malformed_values() {
        let keys = device(9);
        let valid = keys.node_id();
        for bad in [
            String::new(),
            "AAAA".to_owned(),
            format!("{valid}="),
            format!("{valid} "),
            format!(" {}", valid),
            "!".repeat(43),
            "A".repeat(42),
            format!("{valid}A"),
        ] {
            assert!(NodeId::parse(&bad).is_err(), "should reject {bad:?}");
        }
        // 合法形状的 NodeId 也可能是别的公钥的指纹；必须用 verify_public_key 核对绑定。
        let arbitrary_digest = NodeId::parse(&base64url_encode(&[0u8; 32])).unwrap();
        assert!(!arbitrary_digest.verify_public_key(&keys.public_keys().signing));
        let other = NodeId::parse(&base64url_encode(&[7u8; 32])).unwrap();
        assert!(!other.verify_public_key(&keys.public_keys().signing));
        assert_eq!(
            other
                .require_public_key(&keys.public_keys().signing)
                .unwrap_err()
                .kind(),
            IdentityErrorKind::NodeIdMismatch
        );
    }
}
