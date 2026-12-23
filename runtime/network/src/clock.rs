//! 时间与期限：统一用 i64 Unix 毫秒（与 runtime/identity 的证书时间单位一致）。
//!
//! 时钟通过 trait 注入，便于用 ManualClock 做确定性测试（握手/会话/发现都不读墙钟）。

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub trait Clock: Send + Sync {
    fn now_unix_ms(&self) -> i64;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix_ms(&self) -> i64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(delta) => delta.as_millis() as i64,
            Err(_) => 0,
        }
    }
}

/// 手动推进的时钟（仅测试/回放使用）。
#[derive(Debug)]
pub struct ManualClock {
    now: Mutex<i64>,
}

impl ManualClock {
    pub fn new(now_unix_ms: i64) -> Self {
        ManualClock {
            now: Mutex::new(now_unix_ms),
        }
    }

    pub fn set(&self, now_unix_ms: i64) {
        if let Ok(mut guard) = self.now.lock() {
            *guard = now_unix_ms;
        }
    }

    pub fn advance(&self, delta_ms: i64) {
        if let Ok(mut guard) = self.now.lock() {
            *guard = guard.saturating_add(delta_ms);
        }
    }
}

impl Clock for ManualClock {
    fn now_unix_ms(&self) -> i64 {
        self.now.lock().map(|guard| *guard).unwrap_or(0)
    }
}

/// 绝对期限（Unix 毫秒）。会话/握手/单次交换都用它表达「最晚什么时候必须完成」。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Deadline {
    at_unix_ms: i64,
}

impl Deadline {
    pub fn at_unix_ms(at_unix_ms: i64) -> Self {
        Deadline { at_unix_ms }
    }

    pub fn after(clock: &dyn Clock, timeout_ms: i64) -> Self {
        Deadline {
            at_unix_ms: clock.now_unix_ms().saturating_add(timeout_ms),
        }
    }

    pub fn at_unix_ms_value(self) -> i64 {
        self.at_unix_ms
    }

    pub fn is_expired(self, clock: &dyn Clock) -> bool {
        clock.now_unix_ms() >= self.at_unix_ms
    }

    /// 剩余毫秒；已过期返回 0。
    pub fn remaining_ms(self, clock: &dyn Clock) -> i64 {
        (self.at_unix_ms - clock.now_unix_ms()).max(0)
    }

    pub fn min(self, other: Deadline) -> Deadline {
        Deadline {
            at_unix_ms: self.at_unix_ms.min(other.at_unix_ms),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn manual_clock_advances() {
        let clock = ManualClock::new(1_000);
        assert_eq!(clock.now_unix_ms(), 1_000);
        clock.advance(500);
        assert_eq!(clock.now_unix_ms(), 1_500);
        clock.set(42);
        assert_eq!(clock.now_unix_ms(), 42);
    }

    #[test]
    fn deadline_uses_injected_clock() {
        let clock = ManualClock::new(10_000);
        let deadline = Deadline::after(&clock, 5_000);
        assert_eq!(deadline.at_unix_ms_value(), 15_000);
        assert!(!deadline.is_expired(&clock));
        assert_eq!(deadline.remaining_ms(&clock), 5_000);
        clock.advance(5_000);
        assert!(deadline.is_expired(&clock));
        assert_eq!(deadline.remaining_ms(&clock), 0);
    }

    #[test]
    fn deadline_min_picks_earliest() {
        let a = Deadline::at_unix_ms(100);
        let b = Deadline::at_unix_ms(50);
        assert_eq!(a.min(b), b);
    }

    #[test]
    fn duration_conversion_is_exact_for_network_limits() {
        // 会话 TTL 用毫秒表达；Duration -> i64 不溢出。
        let ttl = Duration::from_secs(600);
        assert_eq!(ttl.as_millis() as i64, 600_000);
    }
}
