//! 无头 Node：生命周期、并发调用、requestId→invocationId 映射、取消与关闭。
//!
//! M2 起 Node 不再自己实现路由：它把归一的请求交给 `kitx_kernel::Kernel`，
//! 自己在外面负责线程、计时器、映射表与 stdio 传输（见 `server.rs`）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kitx_kernel::{CallControl, ControlWait, Kernel};
use kitx_standard::json::JsonValue;

use crate::convert;
use crate::package::PackageHost;
use crate::protocol::{CancelTarget, InvokeWire, StatusWire};
use crate::ulid;
use crate::wire::{self, WireError, PROTOCOL_VERSION, STANDARD_VERSION};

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

#[derive(Debug)]
pub enum NodeError {
    InvalidState {
        expected: &'static str,
        actual: NodeState,
    },
    Io(std::io::Error),
}

impl std::fmt::Display for NodeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NodeError::InvalidState { expected, actual } => write!(
                formatter,
                "Node 状态为 {}，需要 {}",
                actual.as_str(),
                expected
            ),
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
pub struct NodeConfig {
    /// `ready.nodeVersion` 与日志用的版本号。
    pub node_version: String,
    /// `ready.instanceId`；每次进程启动生成（`node-<ULID>`）。
    pub instance_id: String,
    /// 连接的缺省主体（wire JSON 形状，spec/06 `principal`）。
    pub default_principal: JsonValue,
    /// 是否隔离测试身份（`ready.isolatedTestIdentity`）。
    pub isolated_test_identity: bool,
    /// 已装载 Grant 的数量（只用于 `ready.grants` 观测；无则省略）。
    pub grant_count: Option<usize>,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            node_version: env!("CARGO_PKG_VERSION").to_string(),
            instance_id: ulid::new_instance_id(),
            default_principal: wire::object(vec![
                ("kind", wire::string("local_user")),
                ("id", wire::string("u-local")),
            ]),
            isolated_test_identity: false,
            grant_count: None,
        }
    }
}

impl NodeConfig {
    pub fn with_instance_id(mut self, instance_id: impl Into<String>) -> Self {
        self.instance_id = instance_id.into();
        self
    }

    pub fn with_principal(mut self, principal: JsonValue) -> Self {
        self.default_principal = principal;
        self
    }

    pub fn with_isolated_test_identity(mut self, flag: bool) -> Self {
        self.isolated_test_identity = flag;
        self
    }

    pub fn with_grant_count(mut self, count: usize) -> Self {
        self.grant_count = Some(count);
        self
    }
}

pub struct NodeBuilder {
    kernel: Arc<Kernel>,
    config: NodeConfig,
}

impl NodeBuilder {
    pub fn config(mut self, config: NodeConfig) -> Self {
        self.config = config;
        self
    }

    pub fn build(self) -> Node {
        Node::from_arc(self.kernel, self.config)
    }
}

struct InflightCall {
    request_id: String,
    control: CallControl,
}

#[derive(Default)]
struct InflightTable {
    by_invocation: HashMap<String, InflightCall>,
    /// requestId → invocationId；连接生命周期内保留，供完成后的取消幂等/`already_completed` 判定。
    by_request: HashMap<String, String>,
}

#[derive(Clone)]
struct IdempotencyIndexEntry {
    principal: JsonValue,
    capability: String,
    major: u32,
}

struct NodeCore {
    kernel: Arc<Kernel>,
    config: NodeConfig,
    state: Mutex<NodeState>,
    state_changed: Condvar,
    inflight: Mutex<InflightTable>,
    inflight_changed: Condvar,
    idempotency_index: Mutex<HashMap<String, IdempotencyIndexEntry>>,
    package_host: Mutex<Option<Arc<dyn PackageHost>>>,
    started_at: Instant,
    next_spawn_sequence: AtomicU64,
}

/// 可克隆的 Node 句柄；克隆共享同一实例。
#[derive(Clone)]
pub struct Node {
    core: Arc<NodeCore>,
}

impl Node {
    pub fn builder(kernel: Arc<Kernel>) -> NodeBuilder {
        NodeBuilder {
            kernel,
            config: NodeConfig::default(),
        }
    }

