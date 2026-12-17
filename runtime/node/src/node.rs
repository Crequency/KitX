//! Node 生命周期、调用注册、取消与关闭。

use std::collections::HashMap;
use std::fmt;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kitx_kernel::{
    CallControl, CapabilityDescriptor, InvocationError, InvocationOutcome, InvocationRequest,
    Kernel, Provider,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeState {
    Created,
    Starting,
    Ready,
    Stopping,
    Stopped,
    Failed,
}

impl NodeState {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeState::Created => "created",
            NodeState::Starting => "starting",
            NodeState::Ready => "ready",
            NodeState::Stopping => "stopping",
            NodeState::Stopped => "stopped",
            NodeState::Failed => "failed",
        }
    }

    pub fn accepts_calls(self) -> bool {
        self == NodeState::Ready
    }
}

#[derive(Clone, Debug)]
pub struct NodeConfig {
    pub node_version: String,
    pub instance_id: String,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            node_version: env!("CARGO_PKG_VERSION").to_string(),
            instance_id: format!("kitx-node-{}", process::id()),
        }
    }
}

#[derive(Debug)]
pub enum NodeError {
    InvalidState {
        expected: &'static str,
        actual: NodeState,
    },
    DuplicateCallId(String),
    Io(std::io::Error),
}

impl fmt::Display for NodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NodeError::InvalidState { expected, actual } => {
                write!(
                    formatter,
                    "Node 状态为 {}，需要 {}",
                    actual.as_str(),
                    expected
                )
            }
            NodeError::DuplicateCallId(id) => write!(formatter, "调用 ID 重复：{id}"),
            NodeError::Io(error) => write!(formatter, "Node I/O 错误：{error}"),
        }
    }
}

impl std::error::Error for NodeError {}

impl From<std::io::Error> for NodeError {
    fn from(error: std::io::Error) -> Self {
        NodeError::Io(error)
    }
}

#[derive(Clone, Debug)]
pub struct ShutdownReport {
    pub completed: bool,
    pub cancelled_calls: usize,
    pub pending_invocations: Vec<String>,
}

pub struct NodeBuilder {
    config: NodeConfig,
    providers: Vec<Arc<dyn Provider>>,
}

impl Default for NodeBuilder {
    fn default() -> Self {
        Self {
            config: NodeConfig::default(),
            providers: Vec::new(),
        }
    }
}

impl NodeBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn config(mut self, config: NodeConfig) -> Self {
        self.config = config;
        self
    }

    pub fn provider(mut self, provider: Arc<dyn Provider>) -> Self {
        self.providers.push(provider);
        self
    }

    /// 组装完成，但尚未启动（`NodeState::Created`）。
    pub fn build(self) -> Node {
        let mut kernel = Kernel::new();
        for provider in self.providers {
            kernel.register(provider);
        }
        Node {
            core: Arc::new(NodeCore {
                kernel,
                config: self.config,
                state: Mutex::new(NodeState::Created),
                ready: Condvar::new(),
                inflight: Mutex::new(HashMap::new()),
                inflight_changed: Condvar::new(),
                next_call: AtomicU64::new(1),
            }),
        }
    }
}

struct NodeCore {
    kernel: Kernel,
    config: NodeConfig,
    state: Mutex<NodeState>,
    ready: Condvar,
    inflight: Mutex<HashMap<String, CallControl>>,
    inflight_changed: Condvar,
    next_call: AtomicU64,
}

/// 可克隆的 Node 句柄；克隆之间共享同一实例。
#[derive(Clone)]
pub struct Node {
    core: Arc<NodeCore>,
}

impl Node {
    pub fn builder() -> NodeBuilder {
        NodeBuilder::new()
    }

    pub fn instance_id(&self) -> &str {
        &self.core.config.instance_id
    }

    pub fn node_version(&self) -> &str {
        &self.core.config.node_version
    }

