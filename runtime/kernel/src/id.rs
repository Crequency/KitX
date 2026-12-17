//! InvocationId / traceId 的 ULID 形状生成（`inv-`/`tr-` + 26 位 Crockford Base32）。
//!
//! 时间前缀 48 bit + 进程内伪随机 80 bit（`RandomState` 的 SipHash 派生）；
//! 不追求密码学随机性，只要求全局形状正确、进程内可排序且不碰撞。

use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use crate::time::now_unix_ms;

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
static COUNTER: AtomicU64 = AtomicU64::new(0);
static LAST_MS: AtomicU64 = AtomicU64::new(0);
static HASH_KEYS: OnceLock<std::collections::hash_map::RandomState> = OnceLock::new();

fn monotonic_ms() -> u64 {
    let now = now_unix_ms();
    let mut previous = LAST_MS.load(Ordering::Relaxed);
    loop {
        let next = now.max(previous.saturating_add(1));
        match LAST_MS.compare_exchange_weak(previous, next, Ordering::SeqCst, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(actual) => previous = actual,
        }
    }
}

fn encode_ulid(value: u128) -> String {
    let mut out = [0u8; 26];
    let mut rest = value;
    for slot in out.iter_mut().rev() {
        *slot = CROCKFORD[(rest & 31) as usize];
        rest >>= 5;
    }
    // out 只含 ASCII，必然合法。
    String::from_utf8(out.to_vec()).unwrap_or_default()
}

fn generate_ulid() -> String {
    let ms = monotonic_ms() & 0xffff_ffff_ffff; // 48 bit
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let keys = HASH_KEYS.get_or_init(std::collections::hash_map::RandomState::new);
    let mut first = keys.build_hasher();
    first.write_u64(ms);
    first.write_u64(counter);
    let high = first.finish();
    let mut second = keys.build_hasher();
    second.write_u64(high);
    second.write_u64(counter ^ 0x9e37_79b9_7f4a_7c15);
    let low = second.finish();
    let value: u128 = ((ms as u128) << 80) | ((high as u128) << 16) | ((low >> 48) as u128);
    encode_ulid(value)
}

/// 宿主的全局调用标识：`inv-` + 26 位 Crockford Base32（ULID 形状）。
pub struct InvocationId;

impl InvocationId {
    /// 生成新的 `invocationId`。Node 可预分配后写入 `InvocationRequest::with_invocation_id`。
    pub fn generate() -> String {
        format!("inv-{}", generate_ulid())
    }
}

pub(crate) fn generate_trace_id() -> String {
    format!("tr-{}", generate_ulid())
}

pub fn is_valid_invocation_id(value: &str) -> bool {
    let Some(body) = value.strip_prefix("inv-") else {
        return false;
    };
    body.len() == 26 && body.bytes().all(|b| CROCKFORD.contains(&b))
}

pub(crate) fn is_valid_trace_id(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= 128
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invocation_ids_have_the_m1_shape_and_sort() {
        let a = InvocationId::generate();
        let b = InvocationId::generate();
        assert!(is_valid_invocation_id(&a), "{}", a);
        assert!(is_valid_invocation_id(&b));
        assert_ne!(a, b);
        assert!(a < b, "{} should sort before {}", a, b);
        assert!(is_valid_invocation_id("inv-000000000000000000000000AB"));
        assert!(!is_valid_invocation_id("call-0001"));
        assert!(!is_valid_invocation_id("inv-01JB8Q"));
    }
}
