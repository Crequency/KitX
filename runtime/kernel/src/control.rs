//! 单次调用的取消/期限/完成/等待点信号。
//!
//! 取消是**请求**，不承诺回滚；Provider 在自己持有的检查点上观察并决定。
//! 调用结束由 Kernel 调用 `finish()` 唤醒等待方。Node 可以在隔离线程里从
//! 外部 `request_cancel()` / `expire()`，无需阻塞在 Provider 内部。

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlWait {
    Cancelled,
    DeadlineExceeded,
    Finished,
    TimedOut,
}

#[derive(Clone, Debug, Default)]
struct ControlState {
    cancel_requested: bool,
    deadline_exceeded: bool,
    started: bool,
    finished: bool,
    waiting: bool,
}

#[derive(Debug, Default)]
struct ControlInner {
    state: Mutex<ControlState>,
    changed: Condvar,
}

/// 可克隆的调用控制句柄（共享同一份状态）。
#[derive(Clone, Debug, Default)]
pub struct CallControl {
    inner: Arc<ControlInner>,
}

impl CallControl {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, ControlState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 请求取消；已经请求过或已经完成时返回 false（幂等）。
    pub fn request_cancel(&self) -> bool {
        let mut state = self.lock();
        if state.cancel_requested || state.finished {
            return false;
        }
        state.cancel_requested = true;
        self.inner.changed.notify_all();
        true
    }

    /// M0 兼容名：等价于 `request_cancel()`。
    pub fn cancel(&self) -> bool {
        self.request_cancel()
    }

    /// 标记期限已到；执行方的检查点通过 `deadline_exceeded()` 观察。
    /// 幂等；对已完成的调用返回 false。
    pub fn expire(&self) -> bool {
        let mut state = self.lock();
        if state.deadline_exceeded || state.finished {
            return false;
        }
        state.deadline_exceeded = true;
        self.inner.changed.notify_all();
        true
    }

    /// M0 兼容名：取消是否已请求（**不是**已确认取消）。
    pub fn is_cancelled(&self) -> bool {
        self.lock().cancel_requested
    }
    pub fn is_cancel_requested(&self) -> bool {
        self.lock().cancel_requested
    }
    pub fn deadline_exceeded(&self) -> bool {
        self.lock().deadline_exceeded
    }

    /// 执行方开始执行前标记；供取消响应区分 `not_started` 与已开始。
    pub fn mark_started(&self) {
        let mut state = self.lock();
        if !state.started {
            state.started = true;
            self.inner.changed.notify_all();
        }
    }

    pub fn is_started(&self) -> bool {
        self.lock().started
    }

    /// Kernel 在 Provider 返回（或未进入 Provider）后调用，唤醒等待方。
    pub fn finish(&self) {
        let mut state = self.lock();
        state.finished = true;
        self.inner.changed.notify_all();
    }

    pub fn is_finished(&self) -> bool {
        self.lock().finished
    }
    pub fn is_waiting(&self) -> bool {
        self.lock().waiting
    }

    /// Provider 在进入可取消等待点前调用，便于调用方「等到真正开始再取消」。
    pub fn mark_waiting(&self) {
        let mut state = self.lock();
        state.waiting = true;
        self.inner.changed.notify_all();
    }

    /// 阻塞直到取消 / 期限到 / 完成。
    pub fn wait(&self) -> ControlWait {
        let mut state = self.lock();
        loop {
            if let Some(outcome) = wait_ready(&state) {
                return outcome;
            }
            state = self
                .inner
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    pub fn wait_timeout(&self, timeout: Duration) -> ControlWait {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        loop {
            if let Some(outcome) = wait_ready(&state) {
                return outcome;
            }
            let now = Instant::now();
            if now >= deadline {
                return ControlWait::TimedOut;
            }
            let (next, _) = self
                .inner
                .changed
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
    }

    /// 等待 Provider 进入等待点；已完成或超时返回 false。
    pub fn wait_until_waiting(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        loop {
            if state.waiting {
                return true;
            }
            if state.finished || state.cancel_requested || state.deadline_exceeded {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, _) = self
                .inner
                .changed
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
    }
}

fn wait_ready(state: &ControlState) -> Option<ControlWait> {
    // 完成优先：已结算的调用不再报告取消/期限。
    if state.finished {
        return Some(ControlWait::Finished);
    }
    if state.cancel_requested {
        return Some(ControlWait::Cancelled);
    }
    if state.deadline_exceeded {
        return Some(ControlWait::DeadlineExceeded);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_and_finish_are_idempotent() {
        let control = CallControl::new();
        assert!(control.request_cancel());
        assert!(!control.request_cancel());
        assert!(control.is_cancel_requested());
        assert!(!control.is_finished());
        assert_eq!(control.wait(), ControlWait::Cancelled);
        control.finish();
        assert_eq!(control.wait(), ControlWait::Finished);
        assert!(!control.request_cancel());
        assert!(!control.expire());
    }

    #[test]
    fn expire_is_observed_separately_from_cancel() {
        let control = CallControl::new();
        assert!(control.expire());
        assert!(!control.is_cancel_requested());
        assert!(control.deadline_exceeded());
        assert_eq!(control.wait(), ControlWait::DeadlineExceeded);
    }
}