    pub fn new(kernel: Arc<Kernel>, config: NodeConfig) -> Node {
        Self::from_arc(kernel, config)
    }

    fn from_arc(kernel: Arc<Kernel>, config: NodeConfig) -> Node {
        Node {
            core: Arc::new(NodeCore {
                kernel,
                config,
                state: Mutex::new(NodeState::Created),
                state_changed: Condvar::new(),
                inflight: Mutex::new(InflightTable::default()),
                inflight_changed: Condvar::new(),
                idempotency_index: Mutex::new(HashMap::new()),
                package_host: Mutex::new(None),
                started_at: Instant::now(),
                next_spawn_sequence: AtomicU64::new(1),
            }),
        }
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

    pub fn node_version(&self) -> &str {
        &self.core.config.node_version
    }

    pub fn instance_id(&self) -> &str {
        &self.core.config.instance_id
    }

    pub fn isolated_test_identity(&self) -> bool {
        self.core.config.isolated_test_identity
    }

    pub fn grant_count(&self) -> Option<usize> {
        self.core.config.grant_count
    }

    pub fn principal_json(&self) -> &JsonValue {
        &self.core.config.default_principal
    }

    pub fn kernel(&self) -> &Arc<Kernel> {
        &self.core.kernel
    }

    /// Created → Starting → Ready；已 Ready 时重复调用幂等。
    pub fn start(&self) -> Result<(), NodeError> {
        let mut state = self
            .core
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match *state {
            NodeState::Ready => return Ok(()),
            NodeState::Created => {
                *state = NodeState::Starting;
                eprintln!(
                    "[kitx-node] state=starting version={} protocol={}",
                    self.node_version(),
                    PROTOCOL_VERSION
                );
                *state = NodeState::Ready;
                self.core.state_changed.notify_all();
                drop(state);
                eprintln!(
                    "[kitx-node] state=ready version={} instance={} protocol={} standard={}",
                    self.node_version(),
                    self.instance_id(),
                    PROTOCOL_VERSION,
                    STANDARD_VERSION
                );
                Ok(())
            }
            actual => Err(NodeError::InvalidState {
                expected: "created 或 ready",
                actual,
            }),
        }
    }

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
            if matches!(*state, NodeState::Stopped | NodeState::Failed) {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, _) = self
                .core
                .state_changed
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
    }

    /// `ready` 帧（spec/10 §4 + 本地传输附加字段）。
    pub fn ready_frame(&self) -> JsonValue {
        wire::ready_frame(
            self.node_version(),
            self.instance_id(),
            self.core.kernel.catalogue().len(),
            Some(self.principal_json()),
            self.grant_count(),
            self.isolated_test_identity(),
        )
    }

    /// `capabilities` 方法的 `result` 对象。
    pub fn capabilities_payload(&self, include_test_only: bool) -> JsonValue {
        let entries = self.core.kernel.catalogue();
        let mut capabilities: Vec<JsonValue> = Vec::new();
        for entry in entries {
            if entry.test_only && !include_test_only {
                continue;
            }
            capabilities.push(convert::catalogue_entry_to_json(&entry));
        }
        wire::object(vec![
            ("standardVersion", wire::string(STANDARD_VERSION)),
            ("nodeVersion", wire::string(self.node_version())),
            ("instanceId", wire::string(self.instance_id())),
            ("capabilities", JsonValue::Array(capabilities)),
        ])
    }

