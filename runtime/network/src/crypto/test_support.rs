//! **仅测试使用**的不安全原语后端：让握手/会话状态机在没有第三方依赖的情况下可测。
//!
//! 明确的安全声明：这里没有任何密码学强度。
//! - Ed25519 被替换为 SHA-256 构造，"公钥" 就是 32 字节种子本身；
//! - X25519 被替换为对两边种子的排序哈希（只保证双方一致）；
//! - AEAD 是哈希流 XOR + 截断哈希标签，**可伪造**；
//! - 随机数是计数器哈希，不来自系统随机源。
//!
//! 它只用于验证协议逻辑（transcript、密钥派生、计数器、rekey、期限、重放拒绝）。
//! 生产构建通过 feature 关闭（默认不启用），测试代码只应引用 [InsecureTestCrypto]。

use std::sync::atomic::{AtomicU64, Ordering};

use kitx_standard::json::{self, JsonValue};
use kitx_standard::sha256;

use crate::crypto::{
    crypto_error, CryptoSuite, KeyPair, SuiteId, AEAD_TAG_LEN, KEY_LEN, NONCE_LEN,
};
use crate::error::{ErrorCode, NetworkError, Result};
use crate::identity::{
    signature_input, DeviceTrustState, IdentityProvider, LocalIdentity, NodeId, PeerIdentity,
};

/// 测试用后端（每实例自带随机计数，保证测试内不重复）。
#[derive(Debug, Default)]
pub struct InsecureTestCrypto {
    counter: AtomicU64,
}

impl InsecureTestCrypto {
    pub fn new() -> Self {
        InsecureTestCrypto::default()
    }

    fn next_seed(&self) -> [u8; KEY_LEN] {
        let counter = self.counter.fetch_add(1, Ordering::SeqCst);
        let mut input = b"kitx-test-random".to_vec();
        input.extend_from_slice(&counter.to_be_bytes());
        sha256::sha256(&input)
    }

    fn keystream(key: &[u8; KEY_LEN], nonce: &[u8; NONCE_LEN], len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut block: u64 = 0;
        while out.len() < len {
            let mut input = b"kitx-test-aead".to_vec();
            input.extend_from_slice(key);
            input.extend_from_slice(nonce);
            input.extend_from_slice(&block.to_be_bytes());
            out.extend_from_slice(&sha256::sha256(&input));
            block += 1;
        }
        out.truncate(len);
        out
    }
}

impl CryptoSuite for InsecureTestCrypto {
    fn suite_id(&self) -> SuiteId {
        SuiteId::INSECURE_TEST
    }

