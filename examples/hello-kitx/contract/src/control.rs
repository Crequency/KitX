//! 取消与可控长时样例（M0 临时设施）。
//!
//! 取消验证不使用固定延时：调用方先等待「提供者已进入长时样例」的信号，
//! 再显式 `cancel()`；提供者阻塞在条件变量上，由 `cancel()` / `release()` 唤醒。
//! 因此取消测试与机器快慢无关，不依赖 `sleep` 之类的时序假设。
//!
//! M2 由 Kernel 的取消句柄与资源回收替换。

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// 长时样例被唤醒的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlSignal {
    /// 调用方主动让样例「正常完成」。
    Released,
    /// 调用方取消调用。
    Cancelled,
}

#[derive(Debug, Default)]
struct State {
    entered: usize,
    released: bool,
    cancelled: bool,
}

/// 单个调用的控制句柄。
///
/// 可克隆：测试线程持一份用于观察与发信号，提供者线程持另一份用于阻塞等待。
#[derive(Clone, Debug, Default)]
pub struct WorkControl {
    state: Arc<(Mutex<State>, Condvar)>,
}

impl WorkControl {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        let (mutex, _) = &*self.state;
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 请求取消。已在等待中的提供者会被唤醒并返回 `ControlSignal::Cancelled`。
    pub fn cancel(&self) {
        let (_, condvar) = &*self.state;
        let mut state = self.lock();
        state.cancelled = true;
        condvar.notify_all();
    }

    /// 让长时样例正常完成，用于验证「同一路径的成功分支」。
    pub fn release(&self) {
        let (_, condvar) = &*self.state;
        let mut state = self.lock();
        state.released = true;
        condvar.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.lock().cancelled
    }

    /// 是否有提供者已进入长时样例。
    pub fn has_entered(&self) -> bool {
        self.lock().entered > 0
    }

    /// 非阻塞读取当前阶段；尚未收到任何信号时返回 `None`。
    pub fn phase(&self) -> Option<ControlSignal> {
        let state = self.lock();
        if state.cancelled {
            Some(ControlSignal::Cancelled)
        } else if state.released {
            Some(ControlSignal::Released)
        } else {
            None
        }
    }

    /// 提供者侧：登记「已进入长时样例」，然后阻塞到 `release()` 或 `cancel()`。
    ///
    /// 这是样例里唯一的长时等待点，没有超时、没有`sleep`。
    pub fn enter_and_wait(&self) -> ControlSignal {
        let (_, condvar) = &*self.state;
        let mut state = self.lock();
        state.entered += 1;
        condvar.notify_all();
        loop {
            if state.cancelled {
                return ControlSignal::Cancelled;
            }
            if state.released {
                return ControlSignal::Released;
            }
            state = condvar
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// 调用方侧：等待提供者进入长时样例。
    ///
    /// 超时只作为「实现有 bug 时不要永久挂住」的兜底保护，正常路径下永不到达；
    /// 调用方应当断言返回 `true`，不能把超时当成正常的取消语义。
    pub fn wait_entered(&self, timeout: Duration) -> bool {
        let (_, condvar) = &*self.state;
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        loop {
            if state.entered > 0 {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, _timeout) = condvar
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
    }
}
