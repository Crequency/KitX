//! 与外部世界的接缝：能力调用、能力目录、人工审批、时钟、取消与预算。
//!
//! 设计约束（pandecta/08 §2、§3）：Workflow Runtime 不拥有传输、不拥有线程，
//! 也不认识 Kernel / Provider / Remote 的具体类型。执行引擎只通过下面这些 trait
//! 触达外部；kernel 适配器在 kernel-adapter feature 后单独提供。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_standard::json::JsonValue;

use crate::error::IrError;
use crate::json_util::{get_u64, string_array, Obj};
use crate::types::PortType;

// ---------------------------------------------------------------------------
// 主体
// ---------------------------------------------------------------------------

/// 运行主体。字段形状与 kernel 的 Principal 对齐（kind + id），但本 crate 不依赖 kernel；
/// 需要 onBehalfOf 之类的完整链时由适配器在边界上补齐。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorRef {
    pub kind: String,
    pub id: String,
}

impl ActorRef {
    pub fn new(kind: impl Into<String>, id: impl Into<String>) -> Self {
        ActorRef {
            kind: kind.into(),
            id: id.into(),
        }
    }

    pub fn local_user(id: impl Into<String>) -> Self {
        ActorRef::new("local_user", id)
    }

    pub fn agent_session(id: impl Into<String>) -> Self {
        ActorRef::new("agent_session", id)
    }

    pub fn workflow_run(id: impl Into<String>) -> Self {
        ActorRef::new("workflow_run", id)
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("kind", self.kind.clone())
            .str("id", self.id.clone())
            .build()
    }
}

impl Default for ActorRef {
    fn default() -> Self {
        ActorRef::local_user("kitx.local")
    }
}

// ---------------------------------------------------------------------------
// 预算与用量
// ---------------------------------------------------------------------------

/// 一次运行的预算。字段值为 0 表示该维度不设上限（外部策略仍可兜底）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// 最多执行多少个节点（map 的每次迭代算一次调用而不是一次节点）。
    pub max_nodes: u64,
    /// 最多发生多少次能力调用。
    pub max_calls: u64,
    /// 最多传输多少字节（由 invoker 回报）。
    pub max_bytes: u64,
    /// 最多消耗多少计费单位（由 invoker 回报）。
    pub cost_units: u64,
    /// 允许的嵌套深度；本引擎为 1（map 内部不递归展开工作流）。
    pub max_depth: u32,
}

impl Budget {
    pub fn unlimited() -> Self {
        Budget {
            max_nodes: 0,
            max_calls: 0,
            max_bytes: 0,
            cost_units: 0,
            max_depth: 1,
        }
    }

    pub fn new(max_nodes: u64, max_calls: u64, max_bytes: u64, cost_units: u64) -> Self {
        Budget {
            max_nodes,
            max_calls,
            max_bytes,
            cost_units,
            max_depth: 1,
        }
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .u64("maxNodes", self.max_nodes)
            .u64("maxCalls", self.max_calls)
            .u64("maxBytes", self.max_bytes)
            .u64("costUnits", self.cost_units)
            .u32("maxDepth", self.max_depth)
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        let mut budget = Budget::unlimited();
        if let Some(v) = get_u64(value, "maxNodes") {
            budget.max_nodes = v;
        }
        if let Some(v) = get_u64(value, "maxCalls") {
            budget.max_calls = v;
        }
        if let Some(v) = get_u64(value, "maxBytes") {
            budget.max_bytes = v;
        }
        if let Some(v) = get_u64(value, "costUnits") {
            budget.cost_units = v;
        }
        if let Some(v) = get_u64(value, "maxDepth") {
            if v == 0 {
                return Err(IrError::new(
                    "budget.invalid",
                    "maxDepth must be at least 1",
                ));
            }
            budget.max_depth = v as u32;
        }
        Ok(budget)
    }
}

impl Default for Budget {
    fn default() -> Self {
        Budget::unlimited()
    }
}

/// 运行期实际用量。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub nodes: u64,
    pub calls: u64,
    pub bytes: u64,
    /// 模型 token 数（由 invoker 回报；非模型能力恒为 0）。
    pub tokens: u64,
    pub cost_units: u64,
}