    /// 受理 invoke：分配 invocationId、建立映射、起工作线程；返回可等待的结果句柄。
    pub fn begin_invoke(
        &self,
        request_id: &str,
        invoke: InvokeWire,
    ) -> Result<PendingInvocation, WireError> {
        if !self.is_ready() {
            return Err(WireError::lifecycle(
                "lifecycle.not_ready",
                "node is not ready to accept invocations",
            ));
        }
        {
            let table = self
                .core
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(existing) = table.by_request.get(request_id) {
                if table.by_invocation.contains_key(existing) {
                    return Err(WireError::protocol(
                        "protocol.error",
                        "request id is already in flight on this connection",
                    )
                    .with_details(wire::object(vec![(
                        "reason",
                        wire::string("duplicate_request_id"),
                    )])));
                }
            }
        }

        let invocation_id = kitx_kernel::InvocationId::generate();
        let trace_id = invoke.trace_id.clone().unwrap_or_else(ulid::new_trace_id);
        let request = convert::build_invocation_request(
            request_id,
            &invocation_id,
            &invoke,
            self.principal_json(),
            &trace_id,
        )?;

        let control = CallControl::new();
        {
            let mut table = self
                .core
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            table.by_invocation.insert(
                invocation_id.clone(),
                InflightCall {
                    request_id: request_id.to_string(),
                    control: control.clone(),
                },
            );
            table
                .by_request
                .insert(request_id.to_string(), invocation_id.clone());
        }
        if let Some(key) = &invoke.idempotency_key {
            if let Ok(mut index) = self.core.idempotency_index.lock() {
                index.insert(
                    key.clone(),
                    IdempotencyIndexEntry {
                        principal: invoke
                            .principal
                            .clone()
                            .unwrap_or_else(|| self.principal_json().clone()),
                        capability: invoke.capability.clone(),
                        major: invoke.major,
                    },
                );
            }
        }

        self.spawn_deadline_watchdog(&invocation_id, &invoke, &control);

        let (sender, receiver) = mpsc::channel::<JsonValue>();
        let core = Arc::clone(&self.core);
        let thread_invocation_id = invocation_id.clone();
        let thread_control = control.clone();
        let spawn_result = thread::Builder::new()
            .name(format!("kitx-call-{invocation_id}"))
            .spawn(move || {
                let result = core.kernel.invoke(request, &thread_control);
                let frame = result.to_wire_json();
                {
                    let mut table = core
                        .inflight
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    table.by_invocation.remove(&thread_invocation_id);
                    core.inflight_changed.notify_all();
                }
                let _ = sender.send(frame);
            });
        match spawn_result {
            Ok(handle) => Ok(PendingInvocation {
                invocation_id,
                request_id: request_id.to_string(),
                receiver,
                handle: Some(handle),
            }),
            Err(_) => {
                self.finish_inflight(&invocation_id);
                Err(WireError::from_code(
                    "internal",
                    "failed to spawn the invocation worker thread",
                ))
            }
        }
    }

    /// 同步调用（嵌入式 CLI 用）：等价于 begin_invoke + wait。
    pub fn invoke_blocking(
        &self,
        request_id: &str,
        invoke: InvokeWire,
    ) -> Result<JsonValue, WireError> {
        let pending = self.begin_invoke(request_id, invoke)?;
        Ok(pending.wait())
    }

    fn finish_inflight(&self, invocation_id: &str) {
        let mut table = self
            .core
            .inflight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        table.by_invocation.remove(invocation_id);
        self.core.inflight_changed.notify_all();
    }

    /// 到点由 Node 调 `control.expire()`（Kernel 的期限判定依赖它）。
    fn spawn_deadline_watchdog(
        &self,
        invocation_id: &str,
        invoke: &InvokeWire,
        control: &CallControl,
    ) {
        let deadline = convert::effective_deadline_unix_ms(
            &self.core.kernel,
            &invoke.capability,
            invoke.major,
            invoke.timeout_ms,
            invoke.deadline.as_deref(),
        );
        let Some(deadline_ms) = deadline else {
            return;
        };
        let watchdog_control = control.clone();
        let _ = thread::Builder::new()
            .name(format!("kitx-deadline-{invocation_id}"))
            .spawn(move || loop {
                let now = ulid::now_unix_ms();
                if now >= deadline_ms {
                    watchdog_control.expire();
                    break;
                }
                let wait = Duration::from_millis(deadline_ms - now);
                match watchdog_control.wait_timeout(wait) {
                    ControlWait::TimedOut => {
                        watchdog_control.expire();
                        break;
                    }
                    _ => break,
                }
            });
    }

