//! ModelBackend 执行面与确定性 mock（不联网、不加载模型）。
//!
//! 真实 local model / remote-node / cloud 适配器实现 ModelBackend 即可接入；
//! 本 crate 只随包 DeterministicMockBackend（按队列脚本返回，可推进 ManualClock / 触发取消）。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::control::{CallControl, CancelToken, ManualClock};
use crate::error::{ErrorCode, GatewayError};
use crate::message::ModelRequest;
use crate::model::ModelBinding;
use crate::response::{ModelOutput, ModelStreamOutput};

/// 模型执行后端（一个 provider 一个实例，可能服务多个模型）。
/// invoke 为同步调用；超时/取消由 Gateway 检查 + 注入的 CallControl 协作。
pub trait ModelBackend: Send + Sync {
    fn provider_id(&self) -> &str;

    fn invoke(
        &self,
        request: &ModelRequest,
        binding: &ModelBinding,
        control: &CallControl,
    ) -> Result<ModelOutput, GatewayError>;

    /// 可选流式能力：默认返回 execution_failed / stream_unsupported。
    /// Gateway::stream 会在调用前检查 descriptor.supports_streaming。
    fn stream(
        &self,
        _request: &ModelRequest,
        _binding: &ModelBinding,
        _control: &CallControl,
    ) -> Result<ModelStreamOutput, GatewayError> {
        Err(
            GatewayError::execution_failed("this model backend does not implement streaming")
                .with_reason("stream_unsupported"),
        )
    }
}

/// 确定性脚本 mock：每次 invoke 弹出一条 Result<ModelOutput, GatewayError>，不访问任何外部资源。
pub struct DeterministicMockBackend {
    provider_id: String,
    responses: Mutex<VecDeque<Result<ModelOutput, GatewayError>>>,
    streams: Mutex<VecDeque<Result<ModelStreamOutput, GatewayError>>>,
    call_count: AtomicUsize,
    stream_call_count: AtomicUsize,
    clock: Option<Arc<ManualClock>>,
    advance_ms: u64,
    cancel_during_call: Option<CancelToken>,
}

/// 别名：强调这是脚本化 mock，而不是真模型。
pub type ScriptedBackend = DeterministicMockBackend;

impl DeterministicMockBackend {
    pub fn new(provider_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            responses: Mutex::new(VecDeque::new()),
            streams: Mutex::new(VecDeque::new()),
            call_count: AtomicUsize::new(0),
            stream_call_count: AtomicUsize::new(0),
            clock: None,
            advance_ms: 0,
            cancel_during_call: None,
        }
    }

    pub fn enqueue_response(&self, output: ModelOutput) {
        self.responses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(Ok(output));
    }

    pub fn enqueue_error(&self, error: GatewayError) {
        self.responses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(Err(error));
    }

    pub fn enqueue_stream(&self, output: ModelStreamOutput) {
        self.streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(Ok(output));
    }

    pub fn enqueue_stream_error(&self, error: GatewayError) {
        self.streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(Err(error));
    }

    /// 调用时推进给定的 ManualClock（模拟耗时）；用于确定性的超时/用时测试，不 sleep。
    pub fn with_advance_clock(mut self, clock: Arc<ManualClock>, advance_ms: u64) -> Self {
        self.clock = Some(clock);
        self.advance_ms = advance_ms;
        self
    }

    /// 调用时触发给定 CancelToken（模拟执行中取消）。
    pub fn with_cancel_during_call(mut self, cancel: CancelToken) -> Self {
        self.cancel_during_call = Some(cancel);
        self
    }

    pub fn calls(&self) -> usize {
        self.call_count.load(Ordering::SeqCst)
    }

    pub fn stream_calls(&self) -> usize {
        self.stream_call_count.load(Ordering::SeqCst)
    }

    fn advance_clock_and_cancel(&self) {
        if let Some(clock) = &self.clock {
            if self.advance_ms > 0 {
                clock.advance(self.advance_ms);
            }
        }
        if let Some(cancel) = &self.cancel_during_call {
            cancel.cancel();
        }
    }

    fn pop_response(&self) -> Result<ModelOutput, GatewayError> {
        self.responses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
            .unwrap_or_else(|| {
                Err(GatewayError::execution_failed(format!(
                    "no scripted response queued for provider '{}'",
                    self.provider_id
                ))
                .with_reason("mock_script_exhausted"))
            })
    }

    fn pop_stream(&self) -> Result<ModelStreamOutput, GatewayError> {
        self.streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
            .unwrap_or_else(|| {
                Err(GatewayError::execution_failed(format!(
                    "no scripted stream queued for provider '{}'",
                    self.provider_id
                ))
                .with_reason("mock_script_exhausted"))
            })
    }
}

impl ModelBackend for DeterministicMockBackend {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    fn invoke(
        &self,
        _request: &ModelRequest,
        _binding: &ModelBinding,
        _control: &CallControl,
    ) -> Result<ModelOutput, GatewayError> {
        self.call_count.fetch_add(1, Ordering::SeqCst);
        self.advance_clock_and_cancel();
        self.pop_response()
    }

    fn stream(
        &self,
        _request: &ModelRequest,
        _binding: &ModelBinding,
        _control: &CallControl,
    ) -> Result<ModelStreamOutput, GatewayError> {
        self.stream_call_count.fetch_add(1, Ordering::SeqCst);
        self.advance_clock_and_cancel();
        self.pop_stream()
    }
}