impl Usage {
    pub fn add(&mut self, other: Usage) {
        self.nodes = self.nodes.saturating_add(other.nodes);
        self.calls = self.calls.saturating_add(other.calls);
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.tokens = self.tokens.saturating_add(other.tokens);
        self.cost_units = self.cost_units.saturating_add(other.cost_units);
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .u64("nodes", self.nodes)
            .u64("calls", self.calls)
            .u64("bytes", self.bytes)
            .u64("tokens", self.tokens)
            .u64("costUnits", self.cost_units)
            .build()
    }
}

// ---------------------------------------------------------------------------
// 取消与时钟
// ---------------------------------------------------------------------------

/// 可克隆的取消句柄（共享同一份状态）。
///
/// 取消是**请求**：引擎在节点边界观察；已开始的节点由其 invoker 在检查点上观察，
/// 只有执行方确认后才能报告已取消（pandecta/08 §3）。
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        CancelToken {
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 请求取消；首次请求返回 true（幂等）。
    pub fn cancel(&self) -> bool {
        !self.flag.swap(true, Ordering::SeqCst)
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

/// 可注入的时钟。测试用可推进的假时钟验证超时分支。
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// 系统时钟（Unix 毫秒）。
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(delta) => delta.as_millis() as u64,
            Err(_) => 0,
        }
    }
}

// ---------------------------------------------------------------------------
// 能力目录与签名
// ---------------------------------------------------------------------------

/// 一个能力契约的「执行相关摘要」：够做图校验与需求清单，不复制整份契约文档。
#[derive(Debug, Clone, PartialEq)]
pub struct CapabilitySignature {
    pub capability: String,
    pub major: u32,
    /// 契约摘要（KCJ 规范化后的 sha256），用于核验绑定是否指向同一契约修订。
    pub contract_digest: Option<String>,
    pub request: PortType,
    pub response: PortType,
    /// 契约 semantics.effects（pure / reads / writes / network ...）。
    pub effects: Vec<String>,
    /// 契约 semantics.idempotency。
    pub idempotency: Option<String>,
    /// 契约 semantics.cancellation 是否可取消。
    pub cancellable: bool,
    /// 契约 semantics.approval（never / optional / required）。
    ///
    /// 本 crate **不据此自动拦截**：这里只把事实带出来，是否需要审批、要不要询问，
    /// 由 AutonomyLevel / BaselineGuard（m4-agent-runtime）判定。
    pub approval: Option<String>,
    /// 需要的权限 scope 列表（不含资源具体值）。
    pub permissions: Vec<String>,
    /// 契约 resources 的 kind 列表（image / file / ...）。
    pub resources: Vec<String>,
}

impl CapabilitySignature {
    pub fn new(
        capability: impl Into<String>,
        major: u32,
        request: PortType,
        response: PortType,
    ) -> Self {
        CapabilitySignature {
            capability: capability.into(),
            major,
            contract_digest: None,
            request,
            response,
            effects: Vec::new(),
            idempotency: None,
            cancellable: true,
            approval: None,
            permissions: Vec::new(),
            resources: Vec::new(),
        }
    }

    pub fn key(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }

    pub fn with_contract_digest(mut self, digest: impl Into<String>) -> Self {
        self.contract_digest = Some(digest.into());
        self
    }

    pub fn with_effects(mut self, effects: &[&str]) -> Self {
        self.effects = effects.iter().map(|e| (*e).to_string()).collect();
        self
    }

    pub fn with_permissions(mut self, scopes: &[&str]) -> Self {
        self.permissions = scopes.iter().map(|s| (*s).to_string()).collect();
        self
    }

    pub fn with_resources(mut self, kinds: &[&str]) -> Self {
        self.resources = kinds.iter().map(|k| (*k).to_string()).collect();
        self
    }

    pub fn with_idempotency(mut self, idempotency: impl Into<String>) -> Self {
        self.idempotency = Some(idempotency.into());
        self
    }

    pub fn with_cancellable(mut self, cancellable: bool) -> Self {
        self.cancellable = cancellable;
        self
    }

    pub fn with_approval(mut self, approval: impl Into<String>) -> Self {
        self.approval = Some(approval.into());
        self
    }

