//! 设备长期密钥与公钥/签名的强类型表示。
//!
//! - 签名 / 身份：Ed25519；
//! - 密钥协商：X25519（与签名密钥分开生成、分开存放，不互相派生）；
//! - 私钥明文只出现在 [`DeviceSecretKeys`] / [`DeviceKeyMaterial`] 中，不实现 `Serialize`，
//!   `Debug` 一律脱敏，并在 Drop 时 zeroize。
//!
//! 这些密钥**不是**证书。设备须向账户服务提交公钥与持有证明，由 issuer 根密钥签发
//! [`crate::DeviceCertificate`]；收到一张证书时必须以 issuer 根公钥验签并核对 NodeId。

use std::fmt;
use std::str::FromStr;

use ed25519_dalek::{SigningKey, VerifyingKey};
use rand_core::{OsRng, RngCore};
use x25519_dalek::{PublicKey as X25519PublicKeyInner, StaticSecret};
use zeroize::Zeroize;

use crate::encoding::{base64url_decode_array, base64url_encode};
use crate::error::{IdentityError, IdentityErrorKind};
use crate::node_id::NodeId;

/// Ed25519 公钥 / 签名公钥长度（字节）。
pub const ED25519_PUBLIC_KEY_LEN: usize = 32;
/// Ed25519 签名长度（字节）。
pub const ED25519_SIGNATURE_LEN: usize = 64;
/// X25519 公钥长度（字节）。
pub const X25519_PUBLIC_KEY_LEN: usize = 32;
/// Ed25519 种子长度（字节）。
pub const ED25519_SEED_LEN: usize = 32;
/// 设备安全存储里的密钥材料长度：32 字节 Ed25519 种子 + 32 字节 X25519 私钥。
pub const DEVICE_KEY_MATERIAL_LEN: usize = 64;

/// Ed25519 公钥（32 字节）。
///
/// 解析时拒绝无效曲线点与低阶（weak）公钥；JSON / wire 文本形式为无填充 base64url。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ed25519PublicKey([u8; ED25519_PUBLIC_KEY_LEN]);

impl Ed25519PublicKey {
    pub fn from_bytes(bytes: [u8; ED25519_PUBLIC_KEY_LEN]) -> Result<Self, IdentityError> {
        let verifying_key = VerifyingKey::from_bytes(&bytes).map_err(|_| {
            IdentityError::new(
                IdentityErrorKind::InvalidPublicKey,
                "ed25519 public key is not a valid curve point",
            )
        })?;
        if verifying_key.is_weak() {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidPublicKey,
                "ed25519 public key has small order",
            ));
        }
        Ok(Self(bytes))
    }

    pub fn from_slice(bytes: &[u8]) -> Result<Self, IdentityError> {
        if bytes.len() != ED25519_PUBLIC_KEY_LEN {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidPublicKey,
                "ed25519 public key must be exactly 32 bytes",
            ));
        }
        let mut array = [0u8; ED25519_PUBLIC_KEY_LEN];
        array.copy_from_slice(bytes);
        Self::from_bytes(array)
    }

    pub(crate) fn from_verifying_key(key: &VerifyingKey) -> Self {
        Self(key.to_bytes())
    }

    pub fn to_bytes(&self) -> [u8; ED25519_PUBLIC_KEY_LEN] {
        self.0
    }

    pub fn as_bytes(&self) -> &[u8; ED25519_PUBLIC_KEY_LEN] {
        &self.0
    }

    pub fn to_base64url(&self) -> String {
        base64url_encode(&self.0)
    }

    pub fn from_base64url(value: &str) -> Result<Self, IdentityError> {
        let bytes = base64url_decode_array::<ED25519_PUBLIC_KEY_LEN>(
            value,
            IdentityErrorKind::InvalidPublicKey,
            "ed25519PublicKey",
        )?;
        Self::from_bytes(bytes)
    }

    /// 验证该公钥对 `domain` 下 `payload` 的 Ed25519 签名（统一域分离前缀由本 crate 套上）。
    pub fn verify(
        &self,
        domain: &str,
        payload: &[u8],
        signature: &Ed25519Signature,
    ) -> Result<(), IdentityError> {
        crate::signing::verify_signature(self, domain, payload, signature)
    }
}

impl fmt::Display for Ed25519PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base64url())
    }
}

impl FromStr for Ed25519PublicKey {
    type Err = IdentityError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::from_base64url(value)
    }
}

/// Ed25519 签名（64 字节）；文本形式为无填充 base64url。
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ed25519Signature([u8; ED25519_SIGNATURE_LEN]);

impl Ed25519Signature {
    pub const fn from_bytes(bytes: [u8; ED25519_SIGNATURE_LEN]) -> Self {
        Self(bytes)
    }

