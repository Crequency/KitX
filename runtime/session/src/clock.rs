//! 可注入时钟（Unix epoch 毫秒，i64）。
//!
//! 所有时间戳由 Clock trait 的 now_unix_ms 提供；测试用 ManualClock
//! 固定/推进时间，业务逻辑不直接读系统墙钟。

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// 时钟接缝。
pub trait Clock: Send + Sync {
    /// 当前 Unix epoch 毫秒。
    fn now_unix_ms(&self) -> i64;
}

/// 系统时钟（SystemTime）。早于 epoch 时钳制到 0，超出 i64 时钳到 i64::MAX。
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix_ms(&self) -> i64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(duration) => i64::try_from(duration.as_millis()).unwrap_or(i64::MAX),
            Err(_) => 0,
        }
    }
}

/// 手动时钟：单测与确定性回放使用。
#[derive(Debug)]
pub struct ManualClock {
    now: AtomicI64,
}

impl ManualClock {
    /// 固定到一个时间点。
    pub fn new(now_unix_ms: i64) -> Self {
        Self {
            now: AtomicI64::new(now_unix_ms),
        }
    }

    /// 覆盖为指定时间。
    pub fn set(&self, now_unix_ms: i64) {
        self.now.store(now_unix_ms, Ordering::SeqCst);
    }

    /// 前进 delta_ms，返回推进后的值。
    pub fn advance(&self, delta_ms: i64) -> i64 {
        self.now.fetch_add(delta_ms, Ordering::SeqCst) + delta_ms
    }

    /// 读取当前值（不经过 Clock trait）。
    pub fn now(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }
}

impl Clock for ManualClock {
    fn now_unix_ms(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }
}
