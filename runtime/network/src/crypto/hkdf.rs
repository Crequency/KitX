//! HMAC-SHA256 与 HKDF-SHA256（RFC 2104 / RFC 5869），基于 kitx-standard 的零依赖 SHA-256。
//!
//! 只用标准构造，不发明新算法：salt/ikm/info 的取值与标签见 SESSION-PROTOCOL.md。

use kitx_standard::sha256;

use crate::crypto::crypto_error;
use crate::error::Result;

const BLOCK_LEN: usize = 64;
pub const HASH_LEN: usize = 32;

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; HASH_LEN] {
    let mut normalized = [0u8; BLOCK_LEN];
    if key.len() > BLOCK_LEN {
        normalized[..HASH_LEN].copy_from_slice(&sha256::sha256(key));
    } else {
        normalized[..key.len()].copy_from_slice(key);
    }

    let mut inner = Vec::with_capacity(BLOCK_LEN + data.len());
    for byte in normalized.iter() {
        inner.push(byte ^ 0x36);
    }
    inner.extend_from_slice(data);
    let inner_digest = sha256::sha256(&inner);

    let mut outer = Vec::with_capacity(BLOCK_LEN + HASH_LEN);
    for byte in normalized.iter() {
        outer.push(byte ^ 0x5c);
    }
    outer.extend_from_slice(&inner_digest);
    sha256::sha256(&outer)
}

/// HKDF-Extract：PRK = HMAC(salt, ikm)；空 salt 等价于 32 个零字节。
pub fn extract(salt: &[u8], ikm: &[u8]) -> [u8; HASH_LEN] {
    if salt.is_empty() {
        hmac_sha256(&[0u8; HASH_LEN], ikm)
    } else {
        hmac_sha256(salt, ikm)
    }
}

/// HKDF-Expand：T(i) = HMAC(prk, T(i-1) || info || i)，输出截断到 out.len()。
pub fn expand(prk: &[u8; HASH_LEN], info: &[u8], out: &mut [u8]) -> Result<()> {
    if out.len() > 255 * HASH_LEN {
        return Err(crypto_error("hkdf output length exceeds 255 blocks"));
    }
    let mut previous: Vec<u8> = Vec::new();
    let mut written = 0usize;
    let mut counter: u8 = 1;
    while written < out.len() {
        let mut input = Vec::with_capacity(previous.len() + info.len() + 1);
        input.extend_from_slice(&previous);
        input.extend_from_slice(info);
        input.push(counter);
        let block = hmac_sha256(prk, &input);
        let take = (out.len() - written).min(HASH_LEN);
        out[written..written + take].copy_from_slice(&block[..take]);
        written += take;
        previous = block.to_vec();
        counter = counter.saturating_add(1);
    }
    Ok(())
}

/// 固定 32 字节派生（会话密钥/流量秘密的常用形态）。
pub fn expand32(prk: &[u8; HASH_LEN], info: &[u8]) -> Result<[u8; HASH_LEN]> {
    let mut out = [0u8; HASH_LEN];
    expand(prk, info, &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::b64;

    fn hex(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            out.push_str(&format!("{:02x}", byte));
        }
        out
    }

    #[test]
    fn hmac_sha256_rfc4231_case_1() {
        let key = [0x0bu8; 20];
        let mac = hmac_sha256(&key, b"Hi There");
        assert_eq!(
            hex(&mac),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn hmac_sha256_rfc4231_case_6_long_key_is_hashed_first() {
        let key = [0xaau8; 131];
        let a = hmac_sha256(
            &key,
            b"Test Using Larger Than Block-Size Key - Hash Key First",
        );
        assert_eq!(
            hex(&a),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn hkdf_sha256_rfc5869_case_1() {
        let ikm = [0x0bu8; 22];
        let salt: Vec<u8> = (0u8..=0x0c).collect();
        let info: Vec<u8> = (0xf0u8..=0xf9).collect();
        let prk = extract(&salt, &ikm);
        assert_eq!(
            hex(&prk),
            "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5"
        );
        let mut okm = [0u8; 42];
        expand(&prk, &info, &mut okm).unwrap();
        assert_eq!(
            hex(&okm),
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
        );
    }

    #[test]
    fn hkdf_sha256_rfc5869_case_2_long_inputs() {
        // RFC 5869 A.2：salt=0x60..0xaf、info=0xb0..0xff（均 80 字节）。
        let ikm: Vec<u8> = (0u8..=0x4f).collect();
        let salt: Vec<u8> = (0x60u8..=0xaf).collect();
        let info: Vec<u8> = (0xb0u8..=0xff).collect();
        let prk = extract(&salt, &ikm);
        assert_eq!(
            hex(&prk),
            "06a6b88c5853361a06104c9ceb35b45cef760014904671014a193f40c15fc244"
        );
        let mut okm = [0u8; 82];
        expand(&prk, &info, &mut okm).unwrap();
        assert_eq!(
            hex(&okm),
            "b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71cc30c58179ec3e87c14c01d5c1f3434f1d87"
        );
    }

    #[test]
    fn expand_rejects_oversized_output() {
        let prk = [0u8; 32];
        let mut out = vec![0u8; 255 * 32 + 1];
        assert!(expand(&prk, b"info", &mut out).is_err());
    }

    #[test]
    fn expand_is_prefix_consistent() {
        let prk = [7u8; 32];
        let mut whole = [0u8; 64];
        expand(&prk, b"kitx/session/v1", &mut whole).unwrap();

        let mut first = [0u8; 32];
        expand(&prk, b"kitx/session/v1", &mut first).unwrap();
        assert_eq!(&whole[..32], &first[..]);

        let mut short = [0u8; 20];
        expand(&prk, b"kitx/session/v1", &mut short).unwrap();
        assert_eq!(&whole[..20], &short[..]);

        let mut other_info = [0u8; 32];
        expand(&prk, b"kitx/session/v2", &mut other_info).unwrap();
        assert_ne!(first, other_info, "info 必须影响派生结果");
    }

    #[test]
    fn expand32_matches_expand() {
        let prk = [3u8; 32];
        let direct = expand32(&prk, b"kitx/session/v1/traffic/c2s").unwrap();
        let mut buffer = [0u8; 32];
        expand(&prk, b"kitx/session/v1/traffic/c2s", &mut buffer).unwrap();
        assert_eq!(direct, buffer);
        assert_eq!(b64::encode(&direct).len(), 43);
    }
}
