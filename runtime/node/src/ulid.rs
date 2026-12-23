//! ULID 形状的标识生成（`inv-` / `tr-` / `node-`）。
//!
//! 形态：48 位毫秒时间前缀 + 80 位随机，共 128 位，编成 26 位 Crockford Base32。
//! 规范见 `standard/spec/06-invocation.md` §4.1。标识不是身份凭据；随机源只要求唯一、
//! 不可预测，不用于密码学用途。

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const MASK_80: u128 = (1u128 << 80) - 1;
const MASK_48: u64 = (1u64 << 48) - 1;

static LAST: Mutex<Option<(u64, u128)>> = Mutex::new(None);

/// 当前 Unix 毫秒（墙上时钟，只用于标识与观测；不用于判定超时）。
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 生成一个 26 位 ULID 形状串（同一毫秒内单调递增随机段，跨毫秒按时间排序）。
pub fn ulid() -> String {
    let now = now_unix_ms() & MASK_48;
    let mut guard = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (ms, random) = match *guard {
        Some((last_ms, last_random)) if now <= last_ms => {
            (last_ms, last_random.wrapping_add(1) & MASK_80)
        }
        _ => (now, random_80()),
    };
    *guard = Some((ms, random));
    encode(ms, random)
}

pub fn new_invocation_id() -> String {
    format!("inv-{}", ulid())
}

pub fn new_trace_id() -> String {
    format!("tr-{}", ulid())
}

pub fn new_instance_id() -> String {
    format!("node-{}", ulid())
}

/// 128 位值 → 26 位 Crockford Base32（顶部 2 位恒 0，首字符只会是 0–7）。
fn encode(ms: u64, random: u128) -> String {
    let value = ((ms as u128) << 80) | (random & MASK_80);
    let mut out = [0u8; 26];
    let mut remaining = value;
    for slot in (0..26).rev() {
        out[slot] = ALPHABET[(remaining & 0x1F) as usize];
        remaining >>= 5;
    }
    // ALPHABET 是 ASCII，按字节构造必然合法。
    String::from_utf8(out.to_vec()).unwrap_or_default()
}

/// 80 位随机；`RandomState::new()` 由标准库以 OS 熵初始化，每次构造都有独立密钥。
fn random_80() -> u128 {
    let state = RandomState::new();
    let pid = std::process::id() as u64;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let stack_entropy = (&state as *const RandomState as usize) as u64;
    let mut high = state.build_hasher();
    high.write_u64(pid);
    high.write_u64(nanos);
    high.write_u64(stack_entropy);
    high.write_u8(0x01);
    let first = high.finish();
    let mut low = state.build_hasher();
    low.write_u64(first);
    low.write_u64(pid ^ 0x9E37_79B9_7F4A_7C15);
    low.write_u64(nanos.rotate_left(31));
    low.write_u8(0x02);
    let second = low.finish();
    let combined = ((first as u128) << 64) | (second as u128);
    combined & MASK_80
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_have_expected_shape_and_are_unique() {
        let a = new_invocation_id();
        let b = new_invocation_id();
        assert_eq!(a.len(), 30);
        assert!(a.starts_with("inv-"));
        assert_ne!(a, b);
        for byte in a.bytes().skip(4) {
            assert!(ALPHABET.contains(&byte), "unexpected base32 char: {byte}");
        }
        assert!(new_trace_id().starts_with("tr-"));
        assert!(new_instance_id().starts_with("node-"));
    }
}