    /// 契约是否声明「必须人工确认」。
    pub fn requires_contract_approval(&self) -> bool {
        self.approval.as_deref() == Some("required")
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("capability", self.capability.clone())
            .u32("major", self.major)
            .opt_str("contractDigest", self.contract_digest.clone())
            .value("request", self.request.to_json())
            .value("response", self.response.to_json())
            .value("effects", string_array(&self.effects))
            .opt_str("idempotency", self.idempotency.clone())
            .bool("cancellable", self.cancellable)
            .opt_str("approval", self.approval.clone())
            .value("permissions", string_array(&self.permissions))
            .value("resources", string_array(&self.resources))
            .build()
    }
}

/// 能力目录：IR 只引用契约，校验时需要把契约解析成签名。
///
/// M4 的确定性 Capability Index（m4-capability-index）与 Kernel 的 ContractCatalog
/// 都可以实现本 trait；找不到返回 None，校验会报 capability.unknown。
pub trait CapabilityCatalog {
    fn resolve(&self, capability: &str, major: u32) -> Option<CapabilitySignature>;
}

/// 内存目录（测试、离线草稿预览、示例接线）。
#[derive(Debug, Clone, Default)]
pub struct StaticCatalog {
    entries: Vec<CapabilitySignature>,
}

impl StaticCatalog {
    pub fn new() -> Self {
        StaticCatalog {
            entries: Vec::new(),
        }
    }

    pub fn with(mut self, signature: CapabilitySignature) -> Self {
        self.entries.push(signature);
        self
    }

    pub fn add(&mut self, signature: CapabilitySignature) {
        self.entries.push(signature);
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

impl CapabilityCatalog for StaticCatalog {
    fn resolve(&self, capability: &str, major: u32) -> Option<CapabilitySignature> {
        self.entries
            .iter()
            .find(|entry| entry.capability == capability && entry.major == major)
            .cloned()
    }
}

// ---------------------------------------------------------------------------
// 能力调用
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvokeError {
    /// 权限/授权拒绝（permission.denied 等）。
    Denied { code: String, message: String },
    /// 执行失败（execution_failed、invalid_argument ...）。
    Failed { code: String, message: String },
    /// 执行方确认取消。
    Cancelled,
    /// 执行方观察到期限已到。
    DeadlineExceeded,
    /// 没有可用实现 / 设备离线 / needs rebind。
    Unavailable { message: String },
}

impl InvokeError {
    pub fn denied(message: impl Into<String>) -> Self {
        InvokeError::Denied {
            code: "permission.denied".to_string(),
            message: message.into(),
        }
    }

    pub fn failed(code: impl Into<String>, message: impl Into<String>) -> Self {
        InvokeError::Failed {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        InvokeError::Unavailable {
            message: message.into(),
        }
    }

    pub fn code(&self) -> &str {
        match self {
            InvokeError::Denied { code, .. } => code,
            InvokeError::Failed { code, .. } => code,
            InvokeError::Cancelled => "workflow.cancelled",
            InvokeError::DeadlineExceeded => "workflow.node_deadline_exceeded",
            InvokeError::Unavailable { .. } => "capability_unavailable",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            InvokeError::Denied { message, .. } => message,
            InvokeError::Failed { message, .. } => message,
            InvokeError::Cancelled => "调用已被取消",
            InvokeError::DeadlineExceeded => "节点期限已到",
            InvokeError::Unavailable { message } => message,
        }
    }

    /// 默认重试口径：拒绝与取消不重试；失败与不可用交由节点的 retry 策略决定。
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            InvokeError::Failed { .. } | InvokeError::Unavailable { .. }
        )
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("code", self.code().to_string())
            .str("message", self.message().to_string())
            .build()
    }
}

/// 模型落点：本地模型或网关模型在哪台设备上真实执行（M4 验收要点之一）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSnapshot {
    pub model_id: String,
    /// 执行模型的设备 / Node id。
    pub node_id: String,
    /// local / gateway / cloud 之类的位置说明。
    pub location: String,
}

