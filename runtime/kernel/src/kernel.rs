//! Kernel：能力目录 + Provider 路由 + Invocation 执行（M2 最小实现）。
//!
//! 设计边界：
//! - Kernel 不拥有线程/定时器/传输；Node 负责调度、超时定时器与 requestId 映射。
//! - Kernel 内部可变（`&self`），跨线程共享安全；调用 Provider 时不持任何锁。
//! - 幂等表/调用账本/在途表都在内存（M2 不跨重启；持久化留 M3+）。

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use kitx_standard::contract::Standard;
use kitx_standard::json::JsonValue;
use kitx_standard::kcj;
use kitx_standard::types;

use crate::authorizer::{
    AllowAllAuthorizer, AuthorizationLease, Authorizer, DenyAllAuthorizer, ParentAuthorization,
};
use crate::contract::{
    Cancellation, CatalogueEntry, ContractCatalog, ContractEntry, ContractStatus, Cost, Idempotency,
};
use crate::control::CallControl;
use crate::error::{ErrorCode, ErrorObject, KernelError};
use crate::id::{generate_trace_id, is_valid_invocation_id, InvocationId};
use crate::model::{
    status_for_error_code, Binding, BindingPolicy, Budget, CancelReason, CancelResult,
    InvocationRequest, InvocationResult, InvocationSnapshot, Principal, Timing,
    DEFAULT_IDEMPOTENCY_RETENTION_MS, MIN_IDEMPOTENCY_RETENTION_MS,
};
use crate::provider::{Provider, ProviderCall, ProviderDescriptor};
use crate::state::{InvocationStateMachine, InvocationStatus};
use crate::time::{format_rfc3339_ms, now_unix_ms};
use crate::util::Obj;

pub const DEFAULT_NODE_ID: &str = "node-local";

