//! M4 Node 接线：kitx_agent_runtime -> 真实 Kernel / capability-index / model gateway。
//!
//! 这一层只做薄适配，不复制 Agent 的自主性/预算/审批语义：
//! - NodeCapabilityIndex：kitx_capability_index -> Agent 的 CapabilityIndex/Card/Schema；
//! - KernelToolInvoker：Agent 的 ToolInvoker -> Kernel::invoke（真实治理授权、绑定、错误）；
//! - ScriptedGatewayModel：Agent 的 ModelClient -> kitx_model_gateway；后端是
//!   DeterministicMockBackend 的 scripted 决定（JSON 文本），明确 simulated，不是真实 LLM；
//! - NodeHostBridge：安装/Grant 特权动作暂不开放，均拒绝（Host 由宿主持有）；
//! - NodeBaselineGuard：最小放行（签名/吊销/平台/权限清单检查仍未接，记录为剩余）。
//!
//! CLI `kitx agent run` 是这些适配器的第一个消费方。它只在 AgentRuntime 返回
//! AwaitingApproval 时以 ApprovalResolution 作答：列在 --approve-action 的 ActionClass
//! 批准 once，其余默认 Denied。Kernel 授权始终由真实 GovernanceAuthorizer 判定。

use std::sync::Arc;

pub use kitx_agent_runtime::{ActionClass, AutonomyLevel, AutonomyPolicy, RunLimits};
use kitx_agent_runtime::{
    ActionRequest, AgentError, AgentErrorCode, AgentResult, AgentRuntime, AgentRuntimeConfig,
    ApprovalResolution, BaselineGuard, BaselineReport, CapabilityCard as AgentCapabilityCard,
    CapabilityGap, CapabilityIndex as AgentCapabilityIndex,
    CapabilityQuery as AgentCapabilityQuery, CapabilityRef as AgentCapabilityRef,
    CapabilitySchema as AgentCapabilitySchema, Goal, GrantOutcome, GrantRequest, HostBridge,
    InstallOutcome, InstallRequest, ModelClient, ModelDecision, ModelLocation,
    ModelRequest as AgentModelRequest, ModelTurn, ModelUsage, RunOutcome, RunStatus, ToolBinding,
    ToolCall, ToolFailure, ToolInvoker, ToolOutcome, ToolStatus,
};
use kitx_capability_index::{CapabilityKey, ContractRecord};
use kitx_kernel::{Kernel, Principal};
use kitx_model_gateway::{
    CallControl, DeterministicMockBackend, Message, ModelDescriptor, ModelGateway, ModelLocality,
    ModelOutput, ModelRef, ModelRequest as GatewayModelRequest, ModelTarget, PrivacyClass, Usage,
};
use kitx_standard::json::{parse_json, to_json_string, JsonValue};

use crate::wire;

/// 确定性 scripted 模型（simulated）的身份常量。它们不是任何真实 LLM 的名字。
pub const SIMULATED_MODEL_ID: &str = "kitx.agent.scripted-decision.mock";
pub const SIMULATED_PROVIDER_ID: &str = "kitx.agent.scripted-decisions";
pub const SIMULATED_GATEWAY_ID: &str = "kitx.agent.scripted-gateway";
pub const SIMULATED_FAMILY: &str = "kitx-scripted";

const SCRIPT_SYSTEM_PROMPT: &str = concat!(
    "你是 KitX 的脚本化测试模型适配器（simulated，不是真模型）。",
    "只输出一个 JSON 对象作为 ModelDecision：",
    "search_capabilities / call_tool / report_gap / ask_user / finish。",
    "不要输出任何解释性前后缀。"
);

// ---------------------------------------------------------------------------
// CapabilityIndex：kitx-capability-index -> Agent traits
// ---------------------------------------------------------------------------