    /// 处理 cancel 帧：返回取消响应体（不含 `protocol`/`id`，由 server 补）。
    pub fn cancel(&self, target: &CancelTarget) -> CancelOutcome {
        let resolved: Option<String> = match target {
            CancelTarget::RequestId(request_id) => {
                let table = self
                    .core
                    .inflight
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                table.by_request.get(request_id).cloned()
            }
            CancelTarget::InvocationId(invocation_id) => Some(invocation_id.clone()),
        };
        let Some(invocation_id) = resolved else {
            return CancelOutcome {
                invocation_id: None,
                cancelled: false,
                reason: "not_found".to_string(),
            };
        };
        let result = self.core.kernel.cancel(&invocation_id);
        // P1-2：invoke 已被 Node 受理（mapping 存在）但 Kernel 账本尚未登记时，
        // kernel.cancel 会返回 not_found。此时把取消**锁存**在 Node 的 CallControl 上：
        // Kernel 在 reserve 之后、Provider 启动前会观察到并结算为 cancelled/not_started。
        if !result.cancelled && result.reason == kitx_kernel::CancelReason::NotFound {
            let control = self.core.inflight.lock().ok().and_then(|table| {
                table
                    .by_invocation
                    .get(&invocation_id)
                    .map(|call| call.control.clone())
            });
            if let Some(control) = control {
                // 已锁存/首次请求都视为同一 held-cancel 回复（重复取消幂等）。
                if control.is_cancel_requested() || control.request_cancel() {
                    return CancelOutcome {
                        invocation_id: Some(invocation_id),
                        cancelled: true,
                        reason: "not_started".to_string(),
                    };
                }
            }
        }
        CancelOutcome {
            invocation_id: result.invocation_id.or(Some(invocation_id)),
            cancelled: result.cancelled,
            reason: convert::cancel_reason_str(&result.reason).to_string(),
        }
    }

    /// 注入可选的包管理宿主（由组合根调用；不注入时 package.* 返回 lifecycle.unsupported_operation）。
    pub fn set_package_host(&self, host: Arc<dyn PackageHost>) {
        if let Ok(mut slot) = self.core.package_host.lock() {
            *slot = Some(host);
        }
    }

    /// package.list / package.install / package.remove 的统一入口。
    pub fn package_call(
        &self,
        method: &str,
        params: Option<&JsonValue>,
    ) -> Result<JsonValue, WireError> {
        let host = self
            .core
            .package_host
            .lock()
            .ok()
            .and_then(|slot| slot.clone());
        match host {
            Some(host) => host.call(method, params),
            None => Err(WireError::lifecycle(
                "lifecycle.unsupported_operation",
                "package management is not available on this node",
            )),
        }
    }

    /// `status` 对账：按 invocationId 或 idempotencyKey 查询。
    pub fn status(&self, query: &StatusWire) -> Result<JsonValue, WireError> {
        if let Some(invocation_id) = &query.invocation_id {
            return Ok(match self.core.kernel.status(invocation_id) {
                Some(snapshot) => snapshot.to_status_json(),
                None => wire::object(vec![("found", wire::boolean(false))]),
            });
        }
        let Some(key) = &query.idempotency_key else {
            return Err(WireError::protocol(
                "protocol.error",
                "status.params requires invocationId or idempotencyKey",
            ));
        };
        let entry = self
            .core
            .idempotency_index
            .lock()
            .ok()
            .and_then(|index| index.get(key).cloned());
        let Some(entry) = entry else {
            return Ok(wire::object(vec![("found", wire::boolean(false))]));
        };
        let principal = convert::principal_from_json(&entry.principal)?;
        Ok(
            match self.core.kernel.status_by_idempotency(
                &principal,
                &entry.capability,
                entry.major,
                key,
            ) {
                Some(snapshot) => snapshot.to_status_json(),
                None => wire::object(vec![("found", wire::boolean(false))]),
            },
        )
    }

