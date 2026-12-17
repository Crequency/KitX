//! 单次调用的取消/完成/等待点信号（M0 临时设施）。
//!
//! 取消是请求，不承诺回滚；Provider 在自己的等待点上观察它。
//! 调用完成时由 Node 调用 `finish()`，用于唤醒取消观察线程。

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlWait {
    Cancelled,
    Finished,
    TimedOut,
}

#[derive(Clone, Debug, Default)]
struct ControlState {
    cancelled: bool,
    finished: bool,
    waiting: bool,
}

#[derive(Debug, Default)]
struct ControlInner {
    state: Mutex<ControlState>,
    changed: Condvar,
}

/// 可克隆的调用控制句柄。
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

    /// 请求取消；已经取消或已经完成时返回 false（幂等）。
    pub fn cancel(&self) -> bool {
        let mut state = self.lock();
        if state.cancelled || state.finished {
            return false;
        }
        state.cancelled = true;
        self.inner.changed.notify_all();
        true
    }

    /// 标记调用已结束；唤醒等待取消的观察线程。
    pub fn finish(&self) {
        let mut state = self.lock();
        state.finished = true;
        self.inner.changed.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.lock().cancelled
    }

    pub fn is_finished(&self) -> bool {
        self.lock().finished
    }

    pub fn is_waiting(&self) -> bool {
        self.lock().waiting
    }

    /// Provider 在进入可取消的等待点前调用，便于调用方「等到真正开始再取消」。
    pub fn mark_waiting(&self) {
        let mut state = self.lock();
        state.waiting = true;
        self.inner.changed.notify_all();
    }

    /// 阻塞到取消或完成。
    pub fn wait(&self) -> ControlWait {
        let mut state = self.lock();
        loop {
            if state.cancelled {
                return ControlWait::Cancelled;
            }
            if state.finished {
                return ControlWait::Finished;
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
            if state.cancelled {
                return ControlWait::Cancelled;
            }
            if state.finished {
                return ControlWait::Finished;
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
            if state.finished || state.cancelled {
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