impl ModelSnapshot {
    pub fn new(
        model_id: impl Into<String>,
        node_id: impl Into<String>,
        location: impl Into<String>,
    ) -> Self {
        ModelSnapshot {
            model_id: model_id.into(),
            node_id: node_id.into(),
            location: location.into(),
        }
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("modelId", self.model_id.clone())
            .str("nodeId", self.node_id.clone())
            .str("location", self.location.clone())
            .build()
    }
}

/// 实际执行的实现（审计与复现需要，pandecta 01 §3.2「记录实际执行的实现」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingSnapshot {
    pub provider_id: String,
    pub provider_version: String,
    pub device_id: Option<String>,
    pub contract_digest: Option<String>,
    /// 有模型参与时有值：模型 id 与实际落点。
    pub model: Option<ModelSnapshot>,
}

impl BindingSnapshot {
    pub fn new(provider_id: impl Into<String>, provider_version: impl Into<String>) -> Self {
        BindingSnapshot {
            provider_id: provider_id.into(),
            provider_version: provider_version.into(),
            device_id: None,
            contract_digest: None,
            model: None,
        }
    }

    pub fn with_model(mut self, model: ModelSnapshot) -> Self {
        self.model = Some(model);
        self
    }

    pub fn with_device_id(mut self, device_id: impl Into<String>) -> Self {
        self.device_id = Some(device_id.into());
        self
    }

    pub fn with_contract_digest(mut self, digest: impl Into<String>) -> Self {
        self.contract_digest = Some(digest.into());
        self
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("providerId", self.provider_id.clone())
            .str("providerVersion", self.provider_version.clone())
            .opt_str("deviceId", self.device_id.clone())
            .opt_str("contractDigest", self.contract_digest.clone())
            .opt_value("model", self.model.as_ref().map(|model| model.to_json()))
            .build()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct InvokeOutcome {
    pub output: JsonValue,
    pub invocation_id: Option<String>,
    pub binding: Option<BindingSnapshot>,
    /// Provider 自报的额外用量（子调用、字节、费用）；引擎会累加。
    pub usage: Usage,
}

impl InvokeOutcome {
    pub fn new(output: JsonValue) -> Self {
        InvokeOutcome {
            output,
            invocation_id: None,
            binding: None,
            usage: Usage::default(),
        }
    }

    pub fn with_invocation_id(mut self, invocation_id: impl Into<String>) -> Self {
        self.invocation_id = Some(invocation_id.into());
        self
    }

    pub fn with_binding(mut self, binding: BindingSnapshot) -> Self {
        self.binding = Some(binding);
        self
    }

    pub fn with_usage(mut self, usage: Usage) -> Self {
        self.usage = usage;
        self
    }
}

/// 单次能力调用的上下文。invoker 用它做预算、取消、期限与审计。
pub struct InvokeContext<'a> {
    pub run_id: &'a str,
    pub trace_id: &'a str,
    pub node_id: &'a str,
    pub actor: &'a ActorRef,
    /// 上层取消请求；invoker 应在自己的检查点上观察。
    pub cancel: &'a CancelToken,
    /// 绝对期限（Unix 毫秒）：节点 timeout 与运行级 deadline 的较小者。
    pub deadline_ms: Option<u64>,
    /// 本 crate 的当前时钟读数，便于 invoker 免于重复取时。
    pub now_ms: u64,
    pub parent_invocation_id: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
}

/// 能力调用接缝。
///
/// 实现者负责把 (capability, major, input) 变成一次真实调用：Kernel 的 invoke、
/// 跨设备 remote 调用、或者测试用的假实现。引擎只关心 JSON 输入输出与错误分类。
pub trait CapabilityInvoker {
    fn invoke_capability(
        &self,
        ctx: &InvokeContext<'_>,
        capability: &str,
        major: u32,
        input: &JsonValue,
    ) -> Result<InvokeOutcome, InvokeError>;
}

// ---------------------------------------------------------------------------
// 人工确认
// ---------------------------------------------------------------------------

/// 审批实例 id：`<run_id>/<node_id>`。
///
/// 一次运行里一个 Approval 节点只执行一次，所以它就是"这一张审批卡"的稳定关联 id：
/// `approval.requested` 与 `approval.decided`（以及 `ApprovalRequest::approval_id`）用同一个值。
/// 逐卡批准 / 审计对账都按它关联。
pub fn approval_id_for(run_id: &str, node_id: &str) -> String {
    format!("{run_id}/{node_id}")
}

/// 审批卡可展示的一条输入摘要（**不含原文**）。
///
/// 只说「哪个被门禁节点、哪个输入端口、什么类型、从哪来、值摘要」：真实值只以
/// `digest`（KCJ 规范化后的 sha256）与**结构描述**出现（如 `resourceRef · image/png · 20480 bytes`）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApprovalInputSummary {
    /// 被门禁节点 id。
    pub node: String,
    /// 该节点的输入端口名。
    pub port: String,
    /// 值的类型名（`string` / `resourceRef` / `record` …）；未求出时是声明的端口类型。
    pub type_name: String,
    /// 值来自哪里：`literal` / `input.<name>` / `<node>.<port>` / `var.<name>` / `template`。
    pub source: String,
    /// 审批时该值是否已经求出（false = 来源节点还没成功，卡片只能显示引用）。
    pub resolved: bool,
    /// 规范化 JSON 的 sha256（`sha256:…`）；未求出为 None。
    pub digest: Option<String>,
    /// 人读的结构描述（**绝不复制原文**）：类型 + 长度 / 字段名 / 资源元数据。
    pub description: String,
}

