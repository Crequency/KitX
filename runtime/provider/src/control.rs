//! 协作取消控制：Provider 在检查点观察取消请求；取消是请求，不是命令。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// 取消信号（只读观察者）。组合根可以把 Kernel 的 CallControl 适配成这个 trait，
/// 无需额外线程或桥接。
pub trait CancelSignal: Send + Sync {
    fn is_cancel_requested(&self) -> bool;
}

/// 独立可持有的取消控制（测试、直接使用 ProviderRuntime 的组合根使用）。
#[derive(Clone, Debug, Default)]
pub struct CallControl {
    cancelled: Arc<AtomicBool>,
}

impl CallControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// 发出取消请求；返回值表示本次调用是否把标志从 false 翻到 true。
    pub fn cancel(&self) -> bool {
        !self.cancelled.swap(true, Ordering::SeqCst)
    }

    pub fn request_cancel(&self) -> bool {
        self.cancel()
    }

    pub fn is_cancel_requested(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn is_cancelled(&self) -> bool {
        self.is_cancel_requested()
    }
}

impl CancelSignal for CallControl {
    fn is_cancel_requested(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// 用闭包适配任意取消信号（例如 Kernel 的 `CallControl::is_cancel_requested`）。
/// 借用型闭包可这样用：`let probe = FnCancelSignal(|| kernel_control.is_cancel_requested());`
pub struct FnCancelSignal<F>(pub F);

impl<F> CancelSignal for FnCancelSignal<F>
where
    F: Fn() -> bool + Send + Sync,
{
    fn is_cancel_requested(&self) -> bool {
        (self.0)()
    }
}
