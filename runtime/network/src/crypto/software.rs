//! 真实密码学后端（feature software-crypto）。
//!
//! 组合：x25519-dalek（ECDHE）、ed25519-dalek（设备证书签名验签）、
//! chacha20-poly1305（AEAD）、getrandom（系统随机源）。
//! 本文件是唯一直接接触第三方密码学库的地方，便于整体替换（如改 rustls/ring 或加后量子套件）。
//!
//! 注意：本阶段（M3 轻量写码）**未编译**，依赖版本由 M3 集成 owner 纳入 workspace 时冻结。

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use x25519_dalek::{PublicKey, StaticSecret};

use crate::crypto::{crypto_error, CryptoSuite, KeyPair, SuiteId, KEY_LEN, NONCE_LEN};
use crate::error::Result;

/// 软件实现的默认套件：X25519 + HKDF-SHA256 + ChaCha20-Poly1305。
#[derive(Clone, Copy, Debug, Default)]
pub struct SoftwareCrypto;

impl SoftwareCrypto {
    pub fn new() -> Self {
        SoftwareCrypto
    }
}

impl CryptoSuite for SoftwareCrypto {
    fn suite_id(&self) -> SuiteId {
        SuiteId::X25519_CHACHA20POLY1305_SHA256
    }

    fn random_bytes(&self, len: usize) -> Result<Vec<u8>> {
        let mut buffer = vec![0u8; len];
        getrandom::getrandom(&mut buffer)
            .map_err(|_| crypto_error("system random source failed"))?;
        Ok(buffer)
    }

    fn generate_key_pair(&self) -> Result<KeyPair> {
        let mut secret = [0u8; KEY_LEN];
        getrandom::getrandom(&mut secret)
            .map_err(|_| crypto_error("system random source failed"))?;
        let static_secret = StaticSecret::from(secret);
        let public = PublicKey::from(&static_secret).to_bytes();
        Ok(KeyPair::new(public, secret))
    }

    fn diffie_hellman(
        &self,
        secret: &[u8; KEY_LEN],
        peer_public: &[u8; KEY_LEN],
    ) -> Result<[u8; KEY_LEN]> {
        let static_secret = StaticSecret::from(*secret);
        let peer = PublicKey::from(*peer_public);
        let shared = static_secret.diffie_hellman(&peer).to_bytes();
        if shared.iter().all(|byte| *byte == 0) {
            // 小阶点：拒绝，避免把全零秘密派生进密钥。
            return Err(crypto_error("x25519 shared secret is all zero"));
        }
        Ok(shared)
    }

    fn aead_seal(
        &self,
        key: &[u8; KEY_LEN],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>> {
        let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
        cipher
            .encrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| crypto_error("aead seal failed"))
    }

    fn aead_open(
        &self,
        key: &[u8; KEY_LEN],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>> {
        let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
        cipher
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map_err(|_| crypto_error("aead authentication failed"))
    }

    fn ed25519_verify(
        &self,
        public_key: &[u8; 32],
        message: &[u8],
        signature: &[u8],
    ) -> Result<bool> {
        let verifying_key = match VerifyingKey::from_bytes(public_key) {
            Ok(key) => key,
            Err(_) => return Ok(false),
        };
        let signature = match Signature::from_slice(signature) {
            Ok(signature) => signature,
            Err(_) => return Ok(false),
        };
        // verify_strict 拒绝小阶公钥与非规范签名。
        Ok(verifying_key.verify_strict(message, &signature).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::nonce_for;

    fn suite() -> SoftwareCrypto {
        SoftwareCrypto::new()
    }

    #[test]
    fn ecdhe_agrees_on_both_sides() {
        let alice = suite().generate_key_pair().unwrap();
        let bob = suite().generate_key_pair().unwrap();
        let alice_shared = suite()
            .diffie_hellman(alice.secret(), &bob.public_key())
            .unwrap();
        let bob_shared = suite()
            .diffie_hellman(bob.secret(), &alice.public_key())
            .unwrap();
        assert_eq!(alice_shared, bob_shared);
        assert_ne!(alice_shared, [0u8; 32]);
        assert_ne!(alice.public_key(), bob.public_key());
    }

    #[test]
    fn aead_roundtrip_and_tamper_detection() {
        let key = [0x42u8; 32];
        let nonce = nonce_for(0, 7);
        let sealed = suite()
            .aead_seal(&key, &nonce, b"header", b"payload")
            .unwrap();
        assert_ne!(&sealed[..7], b"payload");
        let opened = suite().aead_open(&key, &nonce, b"header", &sealed).unwrap();
        assert_eq!(opened, b"payload");

        // AAD 不匹配 -> 认证失败。
        assert!(suite().aead_open(&key, &nonce, b"other", &sealed).is_err());
        // 密文篡改 -> 认证失败。
        let mut tampered = sealed.clone();
        tampered[0] ^= 0x01;
        assert!(suite()
            .aead_open(&key, &nonce, b"header", &tampered)
            .is_err());
        // 换 nonce -> 认证失败。
        assert!(suite()
            .aead_open(&key, &nonce_for(0, 8), b"header", &sealed)
            .is_err());
    }

    #[test]
    fn reject_all_zero_public_key() {
        let key_pair = suite().generate_key_pair().unwrap();
        assert!(suite()
            .diffie_hellman(key_pair.secret(), &[0u8; 32])
            .is_err());
    }

    #[test]
    fn ed25519_verify_rejects_garbage() {
        let verifying = [1u8; 32];
        assert!(!suite()
            .ed25519_verify(&verifying, b"msg", &[0u8; 64])
            .unwrap());
        assert!(!suite()
            .ed25519_verify(&verifying, b"msg", b"short")
            .unwrap());
    }

    #[test]
    fn random_bytes_are_not_trivially_repeating() {
        let a = suite().random_bytes(32).unwrap();
        let b = suite().random_bytes(32).unwrap();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }
}