impl ApprovalInputSummary {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("node", self.node.clone())
            .str("port", self.port.clone())
            .str("type", self.type_name.clone())
            .str("source", self.source.clone())
            .bool("resolved", self.resolved)
            .opt_str("digest", self.digest.clone())
            .str("description", self.description.clone())
            .build()
    }
}

/// 输入里出现的资源引用摘要（ResourceRef 的定位与版本字段，不含内容）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApprovalResourceSummary {
    pub node: String,
    pub port: String,
    pub file_id: Option<String>,
    pub media_type: Option<String>,
    pub size: Option<String>,
    pub revision: Option<String>,
    /// 资源自身的摘要（ResourceRef.digest），不是值的 JSON 摘要。
    pub digest: Option<String>,
}

impl ApprovalResourceSummary {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("node", self.node.clone())
            .str("port", self.port.clone())
            .opt_str("fileId", self.file_id.clone())
            .opt_str("mediaType", self.media_type.clone())
            .opt_str("size", self.size.clone())
            .opt_str("revision", self.revision.clone())
            .opt_str("digest", self.digest.clone())
            .build()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApprovalRequest {
    /// 本次审批实例的稳定 id（`approval_id_for(run_id, node_id)`）；
    /// `approval.requested` 与 `approval.decided` 都带它，便于逐卡批准。
    pub approval_id: String,
    pub run_id: String,
    pub trace_id: String,
    pub node_id: String,
    pub prompt: String,
    pub capability: Option<String>,
    pub permissions: Vec<String>,
    pub effects: Vec<String>,
    /// 被这张审批卡门禁的节点（沿图可达的 effectful / 契约要求审批节点，按图序）。
    pub gates: Vec<String>,
    /// 被门禁节点的输入摘要（只含类型、来源、摘要与结构描述，不含原文）。
    pub inputs: Vec<ApprovalInputSummary>,
    /// 输入里提取出的资源引用摘要。
    pub resources: Vec<ApprovalResourceSummary>,
    /// 这包材料的整体摘要（`sha256:…`）；没有门禁目标时为 None。
    pub material_digest: Option<String>,
}

impl ApprovalRequest {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("approvalId", self.approval_id.clone())
            .str("runId", self.run_id.clone())
            .str("traceId", self.trace_id.clone())
            .str("nodeId", self.node_id.clone())
            .str("prompt", self.prompt.clone())
            .opt_str("capability", self.capability.clone())
            .value("permissions", string_array(&self.permissions))
            .value("effects", string_array(&self.effects))
            .value("gates", string_array(&self.gates))
            .value(
                "inputs",
                JsonValue::Array(self.inputs.iter().map(|input| input.to_json()).collect()),
            )
            .value(
                "resources",
                JsonValue::Array(
                    self.resources
                        .iter()
                        .map(|resource| resource.to_json())
                        .collect(),
                ),
            )
            .opt_str("materialDigest", self.material_digest.clone())
            .build()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approved,
    Denied,
}

/// 审批结论的审计信息：谁放行的、放行范围多大、因为什么。
///
/// workflow 引擎只负责把它写进 Trace（approval.decided），不解释 scope 的语义；
/// once / session / always 的落地（以及"绝不由图引擎偷偷升级"）归 Agent Runtime。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalReport {
    /// 这次结论属于哪一张审批卡（= `ApprovalRequest::approval_id`）。
    ///
    /// broker 自己不必填：引擎在收到 report 后写入同一个 id，所以 `approval.decided`
    /// 的 detail 里一定有 `approvalId`，可与 `approval.requested` / 卡片逐一对上。
    pub approval_id: Option<String>,
    pub decision: ApprovalDecision,
    /// once / session / always；None 表示由宿主决定或未声明。
    pub scope: Option<String>,
    /// true 表示自动放行（对应 AutonomyLevel::ModelDecides），需要审计理由。
    pub automatic: bool,
    pub reason: Option<String>,
}

