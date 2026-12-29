//! 无头 Node：生命周期、并发调用、requestId→invocationId 映射、取消与关闭。
//!
//! M2 起 Node 不再自己实现路由：它把归一的请求交给 `kitx_kernel::Kernel`，
//! 自己在外面负责线程、计时器、映射表与 stdio 传输（见 `server.rs`）。

use std::collections::{HashMap, VecDeque};
use std::sync::{mpsc, Arc, Condvar, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kitx_kernel::{CallControl, ControlWait, Kernel};
use kitx_standard::json::{JsonValue, Number};

use crate::convert;
use crate::package::PackageHost;
use crate::protocol::{AuditListWire, CancelTarget, InvocationsListWire, InvokeWire, StatusWire};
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
    account_resolver: Option<Arc<dyn crate::account::AccountResolver>>,
    discovery_source: Option<Arc<dyn crate::discovery::DiscoverySource>>,
}

impl NodeBuilder {
    pub fn config(mut self, config: NodeConfig) -> Self {
        self.config = config;
        self
    }

    /// 注入可选的 AccountResolver（`devices.list` 的只读数据源；不改变 AccountReplica 语义）。
    pub fn account_resolver(mut self, resolver: Arc<dyn crate::account::AccountResolver>) -> Self {
        self.account_resolver = Some(resolver);
        self
    }

    /// 注入可选的只读发现快照源（`discovery.list` 的数据源）。
    /// 不注入时 `discovery.list` 回 available:false + unavailableReason:discovery_not_enabled。
    pub fn discovery_source(mut self, source: Arc<dyn crate::discovery::DiscoverySource>) -> Self {
        self.discovery_source = Some(source);
        self
    }

    pub fn build(self) -> Node {
        let node = Node::from_arc(self.kernel, self.config);
        if let Some(resolver) = self.account_resolver {
            node.set_account_resolver(resolver);
        }
        if let Some(source) = self.discovery_source {
            node.set_discovery_source(source);
        }
        node
    }
}

struct InflightCall {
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

/// Node 内存保留的最近一次 invocation 摘要（console invocations.list 数据源）。
#[derive(Clone, Debug)]
struct RecentInvocation {
    invocation_id: String,
    request_id: String,
    capability: String,
    major: u32,
    trace_id: String,
    parent_invocation_id: Option<String>,
    principal: JsonValue,
    status: String,
    started_at_unix_ms: u64,
    timing: Option<JsonValue>,
    error_code: Option<String>,
    replayed: bool,
    /// 由 AgentRunHost observer 写入的 agent tool call：关联的 runId；普通 invoke 为 None。
    agent_run_id: Option<String>,
}

/// AgentRunHost 的 tool call 摘要 → 同一个 Node invocations ring。
/// 只持有 Weak<NodeCore>，避免 Node → Host（host 已通过 console_runs 持有）的引用环。
struct NodeInvocationObserver {
    core: Weak<NodeCore>,
}

impl crate::agent_run::AgentInvocationObserver for NodeInvocationObserver {
    fn record(&self, summary: &crate::agent_run::AgentInvocationSummary) {
        let Some(core) = self.core.upgrade() else {
            return;
        };
        let timing = wire::object(vec![(
            "durationMs",
            wire::number(summary.duration_ms as i64),
        )]);
        let mut recent = core
            .recent_invocations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        recent.push_front(RecentInvocation {
            invocation_id: summary.invocation_id.clone(),
            request_id: summary.request_id.clone(),
            capability: summary.capability.clone(),
            major: summary.major,
            trace_id: summary.trace_id.clone(),
            parent_invocation_id: None,
            principal: summary.principal.clone(),
            status: summary.status.clone(),
            started_at_unix_ms: summary.started_at_unix_ms,
            timing: Some(timing),
            error_code: summary.error_code.clone(),
            replayed: summary.replayed,
            agent_run_id: Some(summary.run_id.clone()),
        });
        while recent.len() > crate::console_api::MAX_RECENT_INVOCATIONS {
            recent.pop_back();
        }
    }
}

/// Console 审批 / Agent run 控制面（组合根注入）。
#[derive(Clone)]
struct ConsoleRunRuntime {
    approvals: Arc<crate::approvals::ApprovalRegistry>,
    runs: Arc<crate::agent_run::AgentRunHost>,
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
    /// CLI 组合根注入的 governance Authorizer（grants.list/grants.revoke/audit.list）。
    governance: Mutex<Option<Arc<kitx_governance::Authorizer>>>,
    /// 最近 N 条 invocation 摘要（in-memory，重启清空；新→旧）。
    recent_invocations: Mutex<VecDeque<RecentInvocation>>,
    /// Console approvals / Agent run 控制面；未注入时对应方法回 lifecycle.unsupported_operation。
    console_runs: Mutex<Option<ConsoleRunRuntime>>,
    /// workflow run 控制面（与 AgentRunHost 并存；共用 approval registry）。未注入时 workflow.* 回 unsupported。
    workflow_runs: Mutex<Option<Arc<crate::workflow_run::WorkflowRunHost>>>,
    /// 组合根注入的可选 AccountResolver（`devices.list` 的只读设备快照来源）。
    /// 未注入时 devices.list 回 available:false + unavailableReason（不是 ErrorFrame）。
    account_resolver: Mutex<Option<Arc<dyn crate::account::AccountResolver>>>,
    /// 组合根注入的可选只读发现快照源（`discovery.list` 的数据源）。
    /// 未注入时 discovery.list 回 available:false + unavailableReason:discovery_not_enabled。
    discovery_source: Mutex<Option<Arc<dyn crate::discovery::DiscoverySource>>>,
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
            account_resolver: None,
            discovery_source: None,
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
                governance: Mutex::new(None),
                recent_invocations: Mutex::new(VecDeque::new()),
                console_runs: Mutex::new(None),
                workflow_runs: Mutex::new(None),
                account_resolver: Mutex::new(None),
                discovery_source: Mutex::new(None),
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
            NodeState::Ready => Ok(()),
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