/// 把 capability-index 的卡片映射成 Agent Runtime 的 CapabilityCard。
fn agent_card(card: &kitx_capability_index::CapabilityCard) -> Option<AgentCapabilityCard> {
    let key = CapabilityKey::parse(&card.capability_id)?;
    let mut permissions: Vec<String> = Vec::new();
    for permission in &card.permissions {
        if !permission.scope.is_empty() && !permissions.contains(&permission.scope) {
            permissions.push(permission.scope.clone());
        }
    }
    Some(AgentCapabilityCard {
        capability: AgentCapabilityRef::new(key.capability, key.major),
        summary: card.summary.clone(),
        tags: card.tags.clone(),
        effects: vec![card.effects.as_str().to_string()],
        permissions,
        available: card.available,
        provider: card.providers.first().cloned(),
        node: card.available_devices.first().cloned(),
        requires_approval: card.approval == kitx_kernel::Approval::Required,
    })
}

/// capability-index 的只读快照；每次 agent run 从当前 Kernel 契约 + catalogue 构建。
pub struct NodeCapabilityIndex {
    index: kitx_capability_index::CapabilityIndex,
    include_test_only: bool,
}

impl NodeCapabilityIndex {
    pub fn new(kernel: &Kernel, include_test_only: bool) -> Result<Self, String> {
        Ok(Self {
            index: crate::workflow::capability_index(kernel)?,
            include_test_only,
        })
    }

    fn record_schema(
        &self,
        capability: &AgentCapabilityRef,
        record: &ContractRecord,
    ) -> AgentCapabilitySchema {
        let mut permissions: Vec<String> = Vec::new();
        for permission in &record.permissions {
            if !permission.scope.is_empty() && !permissions.contains(&permission.scope) {
                permissions.push(permission.scope.clone());
            }
        }
        let mut schema = AgentCapabilitySchema::new(
            capability.clone(),
            record.semantics.effects,
            record.schema.input_schema.clone(),
            record.schema.output_schema.clone(),
        )
        .with_requires_approval(record.requires_approval())
        .with_permissions(permissions)
        .with_cancellable(record.semantics.cancellation.is_cancellable());
        // 可用 offer 的 deviceId/provider 是行动卡片展示用的观察事实（不是授权）。
        let key = CapabilityKey::new(capability.id.clone(), capability.major);
        let offers = self.index.offers_for(&key);
        let chosen = offers
            .iter()
            .find(|offer| offer.available && offer.contract_digest == record.digest)
            .or_else(|| {
                offers
                    .iter()
                    .find(|offer| offer.contract_digest == record.digest)
            });
        if let Some(offer) = chosen {
            schema = schema.with_node(offer.device_id.clone());
            if let Some(provider) = &offer.provider_id {
                schema = schema.with_provider(match &offer.provider_version {
                    Some(version) => format!("{provider}@{version}"),
                    None => provider.clone(),
                });
            }
        }
        schema
    }
}

impl AgentCapabilityIndex for NodeCapabilityIndex {
    fn search(&mut self, query: &AgentCapabilityQuery) -> AgentResult<Vec<AgentCapabilityCard>> {
        let mut index_query = kitx_capability_index::CapabilityQuery::new(query.text.clone())
            .with_limit(query.limit)
            // 不可用契约也要露出一张 available=false 的卡，Agent 才能指出能力缺口。
            .with_include_unavailable(true);
        if self.include_test_only {
            index_query = index_query.with_include_test_only(true);
        }
        let result = self.index.search_capabilities(&index_query);
        Ok(result
            .matches
            .iter()
            .filter_map(|hit| agent_card(&hit.card))
            .collect())
    }

    fn describe(
        &mut self,
        capability: &AgentCapabilityRef,
    ) -> AgentResult<Option<AgentCapabilitySchema>> {
        let key = CapabilityKey::new(capability.id.clone(), capability.major);
        let Some(record) = self.index.get_contract(&key).cloned() else {
            return Ok(None);
        };
        Ok(Some(self.record_schema(capability, &record)))
    }
}

// ---------------------------------------------------------------------------
// ToolInvoker：Kernel::invoke
// ---------------------------------------------------------------------------

/// 把 Agent 的 ToolCall 翻译成 Kernel 的 InvocationRequest。
///
/// principal 是 Agent Runtime 的 Goal.principal（agent_session + onBehalfOf 用户）；
/// 授权仍由真实 GovernanceAuthorizer 按该主体和 Grant 判定，绝不旁路。
pub struct KernelToolInvoker {
    // AgentRuntimeConfig 的 Box<dyn ToolInvoker> 是 'static；这里持有 Arc<Kernel>，
    // 与其他 Node 适配器一样共享同一个真实 Kernel，而不是借用 run_agent 的栈引用。
    kernel: Arc<Kernel>,
    principal: Principal,
    trace_id: String,
    request_seq: u64,
}