impl ApprovalReport {
    pub fn new(decision: ApprovalDecision) -> Self {
        ApprovalReport {
            approval_id: None,
            decision,
            scope: None,
            automatic: false,
            reason: None,
        }
    }

    pub fn with_approval_id(mut self, approval_id: impl Into<String>) -> Self {
        self.approval_id = Some(approval_id.into());
        self
    }

    pub fn with_scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    pub fn with_automatic(mut self, automatic: bool) -> Self {
        self.automatic = automatic;
        self
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    pub fn is_approved(&self) -> bool {
        self.decision == ApprovalDecision::Approved
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .bool("approved", self.is_approved())
            .str(
                "decision",
                if self.is_approved() {
                    "approved"
                } else {
                    "denied"
                },
            )
            .opt_str("scope", self.scope.clone())
            .bool("automatic", self.automatic)
            .opt_str("reason", self.reason.clone())
            .opt_str("approvalId", self.approval_id.clone())
            .build()
    }
}

pub trait ApprovalBroker {
    /// 必须实现：给出结论。
    fn decide(&self, request: &ApprovalRequest, ctx: &InvokeContext<'_>) -> ApprovalDecision;

    /// 可选覆盖：给出结论的审计信息。默认不声明 scope、非自动、无理由。
    fn report(
        &self,
        _request: &ApprovalRequest,
        _ctx: &InvokeContext<'_>,
        decision: ApprovalDecision,
    ) -> ApprovalReport {
        ApprovalReport::new(decision)
    }
}

/// 默认：拒绝一切人工确认节点。没有接入审批界面时不得静默通过。
#[derive(Debug, Clone, Copy, Default)]
pub struct DenyAllBroker;

impl ApprovalBroker for DenyAllBroker {
    fn decide(&self, _request: &ApprovalRequest, _ctx: &InvokeContext<'_>) -> ApprovalDecision {
        ApprovalDecision::Denied
    }
}

/// 无条件批准：**仅测试/演示用**。
///
/// 默认构建里不存在（`#[cfg(any(test, feature = "test-support"))]`），避免集成方误用它
/// 静默放行副作用；真实审批必须由 `ApprovalBroker` 的实现（Agent Runtime / Node）提供。
/// 「已经由外部确认过」的路径请显式实现 broker，而不是打开这个开关。
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Copy, Default)]
pub struct AllowAllBroker;

