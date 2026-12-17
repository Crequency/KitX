//! 密码学套件接缝：DH / AEAD / 验签 / 随机数。
//!
//! 本 crate 只使用标准原语（X25519、HKDF-SHA256、ChaCha20-Poly1305、Ed25519 验签），
//! 不自行设计密码学。真实后端见 [software]（feature software-crypto），测试后端见 [test_support]。
//!
//! 设备私钥不在这里：签名由 [crate::identity::IdentityProvider] 落到 OS 安全存储。

pub mod hkdf;
#[cfg(feature = "software-crypto")]
pub mod software;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

use std::fmt;

use crate::error::{ErrorCode, NetworkError, Result};

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;
pub const AEAD_TAG_LEN: usize = 16;

/// 算法套件标识（wire 上的 u16，协商与 transcript 都绑定它）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SuiteId(pub u16);

impl SuiteId {
    /// X25519 ECDHE + HKDF-SHA256 + ChaCha20-Poly1305 + Ed25519 证书。
    pub const X25519_CHACHA20POLY1305_SHA256: SuiteId = SuiteId(0x0001);
    /// 仅用于测试的不安全套件，生产握手默认拒绝。
    pub const INSECURE_TEST: SuiteId = SuiteId(0xF0F0);

    pub fn as_u16(self) -> u16 {
        self.0
    }

    pub fn label(self) -> &'static str {
        match self.0 {
            0x0001 => "X25519-HKDF-SHA256-CHACHA20-POLY1305",
            0xF0F0 => "INSECURE-TEST-ONLY",
            _ => "unknown",
        }
    }

    /// 生产握手是否接受该套件。
    pub fn is_production(self) -> bool {
        self == SuiteId::X25519_CHACHA20POLY1305_SHA256
    }
}

/// 临时 X25519 密钥对。只在握手期间存活；Drop 时尽力清零私钥字节（不承诺抗内存取证）。
pub struct KeyPair {
    public: [u8; KEY_LEN],
    secret: [u8; KEY_LEN],
}

impl KeyPair {
    pub(crate) fn new(public: [u8; KEY_LEN], secret: [u8; KEY_LEN]) -> Self {
        KeyPair { public, secret }
    }

    pub fn public_key(&self) -> [u8; KEY_LEN] {
        self.public
    }

    pub(crate) fn secret(&self) -> &[u8; KEY_LEN] {
        &self.secret
    }
}

impl fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 私钥永不进日志。
        write!(f, "KeyPair(public={})", crate::b64::encode(&self.public))
    }
}

impl Drop for KeyPair {
    fn drop(&mut self) {
        self.secret.fill(0);
    }
}

/// AEAD/计数器 nonce：epoch u32be || counter u64be（12 字节）。
pub fn nonce_for(epoch: u32, counter: u64) -> [u8; NONCE_LEN] {
    let mut nonce = [0u8; NONCE_LEN];
    nonce[..4].copy_from_slice(&epoch.to_be_bytes());
    nonce[4..].copy_from_slice(&counter.to_be_bytes());
    nonce
}

/// 密码学原语接缝。所有方法无状态（除随机数源），实现必须内部可变安全。
pub trait CryptoSuite: Send + Sync {
    fn suite_id(&self) -> SuiteId;

    fn random_bytes(&self, len: usize) -> Result<Vec<u8>>;

    fn generate_key_pair(&self) -> Result<KeyPair>;

    /// X25519。必须拒绝全零共享秘密（小阶点贡献行为）。
    fn diffie_hellman(
        &self,
        secret: &[u8; KEY_LEN],
        peer_public: &[u8; KEY_LEN],
    ) -> Result<[u8; KEY_LEN]>;

    fn aead_seal(
        &self,
        key: &[u8; KEY_LEN],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>>;

    fn aead_open(
        &self,
        key: &[u8; KEY_LEN],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>>;

    /// Ed25519 验签；返回 Ok(false) 表示签名不合法，Err 表示输入无法解析。
    fn ed25519_verify(
        &self,
        public_key: &[u8; 32],
        message: &[u8],
        signature: &[u8],
    ) -> Result<bool>;
}

/// 密码学失败统一映射（不把后端细节写进错误消息，避免侧信道/日志噪声）。
pub(crate) fn crypto_error(detail: &str) -> NetworkError {
    NetworkError::new(ErrorCode::CryptoFailure, detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_layout_binds_epoch_and_counter() {
        let nonce = nonce_for(0x0102_0304, 0x0506_0708_090a_0b0c);
        assert_eq!(&nonce[..4], &[1, 2, 3, 4]);
        assert_eq!(&nonce[4..], &[5, 6, 7, 8, 9, 10, 11, 12]);
        assert_ne!(nonce_for(1, 0), nonce_for(0, 1));
        assert_ne!(nonce_for(1, 5), nonce_for(1, 6));
    }

    #[test]
    fn suite_labels_are_stable() {
        assert!(SuiteId::X25519_CHACHA20POLY1305_SHA256.is_production());
        assert!(!SuiteId::INSECURE_TEST.is_production());
        assert_eq!(SuiteId::INSECURE_TEST.as_u16(), 0xF0F0);
    }

    #[test]
    fn keypair_debug_hides_secret() {
        let pair = KeyPair::new([1u8; 32], [2u8; 32]);
        let text = format!("{:?}", pair);
        assert!(text.contains("KeyPair"));
        assert!(!text.contains(&crate::b64::encode(&[2u8; 32])));
    }
}