impl KernelToolInvoker {
    pub fn new(kernel: Arc<Kernel>, principal: Principal, trace_id: impl Into<String>) -> Self {
        Self {
            kernel,
            principal,
            trace_id: trace_id.into(),
            request_seq: 0,
        }
    }
}

impl ToolInvoker for KernelToolInvoker {
    fn invoke(&mut self, call: &ToolCall) -> AgentResult<ToolOutcome> {
        self.request_seq = self.request_seq.saturating_add(1);
        let request_id = format!("agent-{}-{}", self.trace_id, self.request_seq);
        let mut request = kitx_kernel::InvocationRequest::new(
            request_id,
            call.capability.id.clone(),
            call.capability.major,
            call.input.clone(),
            self.principal.clone(),
        )
        .with_trace_id(self.trace_id.clone())
        .with_budget(call.budget);
        if let Some(timeout_ms) = call.timeout_ms {
            request = request.with_timeout_ms(timeout_ms);
        }
        if let Some(key) = &call.idempotency_key {
            request = request.with_idempotency_key(key.clone());
        }
        let control = kitx_kernel::CallControl::new();
        let result = self.kernel.invoke(request, &control);
        let duration_ms = result.timing.duration_ms;
        let binding = ToolBinding::from_kernel(&result.binding);
        let evidence = binding.location_evidence();
        if result.is_success() {
            let output = result.output.clone().unwrap_or(JsonValue::Null);
            Ok(ToolOutcome::succeeded(
                result.invocation_id.clone(),
                output,
                Some(binding),
                duration_ms,
            )
            .with_evidence(evidence))
        } else {
            let status = match result.status {
                kitx_kernel::InvocationStatus::Cancelled => ToolStatus::Cancelled,
                kitx_kernel::InvocationStatus::TimedOut => ToolStatus::TimedOut,
                kitx_kernel::InvocationStatus::Unknown => ToolStatus::Unknown,
                _ => ToolStatus::Failed,
            };
            let failure = result
                .error
                .as_ref()
                .map(ToolFailure::from_error_object)
                .unwrap_or_else(|| {
                    ToolFailure::new(
                        "execution_failed",
                        format!("Kernel 调用未成功（status={}）", result.status.as_str()),
                    )
                });
            let mut outcome =
                ToolOutcome::failed(result.invocation_id.clone(), status, failure, duration_ms);
            outcome.binding = Some(binding);
            outcome.evidence = Some(evidence);
            Ok(outcome)
        }
    }
}

// ---------------------------------------------------------------------------
// ModelClient：Agent ModelClient -> kitx-model-gateway（simulated scripted）
// ---------------------------------------------------------------------------

fn required_str<'a>(value: &'a JsonValue, field: &str) -> Result<&'a str, String> {
    value
        .lookup(field)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("scripted decision 缺少字符串字段 {field}"))
}

fn optional_str(value: &JsonValue, field: &str) -> String {
    value
        .lookup(field)
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string()
}

/// 解析脚本里的一条 ModelDecision JSON（与 ModelDecision::to_json 同形的子集）。
pub fn parse_scripted_decision(value: &JsonValue) -> Result<ModelDecision, String> {
    let kind = required_str(value, "kind")?;
    match kind {
        "search_capabilities" => Ok(ModelDecision::SearchCapabilities {
            query: required_str(value, "query")?.to_string(),
            reason: optional_str(value, "reason"),
        }),
        "call_tool" => {
            let raw_major = value
                .lookup("major")
                .and_then(JsonValue::as_integer)
                .ok_or_else(|| "scripted call_tool 缺少整数 major".to_string())?;
            let major = u32::try_from(raw_major)
                .map_err(|_| format!("scripted call_tool major 超出范围：{raw_major}"))?;
            Ok(ModelDecision::CallTool {
                capability: required_str(value, "capability")?.to_string(),
                major,
                input: value.lookup("input").cloned().unwrap_or(JsonValue::Null),
                reason: optional_str(value, "reason"),
            })
        }
        "report_gap" => {
            let requirement = required_str(value, "requirement")?;
            let detail = required_str(value, "detail")?;
            Ok(ModelDecision::ReportGap {
                gap: CapabilityGap::new(requirement, detail),
                reason: optional_str(value, "reason"),
            })
        }
        "ask_user" => Ok(ModelDecision::AskUser {
            question: required_str(value, "question")?.to_string(),
        }),
        "finish" => Ok(ModelDecision::Finish {
            summary: required_str(value, "summary")?.to_string(),
            result: value.lookup("result").cloned().unwrap_or(JsonValue::Null),
        }),
        other => Err(format!(
            "scripted decision kind 不支持：{other}（可用 search_capabilities / call_tool / report_gap / ask_user / finish）"
        )),
    }
}