    /// 停止受理新调用，请求取消在途调用并等待结果（受 timeout 限制）。
    pub fn shutdown(&self, timeout: Duration) -> ShutdownReport {
        {
            let mut state = self
                .core
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match *state {
                NodeState::Stopped => {
                    return ShutdownReport {
                        completed: true,
                        cancelled_calls: 0,
                        pending_invocations: Vec::new(),
                    };
                }
                NodeState::Created => {
                    *state = NodeState::Stopped;
                    self.core.state_changed.notify_all();
                    return ShutdownReport {
                        completed: true,
                        cancelled_calls: 0,
                        pending_invocations: Vec::new(),
                    };
                }
                _ => {
                    *state = NodeState::Stopping;
                }
            }
        }
        eprintln!("[kitx-node] state=stopping");
        let ids: Vec<String> = {
            let table = self
                .core
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            table.by_invocation.keys().cloned().collect()
        };
        let mut cancelled_calls = 0usize;
        for invocation_id in &ids {
            let result = self.core.kernel.cancel(invocation_id);
            if result.cancelled {
                cancelled_calls += 1;
            }
        }
        let deadline = Instant::now() + timeout;
        let mut pending_invocations = Vec::new();
        {
            let mut table = self
                .core
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                if table.by_invocation.is_empty() {
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    pending_invocations = table.by_invocation.keys().cloned().collect();
                    pending_invocations.sort();
                    break;
                }
                let (next, _) = self
                    .core
                    .inflight_changed
                    .wait_timeout(table, deadline - now)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                table = next;
            }
        }
        {
            let mut state = self
                .core
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *state = NodeState::Stopped;
            self.core.state_changed.notify_all();
        }
        eprintln!(
            "[kitx-node] state=stopped completed={} cancelled={} pending={}",
            pending_invocations.is_empty(),
            cancelled_calls,
            pending_invocations.len()
        );
        ShutdownReport {
            completed: pending_invocations.is_empty(),
            cancelled_calls,
            pending_invocations,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CancelOutcome {
    pub invocation_id: Option<String>,
    pub cancelled: bool,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct ShutdownReport {
    pub completed: bool,
    pub cancelled_calls: usize,
    pub pending_invocations: Vec<String>,
}

/// 一次已受理调用的结果句柄。
pub struct PendingInvocation {
    invocation_id: String,
    request_id: String,
    receiver: mpsc::Receiver<JsonValue>,
    handle: Option<JoinHandle<()>>,
}

impl PendingInvocation {
    pub fn invocation_id(&self) -> &str {
        &self.invocation_id
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// 等待结果帧（`InvocationResult.to_wire_json()`）；工作线程异常结束时回 internal 错误帧。
    pub fn wait(mut self) -> JsonValue {
        let frame = match self.receiver.recv() {
            Ok(frame) => frame,
            Err(_) => wire::error_frame(
                Some(&self.request_id),
                &WireError::from_code(
                    "internal",
                    "invocation worker ended without producing a result",
                ),
            ),
        };
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        frame
    }
}

#[cfg(test)]
mod cancel_race_tests {
    use super::*;
    use crate::protocol::CancelTarget;
    use kitx_kernel::InvocationId;

    #[test]
    fn cancel_is_latched_when_kernel_has_not_registered_the_invocation_yet() {
        let kernel = Arc::new(Kernel::new("node-test"));
        let node = Node::new(Arc::clone(&kernel), NodeConfig::default());
        let invocation_id = InvocationId::generate();
        let control = CallControl::new();
        {
            let mut table = node.core.inflight.lock().unwrap();
            table.by_invocation.insert(
                invocation_id.clone(),
                InflightCall {
                    request_id: "r-held".to_string(),
                    control: control.clone(),
                },
            );
            table
                .by_request
                .insert("r-held".to_string(), invocation_id.clone());
        }

        // Kernel 账本里还没有这条 invocation：直接 kernel.cancel 会得到 not_found。
        // Node 必须识别 by_request 映射仍存在，锁存到该 CallControl 并回 cancelled/not_started。
        assert!(!kernel.cancel(&invocation_id).cancelled);
        assert_eq!(
            kernel.cancel(&invocation_id).reason,
            kitx_kernel::CancelReason::NotFound
        );
        let first = node.cancel(&CancelTarget::RequestId("r-held".to_string()));
        assert!(first.cancelled);
        assert_eq!(first.reason, "not_started");
        assert_eq!(first.invocation_id.as_deref(), Some(invocation_id.as_str()));
        assert!(
            control.is_cancel_requested(),
            "cancel must be latched on the Node-held CallControl"
        );

        // 重复取消幂等（同一 held-cancel 回复）。
        let again = node.cancel(&CancelTarget::RequestId("r-held".to_string()));
        assert!(again.cancelled);
        assert_eq!(again.reason, "not_started");

        let missing = node.cancel(&CancelTarget::InvocationId(InvocationId::generate()));
        assert!(!missing.cancelled);
        assert_eq!(missing.reason, "not_found");
    }
}