    pub fn from_slice(bytes: &[u8]) -> Result<Self, IdentityError> {
        if bytes.len() != ED25519_SIGNATURE_LEN {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidSignature,
                "ed25519 signature must be exactly 64 bytes",
            ));
        }
        let mut array = [0u8; ED25519_SIGNATURE_LEN];
        array.copy_from_slice(bytes);
        Ok(Self(array))
    }

    pub fn to_bytes(&self) -> [u8; ED25519_SIGNATURE_LEN] {
        self.0
    }

    pub fn as_bytes(&self) -> &[u8; ED25519_SIGNATURE_LEN] {
        &self.0
    }

    pub fn to_base64url(&self) -> String {
        base64url_encode(&self.0)
    }

    pub fn from_base64url(value: &str) -> Result<Self, IdentityError> {
        let bytes = base64url_decode_array::<ED25519_SIGNATURE_LEN>(
            value,
            IdentityErrorKind::InvalidSignature,
            "signature",
        )?;
        Ok(Self(bytes))
    }
}

impl fmt::Debug for Ed25519Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ed25519Signature({})", self.to_base64url())
    }
}

impl fmt::Display for Ed25519Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base64url())
    }
}

/// X25519 公钥（32 字节）；文本形式为无填充 base64url。
///
/// 只做全零拒绝等最小校验；真正协商时必须检查 `SharedSecret` 的 contributory 结果
/// （本 crate 的 `diffie_hellman` 已检查）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KeyAgreementPublicKey([u8; X25519_PUBLIC_KEY_LEN]);

impl KeyAgreementPublicKey {
    pub fn from_bytes(bytes: [u8; X25519_PUBLIC_KEY_LEN]) -> Result<Self, IdentityError> {
        if bytes.iter().all(|byte| *byte == 0) {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidPublicKey,
                "x25519 public key must not be all zero",
            ));
        }
        Ok(Self(bytes))
    }

    pub fn from_slice(bytes: &[u8]) -> Result<Self, IdentityError> {
        if bytes.len() != X25519_PUBLIC_KEY_LEN {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidPublicKey,
                "x25519 public key must be exactly 32 bytes",
            ));
        }
        let mut array = [0u8; X25519_PUBLIC_KEY_LEN];
        array.copy_from_slice(bytes);
        Self::from_bytes(array)
    }

    pub fn to_bytes(&self) -> [u8; X25519_PUBLIC_KEY_LEN] {
        self.0
    }

    pub fn as_bytes(&self) -> &[u8; X25519_PUBLIC_KEY_LEN] {
        &self.0
    }

    pub fn to_base64url(&self) -> String {
        base64url_encode(&self.0)
    }

    pub fn from_base64url(value: &str) -> Result<Self, IdentityError> {
        let bytes = base64url_decode_array::<X25519_PUBLIC_KEY_LEN>(
            value,
            IdentityErrorKind::InvalidPublicKey,
            "keyAgreementPublicKey",
        )?;
        Self::from_bytes(bytes)
    }
}

impl fmt::Display for KeyAgreementPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base64url())
    }
}

impl FromStr for KeyAgreementPublicKey {
    type Err = IdentityError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::from_base64url(value)
    }
}

/// 与网络文档中的 `signingPublicKey` 同义。
pub type SigningPublicKey = Ed25519PublicKey;
/// 与网络文档中的 X25519 公钥同义。
pub type X25519PublicKey = KeyAgreementPublicKey;

/// 一台设备随证书公布的两把长期公钥。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevicePublicKeys {
    pub signing: Ed25519PublicKey,
    pub agreement: KeyAgreementPublicKey,
}

impl DevicePublicKeys {
    pub fn new(signing: Ed25519PublicKey, agreement: KeyAgreementPublicKey) -> Self {
        Self { signing, agreement }
    }

    /// `NodeId = base64url_nopad(SHA-256("kitx-node-v1" || signing_pubkey_32bytes))`。
    pub fn node_id(&self) -> NodeId {
        NodeId::from_public_key(&self.signing)
    }
}

/// 交给 OS 安全存储（DPAPI / CNG、Keychain、Android Keystore、iOS Keychain 等）保存的密钥材料。
///
/// 布局（固定 64 字节，**仅用于安全存储适配器**，不是 wire 格式）：
/// - `[0..32]`  Ed25519 种子（32 字节）；
/// - `[32..64]` X25519 私钥原始字节（32 字节，按 X25519 规定在运算时 clamp）。
///
/// 不得写进 JSON 配置、日志、仓库或分析事件；`Debug` 已脱敏，不实现 `Serialize`。
pub struct DeviceKeyMaterial([u8; DEVICE_KEY_MATERIAL_LEN]);

impl DeviceKeyMaterial {
    pub fn from_bytes(bytes: [u8; DEVICE_KEY_MATERIAL_LEN]) -> Self {
        Self(bytes)
    }

