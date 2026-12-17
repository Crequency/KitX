//! 入站信封的 nonce 防重放窗口：按 (fromNode, sessionId) 分桶。
//!
//! - 每个桶有 TTL 与容量上限；**容量满时拒绝新信封**（不再静默驱逐最旧 nonce，
//!   否则窗口内的旧信封会重新可放行）。
//! - 生产环境的 nonce 必须来自 CSPRNG（见 `nonce::NonceSource` / `OsNonceSource`）；
//!   `nonce_for` 仅是单测构造坏例使用的确定性生成器，不在 RemoteClient 生产路径中。

use std::collections::HashMap;

use crate::error::RemoteError;
use crate::util::is_lower_hex;

/// 16 字节 nonce 的小写 hex 文本长度。
pub const NONCE_HEX_LEN: usize = 32;

#[derive(Clone, Debug)]
pub struct ReplayWindow {
    ttl_ms: i64,
    capacity: usize,
    seen: HashMap<String, i64>,
}

impl ReplayWindow {
    pub fn new(ttl_ms: i64, capacity: usize) -> Self {
        Self {
            ttl_ms: ttl_ms.max(1),
            capacity: capacity.max(1),
            seen: HashMap::new(),
        }
    }

    /// 校验 nonce 形态并在窗口内登记；重复/非法/窗口满 → 结构化 `protocol.error`。
    pub fn check_and_insert(&mut self, nonce: &str, now_ms: i64) -> Result<(), RemoteError> {
        if !is_lower_hex(nonce, NONCE_HEX_LEN) {
            return Err(RemoteError::protocol(
                "invalid_nonce",
                "nonce must be 32 lowercase hex characters (16 bytes)",
            ));
        }
        self.seen
            .retain(|_, seen_at| now_ms.saturating_sub(*seen_at) < self.ttl_ms);
        if self.seen.contains_key(nonce) {
            return Err(RemoteError::protocol(
                "replay_detected",
                "nonce has already been used inside the replay window",
            ));
        }
        if self.seen.len() >= self.capacity {
            // 不驱逐：满窗口拒绝新 nonce（可能误伤合法高负载流量，但不会让已见 nonce 复活）。
            return Err(RemoteError::protocol(
                "replay_window_full",
                "replay window is full; refusing new nonces instead of evicting seen ones",
            ));
        }
        self.seen.insert(nonce.to_string(), now_ms);
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

/// 按 (fromNode, sessionId) 分桶的重放账本（一个 RemoteService 可服务多条会话）。
#[derive(Debug)]
pub struct ReplayBook {
    ttl_ms: i64,
    capacity_per_bucket: usize,
    buckets: HashMap<(String, String), ReplayWindow>,
}

impl ReplayBook {
    pub fn new(ttl_ms: i64, capacity_per_bucket: usize) -> Self {
        Self {
            ttl_ms: ttl_ms.max(1),
            capacity_per_bucket: capacity_per_bucket.max(1),
            buckets: HashMap::new(),
        }
    }

    pub fn check_and_insert(
        &mut self,
        from_node: &str,
        session_id: &str,
        nonce: &str,
        now_ms: i64,
    ) -> Result<(), RemoteError> {
        let window = self
            .buckets
            .entry((from_node.to_string(), session_id.to_string()))
            .or_insert_with(|| ReplayWindow::new(self.ttl_ms, self.capacity_per_bucket));
        window.check_and_insert(nonce, now_ms)
    }

    /// 所有桶内已登记 nonce 的总数（便于观察/测试）。
    pub fn len(&self) -> usize {
        self.buckets.values().map(|window| window.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.buckets.values().all(|window| window.is_empty())
    }

    /// 某个 (fromNode, sessionId) 桶的已用容量。
    pub fn bucket_len(&self, from_node: &str, session_id: &str) -> usize {
        self.buckets
            .get(&(from_node.to_string(), session_id.to_string()))
            .map(|window| window.len())
            .unwrap_or(0)
    }
}

/// 仅供单测构造坏例/确定性 nonce 的生成器（sha256(seed|counter) 前 16 字节）。
/// **不在 RemoteClient 生产路径中**；生产用 `nonce::OsNonceSource`（CSPRNG）。
pub fn nonce_for(seed: &str, counter: u64) -> String {
    let digest =
        kitx_standard::sha256::sha256_hex(format!("kitx-remote-nonce|{seed}|{counter}").as_bytes());
    digest[..NONCE_HEX_LEN].to_string()
}
