//! 线格式基础：base64url、长度前缀、签名输入。
//!
//! 所有签名共用同一前缀，避免同一把 Ed25519 密钥的签名在
//! 公告 / 证书 / 注册证明 / 账户操作等用途之间被平移重放。

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;

use crate::error::{IdentityError, IdentityErrorKind};

/// 所有 Ed25519 签名的统一上下文前缀（含结尾 NUL）。
pub const SIGNATURE_CONTEXT: &[u8] = b"kitx-signature-v1\0";

/// 标准 base64url，无填充。
pub fn base64url_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// 严格解码 base64url：不得带 `=` 填充，且解码后必须能重新编码成完全相同的字符串
/// （拒绝非 canonical 的尾随位）。
pub fn base64url_decode(
    input: &str,
    kind: IdentityErrorKind,
    field: &str,
) -> Result<Vec<u8>, IdentityError> {
    if input.contains('=') {
        return Err(IdentityError::new(
            kind,
            format!("{field} must be unpadded base64url"),
        ));
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(input.as_bytes())
        .map_err(|_| IdentityError::new(kind, format!("{field} is not valid base64url")))?;
    if URL_SAFE_NO_PAD.encode(&decoded) != input {
        return Err(IdentityError::new(
            kind,
            format!("{field} is not canonical base64url"),
        ));
    }
    Ok(decoded)
}

/// 严格解码固定长度的 base64url 值。
pub fn base64url_decode_array<const N: usize>(
    input: &str,
    kind: IdentityErrorKind,
    field: &str,
) -> Result<[u8; N], IdentityError> {
    let decoded = base64url_decode(input, kind, field)?;
    if decoded.len() != N {
        return Err(IdentityError::new(
            kind,
            format!("{field} must decode to exactly {N} bytes"),
        ));
    }
    let mut array = [0u8; N];
    array.copy_from_slice(&decoded);
    Ok(array)
}

/// 追加 `u32be(len) || bytes`。调用方字段均有上界（证书/挑战 ≤ 数百字节）。
pub fn push_length_prefixed(buffer: &mut Vec<u8>, field: &[u8]) {
    debug_assert!(
        u32::try_from(field.len()).is_ok(),
        "length-prefixed field does not fit u32"
    );
    let len = field.len() as u32;
    buffer.extend_from_slice(&len.to_be_bytes());
    buffer.extend_from_slice(field);
}

/// 统一的签名输入：
/// `b"kitx-signature-v1\0" || u16be(domain.len()) || domain || payload`。
///
/// `payload` 的具体布局由各 domain 规定；本函数只套域前缀，调用方不要自行再拼一次。
pub fn signature_input(domain: &str, payload: &[u8]) -> Result<Vec<u8>, IdentityError> {
    crate::domain::validate_signature_domain(domain)?;
    let domain_bytes = domain.as_bytes();
    let mut input =
        Vec::with_capacity(SIGNATURE_CONTEXT.len() + 2 + domain_bytes.len() + payload.len());
    input.extend_from_slice(SIGNATURE_CONTEXT);
    input.extend_from_slice(&(domain_bytes.len() as u16).to_be_bytes());
    input.extend_from_slice(domain_bytes);
    input.extend_from_slice(payload);
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_roundtrip_and_strictness() {
        let bytes = [0u8, 1, 2, 250, 255];
        let encoded = base64url_encode(&bytes);
        assert!(!encoded.contains('='));
        assert_eq!(
            base64url_decode(&encoded, IdentityErrorKind::InvalidField, "x").unwrap(),
            bytes
        );
        assert!(
            base64url_decode(&format!("{encoded}="), IdentityErrorKind::InvalidField, "x").is_err()
        );
        assert!(base64url_decode("*not-base64*", IdentityErrorKind::InvalidField, "x").is_err());
        let array: [u8; 5] =
            base64url_decode_array(&encoded, IdentityErrorKind::InvalidField, "x").unwrap();
        assert_eq!(array, bytes);
        assert!(
            base64url_decode_array::<4>(&encoded, IdentityErrorKind::InvalidField, "x").is_err()
        );
    }

    #[test]
    fn signature_input_has_the_agreed_prefix_and_length() {
        let input = signature_input("kitx.session.auth.v1", b"payload").unwrap();
        let mut expected = Vec::new();
        expected.extend_from_slice(b"kitx-signature-v1\0");
        expected.extend_from_slice(&20u16.to_be_bytes());
        expected.extend_from_slice(b"kitx.session.auth.v1");
        expected.extend_from_slice(b"payload");
        assert_eq!(input, expected);
        assert!(signature_input("Kitx.Session.Auth.v1", b"payload").is_err());
    }
}