/// 默认确定性脚本：检索 -> 调内建只读 system.info -> finish。不是真实 LLM 的输出。
pub fn default_script() -> Vec<JsonValue> {
    vec![
        wire::object(vec![
            ("kind", wire::string("search_capabilities")),
            ("query", wire::string("system info 系统信息")),
            ("reason", wire::string("先检索有哪些可用系统信息能力")),
        ]),
        wire::object(vec![
            ("kind", wire::string("call_tool")),
            ("capability", wire::string("kitx.system.info")),
            ("major", wire::number(1)),
            (
                "input",
                wire::object(vec![("includeProcess", wire::boolean(true))]),
            ),
            ("reason", wire::string("调用内建只读能力读取本机系统信息")),
        ]),
        wire::object(vec![
            ("kind", wire::string("finish")),
            (
                "summary",
                wire::string("脚本化模型已完成本轮系统信息查询。"),
            ),
            (
                "result",
                wire::object(vec![
                    ("simulated", wire::boolean(true)),
                    (
                        "note",
                        wire::string("工具真实输出见 trace/tool_call_finished"),
                    ),
                ]),
            ),
        ]),
    ]
}

/// Agent 的 ModelClient：每个 respond 都经 kitx-model-gateway.invoke 取下一段脚本决定 TEXT。
struct ScriptedGatewayModel {
    gateway: ModelGateway,
    model_id: String,
    provider_id: String,
    trace_id: String,
}

impl ScriptedGatewayModel {
    fn new(node_id: &str, trace_id: &str, script: &[JsonValue]) -> Result<Self, String> {
        let mut gateway = ModelGateway::new(Arc::new(kitx_model_gateway::SystemClock));
        let descriptor = ModelDescriptor::new(
            SIMULATED_MODEL_ID,
            SIMULATED_PROVIDER_ID,
            ModelLocality::Local,
            Some(node_id),
            SIMULATED_FAMILY,
        )
        .with_gateway_id(SIMULATED_GATEWAY_ID)
        .with_input_modalities(vec![kitx_model_gateway::Modality::Text])
        .with_output_modalities(vec![kitx_model_gateway::Modality::Text])
        .with_context_window(32_768)
        .with_tools(false)
        .with_privacy(PrivacyClass::LocalOnly)
        .with_prompt_template("kitx.agent.scripted-decision", "1");
        gateway.register_model(descriptor).map_err(|error| {
            format!(
                "model gateway 注册 simulated 模型失败：{}: {}",
                error.code_str(),
                error.message()
            )
        })?;
        let backend = Arc::new(DeterministicMockBackend::new(SIMULATED_PROVIDER_ID));
        for decision in script {
            backend.enqueue_response(ModelOutput::text(
                to_json_string(decision),
                Usage::new(0, 0, 0),
            ));
        }
        gateway.register_backend(backend).map_err(|error| {
            format!(
                "model gateway 注册 simulated backend 失败：{}: {}",
                error.code_str(),
                error.message()
            )
        })?;
        Ok(Self {
            gateway,
            model_id: SIMULATED_MODEL_ID.to_string(),
            provider_id: SIMULATED_PROVIDER_ID.to_string(),
            trace_id: trace_id.to_string(),
        })
    }