    pub fn state(&self) -> NodeState {
        *self
            .core
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn is_ready(&self) -> bool {
        self.state().accepts_calls()
    }

    pub fn provider_ids(&self) -> Vec<String> {
        self.core.kernel.provider_ids()
    }

    pub fn catalogue(&self) -> Vec<CapabilityDescriptor> {
        self.core.kernel.catalogue()
    }

    /// Created → Starting → Ready。已 Ready 时重复调用是幂等的。
    pub fn start(&self) -> Result<(), NodeError> {
        let mut state = self
            .core
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let current = *state;
        match current {
            NodeState::Ready => return Ok(()),
            NodeState::Created => {
                *state = NodeState::Starting;
                drop(state);
                eprintln!("[kitx-node] state=starting version={}", self.node_version());
                let mut state = self
                    .core
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *state = NodeState::Ready;
                self.core.ready.notify_all();
                drop(state);
                eprintln!(
                    "[kitx-node] state=ready version={} instance={} protocol={}",
                    self.node_version(),
                    self.instance_id(),
                    kitx_kernel::PROTOCOL_VERSION
                );
                Ok(())
            }
            actual => Err(NodeError::InvalidState {
                expected: "created 或 ready",
                actual,
            }),
        }
    }

    /// 等待进入 Ready；Stopped/Failed 时立即返回 false。
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self
            .core
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if *state == NodeState::Ready {
                return true;
            }
            if *state == NodeState::Stopped || *state == NodeState::Failed {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, _) = self
                .core
                .ready
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
    }

    fn ensure_ready(&self) -> Result<(), NodeError> {
        let state = self.state();
        if state.accepts_calls() {
            Ok(())
        } else {
            Err(NodeError::InvalidState {
                expected: "ready",
                actual: state,
            })
        }
    }

    /// 预分配调用 ID；供传输层在 spawn 之前建立「桌面 id → invocationId」映射。
    pub fn allocate_call_id(&self) -> String {
        let sequence = self.core.next_call.fetch_add(1, Ordering::SeqCst);
        format!("call-{sequence:04}")
    }

    fn prepare_request(
        &self,
        mut request: InvocationRequest,
    ) -> Result<InvocationRequest, NodeError> {
        if request.id.trim().is_empty() {
            request.id = self.allocate_call_id();
        }
        Ok(request)
    }

    fn register_call(
        &self,
        request: &InvocationRequest,
        control: CallControl,
    ) -> Result<(), NodeError> {
        let mut inflight = self
            .core
            .inflight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inflight.contains_key(&request.id) {
            return Err(NodeError::DuplicateCallId(request.id.clone()));
        }
        inflight.insert(request.id.clone(), control);
        Ok(())
    }

    fn finish_call(
        &self,
        request: &InvocationRequest,
        control: &CallControl,
        outcome: &InvocationOutcome,
    ) {
        {
            let mut inflight = self
                .core
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inflight.remove(&request.id);
            self.core.inflight_changed.notify_all();
        }
        control.finish();
        eprintln!(
            "[kitx-record] id={} capability={} status={}",
            request.id,
            request.target(),
            if outcome.is_ok() { "ok" } else { "error" }
        );
    }

    fn discard_call(&self, request_id: &str) {
        let mut inflight = self
            .core
            .inflight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inflight.remove(request_id);
        self.core.inflight_changed.notify_all();
    }
    /// 同步调用。Node 不可用时返回 `NodeError`（传输层问题），调用本身失败则返回 `Ok(InvocationOutcome)`。
    pub fn invoke(&self, request: InvocationRequest) -> Result<InvocationOutcome, NodeError> {
        self.ensure_ready()?;
        let request = self.prepare_request(request)?;
        let control = CallControl::new();
        self.register_call(&request, control.clone())?;
        let outcome = self.core.kernel.invoke(&request, &control);
        self.finish_call(&request, &control, &outcome);
        Ok(outcome)
    }

