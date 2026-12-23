//! runtime/remote 内部小工具：JSON 取值/构造、hex、base64url、RFC3339 UTC 与摘要。
//!
//! 这些函数只做编码与形态校验，不包含密码学原语：摘要复用 `kitx-standard` 的 SHA-256。
//! 信封签名由 `signing` 模块的 `EnvelopeSigner`/`EnvelopeVerifier` 提供（由 m3-identity 的
//! Ed25519 实现适配；本 crate 内的 `SimulatedSigner` 仅用于内存模拟，不是密码学实现）。

use kitx_standard::json::{JsonValue, Number};

use crate::error::RemoteError;

pub fn u64_json(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

pub fn i64_json(value: i64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

/// 以给定键顺序构造 JSON 对象（KCJ 规范化时会按键排序，顺序不参与签名语义）。
pub fn obj(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

pub fn empty_object() -> JsonValue {
    JsonValue::Object(Vec::new())
}

pub fn string_array(values: &[String]) -> JsonValue {
    JsonValue::Array(
        values
            .iter()
            .map(|value| JsonValue::String(value.clone()))
            .collect(),
    )
}

pub fn req_str(value: &JsonValue, key: &str) -> Result<String, RemoteError> {
    value
        .lookup(key)
        .and_then(|item| item.as_str())
        .map(|item| item.to_string())
        .ok_or_else(|| {
            RemoteError::invalid_argument(format!("missing or invalid string field `{key}`"))
        })
}

pub fn opt_str(value: &JsonValue, key: &str) -> Result<Option<String>, RemoteError> {
    match value.lookup(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(RemoteError::invalid_argument(format!(
            "field `{key}` must be a string or null"
        ))),
    }
}

pub fn req_u64(value: &JsonValue, key: &str) -> Result<u64, RemoteError> {
    let integer = value
        .lookup(key)
        .and_then(|item| item.as_integer())
        .ok_or_else(|| {
            RemoteError::invalid_argument(format!(
                "missing or invalid unsigned integer field `{key}`"
            ))
        })?;
    if integer < 0 || integer > u64::MAX as i128 {
        return Err(RemoteError::invalid_argument(format!(
            "field `{key}` is out of range for UInt64"
        )));
    }
    Ok(integer as u64)
}

pub fn opt_u64(value: &JsonValue, key: &str) -> Result<Option<u64>, RemoteError> {
    match value.lookup(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Number(_)) => req_u64(value, key).map(Some),
        Some(_) => Err(RemoteError::invalid_argument(format!(
            "field `{key}` must be an unsigned integer or null"
        ))),
    }
}

pub fn req_bool(value: &JsonValue, key: &str) -> Result<bool, RemoteError> {
    value
        .lookup(key)
        .and_then(|item| item.as_bool())
        .ok_or_else(|| {
            RemoteError::invalid_argument(format!("missing or invalid boolean field `{key}`"))
        })
}

pub fn req_array<'a>(value: &'a JsonValue, key: &str) -> Result<&'a Vec<JsonValue>, RemoteError> {
    value
        .lookup(key)
        .and_then(|item| item.as_array())
        .ok_or_else(|| {
            RemoteError::invalid_argument(format!("missing or invalid array field `{key}`"))
        })
}

pub fn string_list(value: &JsonValue, key: &str) -> Result<Vec<String>, RemoteError> {
    let items = req_array(value, key)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item.as_str() {
            Some(text) => out.push(text.to_string()),
            None => {
                return Err(RemoteError::invalid_argument(format!(
                    "field `{key}` must contain only strings"
                )))
            }
        }
    }
    Ok(out)
}