    pub fn try_from_slice(bytes: &[u8]) -> Result<Self, IdentityError> {
        if bytes.len() != DEVICE_KEY_MATERIAL_LEN {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidKeyMaterial,
                "device key material must be exactly 64 bytes",
            ));
        }
        let mut array = [0u8; DEVICE_KEY_MATERIAL_LEN];
        array.copy_from_slice(bytes);
        Ok(Self(array))
    }

    /// 原始秘密字节；只交给 OS 安全存储或本 crate 的 `DeviceSecretKeys::from_key_material`。
    pub fn as_bytes(&self) -> &[u8; DEVICE_KEY_MATERIAL_LEN] {
        &self.0
    }
}

impl Clone for DeviceKeyMaterial {
    fn clone(&self) -> Self {
        Self(self.0)
    }
}

impl PartialEq for DeviceKeyMaterial {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for DeviceKeyMaterial {}

impl fmt::Debug for DeviceKeyMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceKeyMaterial(<redacted>)")
    }
}

impl Drop for DeviceKeyMaterial {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// 一台设备的长期身份密钥对：Ed25519（签名）与 X25519（密钥协商）。
///
/// 不实现 `Clone` / `Serialize` / `Copy`；`Debug` 脱敏；析构时 zeroize 自己的种子字节。
pub struct DeviceSecretKeys {
    signing_seed: [u8; ED25519_SEED_LEN],
    agreement_secret: [u8; X25519_PUBLIC_KEY_LEN],
}

impl DeviceSecretKeys {
    /// 用 OS CSPRNG 生成两把**独立**的长期密钥。
    pub fn generate() -> Result<Self, IdentityError> {
        let mut material = [0u8; DEVICE_KEY_MATERIAL_LEN];
        let mut rng = OsRng;
        rng.try_fill_bytes(&mut material).map_err(|_| {
            IdentityError::new(
                IdentityErrorKind::RandomnessUnavailable,
                "OS CSPRNG is unavailable",
            )
        })?;
        let keys = Self::from_key_material(&DeviceKeyMaterial::from_bytes(material));
        material.zeroize();
        Ok(keys)
    }

    /// 从 OS 安全存储取出的材料恢复密钥。
    pub fn from_key_material(material: &DeviceKeyMaterial) -> Self {
        let bytes = material.as_bytes();
        let mut signing_seed = [0u8; ED25519_SEED_LEN];
        signing_seed.copy_from_slice(&bytes[..ED25519_SEED_LEN]);
        let mut agreement_secret = [0u8; X25519_PUBLIC_KEY_LEN];
        agreement_secret.copy_from_slice(&bytes[ED25519_SEED_LEN..]);
        Self {
            signing_seed,
            agreement_secret,
        }
    }

    /// 导出给 OS 安全存储保存的材料。调用方不要把它写入普通文件或日志。
    pub fn to_key_material(&self) -> DeviceKeyMaterial {
        let mut bytes = [0u8; DEVICE_KEY_MATERIAL_LEN];
        bytes[..ED25519_SEED_LEN].copy_from_slice(&self.signing_seed);
        bytes[ED25519_SEED_LEN..].copy_from_slice(&self.agreement_secret);
        DeviceKeyMaterial::from_bytes(bytes)
    }

    pub fn public_keys(&self) -> DevicePublicKeys {
        let signing_key = SigningKey::from_bytes(&self.signing_seed);
        let verifying_key = signing_key.verifying_key();
        let agreement_secret = StaticSecret::from(self.agreement_secret);
        let agreement_public = X25519PublicKeyInner::from(&agreement_secret);
        DevicePublicKeys {
            signing: Ed25519PublicKey::from_verifying_key(&verifying_key),
            agreement: KeyAgreementPublicKey(agreement_public.to_bytes()),
        }
    }

    /// 本设备 NodeId = Ed25519 签名公钥指纹。
    pub fn node_id(&self) -> NodeId {
        NodeId::from_public_key(&self.public_keys().signing)
    }

    /// 用设备身份私钥签名；**域前缀由本方法套上**，`payload` 只需是该 domain 规定的正文。
    pub fn sign(&self, domain: &str, payload: &[u8]) -> Result<Ed25519Signature, IdentityError> {
        let signing_key = SigningKey::from_bytes(&self.signing_seed);
        crate::signing::sign_with_signing_key(&signing_key, domain, payload)
    }