    /// 异步调用：返回句柄，可等待结果，也可从另一线程取消。
    pub fn submit(&self, request: InvocationRequest) -> Result<PendingInvocation, NodeError> {
        self.ensure_ready()?;
        let request = self.prepare_request(request)?;
        let control = CallControl::new();
        self.register_call(&request, control.clone())?;
        let call_id = request.id.clone();
        let (sender, receiver) = mpsc::channel();
        let node = self.clone();
        let thread_control = control.clone();
        let builder = thread::Builder::new().name(format!("kitx-call-{call_id}"));
        let handle = match builder.spawn(move || {
            let outcome = node.core.kernel.invoke(&request, &thread_control);
            node.finish_call(&request, &thread_control, &outcome);
            let _ = sender.send(outcome);
        }) {
            Ok(handle) => handle,
            Err(error) => {
                self.discard_call(&call_id);
                return Err(NodeError::Io(error));
            }
        };
        Ok(PendingInvocation {
            id: call_id,
            control,
            receiver,
            handle: Some(handle),
        })
    }

    /// 请求取消；返回是否新发出了取消信号（已结束或不存在都返回 false）。
    pub fn cancel(&self, invocation_id: &str) -> bool {
        let control = {
            let inflight = self
                .core
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inflight.get(invocation_id).cloned()
        };
        match control {
            Some(control) => control.cancel(),
            None => false,
        }
    }

    pub fn cancel_all(&self) -> usize {
        let controls: Vec<CallControl> = {
            let inflight = self
                .core
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inflight.values().cloned().collect()
        };
        let mut cancelled = 0;
        for control in controls {
            if control.cancel() {
                cancelled += 1;
            }
        }
        cancelled
    }

    /// 停止接受新调用，取消在途调用并等待其结束（受 timeout 限制）。
    pub fn shutdown(&self, timeout: Duration) -> ShutdownReport {
        let mut state = self
            .core
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let current = *state;
        match current {
            NodeState::Stopped => {
                return ShutdownReport {
                    completed: true,
                    cancelled_calls: 0,
                    pending_invocations: Vec::new(),
                };
            }
            NodeState::Created => {
                *state = NodeState::Stopped;
                self.core.ready.notify_all();
                drop(state);
                eprintln!("[kitx-node] state=stopped (never started)");
                return ShutdownReport {
                    completed: true,
                    cancelled_calls: 0,
                    pending_invocations: Vec::new(),
                };
            }
            NodeState::Stopping => {
                // 另一个调用正在关闭；这里只等待它完成。
            }
            _ => {
                *state = NodeState::Stopping;
            }
        }
        drop(state);
        eprintln!("[kitx-node] state=stopping");
        let cancelled_calls = self.cancel_all();
        let deadline = Instant::now() + timeout;
        let mut pending_invocations = Vec::new();
        {
            let mut inflight = self
                .core
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                if inflight.is_empty() {
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    pending_invocations = inflight.keys().cloned().collect();
                    pending_invocations.sort();
                    break;
                }
                let (next, _) = self
                    .core
                    .inflight_changed
                    .wait_timeout(inflight, deadline - now)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                inflight = next;
            }
        }
        let mut state = self
            .core
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *state = NodeState::Stopped;
        self.core.ready.notify_all();
        drop(state);
        eprintln!(
            "[kitx-node] state=stopped completed={} cancelled={} pending={:?}",
            pending_invocations.is_empty(),
            cancelled_calls,
            pending_invocations
        );
        ShutdownReport {
            completed: pending_invocations.is_empty(),
            cancelled_calls,
            pending_invocations,
        }
    }
}

pub struct PendingInvocation {
    id: String,
    control: CallControl,
    receiver: mpsc::Receiver<InvocationOutcome>,
    handle: Option<JoinHandle<()>>,
}

impl PendingInvocation {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn control(&self) -> &CallControl {
        &self.control
    }

    /// 非阻塞读取；结果到达后调用线程可能仍在收尾。
    pub fn try_recv(&self) -> Option<InvocationOutcome> {
        self.receiver.try_recv().ok()
    }

    /// 等待结果并回收调用线程；线程异常结束（未发送结果）时返回 internal。
    pub fn wait(mut self) -> InvocationOutcome {
        let outcome = match self.receiver.recv() {
            Ok(outcome) => outcome,
            Err(_) => InvocationOutcome::failed(
                self.id.clone(),
                "",
                1,
                InvocationError::internal(format!("调用 {} 在工作线程返回结果前结束", self.id)),
            ),
        };
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        outcome
    }
}