pub fn is_lower_hex(text: &str, expected_len: usize) -> bool {
    text.len() == expected_len
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut index = 0;
    while index < bytes.len() {
        let high = hex_digit(bytes[index])?;
        let low = hex_digit(bytes[index + 1])?;
        out.push((high << 4) | low);
        index += 2;
    }
    Some(out)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

const BASE64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// base64url 无填充（与 m3-identity / m3-session 的文本编码一致）。
pub fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 4 + 2) / 3);
    let mut index = 0;
    while index + 3 <= bytes.len() {
        let block = ((bytes[index] as u32) << 16)
            | ((bytes[index + 1] as u32) << 8)
            | (bytes[index + 2] as u32);
        out.push(BASE64URL[((block >> 18) & 63) as usize] as char);
        out.push(BASE64URL[((block >> 12) & 63) as usize] as char);
        out.push(BASE64URL[((block >> 6) & 63) as usize] as char);
        out.push(BASE64URL[(block & 63) as usize] as char);
        index += 3;
    }
    match bytes.len() - index {
        1 => {
            let block = (bytes[index] as u32) << 16;
            out.push(BASE64URL[((block >> 18) & 63) as usize] as char);
            out.push(BASE64URL[((block >> 12) & 63) as usize] as char);
        }
        2 => {
            let block = ((bytes[index] as u32) << 16) | ((bytes[index + 1] as u32) << 8);
            out.push(BASE64URL[((block >> 18) & 63) as usize] as char);
            out.push(BASE64URL[((block >> 12) & 63) as usize] as char);
            out.push(BASE64URL[((block >> 6) & 63) as usize] as char);
        }
        _ => {}
    }
    out
}

pub fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= if bits == 0 { 0 } else { (1u32 << bits) - 1 };
        }
    }
    if bits > 0 && buffer != 0 {
        // 非规范的尾部填充就拒绝（不把危险输入静默归一化）。
        return None;
    }
    Some(out)
}

pub fn sha256_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", kitx_standard::sha256::sha256_hex(bytes))
}

/// 解析 `sha256:<64 lowercase hex>`；返回 32 字节摘要。
pub fn sha256_digest_bytes(digest: &str) -> Option<Vec<u8>> {
    let hex = digest.strip_prefix("sha256:")?;
    if !is_lower_hex(hex, 64) {
        return None;
    }
    hex_decode(hex)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    (year + if month <= 2 { 1 } else { 0 }, month, day)
}

/// Unix epoch 毫秒 → RFC3339 UTC（`YYYY-MM-DDTHH:MM:SS[.mmm]Z`）。
pub fn format_rfc3339_utc(unix_ms: i64) -> String {
    let days = unix_ms.div_euclid(86_400_000);
    let rem = unix_ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600_000;
    let minute = (rem % 3_600_000) / 60_000;
    let second = (rem % 60_000) / 1000;
    let milli = rem % 1000;
    if milli == 0 {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            year, month, day, hour, minute, second
        )
    } else {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            year, month, day, hour, minute, second, milli
        )
    }
}

/// RFC3339 UTC（Z 结尾，可带 1..3 位毫秒）→ Unix epoch 毫秒。
pub fn parse_rfc3339_utc(text: &str) -> Option<i64> {
    kitx_standard::datetime::validate_datetime(text, None).ok()?;
    let bytes = text.as_bytes();
    let year: i64 = text.get(0..4)?.parse().ok()?;
    let month: i64 = text.get(5..7)?.parse().ok()?;
    let day: i64 = text.get(8..10)?.parse().ok()?;
    let hour: i64 = text.get(11..13)?.parse().ok()?;
    let minute: i64 = text.get(14..16)?.parse().ok()?;
    let second: i64 = text.get(17..19)?.parse().ok()?;
    let mut millis: i64 = 0;
    if bytes.get(19) == Some(&b'.') {
        let rest = &text[20..];
        let digits = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let fraction = &rest[..digits];
        let mut padded = fraction.to_string();
        while padded.len() < 3 {
            padded.push('0');
        }
        millis = padded[..3].parse().ok()?;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_and_base64url_round_trip() {
        let payload = b"kitx remote payload";
        let hex = hex_encode(payload);
        assert_eq!(hex_decode(&hex).as_deref(), Some(&payload[..]));
        let encoded = base64url_encode(payload);
        assert_eq!(base64url_decode(&encoded).as_deref(), Some(&payload[..]));
        assert_eq!(base64url_encode(b"f"), "Zg");
        assert_eq!(base64url_decode("Zg").as_deref(), Some(&b"f"[..]));
        assert!(base64url_decode("A").is_none());
        assert!(base64url_decode("!!").is_none());
    }

    #[test]
    fn rfc3339_round_trip() {
        let sample = 1_766_016_000_000i64; // 2025-12-18T00:00:00Z
        let text = format_rfc3339_utc(sample);
        assert_eq!(text, "2025-12-18T00:00:00Z");
        assert_eq!(parse_rfc3339_utc(&text), Some(sample));
        let with_millis = format_rfc3339_utc(sample + 123);
        assert_eq!(with_millis, "2025-12-18T00:00:00.123Z");
        assert_eq!(parse_rfc3339_utc(&with_millis), Some(sample + 123));
    }
}
