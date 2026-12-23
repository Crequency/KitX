//! 会话密钥派生（HKDF-SHA256，RFC 5869）。
//!
//! 一次握手派生两条独立流量秘密（c2s / s2c）；每个 epoch 的 AEAD 密钥由流量秘密再派生，
//! rekey 只推进本方向的秘密链（TLS 1.3 KeyUpdate 形态）。
//!
//! 标签（info/salt）见 SESSION-PROTOCOL.md §4。所有派生都绑定套件号，防止跨套件复用。

use kitx_standard::sha256;

use crate::crypto::hkdf::{self, HASH_LEN};
use crate::crypto::SuiteId;
use crate::error::Result;

pub(crate) const LABEL_TRANSCRIPT: &[u8] = b"kitx/session/v1/transcript";
pub(crate) const LABEL_TRAFFIC_C2S: &[u8] = b"kitx/session/v1/traffic/c2s";
pub(crate) const LABEL_TRAFFIC_S2C: &[u8] = b"kitx/session/v1/traffic/s2c";
pub(crate) const LABEL_EPOCH_KEY: &[u8] = b"kitx/session/v1/keys";
pub(crate) const LABEL_REKEY: &[u8] = b"kitx/session/v1/rekey";
pub(crate) const LABEL_SESSION_ID: &[u8] = b"kitx/session/v1/id";

/// SHA-256(parts 依次拼接)。
pub(crate) fn hash_parts(parts: &[&[u8]]) -> [u8; HASH_LEN] {
    let total: usize = parts.iter().map(|part| part.len()).sum();
    let mut input = Vec::with_capacity(total);
    for part in parts {
        input.extend_from_slice(part);
    }
    sha256::sha256(&input)
}

pub(crate) struct TrafficSecrets {
    pub c2s: [u8; HASH_LEN],
    pub s2c: [u8; HASH_LEN],
}

/// prk = HKDF-Extract(salt = transcript_hash, ikm = X25519 shared secret)。
pub(crate) fn derive_traffic_secrets(
    shared_secret: &[u8; HASH_LEN],
    transcript_hash: &[u8; HASH_LEN],
    suite: SuiteId,
) -> Result<TrafficSecrets> {
    let prk = hkdf::extract(transcript_hash, shared_secret);
    let suite_bytes = suite.as_u16().to_be_bytes();

    let mut info_c2s = LABEL_TRAFFIC_C2S.to_vec();
    info_c2s.extend_from_slice(&suite_bytes);
    let c2s = hkdf::expand32(&prk, &info_c2s)?;

    let mut info_s2c = LABEL_TRAFFIC_S2C.to_vec();
    info_s2c.extend_from_slice(&suite_bytes);
    let s2c = hkdf::expand32(&prk, &info_s2c)?;

    Ok(TrafficSecrets { c2s, s2c })
}

/// 某方向、某 epoch 的 AEAD 密钥。
pub(crate) fn epoch_key(secret: &[u8; HASH_LEN], epoch: u32) -> Result<[u8; HASH_LEN]> {
    let mut info = LABEL_EPOCH_KEY.to_vec();
    info.extend_from_slice(&epoch.to_be_bytes());
    hkdf::expand32(secret, &info)
}

/// 秘密链前进一格（旧秘密应立即丢弃）。
pub(crate) fn next_secret(secret: &[u8; HASH_LEN]) -> Result<[u8; HASH_LEN]> {
    hkdf::expand32(secret, LABEL_REKEY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directions_and_epochs_are_independent() {
        let shared = [0x21u8; 32];
        let transcript = [0x42u8; 32];
        let secrets = derive_traffic_secrets(&shared, &transcript, SuiteId::INSECURE_TEST).unwrap();
        assert_ne!(secrets.c2s, secrets.s2c);

        let key0 = epoch_key(&secrets.c2s, 0).unwrap();
        let key1 = epoch_key(&secrets.c2s, 1).unwrap();
        assert_ne!(key0, key1);
        assert_ne!(key0, epoch_key(&secrets.s2c, 0).unwrap());

        let next = next_secret(&secrets.c2s).unwrap();
        assert_ne!(next, secrets.c2s);
        assert_eq!(next, next_secret(&secrets.c2s).unwrap());
        assert_ne!(next, next_secret(&next).unwrap());
    }

    #[test]
    fn suite_id_changes_derivation() {
        let shared = [1u8; 32];
        let transcript = [2u8; 32];
        let a = derive_traffic_secrets(&shared, &transcript, SuiteId::INSECURE_TEST).unwrap();
        let b = derive_traffic_secrets(
            &shared,
            &transcript,
            SuiteId::X25519_CHACHA20POLY1305_SHA256,
        )
        .unwrap();
        assert_ne!(a.c2s, b.c2s);
        assert_ne!(a.s2c, b.s2c);
    }

    #[test]
    fn transcript_hash_is_order_sensitive() {
        // 口径是 parts 依次拼接后 SHA-256：同一串的不同切分相同，交换顺序不同。
        assert_eq!(hash_parts(&[b"a", b"bc"]), hash_parts(&[b"ab", b"c"]));
        assert_eq!(hash_parts(&[b"a", b"bc"]), hash_parts(&[b"abc"]));
        assert_ne!(hash_parts(&[b"a", b"bc"]), hash_parts(&[b"bc", b"a"]));
    }

    #[test]
    fn derivation_is_deterministic() {
        let shared = [9u8; 32];
        let transcript = [8u8; 32];
        let a = derive_traffic_secrets(&shared, &transcript, SuiteId::INSECURE_TEST).unwrap();
        let b = derive_traffic_secrets(&shared, &transcript, SuiteId::INSECURE_TEST).unwrap();
        assert_eq!(a.c2s, b.c2s);
        assert_eq!(a.s2c, b.s2c);
    }
}