    fn prompt_payload(request: &AgentModelRequest<'_>) -> JsonValue {
        wire::object(vec![
            (
                "purpose",
                JsonValue::String(request.purpose.as_str().to_string()),
            ),
            ("goal", request.goal.to_json()),
            ("requirements", request.requirements.to_json()),
            (
                "cards",
                JsonValue::Array(request.cards.iter().map(|card| card.to_json()).collect()),
            ),
            (
                "transcript",
                JsonValue::Array(
                    request
                        .transcript
                        .iter()
                        .map(|entry| entry.to_json())
                        .collect(),
                ),
            ),
            ("budget", request.budget.to_json()),
        ])
    }
}

impl ModelClient for ScriptedGatewayModel {
    fn respond(&mut self, request: AgentModelRequest<'_>) -> AgentResult<ModelTurn> {
        let payload = Self::prompt_payload(&request);
        let gateway_request = GatewayModelRequest::new(ModelTarget::Reference(
            ModelRef::new(self.model_id.clone()).with_provider_id(self.provider_id.clone()),
        ))
        .with_system(SCRIPT_SYSTEM_PROMPT)
        .with_message(Message::user(to_json_string(&payload)));
        let control = CallControl::new().with_trace_id(self.trace_id.clone());
        let response = self
            .gateway
            .invoke(&gateway_request, &control)
            .map_err(|error| {
                AgentError::model_failed(format!(
                    "model gateway {}: {}",
                    error.code_str(),
                    error.message()
                ))
            })?;
        let decision_value = parse_json(response.text_content().trim()).map_err(|error| {
            AgentError::model_failed(format!("scripted decision 不是 JSON：{error}"))
        })?;
        let decision = parse_scripted_decision(&decision_value)
            .map_err(|message| AgentError::model_failed(message))?;
        let gateway_id = response
            .binding
            .gateway_id()
            .unwrap_or(SIMULATED_GATEWAY_ID)
            .to_string();
        let node = response.binding.device_id().unwrap_or("local").to_string();
        let local = response.binding.locality() == ModelLocality::Local;
        let location = ModelLocation::new(
            gateway_id,
            node,
            response.binding.model_id().to_string(),
            local,
        );
        let usage = ModelUsage {
            input_tokens: response.usage.prompt_tokens,
            output_tokens: response.usage.completion_tokens,
            cost_units: response.usage.cost_micros,
        };
        Ok(ModelTurn::new(decision, location)
            .with_usage(usage)
            .with_evidence(response.location_evidence.clone()))
    }
}

// ---------------------------------------------------------------------------
// Host / Baseline（最小、受控）
// ---------------------------------------------------------------------------

/// 最小 HostBridge：安装与 Grant 签发在 kitx agent run 尚未开放，明确拒绝。
/// 这不是绕过：Agent 仍必须经 runtime 的审批门控才会到达这里，而这里不会签发任何 Grant。
#[derive(Clone, Copy, Debug, Default)]
pub struct NodeHostBridge;

impl HostBridge for NodeHostBridge {
    fn install_provider(&mut self, request: &InstallRequest) -> AgentResult<InstallOutcome> {
        Ok(InstallOutcome::not_installed(format!(
            "kitx agent run 未开放 Provider 安装（{}）：请显式使用 kitx packages install",
            request.provider_id
        )))
    }

    fn request_grant(&mut self, _request: &GrantRequest) -> AgentResult<GrantOutcome> {
        Err(AgentError::host_action_failed(
            "kitx agent run 不签发 Grant；测试身份 Grant 只由 CLI --identity 宿主预置，Agent 不能自授权",
        ))
    }
}

/// 最小 BaselineGuard：当前不读取签名/吊销/平台/权限清单事实，故只返回带注记的 clear。
/// 注记会进入 ActionRequest/审批卡；这是明确剩余，不是已经完成的安全基线。
#[derive(Clone, Copy, Debug, Default)]
pub struct NodeBaselineGuard;

impl BaselineGuard for NodeBaselineGuard {
    fn check(&self, _action: &ActionRequest) -> BaselineReport {
        let mut report = BaselineReport::clear();
        report
            .notes
            .push("Node 最小基线：签名/吊销/平台/权限清单校验尚未接入 agent 适配器".to_string());
        report
    }
}

// ---------------------------------------------------------------------------
// 高层入口：具名 AgentRuntime 装配 + 审批作答 + 输出 payload
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct AgentRunError {
    pub code: &'static str,
    pub message: String,
}