    fn random_bytes(&self, len: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len + 32);
        while out.len() < len {
            out.extend_from_slice(&self.next_seed());
        }
        out.truncate(len);
        Ok(out)
    }

    fn generate_key_pair(&self) -> Result<KeyPair> {
        let seed = self.next_seed();
        Ok(KeyPair::new(seed, seed))
    }

    fn diffie_hellman(
        &self,
        secret: &[u8; KEY_LEN],
        peer_public: &[u8; KEY_LEN],
    ) -> Result<[u8; KEY_LEN]> {
        if secret.iter().all(|byte| *byte == 0) || peer_public.iter().all(|byte| *byte == 0) {
            return Err(crypto_error("test dh rejects zero key material"));
        }
        let (low, high) = if secret <= peer_public {
            (secret, peer_public)
        } else {
            (peer_public, secret)
        };
        let mut input = b"kitx-test-dh".to_vec();
        input.extend_from_slice(low);
        input.extend_from_slice(high);
        Ok(sha256::sha256(&input))
    }

    fn aead_seal(
        &self,
        key: &[u8; KEY_LEN],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>> {
        let keystream = InsecureTestCrypto::keystream(key, nonce, plaintext.len());
        let ciphertext: Vec<u8> = plaintext
            .iter()
            .zip(keystream.iter())
            .map(|(byte, stream)| byte ^ stream)
            .collect();
        let tag = InsecureTestCrypto::tag(key, nonce, aad, &ciphertext);
        let mut out = ciphertext;
        out.extend_from_slice(&tag);
        Ok(out)
    }

    fn aead_open(
        &self,
        key: &[u8; KEY_LEN],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>> {
        if ciphertext.len() < AEAD_TAG_LEN {
            return Err(crypto_error("test aead input shorter than tag"));
        }
        let split = ciphertext.len() - AEAD_TAG_LEN;
        let (body, tag) = ciphertext.split_at(split);
        let expected = InsecureTestCrypto::tag(key, nonce, aad, body);
        if expected[..] != tag[..] {
            return Err(crypto_error("test aead authentication failed"));
        }
        let keystream = InsecureTestCrypto::keystream(key, nonce, body.len());
        Ok(body
            .iter()
            .zip(keystream.iter())
            .map(|(byte, stream)| byte ^ stream)
            .collect())
    }

    fn ed25519_verify(
        &self,
        public_key: &[u8; 32],
        message: &[u8],
        signature: &[u8],
    ) -> Result<bool> {
        if signature.len() != KEY_LEN {
            return Ok(false);
        }
        let expected = InsecureTestCrypto::signature(public_key, message);
        Ok(expected[..] == signature[..])
    }
}

impl InsecureTestCrypto {
    fn tag(
        key: &[u8; KEY_LEN],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        body: &[u8],
    ) -> [u8; AEAD_TAG_LEN] {
        let mut input = b"kitx-test-tag".to_vec();
        input.extend_from_slice(key);
        input.extend_from_slice(nonce);
        input.extend_from_slice(&(aad.len() as u32).to_be_bytes());
        input.extend_from_slice(aad);
        input.extend_from_slice(body);
        let digest = sha256::sha256(&input);
        let mut tag = [0u8; AEAD_TAG_LEN];
        tag.copy_from_slice(&digest[..AEAD_TAG_LEN]);
        tag
    }

    /// 测试签名：sha256("test-ed25519" || pubkey || message)。pubkey 即种子，见模块注释。
    fn signature(public_key: &[u8; 32], message: &[u8]) -> [u8; KEY_LEN] {
        let mut input = b"kitx-test-ed25519".to_vec();
        input.extend_from_slice(public_key);
        input.extend_from_slice(message);
        sha256::sha256(&input)
    }
}

/// 测试设备身份：证书字节是封闭 JSON（camelCase，与 kitx-identity 字段同名），
/// 但签名只是哈希构造，**不含 issuer 根签名校验**。
pub struct TestIdentity {
    seed: [u8; 32],
    view: PeerIdentity,
    certificate: Vec<u8>,
}

impl TestIdentity {
    pub fn new(
        seed: [u8; 32],
        issuer_id: &str,
        account_id: &str,
        issued_at_ms: i64,
        expires_at_ms: i64,
    ) -> Self {
        let node_id = NodeId::from_signing_public_key(&seed);
        let view = PeerIdentity {
            node_id,
            issuer_id: issuer_id.to_string(),
            account_id: account_id.to_string(),
            cert_id: format!("cert-{}", &node_id.to_text()[..8]),
            signing_public_key: seed,
            key_agreement_public_key: sha256::sha256(&{
                let mut input = b"kitx-test-x25519".to_vec();
                input.extend_from_slice(&seed);
                input
            }),
            issued_at_unix_ms: issued_at_ms,
            expires_at_unix_ms: expires_at_ms,
            trust: DeviceTrustState::Verified,
            clock_skew_ms: 0,
        };
        let certificate = TestIdentity::encode_certificate(&view);
        TestIdentity {
            seed,
            view,
            certificate,
        }
    }

    pub fn from_byte(
        seed_byte: u8,
        issuer_id: &str,
        account_id: &str,
        issued_at_ms: i64,
        expires_at_ms: i64,
    ) -> Self {
        TestIdentity::new(
            [seed_byte; 32],
            issuer_id,
            account_id,
            issued_at_ms,
            expires_at_ms,
        )
    }

    pub fn view(&self) -> &PeerIdentity {
        &self.view
    }

    pub fn seed(&self) -> &[u8; 32] {
        &self.seed
    }

    fn encode_certificate(view: &PeerIdentity) -> Vec<u8> {
        let fields = vec![
            (
                "version".to_string(),
                JsonValue::Number(json::Number::new("1")),
            ),
            (
                "certId".to_string(),
                JsonValue::string(view.cert_id.clone()),
            ),
            (
                "issuerId".to_string(),
                JsonValue::string(view.issuer_id.clone()),
            ),
            (
                "accountId".to_string(),
                JsonValue::string(view.account_id.clone()),
            ),
            (
                "nodeId".to_string(),
                JsonValue::string(view.node_id.to_text()),
            ),
            (
                "signingPublicKey".to_string(),
                JsonValue::string(crate::b64::encode(&view.signing_public_key)),
            ),
            (
                "keyAgreementPublicKey".to_string(),
                JsonValue::string(crate::b64::encode(&view.key_agreement_public_key)),
            ),
            (
                "issuedAt".to_string(),
                JsonValue::Number(json::Number::new(view.issued_at_unix_ms.to_string())),
            ),
            (
                "expiresAt".to_string(),
                JsonValue::Number(json::Number::new(view.expires_at_unix_ms.to_string())),
            ),
            (
                "signature".to_string(),
                JsonValue::string("test".to_string()),
            ),
        ];
        json::to_json_string(&JsonValue::Object(fields)).into_bytes()
    }

    fn decode_certificate(bytes: &[u8]) -> Result<PeerIdentity> {
        let text = std::str::from_utf8(bytes).map_err(|_| {
            NetworkError::new(ErrorCode::HandshakeCertificate, "certificate is not utf-8")
        })?;
        let value = json::parse_json(text).map_err(|_| {
            NetworkError::new(ErrorCode::HandshakeCertificate, "certificate is not json")
        })?;
        let JsonValue::Object(pairs) = &value else {
            return Err(NetworkError::new(
                ErrorCode::HandshakeCertificate,
                "certificate must be an object",
            ));
        };
        let node_id = NodeId::parse(&cert_text_field(pairs, "nodeId")?)?;
        let signing_public_key =
            crate::b64::decode_array::<32>(&cert_text_field(pairs, "signingPublicKey")?)
                .map_err(|reason| NetworkError::new(ErrorCode::HandshakeCertificate, reason))?;
        if !node_id.verify_public_key(&signing_public_key) {
            return Err(NetworkError::new(
                ErrorCode::HandshakeCertificate,
                "certificate node id does not match signing key",
            ));
        }
        let key_agreement_public_key =
            crate::b64::decode_array::<32>(&cert_text_field(pairs, "keyAgreementPublicKey")?)
                .map_err(|reason| NetworkError::new(ErrorCode::HandshakeCertificate, reason))?;

        Ok(PeerIdentity {
            node_id,
            issuer_id: cert_text_field(pairs, "issuerId")?,
            account_id: cert_text_field(pairs, "accountId")?,
            cert_id: cert_text_field(pairs, "certId")?,
            signing_public_key,
            key_agreement_public_key,
            issued_at_unix_ms: cert_integer_field(pairs, "issuedAt")?,
            expires_at_unix_ms: cert_integer_field(pairs, "expiresAt")?,
            trust: DeviceTrustState::Verified,
            clock_skew_ms: 0,
        })
    }
}

fn cert_field<'a>(pairs: &'a [(String, JsonValue)], name: &str) -> Result<&'a JsonValue> {
    pairs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
        .ok_or_else(|| {
            NetworkError::new(
                ErrorCode::HandshakeCertificate,
                format!("certificate missing {}", name),
            )
        })
}

