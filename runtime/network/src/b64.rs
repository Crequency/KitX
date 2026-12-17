//! base64url（RFC 4648 §5）**无填充**编解码。NodeId / 公钥 / 签名 / 会话 ID 的文本形式统一用它。
//!
//! 严格模式：编码永不输出 '='；解码拒绝 '='、'+'、'/'、空白与任何非字母表字符，
//! 并拒绝长度 mod 4 == 1 的输入（不可能由无填充编码产生）。

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn value_of(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

pub fn encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut chunks = data.chunks_exact(3);
    for chunk in &mut chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | chunk[2] as u32;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(ALPHABET[(n >> 6) as usize & 63] as char);
        out.push(ALPHABET[n as usize & 63] as char);
    }
    match chunks.remainder() {
        [a] => {
            let n = (*a as u32) << 16;
            out.push(ALPHABET[(n >> 18) as usize & 63] as char);
            out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        }
        [a, b] => {
            let n = ((*a as u32) << 16) | ((*b as u32) << 8);
            out.push(ALPHABET[(n >> 18) as usize & 63] as char);
            out.push(ALPHABET[(n >> 12) as usize & 63] as char);
            out.push(ALPHABET[(n >> 6) as usize & 63] as char);
        }
        _ => {}
    }
    out
}

/// 解码；错误信息只描述形状，不回显输入（避免把密钥/签名写进日志）。
pub fn decode(text: &str) -> std::result::Result<Vec<u8>, &'static str> {
    let bytes = text.as_bytes();
    if bytes.len() % 4 == 1 {
        return Err("invalid base64url length");
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3 + 2);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &b in bytes {
        let value = match value_of(b) {
            Some(v) => v as u32,
            None => return Err("invalid base64url character"),
        };
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1u32 << bits) - 1;
        }
    }
    // 剩余比特必须全零，否则不是 canonical 编码。
    if acc != 0 {
        return Err("non-canonical base64url trailing bits");
    }
    Ok(out)
}

/// 定长解码：长度不符时报错（NodeId 32B、公钥 32B、签名 64B）。
pub fn decode_array<const N: usize>(text: &str) -> std::result::Result<[u8; N], &'static str> {
    let bytes = decode(text)?;
    if bytes.len() != N {
        return Err("unexpected base64url length");
    }
    let mut out = [0u8; N];
    out.copy_from_slice(&bytes);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4648_vectors_without_padding() {
        assert_eq!(encode(b""), "");
        assert_eq!(encode(b"f"), "Zg");
        assert_eq!(encode(b"fo"), "Zm8");
        assert_eq!(encode(b"foo"), "Zm9v");
        assert_eq!(encode(b"foob"), "Zm9vYg");
        assert_eq!(encode(b"fooba"), "Zm9vYmE");
        assert_eq!(encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn roundtrip_all_lengths() {
        let data: Vec<u8> = (0u8..=255).collect();
        for len in 0..=data.len() {
            let slice = &data[..len];
            let text = encode(slice);
            assert!(!text.contains('='));
            assert_eq!(decode(&text).unwrap(), slice);
        }
    }

    #[test]
    fn rejects_padding_and_junk() {
        assert!(decode(
            "Zm9v
"
        )
        .is_err());
        assert!(decode("Zm9v=").is_err());
        assert!(decode("Zm+9").is_err());
        assert!(decode("Z").is_err());
        // 非 canonical 尾比特。
        assert!(decode("Zh").is_err());
    }

    #[test]
    fn decodes_fixed_length_arrays() {
        let key = [7u8; 32];
        let text = encode(&key);
        assert_eq!(text.len(), 43);
        assert_eq!(decode_array::<32>(&text).unwrap(), key);
        assert!(decode_array::<31>(&text).is_err());
    }
}