impl AgentRunError {
    fn invalid_argument(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_argument",
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            code: "internal",
            message: message.into(),
        }
    }
}

impl std::fmt::Display for AgentRunError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

/// `kitx agent run` 的输入。所有决定都显式给出：脚本化模型、策略、审批动作类别。
pub struct AgentRunOptions {
    pub goal: String,
    pub goal_id: String,
    pub trace_id: String,
    pub principal: Principal,
    /// 空 -> 内置 default_script()。每项是 ModelDecision 形状的 JSON。
    pub script: Vec<JsonValue>,
    /// 是否把 testOnly 场景 Provider 的能力也交给索引（应只随 --with-scenario-providers 设 true）。
    pub include_test_only: bool,
    /// 允许 CLI 在 AgentRuntime 明确 Ask 时回答 Approved{Once} 的 ActionClass 名。
    /// 不在列表里的审批卡默认回答 Denied。绝不绕过 AgentRuntime 的 gate。
    pub approve_actions: Vec<String>,
    pub policy: AutonomyPolicy,
    pub limits: RunLimits,
}

pub struct AgentRunReport {
    pub exit_code: i32,
    pub payload: JsonValue,
}

const DEFAULT_DENIED_REASON: &str =
    "kitx agent run 默认拒绝：未用 --approve-action <class> 显式批准这个动作类别";

fn agent_exit_code(outcome: &RunOutcome) -> i32 {
    match outcome.status {
        RunStatus::Completed => 0,
        RunStatus::BlockedByPolicy => 8,
        RunStatus::BudgetExhausted => 5,
        RunStatus::TimedOut => 7,
        RunStatus::Cancelled => 6,
        RunStatus::Failed => outcome
            .error
            .as_ref()
            .and_then(|error| {
                kitx_standard::error::exit_code_for(error.code.kernel_code().as_str())
            })
            .map(i32::from)
            .unwrap_or(70),
        RunStatus::AwaitingApproval | RunStatus::AwaitingUserInput => 70,
    }
}

fn simulated_model_json() -> JsonValue {
    wire::object(vec![
        ("simulated", JsonValue::Bool(true)),
        ("deterministic", JsonValue::Bool(true)),
        ("mode", wire::string("scripted-decisions")),
        ("providerId", wire::string(SIMULATED_PROVIDER_ID)),
        ("modelId", wire::string(SIMULATED_MODEL_ID)),
        ("gatewayId", wire::string(SIMULATED_GATEWAY_ID)),
        (
            "note",
            wire::string("确定性脚本经 kitx-model-gateway 调度；不是真实 LLM，也不做真实推理"),
        ),
    ])
}