fn cert_text_field(pairs: &[(String, JsonValue)], name: &str) -> Result<String> {
    match cert_field(pairs, name)? {
        JsonValue::String(text) => Ok(text.clone()),
        _ => Err(NetworkError::new(
            ErrorCode::HandshakeCertificate,
            format!("certificate field {} must be a string", name),
        )),
    }
}

fn cert_integer_field(pairs: &[(String, JsonValue)], name: &str) -> Result<i64> {
    match cert_field(pairs, name)? {
        JsonValue::Number(number) => number.as_i64().ok_or_else(|| {
            NetworkError::new(
                ErrorCode::HandshakeCertificate,
                format!("certificate field {} must be an integer", name),
            )
        }),
        _ => Err(NetworkError::new(
            ErrorCode::HandshakeCertificate,
            format!("certificate field {} must be a number", name),
        )),
    }
}

impl IdentityProvider for TestIdentity {
    fn local_identity(&self) -> Result<LocalIdentity> {
        Ok(LocalIdentity {
            certificate: self.certificate.clone(),
            view: self.view.clone(),
        })
    }

    fn sign(&self, domain: &str, payload: &[u8]) -> Result<Vec<u8>> {
        // 与 kitx-identity 的签名输入一致：域前缀 + domain + payload，然后做（测试）签名。
        let input = signature_input(domain, payload)?;
        let mut message = Vec::with_capacity(input.len() + 8);
        message.extend_from_slice(&input);
        Ok(InsecureTestCrypto::signature(&self.seed, &message).to_vec())
    }