    /// X25519 原始协商输出（32 字节）。**不是**会话密钥：调用方必须再把此输出作为 IKM 交给
    /// 标准 KDF（如 HKDF-SHA256），并把握手 transcript 绑定进去；不要直接拿它当 AEAD key。
    ///
    /// 对端公钥导致非 contributory（全零）输出时返回 `KeyAgreementFailed`。
    pub fn diffie_hellman(
        &self,
        peer: &KeyAgreementPublicKey,
    ) -> Result<SharedSecret, IdentityError> {
        let secret = StaticSecret::from(self.agreement_secret);
        let peer_public = X25519PublicKeyInner::from(peer.0);
        let shared = secret.diffie_hellman(&peer_public);
        if !shared.was_contributory() {
            return Err(IdentityError::new(
                IdentityErrorKind::KeyAgreementFailed,
                "x25519 peer key produced a non-contributory shared secret",
            ));
        }
        let mut bytes = [0u8; X25519_PUBLIC_KEY_LEN];
        bytes.copy_from_slice(shared.as_bytes());
        Ok(SharedSecret(bytes))
    }
}

impl fmt::Debug for DeviceSecretKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceSecretKeys(<redacted>)")
    }
}

impl Drop for DeviceSecretKeys {
    fn drop(&mut self) {
        self.signing_seed.zeroize();
        self.agreement_secret.zeroize();
    }
}

/// X25519 协商输出；不实现 `Clone`，`Debug` 脱敏，Drop 时 zeroize。
pub struct SharedSecret([u8; X25519_PUBLIC_KEY_LEN]);

impl SharedSecret {
    pub fn as_bytes(&self) -> &[u8; X25519_PUBLIC_KEY_LEN] {
        &self.0
    }
}

impl fmt::Debug for SharedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SharedSecret(<redacted>)")
    }
}

impl Drop for SharedSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_material() -> DeviceKeyMaterial {
        let mut bytes = [0u8; DEVICE_KEY_MATERIAL_LEN];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = (index as u8).wrapping_mul(7).wrapping_add(3);
        }
        DeviceKeyMaterial::from_bytes(bytes)
    }

    #[test]
    fn key_material_roundtrip_and_redaction() {
        let material = test_material();
        let keys = DeviceSecretKeys::from_key_material(&material);
        let again = DeviceSecretKeys::from_key_material(&keys.to_key_material());
        assert_eq!(keys.public_keys(), again.public_keys());
        assert_eq!(keys.node_id(), again.node_id());
        assert_eq!(format!("{:?}", keys), "DeviceSecretKeys(<redacted>)");
        assert_eq!(format!("{:?}", material), "DeviceKeyMaterial(<redacted>)");
        assert!(DeviceKeyMaterial::try_from_slice(&[0u8; 3]).is_err());
    }

    #[test]
    fn base64url_keys_and_signatures_roundtrip() {
        let keys = DeviceSecretKeys::from_key_material(&test_material());
        let public = keys.public_keys();
        let signing_text = public.signing.to_base64url();
        assert_eq!(
            Ed25519PublicKey::from_base64url(&signing_text).unwrap(),
            public.signing
        );
        assert!(Ed25519PublicKey::from_base64url(&format!("{signing_text}=")).is_err());
        let agreement_text = public.agreement.to_base64url();
        assert_eq!(
            KeyAgreementPublicKey::from_base64url(&agreement_text).unwrap(),
            public.agreement
        );
        let signature = keys
            .sign(crate::domain::DOMAIN_SESSION_AUTH, b"payload")
            .unwrap();
        let signature_text = signature.to_base64url();
        assert_eq!(
            Ed25519Signature::from_base64url(&signature_text).unwrap(),
            signature
        );
    }

    #[test]
    fn weak_and_malformed_public_keys_are_rejected() {
        assert!(Ed25519PublicKey::from_base64url("AAAA").is_err());
        assert!(KeyAgreementPublicKey::from_bytes([0u8; 32]).is_err());
        assert!(KeyAgreementPublicKey::from_slice(&[1u8; 31]).is_err());
        let mut bytes = DeviceSecretKeys::from_key_material(&test_material())
            .public_keys()
            .signing
            .to_bytes();
        bytes[0] ^= 0xff;
        // 篡改后的字节可能不是合法曲线点，也可能只是另一把公钥；两种都不得等于原指纹。
        if let Ok(other) = Ed25519PublicKey::from_bytes(bytes) {
            assert_ne!(
                other,
                DeviceSecretKeys::from_key_material(&test_material())
                    .public_keys()
                    .signing
            );
        }
    }

    #[test]
    fn diffie_hellman_is_symmetric() {
        let a = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([1u8; 64]));
        let b = DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([2u8; 64]));
        let shared_a = a.diffie_hellman(&b.public_keys().agreement).unwrap();
        let shared_b = b.diffie_hellman(&a.public_keys().agreement).unwrap();
        assert_eq!(shared_a.as_bytes(), shared_b.as_bytes());
        assert_ne!(shared_a.as_bytes(), a.public_keys().agreement.as_bytes());
        assert_eq!(format!("{:?}", shared_a), "SharedSecret(<redacted>)");
    }
}