/// 装配真实 Node 适配器并驱动一次 Agent 运行。
///
/// - 只由 AgentRuntime 的 AutonomyPolicy / gate 决定是否 Ask；本函数只在 AwaitingApproval 时作答。
/// - 所列 ActionClass -> Approved{Once}；否则 Denied。
/// - Kernel 授权仍由调用方的真实 GovernanceAuthorizer 判定（本函数不构造 Grant）。
pub fn run_agent(
    kernel: &Arc<Kernel>,
    options: AgentRunOptions,
) -> Result<AgentRunReport, AgentRunError> {
    for class in &options.approve_actions {
        if ActionClass::parse(class).is_none() {
            return Err(AgentRunError::invalid_argument(format!(
                "未知的 approve action class：{class}"
            )));
        }
    }
    let script = if options.script.is_empty() {
        default_script()
    } else {
        options.script.clone()
    };
    for entry in &script {
        parse_scripted_decision(entry).map_err(AgentRunError::invalid_argument)?;
    }
    let index = NodeCapabilityIndex::new(kernel, options.include_test_only)
        .map_err(AgentRunError::internal)?;
    let model = ScriptedGatewayModel::new(kernel.node_id(), &options.trace_id, &script)
        .map_err(AgentRunError::internal)?;
    let tools = KernelToolInvoker::new(
        Arc::clone(kernel),
        options.principal.clone(),
        options.trace_id.clone(),
    );
    let config = AgentRuntimeConfig::new(
        options.trace_id.clone(),
        Box::new(model),
        Box::new(index),
        Box::new(tools),
        Box::new(NodeBaselineGuard),
        Box::new(NodeHostBridge),
    )
    .with_policy(options.policy)
    .with_limits(options.limits);
    let mut runtime = AgentRuntime::new(config);
    let goal = Goal::new(
        options.goal_id.clone(),
        options.goal.clone(),
        options.principal.clone(),
    );
    let mut outcome = match runtime.start(goal) {
        Ok(outcome) => outcome,
        Err(error)
            if matches!(
                error.code,
                AgentErrorCode::InvalidGoal | AgentErrorCode::InvalidDecision
            ) =>
        {
            return Err(AgentRunError::invalid_argument(error.to_string()));
        }
        Err(error) => return Err(AgentRunError::internal(error.to_string())),
    };
    loop {
        match outcome.status {
            RunStatus::AwaitingApproval => {
                let card = outcome.approval.clone().ok_or_else(|| {
                    AgentRunError::internal("AwaitingApproval 结果缺少 approval 卡")
                })?;
                let approved = options
                    .approve_actions
                    .iter()
                    .any(|class| class == card.action.class.as_str());
                let resolution = if approved {
                    ApprovalResolution::approved_once()
                } else {
                    ApprovalResolution::denied(DEFAULT_DENIED_REASON)
                };
                outcome = runtime
                    .resolve_approval(&card.approval_id, resolution)
                    .map_err(|error| AgentRunError::internal(error.to_string()))?;
            }
            RunStatus::AwaitingUserInput => break,
            _ => break,
        }
    }
    let trace = runtime
        .trace()
        .to_sanitized_json()
        .map_err(|error| AgentRunError::internal(format!("agent trace 脱敏失败：{error:?}")))?;
    let exit_code = agent_exit_code(&outcome);
    let mut entries = match outcome.to_json() {
        JsonValue::Object(entries) => entries,
        _ => Vec::new(),
    };
    entries.push(("simulatedModel".to_string(), JsonValue::Bool(true)));
    entries.push(("model".to_string(), simulated_model_json()));
    entries.push(("trace".to_string(), trace));
    entries.push(("exitCode".to_string(), wire::number(exit_code as i64)));
    entries.push((
        "agentRuntimeVersion".to_string(),
        JsonValue::String(kitx_agent_runtime::AGENT_RUNTIME_VERSION.to_string()),
    ));
    Ok(AgentRunReport {
        exit_code,
        payload: JsonValue::Object(entries),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_script_parses_to_search_call_finish() {
        let script = default_script();
        let decisions: Vec<ModelDecision> = script
            .iter()
            .map(|entry| parse_scripted_decision(entry).expect("decision"))
            .collect();
        assert_eq!(decisions.len(), 3);
        assert!(matches!(
            decisions[0],
            ModelDecision::SearchCapabilities { .. }
        ));
        assert!(matches!(decisions[1], ModelDecision::CallTool { .. }));
        assert!(matches!(decisions[2], ModelDecision::Finish { .. }));
    }

    #[test]
    fn unknown_or_malformed_scripted_decisions_are_rejected() {
        let unknown = wire::object(vec![("kind", wire::string("teleport"))]);
        assert!(parse_scripted_decision(&unknown).is_err());
        let missing_major = wire::object(vec![
            ("kind", wire::string("call_tool")),
            ("capability", wire::string("kitx.system.info")),
        ]);
        assert!(parse_scripted_decision(&missing_major).is_err());
    }

    #[test]
    fn minimal_host_bridge_never_installs_or_grants() {
        let mut host = NodeHostBridge;
        let installation = host
            .install_provider(&InstallRequest::new("example.provider", "test"))
            .expect("install outcome");
        assert!(!installation.installed);
        let grant = GrantRequest::new(
            kitx_kernel::Principal::agent_session("as-test"),
            vec!["kitx.system.info@1".to_string()],
            "test",
        );
        assert!(host.request_grant(&grant).is_err());
    }

    #[test]
    fn baseline_reports_are_clear_with_a_residual_note() {
        let action = ActionRequest::new(ActionClass::ReadOnlyTool, "test");
        let report = NodeBaselineGuard.check(&action);
        assert!(report.is_clear());
        assert!(!report.notes.is_empty());
    }
}