        let history_principal = invoke
            .principal
            .clone()
            .unwrap_or_else(|| self.principal_json().clone());
        {
            let mut recent = self
                .core
                .recent_invocations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            recent.push_front(RecentInvocation {
                invocation_id: invocation_id.clone(),
                request_id: request_id.to_string(),
                capability: invoke.capability.clone(),
                major: invoke.major,
                trace_id: trace_id.clone(),
                parent_invocation_id: invoke.parent_invocation_id.clone(),
                principal: history_principal,
                status: "running".to_string(),
                started_at_unix_ms: ulid::now_unix_ms(),
                timing: None,
                error_code: None,
                replayed: false,
                agent_run_id: None,
            });
            while recent.len() > crate::console_api::MAX_RECENT_INVOCATIONS {
                recent.pop_back();
            }
        }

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
                    let mut recent = core
                        .recent_invocations
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Some(entry) = recent
                        .iter_mut()
                        .find(|entry| entry.invocation_id == thread_invocation_id)
                    {
                        entry.status = result.status.as_str().to_string();
                        entry.error_code = result
                            .error
                            .as_ref()
                            .map(|error| error.code.as_str().to_string());
                        entry.timing = Some(result.timing.to_json());
                        entry.replayed = result.replayed;
                        entry.trace_id = result.trace_id.clone();
                        entry.parent_invocation_id = result.parent_invocation_id.clone();
                    }
                }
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
                if let Ok(mut recent) = self.core.recent_invocations.lock() {
                    if let Some(entry) = recent
                        .iter_mut()
                        .find(|entry| entry.invocation_id == invocation_id)
                    {
                        entry.status = "failed".to_string();
                        entry.error_code = Some("internal".to_string());
                    }
                }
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
        // stdin EOF / shutdown：把 pending approvals 标 cancelled 并唤醒 worker（stdin 读循环已停）。
        if let Ok(runtime) = self.console_run_runtime() {
            let cancelled = runtime
                .approvals
                .cancel_all("node_shutdown", ulid::now_unix_ms());
            if cancelled > 0 {
                eprintln!("[kitx-node] approvals cancelled on shutdown: {cancelled}");
            }
        }
        if let Some(workflow_host) = self.workflow_run_host_opt() {
            workflow_host.cancel_all("node_shutdown");
        }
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

impl Node {
    /// 注入 CLI 组合根的 governance Authorizer（与 Kernel 的 GovernanceAuthorizer 共享同一 GrantStore）。
    /// 未注入时 grants.* / audit.list 返回 lifecycle.unsupported_operation（不伪造空列表）。
    pub fn set_governance_authorizer(&self, authorizer: Arc<kitx_governance::Authorizer>) {
        let mut slot = self
            .core
            .governance
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(authorizer);
    }

    /// 注入可选的 AccountResolver（`devices.list` 的只读数据源）。
    /// 不注入时 devices.list 仍回 Ok：available:false + unavailableReason:account_state_not_configured。
    pub fn set_account_resolver(&self, resolver: Arc<dyn crate::account::AccountResolver>) {
        *self
            .core
            .account_resolver
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(resolver);
    }