    fn verify_peer_certificate(
        &self,
        certificate: &[u8],
        now_unix_ms: i64,
    ) -> Result<PeerIdentity> {
        let view = TestIdentity::decode_certificate(certificate)?;
        if now_unix_ms < view.issued_at_unix_ms {
            return Err(NetworkError::new(
                ErrorCode::HandshakeCertificate,
                "certificate not yet valid",
            ));
        }
        if now_unix_ms >= view.expires_at_unix_ms {
            return Err(NetworkError::new(
                ErrorCode::HandshakeExpired,
                "certificate expired",
            ));
        }
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_backend_is_not_production() {
        assert!(!InsecureTestCrypto::new().suite_id().is_production());
    }

    #[test]
    fn test_certificate_roundtrips_and_checks_node_id() {
        let identity = TestIdentity::from_byte(7, "issuer-a", "account-1", 1_000, 9_000);
        let bytes = identity.local_identity().unwrap().certificate;
        let view = TestIdentity::decode_certificate(&bytes).unwrap();
        assert_eq!(view.node_id, identity.view().node_id);
        assert_eq!(view.account_id, "account-1");
        assert!(view.node_id_matches_keys());

        let mut tampered = bytes.clone();
        // 把 nodeId 改成另一把钥匙的指纹：必须被拒绝。
        let other = TestIdentity::from_byte(8, "issuer-a", "account-1", 1_000, 9_000);
        let replacement = other.view().node_id.to_text();
        let original = identity.view().node_id.to_text();
        let text = String::from_utf8(tampered.clone())
            .unwrap()
            .replace(&original, &replacement);
        tampered = text.into_bytes();
        assert!(TestIdentity::decode_certificate(&tampered).is_err());
    }

    #[test]
    fn test_signature_verifies_only_for_own_key() {
        let identity = TestIdentity::from_byte(3, "issuer-a", "account-1", 0, 9_000);
        let crypto = InsecureTestCrypto::new();
        let signature = identity
            .sign("kitx.session.auth.v1", b"transcript")
            .unwrap();
        let message = signature_input("kitx.session.auth.v1", b"transcript").unwrap();
        assert!(crypto
            .ed25519_verify(&identity.view().signing_public_key, &message, &signature)
            .unwrap());
        let other = TestIdentity::from_byte(4, "issuer-a", "account-1", 0, 9_000);
        assert!(!crypto
            .ed25519_verify(&other.view().signing_public_key, &message, &signature)
            .unwrap());
    }

    #[test]
    fn expired_certificate_is_rejected() {
        let identity = TestIdentity::from_byte(9, "issuer-a", "account-1", 1_000, 2_000);
        let certificate = identity.local_identity().unwrap().certificate;
        assert!(identity
            .verify_peer_certificate(&certificate, 1_500)
            .is_ok());
        assert!(identity
            .verify_peer_certificate(&certificate, 2_000)
            .is_err());
        assert!(identity.verify_peer_certificate(&certificate, 999).is_err());
    }
}