/// 对账得到的权威结果（把 timed_out / unknown 改写为权威终态）。
#[derive(Clone, Debug)]
pub enum ReconciledOutcome {
    Succeeded(JsonValue),
    Failed(ErrorObject),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DedupKey {
    principal_id: String,
    capability: String,
    major: u32,
    key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DedupState {
    InFlight,
    Terminal(InvocationStatus),
}

#[derive(Clone, Debug)]
struct IdempotencyEntry {
    request_digest: String,
    invocation_id: String,
    state: DedupState,
    expires_at: Instant,
}

#[allow(dead_code)]
struct LedgerRecord {
    snapshot: InvocationSnapshot,
    control: Option<CallControl>,
    cancellation: Cancellation,
    parent_id: Option<String>,
    depth: u32,
    /// 子调用剩余额度（max_calls / max_bytes / cost_units 为剩余量）。
    remaining: Budget,
    /// 还允许再向下几层（根：maxDepth-1）。
    remaining_depth: u32,
    terminal: bool,
    running: bool,
    cancel_reply: Option<(bool, CancelReason)>,
    created_at: Instant,
    deadline: Option<Instant>,
    /// 本次授权允许子调用继承的范围（审批/资源衰减）；由授权成功后的租约填入。
    parent_scope: Option<ParentAuthorization>,
}

#[derive(Default)]
struct Ledger {
    records: HashMap<String, LedgerRecord>,
    dedup: HashMap<DedupKey, IdempotencyEntry>,
}

impl Ledger {
    fn prune(&mut self, now: Instant, retention: Duration) {
        self.records.retain(|_, record| {
            !(record.terminal && now.saturating_duration_since(record.created_at) >= retention)
        });
        self.dedup.retain(|_, entry| entry.expires_at > now);
    }
}

/// 进入调用流程时的上下文（仅本模块使用）。
struct InvokeCtx {
    invocation_id: String,
    request_id: String,
    trace_id: String,
    parent_invocation_id: Option<String>,
    capability: String,
    major: u32,
    principal_id: String,
    started: Instant,
    started_at: String,
    control: CallControl,
    machine: InvocationStateMachine,
    binding: Binding,
    dedup_key: Option<DedupKey>,
    request_digest: Option<String>,
    cancellation: Cancellation,
    depth: u32,
    remaining_depth: u32,
    deadline: Option<Instant>,
    /// 父调用的授权范围快照（由 reserve() 从父账本记录填入）；根调用为 None。
    parent_authorization: Option<ParentAuthorization>,
    /// 本次调用在授权成功后持有的租约；终态时由 commit() 调 Authorizer::complete。
    lease: Option<AuthorizationLease>,
}

/// reserve() 的结论：正常执行 / 幂等重放（还须只读授权）/ 直接返回（冲突、在途等）。
enum ReserveOutcome {
    Execute,
    Replay(InvocationResult),
    Immediate(InvocationResult),
}

/// KitX 单机 Kernel。
pub struct Kernel {
    node_id: String,
    contracts: RwLock<ContractCatalog>,
    providers: RwLock<Vec<Arc<dyn Provider>>>,
    authorizer: RwLock<Arc<dyn Authorizer>>,
    ledger: Mutex<Ledger>,
    retention_ms: AtomicU64,
}

impl Default for Kernel {
    fn default() -> Self {
        Self::new(DEFAULT_NODE_ID)
    }
}

impl Kernel {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            contracts: RwLock::new(ContractCatalog::new()),
            providers: RwLock::new(Vec::new()),
            authorizer: RwLock::new(Arc::new(DenyAllAuthorizer)),
            ledger: Mutex::new(Ledger::default()),
            retention_ms: AtomicU64::new(DEFAULT_IDEMPOTENCY_RETENTION_MS),
        }
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// 幂等/账本记录保留窗口；小于 10 分钟会被夹到 10 分钟（spec/06 §5）。
    pub fn with_idempotency_retention_ms(self, ms: u64) -> Self {
        self.set_idempotency_retention_ms(ms);
        self
    }

    pub fn set_idempotency_retention_ms(&self, ms: u64) {
        self.retention_ms
            .store(ms.max(MIN_IDEMPOTENCY_RETENTION_MS), Ordering::Relaxed);
    }

    fn retention(&self) -> Duration {
        Duration::from_millis(
            self.retention_ms
                .load(Ordering::Relaxed)
                .max(MIN_IDEMPOTENCY_RETENTION_MS),
        )
    }

    // ---- 锁助手（毒化锁也可恢复：Kernel 没有 unsafe，panic 只可能来自外部） ----

    fn read_contracts(&self) -> RwLockReadGuard<'_, ContractCatalog> {
        self.contracts
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    fn write_contracts(&self) -> RwLockWriteGuard<'_, ContractCatalog> {
        self.contracts
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    fn read_providers(&self) -> RwLockReadGuard<'_, Vec<Arc<dyn Provider>>> {
        self.providers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    fn write_providers(&self) -> RwLockWriteGuard<'_, Vec<Arc<dyn Provider>>> {
        self.providers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    fn read_authorizer(&self) -> RwLockReadGuard<'_, Arc<dyn Authorizer>> {
        self.authorizer
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    fn lock_ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // ---- 授权钩子 ----

    /// 安装授权器（governance 适配器）。不安装时默认 `DenyAllAuthorizer`：
    /// **一切调用**都会被 `permission.denied` 拒绝（即使契约的 permissions 为空）。
    pub fn set_authorizer(&self, authorizer: Arc<dyn Authorizer>) {
        *self
            .authorizer
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = authorizer;
    }

    /// 显式放行全部调用。仅供测试或明确无权限要求的路径使用。
    pub fn allow_all_authorizer(&self) {
        self.set_authorizer(Arc::new(AllowAllAuthorizer));
    }

    // ---- 契约目录 ----

    pub fn register_contract(&self, document: JsonValue) -> Result<ContractEntry, KernelError> {
        self.write_contracts().register(document)
    }

    pub fn load_standard_contracts(&self, standard: &Standard) -> Result<usize, KernelError> {
        self.write_contracts().load_standard(standard)
    }

    pub fn contract(&self, capability: &str, major: u32) -> Option<ContractEntry> {
        self.read_contracts().get(capability, major).cloned()
    }

    pub fn contract_count(&self) -> usize {
        self.read_contracts().len()
    }

    // ---- Provider 注册与目录 ----

    /// 注册 Provider（同 id 替换；冲突的 cap@major 或摘要不匹配则整份拒绝）。
    pub fn register_provider(
        &self,
        provider: Arc<dyn Provider>,
    ) -> Result<ProviderDescriptor, KernelError> {
        let descriptor = provider.descriptor();
        if descriptor.id.is_empty() || descriptor.version.is_empty() {
            return Err(KernelError::invalid(
                "missing",
                "provider descriptor requires id and version",
            ));
        }
        if descriptor.capabilities.is_empty() {
            return Err(KernelError::invalid(
                "missing",
                "provider descriptor must declare at least one capability",
            ));
        }
        {
            let contracts = self.read_contracts();
            let mut seen: Vec<(String, u32)> = Vec::new();
            for claim in &descriptor.capabilities {
                let key = (claim.capability.clone(), claim.major);
                if seen.contains(&key) {
                    return Err(KernelError::invalid_argument(format!(
                        "provider {} declares {}@{} more than once",
                        descriptor.id, claim.capability, claim.major
                    )));
                }
                seen.push(key);
                match contracts.get(&claim.capability, claim.major) {
                    None => {
                        return Err(KernelError::new(
                            ErrorCode::CAPABILITY_UNAVAILABLE,
                            format!(
                                "cannot register provider {}: no contract for {}@{}",
                                descriptor.id, claim.capability, claim.major
                            ),
                        ));
                    }
                    Some(contract) if contract.digest != claim.contract_digest => {
                        return Err(KernelError::new(
                            ErrorCode::CONTRACT_MISMATCH,
                            format!(
                                "provider {} declares contractDigest {} for {}@{}, but the registered contract has {}",
                                descriptor.id, claim.contract_digest, claim.capability, claim.major, contract.digest
                            ),
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
        let mut providers = self.write_providers();
        for other in providers.iter() {
            if other.descriptor().id == descriptor.id {
                continue;
            }
            let other_descriptor = other.descriptor();
            for claim in &descriptor.capabilities {
                if other_descriptor
                    .supports(&claim.capability, claim.major)
                    .is_some()
                {
                    return Err(KernelError::invalid(
                        "binding_conflict",
                        format!(
                            "{}@{} is already provided by {}",
                            claim.capability, claim.major, other_descriptor.id
                        ),
                    )
                    .with_detail("parameter", JsonValue::String("provides".to_string())));
                }
            }
        }
        if let Some(slot) = providers
            .iter_mut()
            .find(|existing| existing.descriptor().id == descriptor.id)
        {
            *slot = provider;
        } else {
            providers.push(provider);
        }
        Ok(descriptor)
    }

    pub fn unregister_provider(&self, provider_id: &str) -> bool {
        let mut providers = self.write_providers();
        let before = providers.len();
        providers.retain(|provider| provider.descriptor().id != provider_id);
        providers.len() != before
    }

    pub fn provider_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .read_providers()
            .iter()
            .map(|p| p.descriptor().id)
            .collect();
        ids.sort();
        ids
    }

    /// 能力目录：每个已注册契约一条；`available=false` 表示没有 active 实现或契约已 removed。
    pub fn catalogue(&self) -> Vec<CatalogueEntry> {
        let contracts = self.read_contracts();
        let providers = self.read_providers();
        let mut entries: Vec<CatalogueEntry> = contracts
            .entries_sorted()
            .into_iter()
            .map(|contract| {
                let provider = providers.iter().find_map(|provider| {
                    let descriptor = provider.descriptor();
                    let digest = descriptor
                        .supports(&contract.capability, contract.major)
                        .map(|claim| claim.contract_digest.clone());
                    digest.map(|claim_digest| (descriptor, claim_digest))
                });
                let removed = contract.status == ContractStatus::Removed;
                let (provider_id, provider_version, test_only, digest_ok) = match provider {
                    Some((descriptor, claim_digest)) => (
                        Some(descriptor.id),
                        Some(descriptor.version),
                        descriptor.test_only,
                        claim_digest == contract.digest,
                    ),
                    None => (None, None, false, false),
                };
                let available = provider_id.is_some() && digest_ok && !removed;
                let unavailable_reason = if removed {
                    Some("contract_removed".to_string())
                } else if provider_id.is_none() {
                    Some("no_registered_provider".to_string())
                } else if !digest_ok {
                    Some("contract_digest_mismatch".to_string())
                } else {
                    None
                };
                CatalogueEntry {
                    capability: contract.capability.clone(),
                    major: contract.major,
                    contract_digest: contract.digest.clone(),
                    contract_minor: contract.minor,
                    contract_status: contract.status,
                    summary: contract.summary.clone(),
                    provider_id,
                    provider_version,
                    available,
                    unavailable_reason,
                    test_only,
                    deprecated: contract.status == ContractStatus::Deprecated,
                    effects: contract.semantics.effects,
                    idempotency: contract.semantics.idempotency,
                    cancellation: contract.semantics.cancellation,
                    approval: contract.semantics.approval,
                    permissions: contract.permissions.clone(),
                    default_deadline_ms: contract.semantics.default_deadline_ms,
                    max_deadline_ms: contract.semantics.max_deadline_ms,
                }
            })
            .collect();
        entries.sort_by(|a, b| a.capability.cmp(&b.capability).then(a.major.cmp(&b.major)));
        entries
    }

    pub fn allocate_invocation_id(&self) -> String {
        InvocationId::generate()
    }

    // ---- 调用 ----

    /// 执行一次调用（同步）。返回的 `InvocationResult` 可直接 `to_wire_json()`。
    /// 调用方必须传入一个 `CallControl`；Kernel 返回前会对其 `finish()`。
    pub fn invoke(&self, request: InvocationRequest, control: &CallControl) -> InvocationResult {
        let result = self.invoke_inner(&request, control);
        control.finish();
        result
    }

    fn invoke_inner(&self, request: &InvocationRequest, control: &CallControl) -> InvocationResult {
        let started = Instant::now();
        let started_at = format_rfc3339_ms(now_unix_ms());
        let node_id = self.node_id.clone();
        let retention = self.retention();

        let (invocation_id, pre_error) = match &request.invocation_id {
            Some(id) if !is_valid_invocation_id(id) => (
                InvocationId::generate(),
                Some(KernelError::invalid(
                    "type_mismatch",
                    "invalid invocationId (expected inv- + 26 Crockford Base32 chars)",
                )),
            ),
            Some(id) => {
                let used = self.lock_ledger().records.contains_key(id);
                if used {
                    (
                        InvocationId::generate(),
                        Some(KernelError::invalid_argument(
                            "invocationId is already in use",
                        )),
                    )
                } else {
                    (id.clone(), None)
                }
            }
            None => (InvocationId::generate(), None),
        };
        let trace_error = match &request.trace_id {
            Some(trace) if trace.chars().count() > 128 => Some(
                KernelError::invalid("out_of_range", "traceId length must be <= 128")
                    .with_detail("parameter", JsonValue::String("traceId".to_string())),
            ),
            _ => None,
        };
        let trace_id = if trace_error.is_some() {
            generate_trace_id() // 失败的 result 也必须携带合法 traceId（≤128）
        } else {
            request
                .trace_id
                .clone()
                .filter(|trace| !trace.is_empty())
                .unwrap_or_else(generate_trace_id)
        };

        let mut ctx = InvokeCtx {
            invocation_id,
            request_id: request.request_id.clone(),
            trace_id,
            parent_invocation_id: request.parent_invocation_id.clone(),
            capability: request.capability.clone(),
            major: request.major,
            principal_id: request.principal.id.clone(),
            started,
            started_at,
            control: control.clone(),
            machine: InvocationStateMachine::new(),
            binding: Binding::unbound(&request.capability, request.major, None, &node_id),
            dedup_key: None,
            request_digest: None,
            cancellation: Cancellation::Cooperative,
            depth: 1,
            remaining_depth: request.budget.max_depth.saturating_sub(1),
            deadline: None,
            parent_authorization: None,
            lease: None,
        };
        let _ = ctx.machine.transition(InvocationStatus::Resolving);

        macro_rules! fail {
            ($error:expr) => {{
                let error: KernelError = $error;
                return self.settle_failure(&mut ctx, error);
            }};
        }

        if let Some(error) = pre_error {
            fail!(error);
        }
        if let Some(error) = trace_error {
            fail!(error);
        }

        // spec/03 §7.1 0.7：期限互斥先于解析契约。
        if request.timeout_ms.is_some() && request.deadline_unix_ms.is_some() {
            fail!(KernelError::invalid_argument(
                "timeoutMs and deadline are mutually exclusive"
            ));
        }
        if request.major == 0 {
            fail!(KernelError::invalid("out_of_range", "major must be >= 1"));
        }
        if request.capability.is_empty() {
            fail!(KernelError::invalid("missing", "capability is required"));
        }

        // 0.8 / 0.9：能力目录解析（三态）。临时 guard 在语句结束即释放。
        let resolved = self
            .read_contracts()
            .get(&request.capability, request.major)
            .cloned();
        let contract = match resolved {
            Some(contract) => contract,
            None => {
                let majors = self.read_contracts().majors(&request.capability);
                if majors.is_empty() {
                    fail!(KernelError::new(
                        ErrorCode::CAPABILITY_UNAVAILABLE,
                        format!(
                            "capability is not registered on this node: {}",
                            request.capability
                        ),
                    ));
                } else {
                    fail!(KernelError::new(
                        ErrorCode::VERSION_NOT_SUPPORTED,
                        format!(
                            "capability {} does not support major version {}; supported majors: {:?}",
                            request.capability, request.major, majors
                        ),
                    ).with_reason("major_not_supported"));
                }
            }
        };
        if contract.status == ContractStatus::Removed {
            fail!(KernelError::new(
                ErrorCode::CAPABILITY_UNAVAILABLE,
                format!(
                    "contract {}@{} has been removed",
                    contract.capability, contract.major
                ),
            ));
        }
        ctx.binding = Binding::unbound(
            &contract.capability,
            contract.major,
            Some(&contract.digest),
            &node_id,
        );
        ctx.cancellation = contract.semantics.cancellation;
        ctx.remaining_depth = request.budget.max_depth.saturating_sub(1);

        // 0.10 / binding digest：锁定契约修订。
        if let Some(expected) = &request.expected_contract_digest {
            if expected != &contract.digest {
                fail!(KernelError::new(
                    ErrorCode::CONTRACT_MISMATCH,
                    format!(
                        "expectedContractDigest does not match the registered contract for {}@{};",
                        contract.capability, contract.major
                    ),
                ));
            }
        }
        if let Some(digest) = &request.binding.contract_digest {
            if digest != &contract.digest {
                fail!(KernelError::new(
                    ErrorCode::CONTRACT_MISMATCH,
                    format!(
                        "binding.contractDigest does not match the registered contract for {}@{}",
                        contract.capability, contract.major
                    ),
                ));
            }
        }

        // 输入按契约 request 校验（KTM，closed record 等全部由标准校验器判定）。
        let request_type = match contract.document.lookup("request") {
            Some(value) => value,
            None => fail!(KernelError::internal(
                "registered contract has no request type"
            )),
        };
        if let Err(error) = types::validate_value_root(request_type, &request.input) {
            fail!(KernelError::from_kitx(error));
        }

        // 幂等键语法（spec/06 §5）。
        if let Some(key) = &request.idempotency_key {
            let length = key.chars().count();
            if length < 1 || length > 128 {
                fail!(KernelError::invalid(
                    "out_of_range",
                    "idempotencyKey length must be 1..=128"
                )
                .with_detail("parameter", JsonValue::String("idempotencyKey".to_string())));
            }
            if contract.semantics.idempotency == Idempotency::None {
                fail!(KernelError::invalid(
                    "idempotency_unsupported",
                    "this contract does not accept idempotencyKey"
                )
                .with_detail("parameter", JsonValue::String("idempotencyKey".to_string())));
            }
        }
        if contract.semantics.idempotency == Idempotency::CallerKey
            && contract.semantics.effects.is_risky()
            && request.idempotency_key.is_none()
        {
            fail!(
                KernelError::invalid("missing", "this contract requires idempotencyKey")
                    .with_detail("parameter", JsonValue::String("idempotencyKey".to_string()))
            );
        }

        // 期限夹取：相对 timeoutMs 或绝对 deadline（Node 解析成 Unix 毫秒）→ 有效窗口。
        let now_ms = now_unix_ms();
        let max_deadline_ms = contract.semantics.max_deadline_ms.max(1);
        let effective_ms = match request.deadline_unix_ms {
            Some(absolute) => absolute.saturating_sub(now_ms).clamp(1, max_deadline_ms),
            None => contract.semantics.effective_timeout_ms(request.timeout_ms),
        };
        ctx.deadline = Some(Instant::now() + Duration::from_millis(effective_ms));

        // 幂等查询/占位、父子预算准入、账本登记（同一把锁内完成）。
        let reserved = match self.reserve(&mut ctx, request, &contract, retention) {
            Ok(outcome) => outcome,
            Err(error) => fail!(error),
        };
        match reserved {
            ReserveOutcome::Immediate(result) => return result, // 冲突 / 在途重复：不登记新调用
            ReserveOutcome::Replay(result) => {
                // P1-1：幂等重放也必须经过**只读**授权判定（不占额度、不重复计费）；撤销/拒绝仍生效。
                let parent = self.parent_authorization_for(
                    request.parent_invocation_id.as_deref(),
                    request,
                    &contract,
                );
                let decision = {
                    let authorizer = self.read_authorizer();
                    authorizer.authorize_replay(request, &contract, parent.as_ref())
                };
                if let Err(error) = decision {
                    fail!(error);
                }
                return result;
            }
            ReserveOutcome::Execute => {}
        }

        // 调用前已被取消/到期：不进入 Provider。
        if ctx.control.is_cancel_requested() {
            fail!(
                KernelError::cancelled("invocation was cancelled before the provider started")
                    .with_reason("not_started")
            );
        }
        if ctx.control.deadline_exceeded() {
            fail!(KernelError::timed_out(
                "deadline exceeded before the provider started"
            ));
        }

        // 绑定：兼容/动态/固定策略。
        let mut candidates: Vec<(Arc<dyn Provider>, ProviderDescriptor)> = {
            let providers = self.read_providers();
            providers
                .iter()
                .filter_map(|provider| {
                    let descriptor = provider.descriptor();
                    match descriptor.supports(&request.capability, request.major) {
                        Some(claim) if claim.contract_digest == contract.digest => {
                            Some((provider.clone(), descriptor))
                        }
                        _ => None,
                    }
                })
                .collect()
        };
        candidates.sort_by(|left, right| left.1.id.cmp(&right.1.id));
        match request.binding.policy {
            BindingPolicy::Pinned => {
                if let Some(provider_id) = &request.binding.provider_id {
                    candidates.retain(|(_, descriptor)| &descriptor.id == provider_id);
                }
                if let Some(provider_version) = &request.binding.provider_version {
                    candidates.retain(|(_, descriptor)| &descriptor.version == provider_version);
                }
            }
            BindingPolicy::Compatible | BindingPolicy::Dynamic => {
                if let Some(provider_id) = &request.binding.provider_id {
                    candidates.retain(|(_, descriptor)| &descriptor.id == provider_id);
                }
            }
        }
        if candidates.is_empty() {
            let pinned = request.binding.policy == BindingPolicy::Pinned;
            let mut error = KernelError::new(
                ErrorCode::CAPABILITY_UNAVAILABLE,
                format!(
                    "no provider matches the requested binding for {}@{}",
                    contract.capability, contract.major
                ),
            );
            if pinned {
                error = error.with_reason("binding_unavailable");
            } else if request.binding.provider_id.is_some() {
                error = error.with_reason("needs_rebind");
            }
            fail!(error);
        }
        let (provider, descriptor) = candidates.remove(0);
        let binding = Binding {
            capability: contract.capability.clone(),
            major: contract.major,
            contract_digest: contract.digest.clone(),
            provider_id: descriptor.id.clone(),
            provider_version: descriptor.version.clone(),
            node: node_id.clone(),
            package_digest: descriptor.package_digest.clone(),
        };
        ctx.binding = binding.clone();

        // 授权（默认 DenyAll；governance 适配器在此占用额度并返回租约）。
        let _ = ctx.machine.transition(InvocationStatus::Authorizing);
        let bytes = request.budget.max_bytes;
        let cost_units = requested_cost_units(request, &contract);
        let lease_result = {
            let authorizer = self.read_authorizer();
            authorizer.authorize(
                request,
                &contract,
                ctx.parent_authorization.as_ref(),
                bytes,
                cost_units,
            )
        };
        let lease = match lease_result {
            Ok(lease) => lease,
            Err(error) => fail!(error),
        };
        // 子调用可继承的范围由授权器随租约返回（governance adapter 用 matched pattern/resources/expiresAt）。
        if let Some(parent_scope) = lease.parent().cloned() {
            self.set_parent_scope(&ctx.invocation_id, parent_scope);
        }
        ctx.lease = Some(lease);
        if ctx.control.is_cancel_requested() {
            fail!(
                KernelError::cancelled("invocation was cancelled before the provider started")
                    .with_reason("not_started")
            );
        }

        let _ = ctx.machine.transition(InvocationStatus::Scheduled);
        let _ = ctx.machine.transition(InvocationStatus::Running);
        ctx.control.mark_started();
        self.mark_running(&ctx.invocation_id);
        if ctx.control.is_cancel_requested() {
            fail!(
                KernelError::cancelled("invocation was cancelled before the provider started")
                    .with_reason("not_started")
            );
        }
        if ctx.control.deadline_exceeded()
            || ctx.deadline.map(|d| Instant::now() >= d).unwrap_or(false)
        {
            fail!(deadline_error(&ctx));
        }

        let provider_id = descriptor.id.clone();
        let invocation_id = ctx.invocation_id.clone();
        let outcome = {
            let call = ProviderCall {
                kernel: self,
                request,
                invocation_id: &invocation_id,
                contract: &contract,
                binding: &binding,
                control: &ctx.control,
            };
            catch_unwind(AssertUnwindSafe(|| provider.invoke(call)))
        };
        match outcome {
            Err(_) => {
                fail!(KernelError::internal(format!(
                    "provider {} panicked while executing {}@{}",
                    provider_id, contract.capability, contract.major
                )));
            }
            Ok(Ok(output)) => {
                let response_type = match contract.document.lookup("response") {
                    Some(value) => value,
                    None => fail!(KernelError::internal(
                        "registered contract has no response type"
                    )),
                };
                if let Err(error) = types::validate_value_root(response_type, &output) {
                    fail!(KernelError::internal(format!(
                        "provider {} returned an invalid response for {}@{}: {}",
                        provider_id, contract.capability, contract.major, error.message
                    )));
                }
                // 完成优先：已拿到权威输出时，期限不覆盖结果。
                self.settle_success(&mut ctx, output)
            }
            Ok(Err(error)) => {
                let past_deadline = ctx.control.deadline_exceeded()
                    || ctx
                        .deadline
                        .map(|deadline| Instant::now() >= deadline)
                        .unwrap_or(false);
                let mapped = match error.code {
                    ErrorCode::CANCELLED => {
                        if past_deadline {
                            deadline_error(&ctx)
                        } else if ctx.control.is_cancel_requested() {
                            KernelError::cancelled("provider confirmed cancellation")
                                .with_reason("cancelled_by_provider")
                        } else {
                            KernelError::cancelled("provider reported cancellation")
                        }
                    }
                    ErrorCode::TIMED_OUT | ErrorCode::OUTCOME_UNKNOWN => error,
                    ErrorCode::INVALID_ARGUMENT | ErrorCode::EXECUTION_FAILED => {
                        if contract
                            .errors
                            .iter()
                            .any(|code| code == error.code.as_str())
                        {
                            error
                        } else {
                            KernelError::internal(format!(
                                "provider returned {} which is not declared by the contract for {}@{}",
                                error.code, contract.capability, contract.major
                            ))
                        }
                    }
                    other => KernelError::internal(format!(
                        "provider returned a non-provider error code: {}",
                        other
                    )),
                };
                fail!(mapped);
            }
        }
    }

    /// 幂等查询/占位 + 父子预算准入 + 账本登记。
    /// `Replay` 由调用方先做只读授权再返回；`Immediate` 直接返回（不登记新调用）。
    fn reserve(
        &self,
        ctx: &mut InvokeCtx,
        request: &InvocationRequest,
        contract: &ContractEntry,
        retention: Duration,
    ) -> Result<ReserveOutcome, KernelError> {
        let now = Instant::now();
        let mut ledger = self.lock_ledger();
        ledger.prune(now, retention);

        if ledger.records.contains_key(&ctx.invocation_id) {
            return Err(KernelError::invalid_argument(
                "invocationId is already in use",
            ));
        }

        // ---- 幂等 ----
        let mut dedup_key: Option<DedupKey> = None;
        let mut request_digest: Option<String> = None;
        if let Some(key) = &request.idempotency_key {
            let digest = compute_request_digest(
                &request.capability,
                request.major,
                &request.principal.id,
                &request.input,
            )?;
            let dk = DedupKey {
                principal_id: request.principal.id.clone(),
                capability: request.capability.clone(),
                major: request.major,
                key: key.clone(),
            };
            if let Some(entry) = ledger.dedup.get(&dk).cloned() {
                if entry.request_digest != digest {
                    let error = KernelError::new(
                        ErrorCode::IDEMPOTENCY_CONFLICT,
                        "idempotencyKey was already used with a different request digest",
                    );
                    return Ok(ReserveOutcome::Immediate(make_failure(ctx, error)));
                }
                match entry.state {
                    DedupState::InFlight => {
                        let error = KernelError::execution_failed(
                            "an invocation with this idempotencyKey is already in flight",
                        )
                        .with_reason("busy");
                        return Ok(ReserveOutcome::Immediate(make_failure(ctx, error)));
                    }
                    DedupState::Terminal(status) => {
                        if status == InvocationStatus::Unknown {
                            let error = KernelError::new(
                                ErrorCode::OUTCOME_UNKNOWN,
                                "the original invocation outcome is unknown and must be reconciled",
                            )
                            .with_reason("may_have_executed");
                            return Ok(ReserveOutcome::Immediate(make_failure(ctx, error)));
                        }
                        if status == InvocationStatus::TimedOut
                            && contract.semantics.cancellation != Cancellation::Immediate
                        {
                            let error = KernelError::new(
                                ErrorCode::OUTCOME_UNKNOWN,
                                "the original invocation timed out and may have side effects",
                            )
                            .with_reason("may_have_executed");
                            return Ok(ReserveOutcome::Immediate(make_failure(ctx, error)));
                        }
                        if let Some(record) = ledger.records.get(&entry.invocation_id) {
                            return Ok(ReserveOutcome::Replay(replay_result(ctx, record)));
                        }
                        // 记录已不在（独立裁剪边缘）：保守按未见处理。
                        ledger.dedup.remove(&dk);
                    }
                }
            }
            dedup_key = Some(dk);
            request_digest = Some(digest);
        }

        // ---- 父子预算准入 ----
        if let Some(parent_id) = &request.parent_invocation_id {
            let Some(parent) = ledger.records.get_mut(parent_id) else {
                return Err(KernelError::invalid(
                    "missing",
                    "parentInvocationId does not reference an accepted invocation",
                )
                .with_detail(
                    "parameter",
                    JsonValue::String("parentInvocationId".to_string()),
                ));
            };
            if parent.terminal {
                return Err(KernelError::invalid(
                    "constraint_violation",
                    "parent invocation is already terminal",
                )
                .with_detail(
                    "parameter",
                    JsonValue::String("parentInvocationId".to_string()),
                ));
            }
            let parent_depth = parent.depth;
            let parent_deadline = parent.deadline;
            let allowed_child_depth = parent.remaining_depth;
            if allowed_child_depth == 0 {
                return Err(budget_exceeded("maxDepth", 0));
            }
            if request.budget.max_depth > allowed_child_depth {
                return Err(budget_exceeded("maxDepth", allowed_child_depth as u64));
            }
            let remaining = parent.remaining;
            if remaining.max_calls == 0 {
                return Err(budget_exceeded("maxCalls", 0));
            }
            if request.budget.max_calls > remaining.max_calls.saturating_sub(1) {
                return Err(budget_exceeded(
                    "maxCalls",
                    remaining.max_calls.saturating_sub(1),
                ));
            }
            if request.budget.max_bytes > remaining.max_bytes {
                return Err(budget_exceeded("maxBytes", remaining.max_bytes));
            }
            if request.budget.cost_units > remaining.cost_units {
                return Err(budget_exceeded("costUnits", remaining.cost_units));
            }
            // 子调用衰减范围：优先用授权器返回的范围；未提供时退化为父能力（保守）。
            let mut parent_scope = parent.parent_scope.clone().unwrap_or_default();
            if parent_scope.allowed_capabilities.is_empty() {
                parent_scope.allowed_capabilities = vec![parent.snapshot.capability.clone()];
            }
            if parent_scope.major == 0 {
                parent_scope.major = parent.snapshot.major;
            }
            parent_scope.remaining_calls = remaining.max_calls;
            parent_scope.remaining_bytes = remaining.max_bytes;
            parent_scope.remaining_cost_units = remaining.cost_units;
            ctx.parent_authorization = Some(parent_scope);
            // R2：子调用期限 ≤ 父调用剩余期限（spec/06 §9 的收窄，取 min）。
            if let Some(parent_deadline) = parent_deadline {
                ctx.deadline = Some(match ctx.deadline {
                    Some(child_deadline) => child_deadline.min(parent_deadline),
                    None => parent_deadline,
                });
            }
            parent.remaining.max_calls -= 1;
            parent.remaining.max_bytes = parent
                .remaining
                .max_bytes
                .saturating_sub(request.budget.max_bytes);
            parent.remaining.cost_units = parent
                .remaining
                .cost_units
                .saturating_sub(request.budget.cost_units);
            let inherited_trace = parent.snapshot.trace_id.clone();
            ctx.depth = parent_depth.saturating_add(1);
            ctx.remaining_depth = request
                .budget
                .max_depth
                .saturating_sub(1)
                .min(allowed_child_depth - 1);
            let trace_absent = request
                .trace_id
                .as_deref()
                .map(|trace| trace.is_empty())
                .unwrap_or(true);
            if trace_absent {
                if let Some(trace) = inherited_trace {
                    ctx.trace_id = trace;
                }
            }
        } else {
            ctx.depth = 1;
            ctx.remaining_depth = request.budget.max_depth.saturating_sub(1);
        }

        // ---- 登记：幂等占位 + 账本记录 ----
        if let (Some(key), Some(digest)) = (dedup_key.clone(), request_digest.clone()) {
            ctx.dedup_key = Some(key.clone());
            ctx.request_digest = Some(digest.clone());
            ledger.dedup.insert(
                key,
                IdempotencyEntry {
                    request_digest: digest,
                    invocation_id: ctx.invocation_id.clone(),
                    state: DedupState::InFlight,
                    expires_at: now + retention,
                },
            );
        }
        let snapshot = InvocationSnapshot {
            invocation_id: ctx.invocation_id.clone(),
            request_id: Some(ctx.request_id.clone()),
            capability: ctx.capability.clone(),
            major: ctx.major,
            status: InvocationStatus::Resolving,
            output: None,
            error: None,
            binding: Some(ctx.binding.clone()),
            trace_id: Some(ctx.trace_id.clone()),
            parent_invocation_id: ctx.parent_invocation_id.clone(),
            replayed: false,
            timing: None,
        };
        ledger.records.insert(
            ctx.invocation_id.clone(),
            LedgerRecord {
                snapshot,
                control: Some(ctx.control.clone()),
                cancellation: ctx.cancellation,
                parent_id: ctx.parent_invocation_id.clone(),
                depth: ctx.depth,
                remaining: request.budget,
                remaining_depth: ctx.remaining_depth,
                terminal: false,
                running: false,
                cancel_reply: None,
                created_at: now,
                deadline: ctx.deadline,
                parent_scope: None,
            },
        );
        Ok(ReserveOutcome::Execute)
    }

    fn mark_running(&self, invocation_id: &str) {
        let mut ledger = self.lock_ledger();
        if let Some(record) = ledger.records.get_mut(invocation_id) {
            record.running = true;
            record.snapshot.status = InvocationStatus::Running;
        }
    }

    /// 授权成功后登记“子调用可继承的范围”，供子调用 `with_parent` 使用。
    fn set_parent_scope(&self, invocation_id: &str, scope: ParentAuthorization) {
        let mut ledger = self.lock_ledger();
        if let Some(record) = ledger.records.get_mut(invocation_id) {
            record.parent_scope = Some(scope);
        }
    }

    /// 重放路径的只读授权：父范围仍适用，但不因重放再消耗父预算。
    fn parent_authorization_for(
        &self,
        parent_id: Option<&str>,
        request: &InvocationRequest,
        contract: &ContractEntry,
    ) -> Option<ParentAuthorization> {
        let parent_id = parent_id?;
        let ledger = self.lock_ledger();
        let record = ledger.records.get(parent_id)?;
        let mut scope = record.parent_scope.clone()?;
        scope.remaining_calls = scope.remaining_calls.max(1);
        scope.remaining_bytes = scope.remaining_bytes.max(request.budget.max_bytes);
        scope.remaining_cost_units = scope
            .remaining_cost_units
            .max(requested_cost_units(request, contract));
        Some(scope)
    }

    fn commit(&self, ctx: &mut InvokeCtx, result: &InvocationResult) {
        let now = Instant::now();
        let retention = self.retention();
        // 授权租约必须在调用终态完成一次（释放 maxConcurrency 等）；在锁外调用授权器。
        let lease = ctx.lease.take();
        let mut ledger = self.lock_ledger();
        ledger.prune(now, retention);
        let snapshot = InvocationSnapshot {
            invocation_id: result.invocation_id.clone(),
            request_id: Some(result.request_id.clone()),
            capability: ctx.capability.clone(),
            major: ctx.major,
            status: result.status,
            output: result.output.clone(),
            error: result.error.clone(),
            binding: Some(result.binding.clone()),
            trace_id: Some(result.trace_id.clone()),
            parent_invocation_id: result.parent_invocation_id.clone(),
            replayed: false,
            timing: Some(result.timing.clone()),
        };
        match ledger.records.get_mut(&result.invocation_id) {
            Some(record) => {
                record.snapshot = snapshot;
                record.terminal = true;
                record.running = false;
                record.control = None;
            }
            None => {
                ledger.records.insert(
                    result.invocation_id.clone(),
                    LedgerRecord {
                        snapshot,
                        control: None,
                        cancellation: ctx.cancellation,
                        parent_id: result.parent_invocation_id.clone(),
                        depth: ctx.depth,
                        remaining: Budget::default(),
                        remaining_depth: 0,
                        terminal: true,
                        running: false,
                        cancel_reply: None,
                        created_at: now,
                        deadline: ctx.deadline,
                        parent_scope: None,
                    },
                );
            }
        }
        if let (Some(key), Some(digest)) = (&ctx.dedup_key, &ctx.request_digest) {
            let owns_entry = ledger
                .dedup
                .get(key)
                .map(|entry| entry.invocation_id == ctx.invocation_id)
                .unwrap_or(false);
            if owns_entry {
                ledger.dedup.insert(
                    key.clone(),
                    IdempotencyEntry {
                        request_digest: digest.clone(),
                        invocation_id: ctx.invocation_id.clone(),
                        state: DedupState::Terminal(result.status),
                        expires_at: now + retention,
                    },
                );
            }
        }
        drop(ledger);
        if let Some(lease) = lease {
            let authorizer = self.read_authorizer().clone();
            authorizer.complete(lease);
        }
    }

    fn settle_failure(&self, ctx: &mut InvokeCtx, error: KernelError) -> InvocationResult {
        let status = status_for_error_code(error.code);
        let _ = ctx.machine.transition(status);
        let result = make_failure(ctx, error);
        self.commit(ctx, &result);
        result
    }

    fn settle_success(&self, ctx: &mut InvokeCtx, output: JsonValue) -> InvocationResult {
        let _ = ctx.machine.transition(InvocationStatus::Succeeded);
        let result = InvocationResult {
            invocation_id: ctx.invocation_id.clone(),
            request_id: ctx.request_id.clone(),
            status: InvocationStatus::Succeeded,
            output: Some(output),
            error: None,
            binding: ctx.binding.clone(),
            trace_id: ctx.trace_id.clone(),
            parent_invocation_id: ctx.parent_invocation_id.clone(),
            replayed: false,
            timing: elapsed_timing(ctx),
        };
        self.commit(ctx, &result);
        result
    }

    // ---- 取消 / 对账 / 状态 ----

    /// 按 invocationId 请求取消。返回 spec/06 §6 的 `{cancelled, reason}` 语义；
    /// 重复取消返回首次结果（幂等）。
    pub fn cancel(&self, invocation_id: &str) -> CancelResult {
        let now = Instant::now();
        let retention = self.retention();
        let mut ledger = self.lock_ledger();
        ledger.prune(now, retention);
        let Some(record) = ledger.records.get_mut(invocation_id) else {
            return CancelResult {
                invocation_id: None,
                cancelled: false,
                reason: CancelReason::NotFound,
                status: None,
            };
        };
        let id = invocation_id.to_string();
        let status = record.snapshot.status;
        if let Some((cancelled, reason)) = record.cancel_reply {
            return CancelResult {
                invocation_id: Some(id),
                cancelled,
                reason,
                status: Some(status),
            };
        }
        if status.is_terminal() {
            let reason = if status == InvocationStatus::Unknown {
                CancelReason::OutcomeUnknown
            } else {
                CancelReason::AlreadyCompleted
            };
            record.cancel_reply = Some((false, reason));
            return CancelResult {
                invocation_id: Some(id),
                cancelled: false,
                reason,
                status: Some(status),
            };
        }
        if record.cancellation == Cancellation::None {
            record.cancel_reply = Some((false, CancelReason::NotCancellable));
            return CancelResult {
                invocation_id: Some(id),
                cancelled: false,
                reason: CancelReason::NotCancellable,
                status: Some(status),
            };
        }
        if let Some(control) = &record.control {
            control.request_cancel();
        }
        let reason = if record.running {
            CancelReason::CancelledByProvider
        } else {
            CancelReason::NotStarted
        };
        record.cancel_reply = Some((true, reason));
        CancelResult {
            invocation_id: Some(id),
            cancelled: true,
            reason,
            status: Some(status),
        }
    }

    /// 按 invocationId 查当前/终态快照（受保留窗口限制）。
    pub fn status(&self, invocation_id: &str) -> Option<InvocationSnapshot> {
        let now = Instant::now();
        let retention = self.retention();
        let mut ledger = self.lock_ledger();
        ledger.prune(now, retention);
        ledger
            .records
            .get(invocation_id)
            .map(|record| record.snapshot.clone())
    }

    /// 按幂等键在去重域 `(本节点, principal.id, capability@major)` 内对账。
    pub fn status_by_idempotency(
        &self,
        principal: &Principal,
        capability: &str,
        major: u32,
        key: &str,
    ) -> Option<InvocationSnapshot> {
        let now = Instant::now();
        let retention = self.retention();
        let mut ledger = self.lock_ledger();
        ledger.prune(now, retention);
        let lookup = DedupKey {
            principal_id: principal.id.clone(),
            capability: capability.to_string(),
            major,
            key: key.to_string(),
        };
        let entry = ledger.dedup.get(&lookup)?;
        ledger
            .records
            .get(&entry.invocation_id)
            .map(|record| record.snapshot.clone())
    }

    /// 对账：只允许把非权威终态（timed_out / unknown）改写为权威结果。
    pub fn reconcile(
        &self,
        invocation_id: &str,
        outcome: ReconciledOutcome,
    ) -> Result<InvocationSnapshot, KernelError> {
        let now = Instant::now();
        let retention = self.retention();
        let mut ledger = self.lock_ledger();
        ledger.prune(now, retention);
        let Some(record) = ledger.records.get_mut(invocation_id) else {
            return Err(KernelError::new(
                ErrorCode::RESOURCE_NOT_FOUND,
                format!("invocation {} was not found", invocation_id),
            ));
        };
        let current = record.snapshot.status;
        if !current.is_reconcilable_terminal() {
            return Err(KernelError::internal(format!(
                "invocation {} is {} and cannot be reconciled",
                invocation_id,
                current.as_str()
            )));
        }
        match outcome {
            ReconciledOutcome::Succeeded(output) => {
                record.snapshot.status = InvocationStatus::Succeeded;
                record.snapshot.output = Some(output);
                record.snapshot.error = None;
            }
            ReconciledOutcome::Failed(error) => {
                if !matches!(
                    error.code,
                    ErrorCode::INVALID_ARGUMENT
                        | ErrorCode::EXECUTION_FAILED
                        | ErrorCode::INTERNAL
                        | ErrorCode::CAPABILITY_UNAVAILABLE
                        | ErrorCode::VERSION_NOT_SUPPORTED
                        | ErrorCode::CONTRACT_MISMATCH
                        | ErrorCode::BUDGET_EXCEEDED
                        | ErrorCode::IDEMPOTENCY_CONFLICT
                ) {
                    return Err(KernelError::internal(
                        "reconciled failure error code must be an authoritative failure code",
                    ));
                }
                record.snapshot.status = InvocationStatus::Failed;
                record.snapshot.output = None;
                record.snapshot.error = Some(error);
            }
        }
        let snapshot = record.snapshot.clone();
        let state = snapshot.status;
        if let Some(key) = ledger.dedup.iter().find_map(|(key, entry)| {
            if entry.invocation_id == invocation_id {
                Some(key.clone())
            } else {
                None
            }
        }) {
            if let Some(entry) = ledger.dedup.get_mut(&key) {
                entry.state = DedupState::Terminal(state);
            }
        }
        Ok(snapshot)
    }

    /// 主动清理过期的终态记录与幂等条目（平时在每次访问时惰性清理）。
    pub fn purge_expired(&self) {
        let now = Instant::now();
        let retention = self.retention();
        self.lock_ledger().prune(now, retention);
    }
}

// ---- 自由函数助手 ----

fn elapsed_timing(ctx: &InvokeCtx) -> Timing {
    Timing {
        started_at: ctx.started_at.clone(),
        ended_at: format_rfc3339_ms(now_unix_ms()),
        duration_ms: ctx.started.elapsed().as_millis() as u64,
    }
}

fn make_failure(ctx: &InvokeCtx, error: KernelError) -> InvocationResult {
    InvocationResult {
        invocation_id: ctx.invocation_id.clone(),
        request_id: ctx.request_id.clone(),
        status: status_for_error_code(error.code),
        output: None,
        error: Some(error.to_error_object()),
        binding: ctx.binding.clone(),
        trace_id: ctx.trace_id.clone(),
        parent_invocation_id: ctx.parent_invocation_id.clone(),
        replayed: false,
        timing: elapsed_timing(ctx),
    }
}

fn replay_result(ctx: &InvokeCtx, record: &LedgerRecord) -> InvocationResult {
    let snapshot = &record.snapshot;
    InvocationResult {
        invocation_id: snapshot.invocation_id.clone(),
        request_id: ctx.request_id.clone(),
        status: snapshot.status,
        output: snapshot.output.clone(),
        error: snapshot.error.clone(),
        binding: snapshot
            .binding
            .clone()
            .unwrap_or_else(|| ctx.binding.clone()),
        trace_id: snapshot
            .trace_id
            .clone()
            .unwrap_or_else(|| ctx.trace_id.clone()),
        parent_invocation_id: snapshot
            .parent_invocation_id
            .clone()
            .or_else(|| ctx.parent_invocation_id.clone()),
        replayed: true,
        timing: snapshot
            .timing
            .clone()
            .unwrap_or_else(|| elapsed_timing(ctx)),
    }
}

/// 期限到期：已确认无副作用（immediate / 未开始）→ timed_out；否则 unknown。
fn deadline_error(ctx: &InvokeCtx) -> KernelError {
    if ctx.cancellation == Cancellation::Immediate {
        KernelError::timed_out("deadline exceeded; no side effects were confirmed")
    } else {
        KernelError::new(
            ErrorCode::OUTCOME_UNKNOWN,
            "deadline exceeded; the invocation may have produced side effects and requires reconciliation",
        ).with_reason("may_have_executed")
    }
}

fn budget_exceeded(name: &str, limit: u64) -> KernelError {
    let limit_json = Obj::new().str("name", name).u64("value", limit).build();
    KernelError::new(
        ErrorCode::BUDGET_EXCEEDED,
        format!("call budget exceeded: {}", name),
    )
    .with_details(Obj::new().value("limit", limit_json).build())
}

/// M2 的预计费用量：只有 `cost=metered` 的契约才把调用预算的 costUnits 计入。
fn requested_cost_units(request: &InvocationRequest, contract: &ContractEntry) -> u64 {
    if contract.semantics.cost == Cost::Metered {
        request.budget.cost_units
    } else {
        0
    }
}

/// spec/06 §5.1：`sha256:hex(SHA256(KCJ({"capability","major","principalId","input"})))`。
fn compute_request_digest(
    capability: &str,
    major: u32,
    principal_id: &str,
    input: &JsonValue,
) -> Result<String, KernelError> {
    let document = Obj::new()
        .str("capability", capability)
        .u64("major", major as u64)
        .str("principalId", principal_id)
        .value("input", input.clone())
        .build();
    kcj::document_digest(&document).map_err(KernelError::from_kitx)
}