#[cfg(any(test, feature = "test-support"))]
impl ApprovalBroker for AllowAllBroker {
    fn decide(&self, _request: &ApprovalRequest, _ctx: &InvokeContext<'_>) -> ApprovalDecision {
        ApprovalDecision::Approved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_token_is_shared_and_idempotent() {
        let token = CancelToken::new();
        let clone = token.clone();
        assert!(!clone.is_cancelled());
        assert!(token.cancel());
        assert!(clone.is_cancelled());
        assert!(!token.cancel());
    }

    #[test]
    fn budget_zero_means_unlimited() {
        let budget = Budget::unlimited();
        assert_eq!(budget.max_nodes, 0);
        assert_eq!(Budget::from_json(&budget.to_json()).unwrap(), budget);
    }

    #[test]
    fn static_catalog_resolves_by_key() {
        let request = PortType::record(vec![crate::types::RecordField::optional(
            "includeProcess",
            PortType::bool_(),
        )])
        .expect("valid request");
        let signature = CapabilitySignature::new("kitx.system.info", 1, request, PortType::json());
        let catalog = StaticCatalog::new().with(signature);
        assert!(catalog.resolve("kitx.system.info", 1).is_some());
        assert!(catalog.resolve("kitx.system.info", 2).is_none());
    }

    #[test]
    fn allow_all_broker_is_test_only_and_keeps_its_semantics() {
        // 该类型只在 test / feature = test-support 下编译（默认构建不可见）。
        let broker = AllowAllBroker;
        let actor = ActorRef::local_user("tester");
        let cancel = CancelToken::new();
        let request = ApprovalRequest {
            run_id: "run".to_string(),
            trace_id: "trace".to_string(),
            node_id: "node".to_string(),
            prompt: "确认？".to_string(),
            capability: None,
            permissions: Vec::new(),
            effects: Vec::new(),
            ..Default::default()
        };
        let context = InvokeContext {
            run_id: "run",
            trace_id: "trace",
            node_id: "node",
            actor: &actor,
            cancel: &cancel,
            deadline_ms: None,
            now_ms: 0,
            parent_invocation_id: None,
            idempotency_key: None,
        };
        assert_eq!(
            broker.decide(&request, &context),
            ApprovalDecision::Approved
        );
        assert_eq!(
            broker.report(&request, &context, ApprovalDecision::Approved),
            ApprovalReport::new(ApprovalDecision::Approved)
        );
    }

    #[test]
    fn approval_request_json_carries_id_and_material() {
        let request = ApprovalRequest {
            approval_id: approval_id_for("run-7", "approve"),
            run_id: "run-7".to_string(),
            trace_id: "trace-7".to_string(),
            node_id: "approve".to_string(),
            prompt: "允许设为壁纸？".to_string(),
            capability: Some("kitx.desktop.set-wallpaper@1".to_string()),
            permissions: vec!["desktop.wallpaper".to_string()],
            effects: vec!["writes".to_string()],
            gates: vec!["wallpaper".to_string()],
            inputs: vec![ApprovalInputSummary {
                node: "wallpaper".to_string(),
                port: "image".to_string(),
                type_name: "resourceRef".to_string(),
                source: "style.image".to_string(),
                resolved: true,
                digest: Some("sha256:abc".to_string()),
                description: "resourceRef · image/png · 20480 bytes".to_string(),
            }],
            resources: vec![ApprovalResourceSummary {
                node: "wallpaper".to_string(),
                port: "image".to_string(),
                file_id: Some("file-1".to_string()),
                media_type: Some("image/png".to_string()),
                size: Some("20480".to_string()),
                revision: Some("1".to_string()),
                digest: Some("sha256:def".to_string()),
            }],
            material_digest: Some("sha256:material".to_string()),
        };
        let json = request.to_json();
        assert_eq!(
            json.lookup("approvalId").and_then(|value| value.as_str()),
            Some("run-7/approve")
        );
        assert_eq!(
            json.lookup("gates")
                .and_then(|value| value.as_array())
                .map(|items| items.len()),
            Some(1)
        );
        let first_input = json
            .lookup("inputs")
            .and_then(|value| value.as_array())
            .and_then(|items| items.first())
            .expect("inputs[0]");
        assert_eq!(
            first_input
                .lookup("digest")
                .and_then(|value| value.as_str()),
            Some("sha256:abc")
        );
        assert_eq!(
            json.lookup("materialDigest")
                .and_then(|value| value.as_str()),
            Some("sha256:material")
        );
        // 默认值也是这个形状（空材料不报错）。
        let empty = ApprovalRequest::default();
        assert_eq!(
            empty
                .to_json()
                .lookup("approvalId")
                .and_then(|value| value.as_str()),
            Some("")
        );
    }

    #[test]
    fn invoke_error_retry_policy() {
        assert!(InvokeError::failed("execution_failed", "boom").retryable());
        assert!(!InvokeError::denied("no").retryable());
        assert!(!InvokeError::Cancelled.retryable());
    }
}