    fn account_resolver(&self) -> Option<Arc<dyn crate::account::AccountResolver>> {
        self.core
            .account_resolver
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// `devices.list`：只读的账户 confirmed 设备快照（不写 account state）。
    ///
    /// - 未注入 AccountResolver（未配置 account state）：返回 available:false +
    ///   unavailableReason:"account_state_not_configured"（ControlResult，不是 ErrorFrame）。
    /// - 已注入：scope/selfNodeId/revision 来自 AccountResolver::get_account，
    ///   devices 来自 AccountResolver::get_devices（confirmed snapshot；不含 pending 的乐观改名）。
    /// - resolver 自身失败：原样返回 Err → ErrorFrame（不伪装成未配置，也不伪造空列表）。
    pub fn devices_list(&self) -> Result<JsonValue, WireError> {
        let Some(resolver) = self.account_resolver() else {
            return Ok(devices_list_unavailable("account_state_not_configured"));
        };
        let account = resolver.get_account()?;
        let listed = resolver.get_devices()?;
        let scope = match account.lookup("scope") {
            Some(scope) => wire::object(vec![
                (
                    "issuerId",
                    string_or_null(scope.lookup("issuerId").and_then(JsonValue::as_str)),
                ),
                (
                    "accountId",
                    string_or_null(scope.lookup("accountId").and_then(JsonValue::as_str)),
                ),
            ]),
            None => JsonValue::Null,
        };
        let devices = listed
            .lookup("devices")
            .and_then(JsonValue::as_array)
            .map(|items| items.iter().map(device_summary_to_json).collect::<Vec<_>>())
            .unwrap_or_default();
        Ok(wire::object(vec![
            ("available", wire::boolean(true)),
            ("source", wire::string("account_replica")),
            ("scope", scope),
            (
                "selfNodeId",
                string_or_null(account.lookup("nodeId").and_then(JsonValue::as_str)),
            ),
            (
                "revision",
                match account.lookup("revision").and_then(JsonValue::as_integer) {
                    Some(value) => {
                        JsonValue::Number(kitx_standard::json::Number::new(value.to_string()))
                    }
                    None => JsonValue::Null,
                },
            ),
            ("devices", JsonValue::Array(devices)),
            ("unavailableReason", JsonValue::Null),
        ]))
    }

    /// 注入可选的只读发现快照源（`discovery.list` 的数据源；由 CLI 组合根在
    /// `--discover` 启动 runner 后注入 `runner.view()`）。不注入时 discovery.list 仍回 Ok：
    /// available:false + unavailableReason:discovery_not_enabled。
    pub fn set_discovery_source(&self, source: Arc<dyn crate::discovery::DiscoverySource>) {
        *self
            .core
            .discovery_source
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(source);
    }

    fn discovery_source(&self) -> Option<Arc<dyn crate::discovery::DiscoverySource>> {
        self.core
            .discovery_source
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// `discovery.list`：只读的发现表快照（不触发 tick / 握手 / 信任写入）。
    ///
    /// - 未注入发现源（未传 `--discover` 或纯 stdio）：返回 available:false +
    ///   unavailableReason:"discovery_not_enabled"（ControlResult，不是 ErrorFrame）。
    /// - 已注入：返回 `DiscoveryRunner::snapshot()` 的投影；`fresh` 用本次响应的 `nowUnixMs`
    ///   判定（`expiresAtUnixMs > nowUnixMs`）；`lastAnnouncedUnixMs` 是公告里的发送方时间，
    ///   不是本机观测时间；`dialable` 只是拨号候选（trust ∈ discovered/verified/shared 且有
    ///   endpoints），既不是已连接，也不是账户已确认/已配对。
    pub fn discovery_list(&self) -> Result<JsonValue, WireError> {
        let now_unix_ms = ulid::now_unix_ms() as i64;
        let Some(source) = self.discovery_source() else {
            return Ok(discovery_list_unavailable(now_unix_ms));
        };
        let mut peers = source.snapshot();
        peers.sort_by_key(|peer| peer.node_id);
        let peers = peers
            .iter()
            .map(|peer| discovery_peer_to_json(peer, now_unix_ms))
            .collect::<Vec<_>>();
        Ok(wire::object(vec![
            ("available", wire::boolean(true)),
            ("source", wire::string("network_discovery")),
            ("selfNodeId", wire::string(&source.self_node_id())),
            ("nowUnixMs", wire::number(now_unix_ms)),
            ("tableTtlMs", wire::number(source.table_ttl_ms())),
            ("peers", JsonValue::Array(peers)),
            ("unavailableReason", JsonValue::Null),
        ]))
    }

    fn governance_authorizer(&self) -> Result<Arc<kitx_governance::Authorizer>, WireError> {
        self.core
            .governance
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or_else(|| {
                WireError::lifecycle(
                    "lifecycle.unsupported_operation",
                    "grants and audit APIs are unavailable: no governance authorizer attached to this node",
                )
            })
    }

    /// 注入 Console 审批 / Agent run 控制面（stdin owner 同 OS 用户可信边界；不适用于远程 listener）。
    /// 未注入时 approvals.* / run.* 返回 lifecycle.unsupported_operation，不伪造空列表或假 run。
    pub fn set_agent_run_host(
        &self,
        host: Arc<crate::agent_run::AgentRunHost>,
        approvals: Arc<crate::approvals::ApprovalRegistry>,
    ) {
        // 让 AgentRunHost 的 tool call 摘要写回同一个 invocations ring；Weak 避免引用环。
        host.set_invocation_observer(Arc::new(NodeInvocationObserver {
            core: Arc::downgrade(&self.core),
        }));
        let mut slot = self
            .core
            .console_runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(ConsoleRunRuntime {
            approvals,
            runs: host,
        });
    }

    fn console_run_runtime_opt(&self) -> Option<ConsoleRunRuntime> {
        self.core
            .console_runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn console_run_runtime(&self) -> Result<ConsoleRunRuntime, WireError> {
        self.console_run_runtime_opt().ok_or_else(|| {
            WireError::lifecycle(
                "lifecycle.unsupported_operation",
                "agent run and approvals APIs are unavailable: no agent run host attached to this node",
            )
        })
    }

    /// 注入 workflow run 控制面；它和 AgentRunHost 共用同一个 ApprovalRegistry（approvals.list/resolve 自动看到卡）。
    /// 未注入时 workflow.validate / run.start(kind=workflow) / run.trace 回 lifecycle.unsupported_operation。
    pub fn set_workflow_run_host(&self, host: Arc<crate::workflow_run::WorkflowRunHost>) {
        *self
            .core
            .workflow_runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(host);
    }

    fn workflow_run_host_opt(&self) -> Option<Arc<crate::workflow_run::WorkflowRunHost>> {
        self.core
            .workflow_runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn workflow_run_host(&self) -> Result<Arc<crate::workflow_run::WorkflowRunHost>, WireError> {
        self.workflow_run_host_opt().ok_or_else(|| {
            WireError::lifecycle(
                "lifecycle.unsupported_operation",
                "workflow APIs are unavailable: no workflow run host attached to this node",
            )
        })
    }

    /// grants.list：授权列表（GrantStore 的权威模型 + usage/remaining 快照）。
    /// 只读；不提供 grant 签发接口（UI 不能自己造 Grant）。
    pub fn grants_list(&self) -> Result<JsonValue, WireError> {
        let authorizer = self.governance_authorizer()?;
        let store = authorizer.store();
        let mut grants: Vec<JsonValue> = Vec::new();
        for grant in store.list() {
            let Some(usage) = store.usage(&grant.grant_id) else {
                continue;
            };
            grants.push(crate::console_api::grant_to_json(&grant, &usage));
        }
        let total = grants.len();
        Ok(wire::object(vec![
            ("grants", JsonValue::Array(grants)),
            ("total", wire::number(total as i64)),
            ("nowUnixMs", wire::number(ulid::now_unix_ms() as i64)),
        ]))
    }

    /// grants.revoke {grantId}：调用 Authorizer::revoke → GrantStore 的立即撤销语义。
    /// 不存在的 grant 是 invalid_argument（details.reason=grant_not_found），不是成功 no-op。
    /// 本地 stdio 信任边界：同 OS 用户可信；没有 caller 认证，能写 Node stdin 的进程即 authority。
    /// 首次实际撤销成功后在 governance audit ring 写一条 decision=revoked 的记录（重复幂等调用不重复写）。
    pub fn grants_revoke(&self, grant_id: &str) -> Result<JsonValue, WireError> {
        let authorizer = self.governance_authorizer()?;
        let store = authorizer.store();
        let now_ms = ulid::now_unix_ms() as i64;
        // 必须先用原子的 revoke_with_outcome 决定唯一赢家：并发下只有把 revoked_at 从
        // None 改成 Some 的那个调用是 NewlyRevoked；其他 AlreadyRevoked 不得再写审计。
        let outcome = authorizer.revoke_with_outcome(grant_id, now_ms);
        if !outcome.revoked() {
            return Err(WireError::from_code(
                "invalid_argument",
                format!("grant not found: {grant_id}"),
            )
            .with_details(wire::object(vec![
                ("reason", wire::string("grant_not_found")),
                ("grantId", wire::string(grant_id)),
            ])));
        }
        let already_revoked = !outcome.newly_revoked();
        let grant_after = store.get(grant_id);
        let revoked_at = grant_after
            .as_ref()
            .and_then(|grant| grant.revoked_at)
            .unwrap_or(now_ms);
        if outcome.newly_revoked() {
            if let Some(grant) = grant_after.as_ref() {
                // 审计事件（不是 authorize 判定）：actor 是本地 stdio 操作者（无强认证，明确标注）。
                let actor = kitx_governance::Principal::local_user("local-stdio");
                let _ = authorizer.record_revocation(&actor, grant, now_ms);
            }
        }
        Ok(wire::object(vec![
            ("grantId", wire::string(grant_id)),
            ("revoked", wire::boolean(true)),
            ("alreadyRevoked", wire::boolean(already_revoked)),
            ("revokedAt", wire::number(revoked_at)),
        ]))
    }

    /// audit.list：Authorizer::audit_records 的最近记录（newest first；limit 上限由协议层限制）。
    /// AuditRecord 本就无输入原文；这里也只映射摘要字段（inputDigest 可追溯，不输出 input/output）。
    pub fn audit_list(&self, query: &AuditListWire) -> Result<JsonValue, WireError> {
        let authorizer = self.governance_authorizer()?;
        let mut records = authorizer.audit_records();
        records.reverse(); // audit_records 是插入序（oldest→newest）；console 要最近记录
        let total = records.len();
        let page: Vec<JsonValue> = records
            .iter()
            .skip(query.offset)
            .take(query.limit)
            .map(crate::console_api::audit_record_to_json)
            .collect();
        let returned = page.len();
        let has_more = query.offset.saturating_add(returned) < total;
        Ok(wire::object(vec![
            ("records", JsonValue::Array(page)),
            ("total", wire::number(total as i64)),
            ("limit", wire::number(query.limit as i64)),
            ("offset", wire::number(query.offset as i64)),
            ("hasMore", wire::boolean(has_more)),
            ("newestFirst", wire::boolean(true)),
        ]))
    }

    /// approvals.list：ApprovalRegistry 脱敏卡片（不含 action.input）。
    /// 默认 pending；status=all 或 includeResolved=true 才带终态。
    pub fn approvals_list(
        &self,
        query: &crate::protocol::ApprovalsListWire,
    ) -> Result<JsonValue, WireError> {
        let runtime = self.console_run_runtime()?;
        let (status, include_resolved) = match query.status.as_deref() {
            Some("all") => (None, true),
            Some(value) => match crate::approvals::ApprovalStatus::parse(value) {
                Some(status) => (Some(status), query.include_resolved),
                None => {
                    return Err(WireError::from_code(
                        "invalid_argument",
                        format!("approvals.list.params.status is unknown: {value}"),
                    )
                    .with_details(wire::object(vec![(
                        "reason",
                        wire::string("approvals.list.invalid_status"),
                    )])))
                }
            },
            None => (None, query.include_resolved),
        };
        let mut list_query = crate::approvals::ApprovalListQuery::new();
        list_query.status = status;
        list_query.run_id = query.run_id.clone();
        list_query.source = query.source.clone();
        list_query.include_resolved = include_resolved;
        list_query.limit = query.limit;
        list_query.offset = query.offset;
        let page = runtime.approvals.list(&list_query, ulid::now_unix_ms());
        Ok(page.to_json())
    }

    /// approvals.resolve：一次性 approve/deny（无 session/always）；只落定审批状态，不等 worker。
    pub fn approvals_resolve(
        &self,
        query: &crate::protocol::ApprovalsResolveWire,
    ) -> Result<JsonValue, WireError> {
        let runtime = self.console_run_runtime()?;
        let Some(decision) = crate::approvals::ApprovalDecision::parse(&query.decision) else {
            return Err(WireError::from_code(
                "invalid_argument",
                format!(
                    "approvals.resolve.params.decision must be approve or deny: {}",
                    query.decision
                ),
            )
            .with_details(wire::object(vec![(
                "reason",
                wire::string("approvals.resolve.invalid_decision"),
            )])));
        };
        match runtime.approvals.resolve(
            &query.approval_id,
            decision,
            query.reason.as_deref(),
            query.expected_card_digest.as_deref(),
            ulid::now_unix_ms(),
        ) {
            Ok(resolution) => Ok(resolution.to_json()),
            Err(error) => Err(approval_error_to_wire(error)),
        }
    }

    /// 旧 resolve_approval 的兼容别名（requestId + approved）。deprecated，行为等价 approvals.resolve 的 once。
    pub fn approvals_resolve_legacy(
        &self,
        request_id: &str,
        approved: bool,
    ) -> Result<JsonValue, WireError> {
        let runtime = self.console_run_runtime()?;
        match runtime
            .approvals
            .resolve_legacy(request_id, approved, ulid::now_unix_ms())
        {
            Ok(resolution) => Ok(resolution.to_json()),
            Err(error) => Err(approval_error_to_wire(error)),
        }
    }

    /// run.start：kind=agent 走 AgentRunHost；kind=workflow 走 WorkflowRunHost（inline definition）。
    /// 立即返回；worker 线程推进，stdio 主循环不阻塞。
    pub fn run_start(&self, query: &crate::protocol::RunStartWire) -> Result<JsonValue, WireError> {
        match query.kind.as_str() {
            "agent" => {
                let runtime = self.console_run_runtime()?;
                let script = match &query.script {
                    Some(JsonValue::Array(items)) => items.clone(),
                    _ => Vec::new(),
                };
                let request = crate::agent_run::AgentRunStartRequest {
                    goal: query.goal.clone().unwrap_or_default(),
                    goal_id: query.goal_id.clone(),
                    trace_id: query.trace_id.clone(),
                    script,
                };
                runtime
                    .runs
                    .start(request)
                    .map(|started| started.to_json())
                    .map_err(agent_run_error_to_wire)
            }
            "workflow" => {
                let workflow_host = self.workflow_run_host()?;
                let definition = query.workflow.clone().ok_or_else(|| {
                    WireError::from_code(
                        "invalid_argument",
                        "run.start kind=workflow requires params.workflow (JSON object or JSON text)",
                    )
                })?;
                let request = crate::workflow_run::WorkflowRunStartRequest {
                    definition,
                    inputs: query.inputs.clone(),
                    run_id: query.run_id.clone(),
                    trace_id: query.trace_id.clone(),
                    deadline_ms: query.deadline_ms,
                    authorization_plan_digest: query.authorization_plan_digest.clone(),
                };
                workflow_host.start(request)
            }
            other => Err(WireError::lifecycle(
                "lifecycle.unsupported_operation",
                format!(
                    "run.start kind={other} is not supported: only kind=agent and kind=workflow are available"
                ),
            )),
        }
    }

    /// run.status：agent 表优先查，再 workflow 表；不含 giant trace/output；未知 runId 返回 run.not_found。
    pub fn run_status(&self, run_id: &str) -> Result<JsonValue, WireError> {
        let agent_runtime = self.console_run_runtime_opt();
        let workflow_host = self.workflow_run_host_opt();
        if agent_runtime.is_none() && workflow_host.is_none() {
            return Err(self
                .console_run_runtime()
                .err()
                .expect("console runtime is absent in this branch"));
        }
        if let Some(runtime) = agent_runtime {
            if let Some(status) = runtime.runs.status(run_id) {
                return Ok(status.to_json());
            }
        }
        if let Some(host) = workflow_host {
            if let Some(status) = host.status(run_id) {
                return Ok(status);
            }
        }
        Err(run_not_found_error(run_id))
    }

    /// run.cancel：先取消 agent run 的 pending approval/cancelRequested；否则取消 workflow run（worker 协同停）。
    pub fn run_cancel(&self, run_id: &str) -> Result<JsonValue, WireError> {
        let agent_runtime = self.console_run_runtime_opt();
        let workflow_host = self.workflow_run_host_opt();
        if agent_runtime.is_none() && workflow_host.is_none() {
            return Err(self
                .console_run_runtime()
                .err()
                .expect("console runtime is absent in this branch"));
        }
        if let Some(runtime) = agent_runtime {
            if let Some(cancel) = runtime.runs.cancel(run_id) {
                return Ok(cancel.to_json());
            }
        }
        if let Some(host) = workflow_host {
            if let Some(cancel) = host.cancel(run_id) {
                return Ok(cancel);
            }
        }
        Err(run_not_found_error(run_id))
    }

    /// workflow.validate：静态预检 workflow IR（对象或 JSON 文本）→ ValidationReport + availability。
    /// testOnly availability 由 Node 装配的 include_test_only 决定，不从请求 params 读。
    pub fn workflow_validate(
        &self,
        query: &crate::protocol::WorkflowValidateWire,
    ) -> Result<JsonValue, WireError> {
        let host = self.workflow_run_host()?;
        host.validate_definition(&query.workflow)
    }

    /// run.trace：与 run.status / run.cancel 保持同一路由顺序（Agent 表优先，再 workflow 表）；
    /// Agent run 返回已脱敏 `kitx.trace/v1` 事件页（支持 afterSeq / limit），workflow run 返回
    /// 既有脱敏 trace 视图。未知 runId → run.not_found；两个宿主都未注入 → lifecycle.unsupported_operation。
    pub fn run_trace(&self, query: &crate::protocol::RunTraceWire) -> Result<JsonValue, WireError> {
        let agent_runtime = self.console_run_runtime_opt();
        let workflow_host = self.workflow_run_host_opt();
        if agent_runtime.is_none() && workflow_host.is_none() {
            return match self.console_run_runtime() {
                Err(error) => Err(error),
                Ok(_) => Err(WireError::lifecycle(
                    "lifecycle.unsupported_operation",
                    "run.trace is unavailable: no run host attached to this node",
                )),
            };
        }
        if let Some(runtime) = agent_runtime {
            if let Some(value) = runtime
                .runs
                .trace(&query.run_id, query.after_seq, query.limit)
            {
                return Ok(value);
            }
        }
        if let Some(host) = &workflow_host {
            match host.trace(&query.run_id, query.after_seq, query.limit) {
                Ok(value) => return Ok(value),
                Err(error) if error.code == "run.not_found" => {}
                Err(error) => return Err(error),
            }
        }
        Err(run_not_found_error(&query.run_id))
    }

    /// run.authorize：按 pending card.source 分发到 AgentRunHost（Agent 普通工具卡）或
    /// WorkflowRunHost（workflow approval 卡，scope 从服务器卡派生），均只签窄 Grant，不批准。
    pub fn run_authorize(
        &self,
        query: &crate::protocol::RunAuthorizeWire,
    ) -> Result<JsonValue, WireError> {
        let runtime = self.console_run_runtime()?;
        let request = crate::agent_run::AgentRunAuthorizeRequest {
            run_id: query.run_id.clone(),
            approval_id: query.approval_id.clone(),
            expected_card_digest: query.expected_card_digest.clone(),
        };
        let workflow_host = self.workflow_run_host_opt();
        let pending_source = runtime
            .approvals
            .pending_view(&query.approval_id)
            .map(|view| view.source.clone());
        let dispatch_to_workflow = match pending_source.as_deref() {
            Some("workflow") => true,
            Some("agent") => false,
            Some(other) => {
                return Err(agent_run_authorize_error_to_wire(
                    crate::agent_run::AgentRunAuthorizeError::Invalid {
                        reason: "run.authorize_not_eligible",
                        message: format!(
                            "approval card source {other:?} is not eligible for run.authorize"
                        ),
                    },
                    &request.run_id,
                ));
            }
            None => workflow_host
                .as_ref()
                .map(|host| {
                    host.has_run(&request.run_id) && runtime.runs.status(&request.run_id).is_none()
                })
                .unwrap_or(false),
        };
        if dispatch_to_workflow {
            // dispatch_to_workflow 只可能在 workflow_host 存在且 run 归属 workflow 时为真。
            // 用 fallible accessor（而非 expect）避免假想状态让请求路径 panic；缺失时仍是 unsupported。
            let host = self.workflow_run_host()?;
            return host
                .authorize(&request)
                .map_err(|error| agent_run_authorize_error_to_wire(error, &request.run_id));
        }
        match runtime.runs.authorize(&request) {
            Ok(authorization) => Ok(authorization.to_json()),
            Err(error) => Err(agent_run_authorize_error_to_wire(error, &request.run_id)),
        }
    }

    /// invocations.list：Node 内存保留的最近 MAX_RECENT_INVOCATIONS 条 invocation 摘要。
    /// 新→旧；支持 limit/offset 与 status/capability/major/traceId/agentRunId 过滤（AND）；重启即清空。
    pub fn invocations_list(&self, query: &InvocationsListWire) -> JsonValue {
        let recent = self
            .core
            .recent_invocations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let filtered: Vec<&RecentInvocation> = recent
            .iter()
            .filter(|entry| {
                query
                    .status
                    .as_deref()
                    .is_none_or(|status| entry.status.as_str() == status)
                    && query
                        .capability
                        .as_deref()
                        .is_none_or(|capability| entry.capability.as_str() == capability)
                    && query.major.is_none_or(|major| entry.major == major)
                    && query
                        .trace_id
                        .as_deref()
                        .is_none_or(|trace_id| entry.trace_id.as_str() == trace_id)
                    && query.agent_run_id.as_deref().is_none_or(|agent_run_id| {
                        entry.agent_run_id.as_deref() == Some(agent_run_id)
                    })
            })
            .collect();
        let total = filtered.len();
        let page: Vec<JsonValue> = filtered
            .iter()
            .skip(query.offset)
            .take(query.limit)
            .map(|entry| recent_invocation_to_json(entry))
            .collect();
        let returned = page.len();
        let has_more = query.offset.saturating_add(returned) < total;
        wire::object(vec![
            ("available", wire::boolean(true)),
            ("source", wire::string("in-memory")),
            (
                "retention",
                wire::string("in-memory; newest MAX_RECENT_INVOCATIONS; cleared on node restart"),
            ),
            (
                "maxRetained",
                wire::number(crate::console_api::MAX_RECENT_INVOCATIONS as i64),
            ),
            ("invocations", JsonValue::Array(page)),
            ("total", wire::number(total as i64)),
            ("limit", wire::number(query.limit as i64)),
            ("offset", wire::number(query.offset as i64)),
            ("hasMore", wire::boolean(has_more)),
        ])
    }
}

/// RecentInvocation → invocations.list 摘要项（字段名与 status 的 wire 形状一致；无 output）。
fn recent_invocation_to_json(entry: &RecentInvocation) -> JsonValue {
    let mut pairs: Vec<(&str, JsonValue)> = vec![
        ("invocationId", wire::string(&entry.invocation_id)),
        ("requestId", wire::string(&entry.request_id)),
        ("capability", wire::string(&entry.capability)),
        ("major", wire::number(entry.major as i64)),
        ("status", wire::string(&entry.status)),
        ("traceId", wire::string(&entry.trace_id)),
        ("principal", entry.principal.clone()),
        (
            "startedAtUnixMs",
            wire::number(entry.started_at_unix_ms as i64),
        ),
        ("replayed", wire::boolean(entry.replayed)),
    ];
    if let Some(parent) = &entry.parent_invocation_id {
        pairs.push(("parentInvocationId", wire::string(parent)));
    }
    if let Some(agent_run_id) = &entry.agent_run_id {
        pairs.push(("agentRunId", wire::string(agent_run_id)));
    }
    if let Some(timing) = &entry.timing {
        pairs.push(("timing", timing.clone()));
    }
    if let Some(error_code) = &entry.error_code {
        pairs.push(("errorCode", wire::string(error_code)));
    }
    wire::object(pairs)
}

fn string_or_null(value: Option<&str>) -> JsonValue {
    match value {
        Some(text) => wire::string(text),
        None => JsonValue::Null,
    }
}

/// `devices.list` 的「未配置 account state」结果：成功 ControlResult，不是 ErrorFrame。
fn devices_list_unavailable(reason: &str) -> JsonValue {
    wire::object(vec![
        ("available", wire::boolean(false)),
        ("source", wire::string("account_replica")),
        ("scope", JsonValue::Null),
        ("selfNodeId", JsonValue::Null),
        ("revision", JsonValue::Null),
        ("devices", JsonValue::Array(Vec::new())),
        ("unavailableReason", wire::string(reason)),
    ])
}

/// `discovery.list` 的「未启用 discovery」结果：成功 ControlResult，不是 ErrorFrame。
fn discovery_list_unavailable(now_unix_ms: i64) -> JsonValue {
    wire::object(vec![
        ("available", wire::boolean(false)),
        ("source", wire::string("network_discovery")),
        ("selfNodeId", JsonValue::Null),
        ("nowUnixMs", wire::number(now_unix_ms)),
        ("tableTtlMs", JsonValue::Null),
        ("peers", JsonValue::Array(Vec::new())),
        ("unavailableReason", wire::string("discovery_not_enabled")),
    ])
}

/// `PeerSnapshot` → discovery.list peer（camelCase）。不返回 lastSource / 证书 / 签名 / 本地 bind 地址。
fn discovery_peer_to_json(
    peer: &kitx_network::discovery::PeerSnapshot,
    now_unix_ms: i64,
) -> JsonValue {
    let endpoints = peer
        .endpoints
        .iter()
        .map(|endpoint| wire::string(&endpoint.to_string()))
        .collect::<Vec<_>>();
    let account = match &peer.account {
        Some(key) => wire::object(vec![
            ("issuerId", wire::string(&key.issuer_id)),
            ("accountId", wire::string(&key.account_id)),
        ]),
        None => JsonValue::Null,
    };
    let certificate_expires_at = match peer.certificate_expires_at_unix_ms {
        Some(value) => wire::number(value),
        None => JsonValue::Null,
    };
    wire::object(vec![
        ("nodeId", wire::string(&peer.node_id.to_text())),
        ("endpoints", JsonValue::Array(endpoints)),
        ("trust", wire::string(peer.trust.as_str())),
        ("seq", JsonValue::Number(Number::new(peer.seq.to_string()))),
        (
            "lastAnnouncedUnixMs",
            wire::number(peer.last_announced_unix_ms),
        ),
        ("expiresAtUnixMs", wire::number(peer.expires_at_unix_ms)),
        ("certificateExpiresAtUnixMs", certificate_expires_at),
        ("account", account),
        ("fresh", wire::boolean(peer.is_fresh(now_unix_ms))),
        ("dialable", wire::boolean(peer.is_dialable())),
    ])
}

/// snapshot 的 revision 字段在 account_snapshot_to_json 里编码为十进制字符串；
/// 协议输出用 JSON number，并兼容已经是 number 的输入。
fn snapshot_revision(value: Option<&JsonValue>) -> JsonValue {
    let parsed = match value {
        Some(JsonValue::String(text)) => text.parse::<u64>().ok(),
        Some(JsonValue::Number(number)) => number.raw.parse::<u64>().ok(),
        _ => None,
    };
    match parsed {
        Some(revision) => JsonValue::Number(kitx_standard::json::Number::new(revision.to_string())),
        None => wire::number(0),
    }
}

/// snapshot device（snake_case）→ devices.list 摘要项（camelCase）。
/// 只投影显示所需字段：不回传 preferences / nameActorNodeId / nameOperationId。
fn device_summary_to_json(device: &JsonValue) -> JsonValue {
    let node_id = device
        .lookup("node_id")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let display_name = device
        .lookup("display_name")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let rename_conflict_count = device
        .lookup("rename_conflicts")
        .and_then(JsonValue::as_array)
        .map(|conflicts| conflicts.len())
        .unwrap_or(0);
    wire::object(vec![
        ("nodeId", wire::string(node_id)),
        ("displayName", wire::string(display_name)),
        (
            "nameRevision",
            snapshot_revision(device.lookup("name_revision")),
        ),
        (
            "preferenceRevision",
            snapshot_revision(device.lookup("preference_revision")),
        ),
        (
            "renameConflictCount",
            wire::number(rename_conflict_count as i64),
        ),
    ])
}

fn approval_error_to_wire(error: crate::approvals::ApprovalError) -> WireError {
    let code = error.code();
    let mut pairs: Vec<(&str, JsonValue)> = vec![("reason", wire::string(code))];
    match &error {
        crate::approvals::ApprovalError::NotPending { status }
        | crate::approvals::ApprovalError::AlreadyResolved { status } => {
            pairs.push(("status", wire::string(status.as_str())));
        }
        crate::approvals::ApprovalError::AmbiguousRequestId { matches } => {
            pairs.push(("matches", wire::number(*matches as i64)));
        }
        crate::approvals::ApprovalError::LimitExceeded { reason } => {
            pairs.push(("cause", wire::string(reason)));
        }
        _ => {}
    }
    WireError::new(code, "permission", false, error.message()).with_details(wire::object(pairs))
}

fn agent_run_error_to_wire(error: crate::agent_run::AgentRunError) -> WireError {
    let code = error.code;
    WireError::new(code, "lifecycle", false, error.message)
        .with_details(wire::object(vec![("reason", wire::string(code))]))
}

fn agent_run_authorize_error_to_wire(
    error: crate::agent_run::AgentRunAuthorizeError,
    run_id: &str,
) -> WireError {
    use crate::agent_run::AgentRunAuthorizeError;
    match error {
        AgentRunAuthorizeError::Approval(inner) => approval_error_to_wire(inner),
        other => {
            let code = other.code();
            let message = other.message();
            let mut pairs: Vec<(&str, JsonValue)> =
                vec![("reason", wire::string(other.reason().unwrap_or(code)))];
            match &other {
                AgentRunAuthorizeError::RunNotRunning { status } => {
                    pairs.push(("status", wire::string(status)));
                }
                AgentRunAuthorizeError::RunNotFound => {
                    pairs.push(("runId", wire::string(run_id)));
                }
                _ => {}
            }
            let wire_error = if code == "invalid_argument" {
                WireError::from_code(code, message)
            } else {
                WireError::new(code, "lifecycle", false, message)
            };
            wire_error.with_details(wire::object(pairs))
        }
    }
}

fn run_not_found_error(run_id: &str) -> WireError {
    WireError::new(
        "run.not_found",
        "lifecycle",
        false,
        format!("run not found: {run_id}"),
    )
    .with_details(wire::object(vec![
        ("reason", wire::string("run.not_found")),
        ("runId", wire::string(run_id)),
    ]))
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

    #[test]
    fn agent_invocation_observer_writes_same_ring_with_optional_agent_run_id_and_retention() {
        let kernel = Arc::new(Kernel::new("node-test"));
        let node = Node::new(Arc::clone(&kernel), NodeConfig::default());
        let observer = NodeInvocationObserver {
            core: Arc::downgrade(&node.core),
        };
        let total = crate::console_api::MAX_RECENT_INVOCATIONS + 5;
        for index in 0..total {
            let summary = crate::agent_run::AgentInvocationSummary {
                run_id: "run-observer-ring".to_string(),
                trace_id: "trace-observer-ring".to_string(),
                invocation_id: format!("inv-agent-{index}"),
                request_id: format!("agent-inv-agent-{index}"),
                capability: "kitx.system.info".to_string(),
                major: 1,
                principal: wire::object(vec![
                    ("kind", wire::string("agent_session")),
                    ("id", wire::string("run-observer-ring")),
                ]),
                status: "succeeded".to_string(),
                started_at_unix_ms: 1_000 + index as u64,
                duration_ms: 2,
                error_code: None,
                replayed: false,
            };
            crate::agent_run::AgentInvocationObserver::record(&observer, &summary);
        }
        let list = node.invocations_list(&InvocationsListWire {
            limit: 200,
            offset: 0,
            status: None,
            capability: None,
            major: None,
            trace_id: None,
            agent_run_id: None,
        });
        assert_eq!(
            list.lookup("total").and_then(JsonValue::as_integer),
            Some(crate::console_api::MAX_RECENT_INVOCATIONS as i128)
        );
        let entries = list
            .lookup("invocations")
            .and_then(JsonValue::as_array)
            .expect("invocations");
        assert_eq!(entries.len(), crate::console_api::MAX_RECENT_INVOCATIONS);
        // push_front：最新一条在首位，最旧 5 条被 evict；与普通 invoke 共用同一个 200 cap。
        assert_eq!(
            entries[0]
                .lookup("invocationId")
                .and_then(JsonValue::as_str),
            Some("inv-agent-204")
        );
        assert_eq!(
            entries[0].lookup("agentRunId").and_then(JsonValue::as_str),
            Some("run-observer-ring")
        );
        assert_eq!(
            entries[0]
                .lookup("timing")
                .and_then(|timing| timing.lookup("durationMs"))
                .and_then(JsonValue::as_integer),
            Some(2)
        );
        assert_eq!(
            entries
                .last()
                .and_then(|last| last.lookup("invocationId"))
                .and_then(JsonValue::as_str),
            Some("inv-agent-5")
        );
        assert!(entries.iter().all(|entry| {
            entry.lookup("agentRunId").is_some()
                && entry.lookup("input").is_none()
                && entry.lookup("output").is_none()
        }));
    }

    #[test]
    fn invocations_list_agent_run_id_filter_is_and_with_existing_filters_and_paging() {
        let kernel = Arc::new(Kernel::new("node-invocation-agent-filter"));
        let node = Node::new(Arc::clone(&kernel), NodeConfig::default());
        node.start().expect("start node");
        let observer = NodeInvocationObserver {
            core: Arc::downgrade(&node.core),
        };
        let record = |run_id: &str,
                      invocation_id: &str,
                      capability: &str,
                      major: u32,
                      status: &str,
                      trace_id: &str,
                      started_at_unix_ms: u64,
                      duration_ms: u64,
                      error_code: Option<&str>| {
            let summary = crate::agent_run::AgentInvocationSummary {
                run_id: run_id.to_string(),
                trace_id: trace_id.to_string(),
                invocation_id: invocation_id.to_string(),
                request_id: format!("agent-{invocation_id}"),
                capability: capability.to_string(),
                major,
                principal: wire::object(vec![
                    ("kind", wire::string("agent_session")),
                    ("id", wire::string(run_id)),
                ]),
                status: status.to_string(),
                started_at_unix_ms,
                duration_ms,
                error_code: error_code.map(str::to_string),
                replayed: false,
            };
            crate::agent_run::AgentInvocationObserver::record(&observer, &summary);
        };
        // 两个 agent run：A 两条（一条 succeeded 一条 failed），B 一条。
        record(
            "run-filter-a",
            "inv-agent-a-1",
            "kitx.system.info",
            1,
            "succeeded",
            "trace-filter-a",
            100,
            5,
            None,
        );
        record(
            "run-filter-a",
            "inv-agent-a-2",
            "kitx.other.tool",
            2,
            "failed",
            "trace-filter-a",
            200,
            7,
            Some("permission.denied"),
        );
        record(
            "run-filter-b",
            "inv-agent-b-1",
            "kitx.system.info",
            1,
            "succeeded",
            "trace-filter-b",
            300,
            3,
            None,
        );
        // 一条普通 invoke（没有 agentRunId）必须永远不被 agentRunId filter 命中。
        let _ = node
            .invoke_blocking(
                "req-filter-regular",
                InvokeWire {
                    capability: "kitx.console.missing.agent-filter-regular".to_string(),
                    major: 1,
                    input: JsonValue::Object(Vec::new()),
                    principal: None,
                    timeout_ms: Some(500),
                    deadline: None,
                    budget: None,
                    binding: None,
                    idempotency_key: None,
                    expected_contract_digest: None,
                    trace_id: Some("trace-filter-regular".to_string()),
                    parent_invocation_id: None,
                },
            )
            .expect("regular invoke accepted");

        let query =
            |limit: usize, offset: usize, agent_run_id: Option<&str>, status: Option<&str>| {
                InvocationsListWire {
                    limit,
                    offset,
                    status: status.map(str::to_string),
                    capability: None,
                    major: None,
                    trace_id: None,
                    agent_run_id: agent_run_id.map(str::to_string),
                }
            };
        let entries = |value: &JsonValue| -> Vec<JsonValue> {
            value
                .lookup("invocations")
                .and_then(JsonValue::as_array)
                .expect("invocations array")
                .clone()
        };

        // 不加 filter 保持旧行为：普通 invoke + 两个 agent run 的 3 条都在，新→旧。
        let all = node.invocations_list(&query(50, 0, None, None));
        assert_eq!(all.lookup("total").and_then(JsonValue::as_integer), Some(4));
        let all_entries = entries(&all);
        assert_eq!(all_entries.len(), 4);
        assert_eq!(
            all_entries[0]
                .lookup("requestId")
                .and_then(JsonValue::as_str),
            Some("req-filter-regular")
        );
        assert!(all_entries[0].lookup("agentRunId").is_none());

        // 只拿到 run A：仅 A 的两条（含 failed），无 B，也无普通 invoke。
        let run_a = node.invocations_list(&query(50, 0, Some("run-filter-a"), None));
        assert_eq!(
            run_a.lookup("total").and_then(JsonValue::as_integer),
            Some(2)
        );
        let a_entries = entries(&run_a);
        assert_eq!(a_entries.len(), 2);
        assert_eq!(
            a_entries[0]
                .lookup("invocationId")
                .and_then(JsonValue::as_str),
            Some("inv-agent-a-2")
        );
        assert_eq!(
            a_entries[1]
                .lookup("invocationId")
                .and_then(JsonValue::as_str),
            Some("inv-agent-a-1")
        );
        assert!(a_entries.iter().all(|entry| {
            entry.lookup("agentRunId").and_then(JsonValue::as_str) == Some("run-filter-a")
                && entry.lookup("requestId").and_then(JsonValue::as_str)
                    != Some("req-filter-regular")
        }));
        let run_b = node.invocations_list(&query(50, 0, Some("run-filter-b"), None));
        assert_eq!(
            run_b.lookup("total").and_then(JsonValue::as_integer),
            Some(1)
        );
        assert_eq!(
            entries(&run_b)[0]
                .lookup("invocationId")
                .and_then(JsonValue::as_str),
            Some("inv-agent-b-1")
        );

        // AND：agentRunId + status，只留 A 的 succeeded 那条（failed 那条被排除）。
        let run_a_succeeded =
            node.invocations_list(&query(50, 0, Some("run-filter-a"), Some("succeeded")));
        assert_eq!(
            run_a_succeeded
                .lookup("total")
                .and_then(JsonValue::as_integer),
            Some(1)
        );
        assert_eq!(
            entries(&run_a_succeeded)[0]
                .lookup("invocationId")
                .and_then(JsonValue::as_str),
            Some("inv-agent-a-1")
        );

        // 未知 run 值：真实空结果（不是错误，也不是全部），total/count/hasMore 都为 0/false。
        let unknown = node.invocations_list(&query(50, 0, Some("run-does-not-exist"), None));
        assert_eq!(
            unknown.lookup("total").and_then(JsonValue::as_integer),
            Some(0)
        );
        assert!(entries(&unknown).is_empty());
        assert_eq!(
            unknown.lookup("hasMore").and_then(JsonValue::as_bool),
            Some(false)
        );

        // count/offset/hasMore 按 agentRunId 过滤后的 total=2 计算。
        let page_one = node.invocations_list(&query(1, 0, Some("run-filter-a"), None));
        assert_eq!(
            page_one.lookup("total").and_then(JsonValue::as_integer),
            Some(2)
        );
        assert_eq!(
            page_one.lookup("hasMore").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(entries(&page_one).len(), 1);
        assert_eq!(
            entries(&page_one)[0]
                .lookup("invocationId")
                .and_then(JsonValue::as_str),
            Some("inv-agent-a-2")
        );
        let page_two = node.invocations_list(&query(1, 1, Some("run-filter-a"), None));
        assert_eq!(
            page_two.lookup("total").and_then(JsonValue::as_integer),
            Some(2)
        );
        assert_eq!(
            page_two.lookup("hasMore").and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(entries(&page_two).len(), 1);
        assert_eq!(
            entries(&page_two)[0]
                .lookup("invocationId")
                .and_then(JsonValue::as_str),
            Some("inv-agent-a-1")
        );
        let page_after_end = node.invocations_list(&query(1, 2, Some("run-filter-a"), None));
        assert_eq!(
            page_after_end
                .lookup("total")
                .and_then(JsonValue::as_integer),
            Some(2)
        );
        assert!(entries(&page_after_end).is_empty());
        assert_eq!(
            page_after_end
                .lookup("hasMore")
                .and_then(JsonValue::as_bool),
            Some(false)
        );

        let _ = node.shutdown(Duration::from_millis(500));
    }
}
