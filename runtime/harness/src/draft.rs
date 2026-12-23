//! Trace → WorkflowDraft（06 §6 / 08 §7.3）。
//!
//! 提取是**确定性**的：只读 Trace 与能力索引，不调用模型、不猜测能力。
//!
//! 规则（每条都能在 Trace 里找到证据）：
//! 1. 只保留成功的 capability span；Agent 对话 / 纯模型规划 span 丢掉，审批与安装不是工作流节点。
//! 2. 输入来源决定命运：`Upstream` → 连线；`UserChosen` → Workflow 输入；
//!    `UtteranceDerived` → 常量 + 审查项（说明来自用户原话）；`Constant`/`Environment` → 常量。
//! 3. `traits.selection` 的能力（如「取最新照片」）若其输出被后续步骤消费，
//!    提炼成 **Workflow 输入 + select if_false 分支**（对齐 `NodeKind::Select`）。
//! 4. 敏感与不确定性显式标注：读个人数据、模型推理（非确定性）、写副作用。
//! 5. 路径类文本与个人数据值脱敏；资源只保留内容摘要（不含原值）。
//! 6. 类型检查按引脚契约做；发现缺失/不一致写成 blocking 诊断，**不允许**带着它确认。

use std::collections::HashMap;
use std::fmt;

use crate::capability::{BindingInfo, BindingPolicy, CapabilityCard, DeviceRole, PinSpec};
use crate::json::Json;
use crate::model::ModelPlacement;
use crate::trace::{InputSource, Span, SpanKind, SpanStatus, Trace};
use crate::traits::{
    ApprovalClaims, CapabilityIndex, ConfirmationAuthority, ConfirmationCredential,
    ConfirmationRejection,
};
use crate::value::{looks_like_path, types_compatible, Value};
use crate::workflow::{Workflow, WorkflowNode, WorkflowParam};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractionOptions {
    /// 读取个人数据的步骤，其文本参数脱敏。
    pub redact_personal: bool,
    /// 路径类文本脱敏（本机绝对路径、kitx-fs URI）。
    pub redact_paths: bool,
    /// 草稿节点上限；超过即截断并给 blocking 诊断。
    pub max_nodes: usize,
    /// 失败/取消的调用是否进入草稿（默认不进）。
    pub keep_failed_spans: bool,
}

impl Default for ExtractionOptions {
    fn default() -> Self {
        Self {
            redact_personal: true,
            redact_paths: true,
            max_nodes: 16,
            keep_failed_spans: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtractionStats {
    pub total_spans: usize,
    pub capability_spans: usize,
    pub kept_nodes: usize,
    pub dropped_chat_spans: usize,
    pub dropped_failed_spans: usize,
    pub dropped_other_spans: usize,
    pub redactions: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeRole {
    /// 普通步骤。
    Step,
    /// 选择节点（对齐 `kitx_workflow` 的 `NodeKind::Select`）：
    /// `condition = IsProvided(input)`；`if_true = 该输入`；`if_false = 本节点输出`。
    /// 导出到引擎 IR 时展开为四件套：`compare(is_provided)` → `branch` → 能力节点
    /// `when=gate.else` → `select(condition=gate.then)`。
    Select { input: String },
}

impl NodeRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            NodeRole::Step => "step",
            NodeRole::Select { .. } => "select",
        }
    }
}

/// 节点条件守卫（对齐 `kitx_workflow::Node.when_`）：只有求值为 true 才执行。
///
/// `SelectElse { select_node }` 表示「仅当该 Select 的 `else` 分支成立（IsProvided=false）时执行」；
/// 这正是导出到引擎的 `gallery.when = gate.else`。`SelectThen` 对应 `gate.then`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeGuard {
    SelectElse { select_node: String },
    SelectThen { select_node: String },
}

impl NodeGuard {
    pub fn select_node(&self) -> &str {
        match self {
            NodeGuard::SelectElse { select_node } => select_node,
            NodeGuard::SelectThen { select_node } => select_node,
        }
    }

    /// Select 的分支端口：`then` / `else`。
    pub fn branch(&self) -> &'static str {
        match self {
            NodeGuard::SelectElse { .. } => "else",
            NodeGuard::SelectThen { .. } => "then",
        }
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("selectNode", Json::str(self.select_node().to_string())),
            ("branch", Json::str(self.branch())),
        ])
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeFlags {
    pub reads_personal_data: bool,
    pub nondeterministic: bool,
    pub writes_side_effects: bool,
    pub uses_model: bool,
    pub requires_approval: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DraftParam {
    pub name: String,
    pub value: Value,
    /// 来自用户原话（例如「水彩画」→ style=watercolor），确认后固化为常量。
    pub derived_from_utterance: bool,
    pub redacted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WiringSource {
    Input(String),
    Node { node_id: String, field: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeWiring {
    pub field: String,
    pub source: WiringSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceHint {
    pub device_id: String,
    pub label: String,
    pub role: DeviceRole,
    pub model: Option<ModelPlacement>,
}

impl DeviceHint {
    pub fn describe(&self) -> String {
        match &self.model {
            Some(model) => format!(
                "{}（{}，模型 {}）",
                self.label,
                self.role.as_str(),
                model.describe()
            ),
            None => format!("{}（{}）", self.label, self.role.as_str()),
        }
    }

    pub fn to_json(&self) -> Json {
        let mut obj = Json::obj(vec![
            ("deviceId", Json::str(self.device_id.clone())),
            ("label", Json::str(self.label.clone())),
            ("role", Json::str(self.role.as_str())),
        ]);
        if let Some(model) = &self.model {
            obj = obj.put("model", model.to_json());
        }
        obj
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Redaction {
    pub field: String,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DraftNode {
    pub node_id: String,
    pub span_id: String,
    pub capability: String,
    pub major: u32,
    pub revision: String,
    pub title: String,
    pub role: NodeRole,
    /// 条件执行守卫；`NodeRole::Select` 的缺省取数节点必须有 `SelectElse`，否则校验阻塞。
    pub guard: Option<NodeGuard>,
    pub params: Vec<DraftParam>,
    pub wiring: Vec<NodeWiring>,
    pub outputs: Vec<PinSpec>,
    pub permissions: Vec<String>,
    pub effects: Vec<String>,
    /// 契约声明为「取一个值」（`traits.selection`）：可提炼成 Workflow 输入。
    pub selection: bool,
    pub flags: NodeFlags,
    pub device: Option<DeviceHint>,
    /// Trace 里观察到的实际绑定；确认时锁进 Workflow。
    pub binding: Option<BindingInfo>,
    pub redactions: Vec<Redaction>,
    pub notes: Vec<String>,
}

impl DraftNode {
    pub fn id(&self) -> String {
        format!("{}@{}（{}）", self.capability, self.major, self.node_id)
    }

    pub fn to_json(&self) -> Json {
        let mut obj = Json::obj(vec![
            ("nodeId", Json::str(self.node_id.clone())),
            ("spanId", Json::str(self.span_id.clone())),
            ("capability", Json::str(self.capability.clone())),
            ("major", Json::int(i64::from(self.major))),
            ("revision", Json::str(self.revision.clone())),
            ("title", Json::str(self.title.clone())),
            ("role", Json::str(self.role.as_str())),
            (
                "params",
                Json::object(
                    self.params
                        .iter()
                        .map(|param| {
                            (
                                param.name.clone(),
                                Json::obj(vec![
                                    ("value", param.value.to_json()),
                                    (
                                        "derivedFromUtterance",
                                        Json::bool(param.derived_from_utterance),
                                    ),
                                    ("redacted", Json::bool(param.redacted)),
                                ]),
                            )
                        })
                        .collect(),
                ),
            ),
            (
                "wiring",
                Json::arr(
                    self.wiring
                        .iter()
                        .map(|wiring| {
                            let source = match &wiring.source {
                                WiringSource::Input(name) => {
                                    Json::obj(vec![("input", Json::str(name.clone()))])
                                }
                                WiringSource::Node { node_id, field } => Json::obj(vec![
                                    ("node", Json::str(node_id.clone())),
                                    ("field", Json::str(field.clone())),
                                ]),
                            };
                            Json::obj(vec![
                                ("field", Json::str(wiring.field.clone())),
                                ("source", source),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "outputs",
                Json::arr(self.outputs.iter().map(PinSpec::to_json).collect()),
            ),
            (
                "permissions",
                Json::arr(
                    self.permissions
                        .iter()
                        .map(|p| Json::str(p.clone()))
                        .collect(),
                ),
            ),
            (
                "effects",
                Json::arr(self.effects.iter().map(|e| Json::str(e.clone())).collect()),
            ),
            (
                "flags",
                Json::obj(vec![
                    (
                        "readsPersonalData",
                        Json::bool(self.flags.reads_personal_data),
                    ),
                    ("nondeterministic", Json::bool(self.flags.nondeterministic)),
                    (
                        "writesSideEffects",
                        Json::bool(self.flags.writes_side_effects),
                    ),
                    ("usesModel", Json::bool(self.flags.uses_model)),
                    ("requiresApproval", Json::bool(self.flags.requires_approval)),
                ]),
            ),
        ]);
        if let Some(device) = &self.device {
            obj = obj.put("device", device.to_json());
        }
        if let Some(binding) = &self.binding {
            obj = obj.put("binding", binding.to_json());
        }
        if let NodeRole::Select { input } = &self.role {
            obj = obj.put("selectFor", Json::str(input.clone()));
        }
        if let Some(guard) = &self.guard {
            obj = obj.put("guard", guard.to_json());
        }
        obj
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftEdge {
    pub from_node: String,
    pub from_field: String,
    pub to_node: String,
    pub to_field: String,
    pub ty: String,
}

impl DraftEdge {
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            (
                "from",
                Json::str(format!("{}.{}", self.from_node, self.from_field)),
            ),
            (
                "to",
                Json::str(format!("{}.{}", self.to_node, self.to_field)),
            ),
            ("type", Json::str(self.ty.clone())),
        ])
    }
}

/// 输入默认来源：运行时可直接用一个选择器取当前值，也可由调用方显式给值。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selector {
    LatestMedia {
        device_role: DeviceRole,
        media_kind: String,
    },
    /// 没有默认来源：运行前必须提供（例如用户点名的一张图）。
    Explicit,
}

impl Selector {
    pub fn describe(&self) -> String {
        match self {
            Selector::LatestMedia {
                device_role,
                media_kind,
            } => format!("{}上最新的{media_kind}", device_role.as_str()),
            Selector::Explicit => "运行前指定".to_string(),
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            Selector::LatestMedia {
                device_role,
                media_kind,
            } => Json::obj(vec![
                ("kind", Json::str("latest-media")),
                ("deviceRole", Json::str(device_role.as_str())),
                ("mediaKind", Json::str(media_kind.clone())),
            ]),
            Selector::Explicit => Json::obj(vec![("kind", Json::str("explicit"))]),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sensitivity {
    None,
    /// 个人数据（照片、通讯录…）：进入草稿/复用前要用户明示。
    PersonalData,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowInput {
    pub name: String,
    pub ty: String,
    pub sensitivity: Sensitivity,
    pub default_selector: Selector,
    pub description: String,
    /// 若该输入由某个 select 节点的 if_false 分支产出，记下节点 id。
    pub produced_by: Option<String>,
}

impl WorkflowInput {
    pub fn to_json(&self) -> Json {
        let mut obj = Json::obj(vec![
            ("name", Json::str(self.name.clone())),
            ("type", Json::str(self.ty.clone())),
            (
                "sensitivity",
                Json::str(match self.sensitivity {
                    Sensitivity::None => "none",
                    Sensitivity::PersonalData => "personal-data",
                }),
            ),
            ("selector", self.default_selector.to_json()),
            ("description", Json::str(self.description.clone())),
        ]);
        if let Some(node_id) = &self.produced_by {
            obj = obj.put("producedBy", Json::str(node_id.clone()));
        }
        obj
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewSeverity {
    Info,
    Warning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewKind {
    SensitiveInput,
    NondeterministicStep,
    SideEffect,
    ModelLocation,
    Redacted,
    DerivedParameter,
    MissingSchema,
    CapturedEnvironment,
    /// 本次运行的该输入由调用方直接提供（选择器没有执行）。
    ProvidedInput,
}

impl ReviewKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewKind::SensitiveInput => "sensitive-input",
            ReviewKind::NondeterministicStep => "nondeterministic-step",
            ReviewKind::SideEffect => "side-effect",
            ReviewKind::ModelLocation => "model-location",
            ReviewKind::Redacted => "redacted",
            ReviewKind::DerivedParameter => "derived-parameter",
            ReviewKind::MissingSchema => "missing-schema",
            ReviewKind::CapturedEnvironment => "captured-environment",
            ReviewKind::ProvidedInput => "provided-input",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewItem {
    pub severity: ReviewSeverity,
    pub kind: ReviewKind,
    pub node_id: Option<String>,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticCode {
    EmptyDraft,
    TooManyNodes,
    TypeMismatch,
    UnknownCapability,
    MissingBinding,
    UnresolvedInput,
    /// `NodeRole::Select` 的缺省取数节点没有 `when` 守卫（对齐引擎的
    /// `select.unselected_branch_runs`）：显式输入时取数节点仍会执行。
    SelectMissingGuard,
    /// 守卫引用的 Select 节点不存在、不是 Select，或不是本节点的条件。
    SelectGuardInvalid,
    /// 参数是脱敏占位（`Value::Redacted`）：不能固化为字面量，必须重新提供或改成输入。
    UnresolvedRedacted,
}

impl DiagnosticCode {
    pub fn as_str(self) -> &'static str {
        match self {
            DiagnosticCode::EmptyDraft => "empty-draft",
            DiagnosticCode::TooManyNodes => "too-many-nodes",
            DiagnosticCode::TypeMismatch => "type-mismatch",
            DiagnosticCode::UnknownCapability => "unknown-capability",
            DiagnosticCode::MissingBinding => "missing-binding",
            DiagnosticCode::UnresolvedInput => "unresolved-input",
            DiagnosticCode::SelectMissingGuard => "select.unselected_branch_runs",
            DiagnosticCode::SelectGuardInvalid => "select.guard_invalid",
            DiagnosticCode::UnresolvedRedacted => "redacted-value",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: DiagnosticCode,
    pub node_id: Option<String>,
    pub message: String,
    /// blocking 诊断存在时不允许确认（避免把可疑草稿变成自动化）。
    pub blocking: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowDraft {
    pub draft_id: String,
    pub source_trace_id: String,
    pub session_id: String,
    pub intent: String,
    pub title: String,
    pub inputs: Vec<WorkflowInput>,
    pub nodes: Vec<DraftNode>,
    pub edges: Vec<DraftEdge>,
    pub policy: BindingPolicy,
    pub review: Vec<ReviewItem>,
    pub diagnostics: Vec<Diagnostic>,
    pub stats: ExtractionStats,
    pub created_at_ms: u64,
}

/// 草稿确认的固定范围（凭证里的 `scope` 必须等于它）。
pub const DRAFT_CONFIRM_SCOPE: &str = "draft.confirm";

/// 一次草稿确认请求。
///
/// 这里**没有** `user_confirmed: bool` 之类可由调用方自证「用户同意了」的字段：
/// 确认必须由宿主权威校验一次性凭证（[`ConfirmationAuthority`]）后才被承认。
/// 模型只能搬运凭证字符串；伪造的 token / 过期凭证 / 重放都会被拒绝。
#[derive(Clone)]
pub struct ConfirmRequest<'a> {
    /// 宿主签发的一次性凭证。
    pub credential: &'a ConfirmationCredential,
    /// 校验凭证的宿主权威（生产实现接 kitx-agent-session）。
    pub authority: &'a dyn ConfirmationAuthority,
    /// 本次确认的时间（宿主时钟；harness 用它再查一次过期）。
    pub now_ms: u64,
    /// 目标 workflow id（None 时用 `wf-<draftId>`）。
    pub workflow_id: Option<String>,
    /// 覆盖草稿的策略（None 时沿用它）。
    pub policy_override: Option<BindingPolicy>,
}

impl fmt::Debug for ConfirmRequest<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // authority 是 trait object（不要求 Debug），凭证的 Debug 已脱敏 token。
        formatter
            .debug_struct("ConfirmRequest")
            .field("credential", self.credential)
            .field("authority", &"<confirmation authority>")
            .field("now_ms", &self.now_ms)
            .field("workflow_id", &self.workflow_id)
            .field("policy_override", &self.policy_override)
            .finish()
    }
}

impl<'a> ConfirmRequest<'a> {
    /// 最小请求：凭证 + 权威 + 时间。
    pub fn new(
        credential: &'a ConfirmationCredential,
        authority: &'a dyn ConfirmationAuthority,
        now_ms: u64,
    ) -> Self {
        Self {
            credential,
            authority,
            now_ms,
            workflow_id: None,
            policy_override: None,
        }
    }

    /// 指定目标 workflow id。
    pub fn with_workflow_id(mut self, workflow_id: impl Into<String>) -> Self {
        self.workflow_id = Some(workflow_id.into());
        self
    }

    /// 覆盖绑定策略。
    pub fn with_policy(mut self, policy: BindingPolicy) -> Self {
        self.policy_override = Some(policy);
        self
    }
}

/// 通过宿主确认权威校验后的批准事实。
///
/// 字段私有、只能由 [`WorkflowDraft::confirm`] 构造：调用方无法凭空造一个「已批准」。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmedApproval {
    confirmation_id: String,
    principal: String,
    draft_id: String,
    scope: String,
    issued_at_ms: u64,
    expires_at_ms: u64,
    approved_at_ms: u64,
    acknowledged_review: bool,
    display_digest: Option<String>,
}

impl ConfirmedApproval {
    fn from_claims(claims: &ApprovalClaims, approved_at_ms: u64) -> Self {
        Self {
            confirmation_id: claims.confirmation_id.clone(),
            principal: claims.principal.clone(),
            draft_id: claims.draft_id.clone(),
            scope: claims.scope.clone(),
            issued_at_ms: claims.issued_at_ms,
            expires_at_ms: claims.expires_at_ms,
            approved_at_ms,
            acknowledged_review: claims.acknowledge_review,
            display_digest: claims.display_digest.clone(),
        }
    }

    /// 被消费的确认 id。
    pub fn confirmation_id(&self) -> &str {
        &self.confirmation_id
    }

    /// 确认主体。
    pub fn principal(&self) -> &str {
        &self.principal
    }

    /// 被批准的草稿 id（重跑时必须仍等于 workflow.from_draft）。
    pub fn draft_id(&self) -> &str {
        &self.draft_id
    }

    /// 确认范围。
    pub fn scope(&self) -> &str {
        &self.scope
    }

    /// 凭证签发时间。
    pub fn issued_at_ms(&self) -> u64 {
        self.issued_at_ms
    }

    /// 凭证过期时间。
    pub fn expires_at_ms(&self) -> u64 {
        self.expires_at_ms
    }

    /// 本次确认时间。
    pub fn approved_at_ms(&self) -> u64 {
        self.approved_at_ms
    }

    /// 宿主是否声明用户已接受 Warning 审查项。
    pub fn acknowledged_review(&self) -> bool {
        self.acknowledged_review
    }

    /// 宿主展示摘要（审批卡 id / 输入摘要等）。
    pub fn display_digest(&self) -> Option<&str> {
        self.display_digest.as_deref()
    }

    /// 审计用 JSON。
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("confirmationId", Json::str(self.confirmation_id.clone())),
            ("principal", Json::str(self.principal.clone())),
            ("draftId", Json::str(self.draft_id.clone())),
            ("scope", Json::str(self.scope.clone())),
            ("issuedAtMs", Json::int(self.issued_at_ms as i64)),
            ("expiresAtMs", Json::int(self.expires_at_ms as i64)),
            ("approvedAtMs", Json::int(self.approved_at_ms as i64)),
            ("acknowledgedReview", Json::bool(self.acknowledged_review)),
            (
                "displayDigest",
                self.display_digest
                    .as_ref()
                    .map(|digest| Json::str(digest.clone()))
                    .unwrap_or(Json::Null),
            ),
        ])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DraftError {
    /// 确认凭证被宿主权威拒绝（伪造 / 过期 / 重放 / 吊销 / 主体或草稿不符）。
    ConfirmationRejected {
        /// 稳定子码（见 `traits::confirm_reason`）。
        code: String,
        detail: String,
    },
    /// 凭证通过校验，但与本次要确认的草稿不一致（跨草稿复用 / 范围不符等）。
    ConfirmationMismatch {
        /// 人类可读细节。
        detail: String,
    },
    BlockingDiagnostics(Vec<String>),
    ReviewNotAcknowledged(Vec<String>),
    EmptyDraft,
    MissingBinding(Vec<String>),
}

impl DraftError {
    pub fn message(&self) -> String {
        match self {
            DraftError::ConfirmationRejected { code, detail } => {
                format!("确认凭证被拒绝（{code}）：{detail}")
            }
            DraftError::ConfirmationMismatch { detail } => {
                format!("确认凭证与本次草稿不匹配：{detail}")
            }
            DraftError::BlockingDiagnostics(items) => format!("存在阻塞诊断：{}", items.join("；")),
            DraftError::ReviewNotAcknowledged(items) => {
                format!("审查项未确认：{}", items.join("；"))
            }
            DraftError::EmptyDraft => "草稿没有任何节点".to_string(),
            DraftError::MissingBinding(items) => format!("缺少绑定：{}", items.join("；")),
        }
    }
}

impl WorkflowDraft {
    /// 从 Trace 提炼草稿。确定性、可重复：同一 Trace 与同一索引必得同一草稿。
    pub fn extract(
        trace: &Trace,
        index: &dyn CapabilityIndex,
        options: &ExtractionOptions,
    ) -> Self {
        let mut stats = ExtractionStats {
            total_spans: trace.spans.len(),
            ..ExtractionStats::default()
        };

        let mut kept: Vec<&Span> = Vec::new();
        for span in &trace.spans {
            match span.kind {
                SpanKind::Capability => {
                    stats.capability_spans += 1;
                    if span.capability.is_none() {
                        stats.dropped_other_spans += 1;
                        continue;
                    }
                    let keep = match span.status {
                        SpanStatus::Succeeded => true,
                        SpanStatus::Skipped => false,
                        _ => options.keep_failed_spans,
                    };
                    if keep {
                        kept.push(span);
                    } else {
                        stats.dropped_failed_spans += 1;
                    }
                }
                SpanKind::AgentTurn | SpanKind::ModelCall => stats.dropped_chat_spans += 1,
                SpanKind::Approval | SpanKind::Install | SpanKind::Control | SpanKind::Note => {
                    stats.dropped_other_spans += 1;
                }
            }
        }

        kept.sort_by(|left, right| {
            left.started_ms
                .cmp(&right.started_ms)
                .then_with(|| left.span_id.cmp(&right.span_id))
        });

        let mut truncated = false;
        if kept.len() > options.max_nodes {
            kept.truncate(options.max_nodes);
            truncated = true;
        }

        let mut nodes: Vec<DraftNode> = Vec::with_capacity(kept.len());
        let mut edges: Vec<DraftEdge> = Vec::new();
        let mut inputs: Vec<WorkflowInput> = Vec::new();
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let mut review: Vec<ReviewItem> = Vec::new();
        let mut node_by_span: HashMap<String, String> = HashMap::new();
        let mut output_types: HashMap<String, Vec<PinSpec>> = HashMap::new();
        // select 控制节点：记录当次走了哪一支（值经由它的 value 端口流动）。
        let mut control_spans: HashMap<String, &Span> = HashMap::new();
        for span in &trace.spans {
            if span.kind == SpanKind::Control {
                control_spans.insert(span.span_id.clone(), span);
            }
        }
        // 兼容旧 Trace：被跳过的选择器 span 同样可能承载下游值的来源。
        let mut skipped_spans: HashMap<String, &Span> = HashMap::new();
        for span in &trace.spans {
            if span.kind == SpanKind::Capability && span.status == SpanStatus::Skipped {
                skipped_spans.insert(span.span_id.clone(), span);
            }
        }

        for (position, span) in kept.iter().enumerate() {
            let node_id = format!("n{}", position + 1);
            node_by_span.insert(span.span_id.clone(), node_id.clone());

            let capability = match &span.capability {
                Some(capability) => capability,
                None => continue,
            };
            let card = index.card(&capability.capability, capability.major);
            if card.is_none() {
                diagnostics.push(Diagnostic {
                    code: DiagnosticCode::UnknownCapability,
                    node_id: Some(node_id.clone()),
                    message: format!(
                        "索引中没有 {} 的契约；可能索引过期，确认前需先刷新",
                        capability.id()
                    ),
                    blocking: true,
                });
            }

            let title = match &card {
                Some(card) => card.title.clone(),
                None => capability.id(),
            };
            let outputs = match &card {
                Some(card) => {
                    // 只把本次运行实际观察到的输出 pin 纳入草稿：契约里的 optional 字段
                    // （例如 system.info.processId）缺席时，不能作为必产出 workflow output 导出，
                    // 否则确认后重跑会 workflow.output_missing。若旧 Trace 没有输出证据，
                    // 保持卡片的完整 pin 列表（兼容既有内存夹具）。
                    let observed: Vec<&str> = span
                        .outputs
                        .iter()
                        .map(|output| output.name.as_str())
                        .collect();
                    if observed.is_empty() {
                        card.outputs.clone()
                    } else {
                        card.outputs
                            .iter()
                            .filter(|pin| observed.contains(&pin.name.as_str()))
                            .cloned()
                            .collect()
                    }
                }
                None => Vec::new(),
            };
            output_types.insert(span.span_id.clone(), outputs.clone());
            let permissions = card
                .as_ref()
                .map(|card| card.permissions.clone())
                .unwrap_or_default();
            let effects = card
                .as_ref()
                .map(|card| card.effects.clone())
                .unwrap_or_default();
            let flags = node_flags(card.as_ref(), span);

            let mut params: Vec<DraftParam> = Vec::new();
            let mut wiring: Vec<NodeWiring> = Vec::new();
            let mut redactions: Vec<Redaction> = Vec::new();

            for trace_input in &span.inputs {
                match &trace_input.source {
                    InputSource::Upstream { span_id, field } => {
                        match node_by_span.get(span_id) {
                            Some(upstream_node) => {
                                let output_ty = output_types
                                    .get(span_id)
                                    .and_then(|pins| pins.iter().find(|pin| pin.name == *field))
                                    .map(|pin| pin.ty.clone())
                                    .unwrap_or_else(|| trace_input.value.type_name());
                                let input_ty = card
                                    .as_ref()
                                    .and_then(|card| card.input_type(&trace_input.name))
                                    .map(str::to_string);
                                if let Some(input_ty) = &input_ty {
                                    if !types_compatible(&output_ty, input_ty) {
                                        diagnostics.push(Diagnostic {
                                            code: DiagnosticCode::TypeMismatch,
                                            node_id: Some(node_id.clone()),
                                            message: format!(
                                                "{}.{} 是 {}，但 {} 需要 {}，不能直接连线",
                                                upstream_node,
                                                field,
                                                output_ty,
                                                trace_input.name,
                                                input_ty
                                            ),
                                            blocking: true,
                                        });
                                    }
                                }
                                edges.push(DraftEdge {
                                    from_node: upstream_node.clone(),
                                    from_field: field.clone(),
                                    to_node: node_id.clone(),
                                    to_field: trace_input.name.clone(),
                                    ty: output_ty.clone(),
                                });
                                wiring.push(NodeWiring {
                                    field: trace_input.name.clone(),
                                    source: WiringSource::Node {
                                        node_id: upstream_node.clone(),
                                        field: field.clone(),
                                    },
                                });
                            }
                            None => {
                                if let Some(control_span) = control_spans.get(span_id) {
                                    let control = control_span.control.clone();
                                    let selected = control
                                        .as_ref()
                                        .map(|control| control.selected.clone())
                                        .unwrap_or_default();
                                    let control_input = control.and_then(|control| control.input);
                                    if selected == "if_true" {
                                        // if_true 分支：值由调用方显式提供 → Workflow 输入（无默认来源）。
                                        let input_name = control_input
                                            .clone()
                                            .unwrap_or_else(|| trace_input.name.clone());
                                        let else_reads_personal = control_span
                                            .inputs
                                            .iter()
                                            .find(|input| input.name == "if_false")
                                            .and_then(|input| match &input.source {
                                                InputSource::Upstream { span_id, .. } => {
                                                    Some(span_id.clone())
                                                }
                                                _ => None,
                                            })
                                            .and_then(|span_id| trace.span(&span_id))
                                            .and_then(|span| {
                                                span.capability.as_ref().and_then(|capability| {
                                                    index.card(
                                                        &capability.capability,
                                                        capability.major,
                                                    )
                                                })
                                            })
                                            .map(|card| card.reads_personal_data())
                                            .unwrap_or(false);
                                        if !inputs.iter().any(|input| input.name == input_name) {
                                            inputs.push(WorkflowInput {
                                                name: input_name.clone(),
                                                ty: trace_input.value.type_name(),
                                                sensitivity: if else_reads_personal
                                                    || flags.reads_personal_data
                                                {
                                                    Sensitivity::PersonalData
                                                } else {
                                                    Sensitivity::None
                                                },
                                                default_selector: Selector::Explicit,
                                                description: format!(
                                                    "本次运行由调用方显式提供（select.if_true；运行 {}）",
                                                    control_span.span_id
                                                ),
                                                produced_by: None,
                                            });
                                        }
                                        wiring.push(NodeWiring {
                                            field: trace_input.name.clone(),
                                            source: WiringSource::Input(input_name.clone()),
                                        });
                                        review.push(ReviewItem {
                                            severity: ReviewSeverity::Info,
                                            kind: ReviewKind::ProvidedInput,
                                            node_id: Some(node_id.clone()),
                                            message: format!(
                                                "输入 {input_name} 由调用方显式提供（select.if_true），复用时需要再次给出",
                                            ),
                                        });
                                    } else {
                                        // if_false 分支：值来自被选中那一支的能力节点。
                                        let source = control_span
                                            .inputs
                                            .iter()
                                            .find(|input| input.name == "if_false")
                                            .and_then(|input| match &input.source {
                                                InputSource::Upstream { span_id, field } => {
                                                    Some((span_id.clone(), field.clone()))
                                                }
                                                _ => None,
                                            });
                                        let mapped = source.and_then(|(source_span, field)| {
                                            node_by_span.get(&source_span).map(|node| {
                                                (source_span.clone(), node.clone(), field)
                                            })
                                        });
                                        match mapped {
                                            Some((source_span, upstream_node, field)) => {
                                                let output_ty = output_types
                                                    .get(&source_span)
                                                    .and_then(|pins| {
                                                        pins.iter().find(|pin| pin.name == field)
                                                    })
                                                    .map(|pin| pin.ty.clone())
                                                    .unwrap_or_else(|| {
                                                        trace_input.value.type_name()
                                                    });
                                                if let Some(input_ty) =
                                                    card.as_ref().and_then(|card| {
                                                        card.input_type(&trace_input.name)
                                                    })
                                                {
                                                    if !types_compatible(&output_ty, input_ty) {
                                                        diagnostics.push(Diagnostic {
                                                            code: DiagnosticCode::TypeMismatch,
                                                            node_id: Some(node_id.clone()),
                                                            message: format!(
                                                                "{}.{} 是 {}，但 {} 需要 {}，不能直接连线",
                                                                upstream_node,
                                                                field,
                                                                output_ty,
                                                                trace_input.name,
                                                                input_ty
                                                            ),
                                                            blocking: true,
                                                        });
                                                    }
                                                }
                                                edges.push(DraftEdge {
                                                    from_node: upstream_node.clone(),
                                                    from_field: field.clone(),
                                                    to_node: node_id.clone(),
                                                    to_field: trace_input.name.clone(),
                                                    ty: output_ty.clone(),
                                                });
                                                wiring.push(NodeWiring {
                                                    field: trace_input.name.clone(),
                                                    source: WiringSource::Node {
                                                        node_id: upstream_node.clone(),
                                                        field: field.clone(),
                                                    },
                                                });
                                            }
                                            None => {
                                                diagnostics.push(Diagnostic {
                                                    code: DiagnosticCode::UnresolvedInput,
                                                    node_id: Some(node_id.clone()),
                                                    message: format!(
                                                        "输入 {} 来自 select 的 if_false 分支，但该能力调用不在草稿中",
                                                        trace_input.name
                                                    ),
                                                    blocking: true,
                                                });
                                            }
                                        }
                                    }
                                } else if let Some(skipped) = skipped_spans.get(span_id) {
                                    // 选择器被调用方的显式输入覆盖：该值应表现为 Workflow 输入（无默认选择器），
                                    // 而不是悬空上游。
                                    let skipped_reads_personal = skipped
                                        .capability
                                        .as_ref()
                                        .and_then(|capability| {
                                            index.card(&capability.capability, capability.major)
                                        })
                                        .map(|card| card.reads_personal_data())
                                        .unwrap_or(false);
                                    let input_name = skipped
                                        .outputs
                                        .first()
                                        .map(|output| output.name.clone())
                                        .unwrap_or_else(|| trace_input.name.clone());
                                    if !inputs.iter().any(|input| input.name == input_name) {
                                        inputs.push(WorkflowInput {
                                            name: input_name.clone(),
                                            ty: trace_input.value.type_name(),
                                            sensitivity: if skipped_reads_personal
                                                || flags.reads_personal_data
                                            {
                                                Sensitivity::PersonalData
                                            } else {
                                                Sensitivity::None
                                            },
                                            default_selector: Selector::Explicit,
                                            description: format!(
                                                "由调用方在运行 {} 时直接提供（选择器未执行）",
                                                skipped.span_id
                                            ),
                                            produced_by: None,
                                        });
                                    }
                                    wiring.push(NodeWiring {
                                        field: trace_input.name.clone(),
                                        source: WiringSource::Input(input_name.clone()),
                                    });
                                    review.push(ReviewItem {
                                            severity: ReviewSeverity::Info,
                                            kind: ReviewKind::ProvidedInput,
                                            node_id: Some(node_id.clone()),
                                            message: format!(
                                                "输入 {input_name} 由调用方显式提供，复用时需要再次给出",
                                            ),
                                        });
                                } else {
                                    diagnostics.push(Diagnostic {
                                        code: DiagnosticCode::UnresolvedInput,
                                        node_id: Some(node_id.clone()),
                                        message: format!(
                                            "输入 {} 来自 {}，但该调用不在草稿中（失败/被丢弃）",
                                            trace_input.name, span_id
                                        ),
                                        blocking: true,
                                    });
                                }
                            }
                        }
                    }
                    InputSource::UserChosen => {
                        let input_name = trace_input.name.clone();
                        if !inputs.iter().any(|input| input.name == input_name) {
                            inputs.push(WorkflowInput {
                                name: input_name.clone(),
                                ty: trace_input.value.type_name(),
                                sensitivity: if flags.reads_personal_data {
                                    Sensitivity::PersonalData
                                } else {
                                    Sensitivity::None
                                },
                                default_selector: Selector::Explicit,
                                description: format!(
                                    "用户在会话中选择的值（原字段 {}）",
                                    trace_input.name
                                ),
                                produced_by: None,
                            });
                        }
                        wiring.push(NodeWiring {
                            field: trace_input.name.clone(),
                            source: WiringSource::Input(trace_input.name.clone()),
                        });
                    }
                    InputSource::UtteranceDerived
                    | InputSource::Constant
                    | InputSource::Environment => {
                        let derived_from_utterance =
                            matches!(trace_input.source, InputSource::UtteranceDerived);
                        let (value, redacted) = redact_value(
                            &trace_input.value,
                            flags.reads_personal_data,
                            options,
                            &trace_input.name,
                            &mut redactions,
                        );
                        params.push(DraftParam {
                            name: trace_input.name.clone(),
                            value,
                            derived_from_utterance,
                            redacted,
                        });
                        if derived_from_utterance {
                            review.push(ReviewItem {
                                severity: ReviewSeverity::Info,
                                kind: ReviewKind::DerivedParameter,
                                node_id: Some(node_id.clone()),
                                message: format!(
                                    "{}={} 来自用户原话，确认后固化为常量",
                                    trace_input.name,
                                    trace_input.value.describe()
                                ),
                            });
                        }
                        if matches!(trace_input.source, InputSource::Environment) {
                            review.push(ReviewItem {
                                severity: ReviewSeverity::Info,
                                kind: ReviewKind::CapturedEnvironment,
                                node_id: Some(node_id.clone()),
                                message: format!(
                                    "{} 取自环境（{}）",
                                    trace_input.name,
                                    trace_input.value.describe()
                                ),
                            });
                        }
                    }
                }
            }

            stats.redactions += redactions.len();
            let device = span.binding.as_ref().map(|binding| DeviceHint {
                device_id: binding.device_id.clone(),
                label: binding.device_label.clone(),
                role: binding.device_role,
                model: binding.model.clone(),
            });
            if span.binding.is_none() {
                diagnostics.push(Diagnostic {
                    code: DiagnosticCode::MissingBinding,
                    node_id: Some(node_id.clone()),
                    message: format!("{} 的 Trace 未记录实际绑定，无法锁定", capability.id()),
                    blocking: false,
                });
            }

            if flags.reads_personal_data {
                review.push(ReviewItem {
                    severity: ReviewSeverity::Warning,
                    kind: ReviewKind::SensitiveInput,
                    node_id: Some(node_id.clone()),
                    message: format!("{} 读取个人数据（{}）", title, effects.join(", ")),
                });
            }
            if flags.nondeterministic {
                let where_model = match span
                    .binding
                    .as_ref()
                    .and_then(|binding| binding.model.as_ref())
                {
                    Some(model) => model.describe(),
                    None => "未记录模型落点".to_string(),
                };
                review.push(ReviewItem {
                    severity: ReviewSeverity::Warning,
                    kind: ReviewKind::NondeterministicStep,
                    node_id: Some(node_id.clone()),
                    message: format!(
                        "{} 含模型推理，输出不保证逐字节可复现（{where_model}）",
                        title
                    ),
                });
            }
            if flags.writes_side_effects {
                review.push(ReviewItem {
                    severity: ReviewSeverity::Warning,
                    kind: ReviewKind::SideEffect,
                    node_id: Some(node_id.clone()),
                    message: format!("{} 会修改系统可见状态（{}）", title, effects.join(", ")),
                });
            }
            if let Some(model) = span
                .binding
                .as_ref()
                .and_then(|binding| binding.model.as_ref())
            {
                review.push(ReviewItem {
                    severity: ReviewSeverity::Info,
                    kind: ReviewKind::ModelLocation,
                    node_id: Some(node_id.clone()),
                    message: format!(
                        "模型阶段固定在 {}；本地模型不把数据送出设备",
                        model.describe()
                    ),
                });
            }

            // 真实引擎 trace 的 revision 可能只落在 binding.contractDigest 上；
            // 索引里有契约 revision 时用它补齐，避免草稿导出空 revision。
            let revision = if capability.revision.trim().is_empty() {
                card.as_ref()
                    .map(|card| card.revision.clone())
                    .unwrap_or_default()
            } else {
                capability.revision.clone()
            };
            let mut binding = span.binding.clone();
            if let Some(binding_value) = &mut binding {
                if binding_value.revision.trim().is_empty() {
                    binding_value.revision = revision.clone();
                }
            }
            nodes.push(DraftNode {
                node_id,
                span_id: span.span_id.clone(),
                capability: capability.capability.clone(),
                major: capability.major,
                revision,
                title,
                role: NodeRole::Step,
                guard: None,
                params,
                wiring,
                outputs,
                permissions,
                effects,
                selection: card
                    .as_ref()
                    .map(|card| card.traits.selection)
                    .unwrap_or(false),
                flags,
                device,
                binding,
                redactions,
                notes: span.notes.clone(),
            });
        }

        promote_selectors(&mut nodes, &mut inputs, &mut review);
        promote_control_selects(&mut nodes, &mut inputs, &mut review, &control_spans);
        diagnostics.extend(select_guard_diagnostics(&nodes));
        diagnostics.extend(redacted_value_diagnostics(&nodes));

        if truncated {
            diagnostics.push(Diagnostic {
                code: DiagnosticCode::TooManyNodes,
                node_id: None,
                message: format!("调用超过 {} 个节点，已截断", options.max_nodes),
                blocking: true,
            });
        }
        if nodes.is_empty() {
            diagnostics.push(Diagnostic {
                code: DiagnosticCode::EmptyDraft,
                node_id: None,
                message: "该 Trace 没有可沉淀的 capability 调用".to_string(),
                blocking: true,
            });
        }

        let redacted_total: usize = nodes.iter().map(|node| node.redactions.len()).sum();
        if redacted_total > 0 {
            review.push(ReviewItem {
                severity: ReviewSeverity::Info,
                kind: ReviewKind::Redacted,
                node_id: None,
                message: format!("已脱敏 {redacted_total} 处路径/个人数据文本，草稿不保留原值"),
            });
        }

        let policy = if nodes
            .iter()
            .any(|node| node.flags.nondeterministic || node.flags.writes_side_effects)
        {
            BindingPolicy::Pinned
        } else {
            BindingPolicy::Compatible
        };

        let title = draft_title(&nodes);
        stats.kept_nodes = nodes.len();

        Self {
            draft_id: format!("draft-{}", trace.trace_id),
            source_trace_id: trace.trace_id.clone(),
            session_id: trace.session_id.clone(),
            intent: trace.intent.clone(),
            title,
            inputs,
            nodes,
            edges,
            policy,
            review,
            diagnostics,
            stats,
            created_at_ms: trace.ended_ms,
        }
    }

    pub fn is_blocking(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.blocking)
            || !self.redacted_value_diagnostics().is_empty()
    }

    pub fn blocking_messages(&self) -> Vec<String> {
        let mut messages: Vec<String> = self
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.blocking)
            .map(|diagnostic| diagnostic.message.clone())
            .collect();
        // 防手改草稿：即使节点被直接改写、diagnostics 被清掉，含 Redacted 参数仍然阻塞。
        for diagnostic in self.redacted_value_diagnostics() {
            if !messages.contains(&diagnostic.message) {
                messages.push(diagnostic.message);
            }
        }
        messages
    }

    /// 现场扫描参数里的脱敏占位；`blocking_messages` / `confirm` / export 共用这一事实。
    pub fn redacted_value_diagnostics(&self) -> Vec<Diagnostic> {
        redacted_value_diagnostics(&self.nodes)
    }

    pub fn warnings(&self) -> Vec<&ReviewItem> {
        self.review
            .iter()
            .filter(|item| item.severity == ReviewSeverity::Warning)
            .collect()
    }

    pub fn node(&self, node_id: &str) -> Option<&DraftNode> {
        self.nodes.iter().find(|node| node.node_id == node_id)
    }

    /// 复核 select 守卫（防手改草稿绕过）：`confirm()` 会重算并把问题当阻塞诊断。
    pub fn select_guard_diagnostics(&self) -> Vec<Diagnostic> {
        select_guard_diagnostics(&self.nodes)
    }

    /// 用户确认后提升为 Workflow。
    ///
    /// 确认凭证由宿主签发、由宿主权威校验（[`ConfirmationAuthority`]）。本函数**分两阶段**调用权威：
    ///
    /// 1. `verify`（只读）：校验凭证，得到批准声明（含 `acknowledge_review` / 过期时间）。
    /// 2. 本函数自己的三道门禁 —— 阻塞诊断（含现场重算的 select 守卫与 Redacted 参数）、Warning 审查项是否被
    ///    声明已读、节点绑定是否完整 —— **全部在消费凭证之前**判定。
    /// 3. 只有门禁全过、紧接着就要返回 `Workflow` 时才 `consume`：消费凭证 + 宿主落 confirmed 事实。
    ///
    /// 因此草稿被 harness 拒绝时凭证**不被烧掉**（P1-R4-A）：宿主存储里仍是 `issued`、草稿仍是
    /// `pending`，用户修正草稿 / 重新确认审查项后仍可（在有效期内）用原凭证确认，或重新签发。
    ///
    /// 凭证不匹配、伪造、过期、重放都不是「再试一次」的临时错误：一律 fail-closed。
    pub fn confirm(&self, request: &ConfirmRequest<'_>) -> Result<Workflow, DraftError> {
        let credential = request.credential;
        if credential.draft_id != self.draft_id {
            return Err(DraftError::ConfirmationMismatch {
                detail: format!(
                    "凭证绑定草稿 {}，本次确认 {}",
                    credential.draft_id, self.draft_id
                ),
            });
        }
        if credential.scope != DRAFT_CONFIRM_SCOPE {
            return Err(DraftError::ConfirmationMismatch {
                detail: format!(
                    "凭证范围 {} 不能用于草稿确认（期望 {DRAFT_CONFIRM_SCOPE}）",
                    credential.scope
                ),
            });
        }

        // 第一阶段：只读校验，不消费。实现不得改任何状态 —— 本函数随后还可能拒绝。
        let claims = match request.authority.verify(&self.draft_id, credential) {
            Ok(claims) => claims,
            Err(ConfirmationRejection { code, detail }) => {
                return Err(DraftError::ConfirmationRejected { code, detail })
            }
        };
        self.check_claims(&claims, credential, request.now_ms)?;

        // 三道门禁全部前移到消费之前（P1-R4-A）：草稿被拒绝时不得已经消耗凭证、
        // 也不得让宿主存储提前变成 confirmed（否则 session 与 harness 的审计不一致）。
        let mut blocking = self.blocking_messages();
        for diagnostic in self.select_guard_diagnostics() {
            if diagnostic.blocking && !blocking.contains(&diagnostic.message) {
                blocking.push(diagnostic.message);
            }
        }
        if !blocking.is_empty() {
            return Err(DraftError::BlockingDiagnostics(blocking));
        }
        if self.nodes.is_empty() {
            return Err(DraftError::EmptyDraft);
        }
        if !claims.acknowledge_review {
            let warnings: Vec<String> = self
                .warnings()
                .into_iter()
                .map(|item| item.message.clone())
                .collect();
            if !warnings.is_empty() {
                return Err(DraftError::ReviewNotAcknowledged(warnings));
            }
        }

        let missing: Vec<String> = self
            .nodes
            .iter()
            .filter(|node| node.binding.is_none())
            .map(|node| node.capability.clone())
            .collect();
        if !missing.is_empty() {
            return Err(DraftError::MissingBinding(missing));
        }
        // 绑定完整性已确认：后面 `node.binding.clone().expect(...)` 必然成立，不再有可失败的校验。

        // 第二阶段：门禁全过、马上就要返回 Workflow 了，才消费凭证。
        // consume 不再返回声明（批准事实就是已校验的 `claims`）；成功之后没有任何可失败步骤。
        if let Err(ConfirmationRejection { code, detail }) =
            request.authority.consume(&self.draft_id, credential)
        {
            return Err(DraftError::ConfirmationRejected { code, detail });
        }

        let policy = request.policy_override.unwrap_or(self.policy);
        let workflow_id = request
            .workflow_id
            .clone()
            .unwrap_or_else(|| format!("wf-{}", self.draft_id));

        let nodes: Vec<WorkflowNode> = self
            .nodes
            .iter()
            .map(|node| WorkflowNode {
                node_id: node.node_id.clone(),
                capability: node.capability.clone(),
                major: node.major,
                revision: node.revision.clone(),
                title: node.title.clone(),
                role: node.role.clone(),
                guard: node.guard.clone(),
                params: node
                    .params
                    .iter()
                    .map(|param| WorkflowParam {
                        name: param.name.clone(),
                        value: param.value.clone(),
                        derived_from_utterance: param.derived_from_utterance,
                    })
                    .collect(),
                wiring: node.wiring.clone(),
                outputs: node.outputs.clone(),
                permissions: node.permissions.clone(),
                effects: node.effects.clone(),
                flags: node.flags.clone(),
                binding: node.binding.clone().expect("过滤后必然有绑定"),
                device: node.device.clone(),
            })
            .collect();

        Ok(Workflow {
            workflow_id,
            version: 1,
            title: self.title.clone(),
            intent: self.intent.clone(),
            from_draft: self.draft_id.clone(),
            from_trace: self.source_trace_id.clone(),
            inputs: self.inputs.clone(),
            nodes,
            edges: self.edges.clone(),
            policy,
            review: self.review.clone(),
            created_at_ms: self.created_at_ms,
            approval: ConfirmedApproval::from_claims(&claims, request.now_ms),
        })
    }

    /// 复核权威返回的批准声明与本次请求逐项自洽（含 harness 侧的过期复检）。
    ///
    /// 权威实现也可能串数据：`draft_id` / `confirmation_id` / `principal` / `scope` 任一不符，
    /// 或 `now_ms > expires_at_ms`，都按 fail-closed 拒绝（不构造 Workflow）。
    fn check_claims(
        &self,
        claims: &ApprovalClaims,
        credential: &ConfirmationCredential,
        now_ms: u64,
    ) -> Result<(), DraftError> {
        if claims.draft_id != self.draft_id {
            return Err(DraftError::ConfirmationMismatch {
                detail: format!(
                    "权威返回的草稿 {} 与本次 {}",
                    claims.draft_id, self.draft_id
                ),
            });
        }
        if claims.confirmation_id != credential.confirmation_id {
            return Err(DraftError::ConfirmationMismatch {
                detail: format!(
                    "权威返回的 confirmationId {} 与凭证 {}",
                    claims.confirmation_id, credential.confirmation_id
                ),
            });
        }
        if claims.principal != credential.principal {
            return Err(DraftError::ConfirmationMismatch {
                detail: format!(
                    "权威返回的确认主体 {} 与凭证 {}",
                    claims.principal, credential.principal
                ),
            });
        }
        if claims.scope != DRAFT_CONFIRM_SCOPE {
            return Err(DraftError::ConfirmationMismatch {
                detail: format!("权威返回的范围 {} 不是 {DRAFT_CONFIRM_SCOPE}", claims.scope),
            });
        }
        if now_ms > claims.expires_at_ms {
            return Err(DraftError::ConfirmationRejected {
                code: crate::traits::confirm_reason::EXPIRED.to_string(),
                detail: format!(
                    "凭证已过期（expiresAtMs {} < nowMs {}）",
                    claims.expires_at_ms, now_ms
                ),
            });
        }
        Ok(())
    }

    pub fn to_json(&self) -> Json {
        let mut obj = Json::obj(vec![
            ("draftId", Json::str(self.draft_id.clone())),
            ("sourceTraceId", Json::str(self.source_trace_id.clone())),
            ("sessionId", Json::str(self.session_id.clone())),
            ("intent", Json::str(self.intent.clone())),
            ("title", Json::str(self.title.clone())),
            ("policy", Json::str(self.policy.as_str())),
            (
                "inputs",
                Json::arr(self.inputs.iter().map(WorkflowInput::to_json).collect()),
            ),
            (
                "nodes",
                Json::arr(self.nodes.iter().map(DraftNode::to_json).collect()),
            ),
            (
                "edges",
                Json::arr(self.edges.iter().map(DraftEdge::to_json).collect()),
            ),
            (
                "review",
                Json::arr(
                    self.review
                        .iter()
                        .map(|item| {
                            Json::obj(vec![
                                (
                                    "severity",
                                    Json::str(match item.severity {
                                        ReviewSeverity::Info => "info",
                                        ReviewSeverity::Warning => "warning",
                                    }),
                                ),
                                ("kind", Json::str(item.kind.as_str())),
                                (
                                    "nodeId",
                                    Json::str(item.node_id.clone().unwrap_or_default()),
                                ),
                                ("message", Json::str(item.message.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "diagnostics",
                Json::arr(
                    self.diagnostics
                        .iter()
                        .map(|diagnostic| {
                            Json::obj(vec![
                                ("code", Json::str(diagnostic.code.as_str())),
                                ("blocking", Json::bool(diagnostic.blocking)),
                                ("message", Json::str(diagnostic.message.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "stats",
                Json::obj(vec![
                    ("totalSpans", Json::int(self.stats.total_spans as i64)),
                    (
                        "capabilitySpans",
                        Json::int(self.stats.capability_spans as i64),
                    ),
                    ("keptNodes", Json::int(self.stats.kept_nodes as i64)),
                    (
                        "droppedChatSpans",
                        Json::int(self.stats.dropped_chat_spans as i64),
                    ),
                    (
                        "droppedFailedSpans",
                        Json::int(self.stats.dropped_failed_spans as i64),
                    ),
                    ("redactions", Json::int(self.stats.redactions as i64)),
                ]),
            ),
        ]);
        if !self.diagnostics.is_empty() {
            obj = obj.put("blocking", Json::bool(self.is_blocking()));
        }
        obj
    }

    pub fn render_text(&self) -> Vec<String> {
        let mut lines = Vec::new();
        lines.push(format!(
            "草稿 {}（来自 {}）",
            self.draft_id, self.source_trace_id
        ));
        lines.push(format!("  意图：{}", self.intent));
        lines.push(format!("  标题：{}", self.title));
        lines.push(format!("  绑定策略：{}", self.policy.as_str()));
        if self.inputs.is_empty() {
            lines.push("  输入：（无，可重复运行同一结果）".to_string());
        } else {
            lines.push("  输入：".to_string());
            for input in &self.inputs {
                lines.push(format!(
                    "    {}: {}（默认 {}；敏感性 {}）",
                    input.name,
                    input.ty,
                    input.default_selector.describe(),
                    match input.sensitivity {
                        Sensitivity::None => "无",
                        Sensitivity::PersonalData => "个人数据",
                    }
                ));
            }
        }
        lines.push("  节点：".to_string());
        for node in &self.nodes {
            let role = match &node.role {
                NodeRole::Step => String::new(),
                NodeRole::Select { input } => format!("［select→{input}］"),
            };
            let device = match &node.device {
                Some(device) => device.describe(),
                None => "未记录设备".to_string(),
            };
            let mut marks = Vec::new();
            if node.flags.reads_personal_data {
                marks.push("个人数据");
            }
            if node.flags.nondeterministic {
                marks.push("非确定性");
            }
            if node.flags.writes_side_effects {
                marks.push("副作用");
            }
            lines.push(format!(
                "    {} {} {} {}{}",
                node.node_id,
                node.capability,
                role,
                device,
                if marks.is_empty() {
                    String::new()
                } else {
                    format!("［{}］", marks.join("、"))
                }
            ));
            for param in &node.params {
                lines.push(format!(
                    "      = {} = {}",
                    param.name,
                    param.value.describe()
                ));
            }
        }
        if !self.edges.is_empty() {
            lines.push("  连线：".to_string());
            for edge in &self.edges {
                lines.push(format!(
                    "    {}.{} → {}.{}（{}）",
                    edge.from_node, edge.from_field, edge.to_node, edge.to_field, edge.ty
                ));
            }
        }
        if !self.review.is_empty() {
            lines.push("  审查项：".to_string());
            for item in &self.review {
                let mark = match item.severity {
                    ReviewSeverity::Info => "info",
                    ReviewSeverity::Warning => "warn",
                };
                lines.push(format!("    [{mark}] {}", item.message));
            }
        }
        if !self.diagnostics.is_empty() {
            lines.push("  诊断：".to_string());
            for diagnostic in &self.diagnostics {
                lines.push(format!(
                    "    {}{} {}",
                    diagnostic.code.as_str(),
                    if diagnostic.blocking {
                        "（阻塞）"
                    } else {
                        ""
                    },
                    diagnostic.message
                ));
            }
        }
        lines.push(format!(
            "  统计：span {} / capability {} / 节点 {} / 丢弃对话 {} / 脱敏 {}",
            self.stats.total_spans,
            self.stats.capability_spans,
            self.stats.kept_nodes,
            self.stats.dropped_chat_spans,
            self.stats.redactions
        ));
        lines
    }
}

fn node_flags(card: Option<&CapabilityCard>, span: &Span) -> NodeFlags {
    let reads_personal_data = card
        .map(CapabilityCard::reads_personal_data)
        .unwrap_or(false);
    let writes_side_effects = card.map(CapabilityCard::writes).unwrap_or(false);
    let uses_model =
        card.map(|card| card.traits.uses_model).unwrap_or(false) || span.model_usage.is_some();
    let nondeterministic =
        uses_model || card.map(|card| !card.traits.deterministic).unwrap_or(false);
    let requires_approval = writes_side_effects || reads_personal_data || uses_model;
    NodeFlags {
        reads_personal_data,
        nondeterministic,
        writes_side_effects,
        uses_model,
        requires_approval,
    }
}

/// 短、纯 ASCII、无空白的 token 视为机器可读值（枚举/模式/媒体类型），不做个人数据脱敏。
fn is_safe_token(text: &str) -> bool {
    !text.is_empty()
        && text.chars().count() <= 32
        && text.chars().all(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':' | '/' | '@' | '+')
        })
}

fn redact_value(
    value: &Value,
    reads_personal: bool,
    options: &ExtractionOptions,
    field: &str,
    redactions: &mut Vec<Redaction>,
) -> (Value, bool) {
    if let Value::Text(text) = value {
        // 机器可读的短枚举值（latest、watercolor、image/png）不是个人信息，保留才能复用工作流。
        if options.redact_personal && reads_personal && !is_safe_token(text) {
            redactions.push(Redaction {
                field: field.to_string(),
                kind: "personal-data".to_string(),
            });
            return (value.redact("personal-data"), true);
        }
        if options.redact_paths && looks_like_path(text) {
            redactions.push(Redaction {
                field: field.to_string(),
                kind: "filesystem-path".to_string(),
            });
            return (value.redact("filesystem-path"), true);
        }
        return (value.clone(), false);
    }
    if let Value::Record(items) = value {
        let mut any_redacted = false;
        let mut out = Vec::with_capacity(items.len());
        for (name, item) in items {
            let (redacted, changed) =
                redact_value(item, reads_personal, options, field, redactions);
            any_redacted |= changed;
            out.push((name.clone(), redacted));
        }
        return (Value::Record(out), any_redacted);
    }
    if let Value::List(items) = value {
        let mut any_redacted = false;
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let (redacted, changed) =
                redact_value(item, reads_personal, options, field, redactions);
            any_redacted |= changed;
            out.push(redacted);
        }
        return (Value::List(out), any_redacted);
    }
    (value.clone(), false)
}

/// 选择器能力 → Workflow 输入。只在「输出确实被下游消费」时提升，避免把孤立调用变成输入。
fn promote_selectors(
    nodes: &mut [DraftNode],
    inputs: &mut Vec<WorkflowInput>,
    review: &mut Vec<ReviewItem>,
) {
    let consumed: Vec<(String, String)> = nodes
        .iter()
        .flat_map(|node| {
            node.wiring
                .iter()
                .filter_map(|wiring| match &wiring.source {
                    WiringSource::Node { node_id, field } => Some((node_id.clone(), field.clone())),
                    WiringSource::Input(_) => None,
                })
        })
        .collect();

    for node in nodes.iter_mut() {
        // 只处理契约声明为「取一个值」且输出确实被下游消费的能力。
        if !node.selection {
            continue;
        }
        let first_consumed = node.outputs.iter().find(|pin| {
            consumed
                .iter()
                .any(|(node_id, field)| *node_id == node.node_id && *field == pin.name)
        });
        let pin = match first_consumed {
            Some(pin) => pin.clone(),
            None => continue,
        };

        if !node.flags.reads_personal_data {
            continue;
        }

        let input_name = pin.name.clone();
        if !inputs.iter().any(|input| input.name == input_name) {
            let media_kind = pin
                .ty
                .strip_prefix("ResourceRef<")
                .and_then(|rest| rest.strip_suffix('>'))
                .unwrap_or("media")
                .split('/')
                .next()
                .unwrap_or("media")
                .to_string();
            let device_role = node
                .device
                .as_ref()
                .map(|device| device.role)
                .unwrap_or(DeviceRole::Phone);
            inputs.push(WorkflowInput {
                name: input_name.clone(),
                ty: pin.ty.clone(),
                sensitivity: Sensitivity::PersonalData,
                default_selector: Selector::LatestMedia {
                    device_role,
                    media_kind,
                },
                description: format!("由 {} 提供；默认取最新，运行时可换成指定值", node.title),
                produced_by: Some(node.node_id.clone()),
            });
        }
        node.role = NodeRole::Select {
            input: input_name.clone(),
        };
        // 缺省取数节点默认受自己的 select 条件保护：只有未显式提供输入时才执行。
        node.guard = Some(NodeGuard::SelectElse {
            select_node: node.node_id.clone(),
        });
        review.push(ReviewItem {
            severity: ReviewSeverity::Info,
            kind: ReviewKind::SensitiveInput,
            node_id: Some(node.node_id.clone()),
            message: format!(
                "{} 提炼为 Workflow 输入 {}：if_false 分支，默认取最新值；显式提供时 select 走 if_true",
                node.title, input_name
            ),
        });
    }
}

/// 真实执行 trace 里的 select（引擎四件套）→ 草稿的 Select 角色与守卫。
///
/// 与 [`promote_selectors`] 的区别：这里不依赖能力卡片的 `traits.selection`，
/// 而是读 Control span 的 `if_false` 上游引用——引擎已经用 `gallery.when = gate.else`
/// 把「显式输入时跳过取数」写进了执行图，草稿必须原样保留这个事实。
fn promote_control_selects(
    nodes: &mut [DraftNode],
    inputs: &mut Vec<WorkflowInput>,
    review: &mut Vec<ReviewItem>,
    controls: &HashMap<String, &Span>,
) {
    let mut implied: Vec<(String, String)> = Vec::new();
    for span in controls.values() {
        let Some(control) = &span.control else {
            continue;
        };
        let Some(input) = control.input.clone() else {
            continue;
        };
        if let Some(upstream) = span.inputs.iter().find(|item| item.name == "if_false") {
            if let InputSource::Upstream { span_id, .. } = &upstream.source {
                implied.push((span_id.clone(), input));
            }
        }
    }
    for node in nodes.iter_mut() {
        let Some((_, input)) = implied
            .iter()
            .find(|(span_id, _)| span_id.as_str() == node.span_id.as_str())
        else {
            continue;
        };
        let input = input.clone();
        if matches!(node.role, NodeRole::Select { .. }) {
            continue;
        }
        let Some(pin) = node.outputs.first().cloned() else {
            continue;
        };
        if !inputs.iter().any(|existing| existing.name == input) {
            inputs.push(WorkflowInput {
                name: input.clone(),
                ty: pin.ty.clone(),
                sensitivity: if node.flags.reads_personal_data {
                    Sensitivity::PersonalData
                } else {
                    Sensitivity::None
                },
                default_selector: Selector::Explicit,
                description: format!(
                    "由执行 Trace 的 select 还原；if_false = {} 的输出",
                    node.capability
                ),
                produced_by: Some(node.node_id.clone()),
            });
        }
        node.role = NodeRole::Select {
            input: input.clone(),
        };
        // 与引擎导出一致：取数节点只在显式输入未提供时执行（gallery.when = gate.else）。
        node.guard = Some(NodeGuard::SelectElse {
            select_node: node.node_id.clone(),
        });
        review.push(ReviewItem {
            severity: ReviewSeverity::Info,
            kind: ReviewKind::ProvidedInput,
            node_id: Some(node.node_id.clone()),
            message: format!(
                "{} 是 select 的 if_false 分支（输入 {}）；显式提供时走 if_true",
                node.title, input
            ),
        });
    }
}

/// 参数含 `Value::Redacted` → blocking 诊断：脱敏占位不是可复用常量。
///
/// 这是 R9-P2-1 的 fail-closed 点之一：CLI `draft extract` 看到 blocking 就拒绝写入；
/// 即使绕过 CLI，`confirm()` 也会经 `blocking_messages()` 现场重算而拒绝。
fn redacted_value_diagnostics(nodes: &[DraftNode]) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for node in nodes {
        for param in &node.params {
            if !param.value.contains_redacted() {
                continue;
            }
            diagnostics.push(Diagnostic {
                code: DiagnosticCode::UnresolvedRedacted,
                node_id: Some(node.node_id.clone()),
                message: format!(
                    "节点 {} 的参数 {} 是脱敏占位（{}），不能固化为字面量；请重新提供该值，或把它改成 Workflow 输入",
                    node.capability,
                    param.name,
                    param.value.describe()
                ),
                blocking: true,
            });
        }
    }
    diagnostics
}

/// select 守卫校验：缺省取数节点必须是自己的 `SelectElse`，否则显式输入时仍会执行。
/// 每条问题都标 blocking（对齐引擎 `select.unselected_branch_runs` 的告警，但在这里升级为阻塞）。
fn select_guard_diagnostics(nodes: &[DraftNode]) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for node in nodes {
        let is_select = matches!(node.role, NodeRole::Select { .. });
        match &node.guard {
            None if is_select => diagnostics.push(Diagnostic {
                code: DiagnosticCode::SelectMissingGuard,
                node_id: Some(node.node_id.clone()),
                message: format!(
                    "节点 {} 是 Select 的缺省取数节点但没有 when 守卫；显式输入时仍会执行（引擎 select.unselected_branch_runs）",
                    node.node_id
                ),
                blocking: true,
            }),
            None => {}
            Some(guard) => {
                let target = nodes.iter().find(|other| other.node_id == guard.select_node());
                let target_is_select = target
                    .map(|other| matches!(other.role, NodeRole::Select { .. }))
                    .unwrap_or(false);
                // Select 的缺省取数节点只能是自己的 `SelectElse`（导出即 gallery.when = gate.else）。
                let wrong_self = is_select
                    && (guard.select_node() != node.node_id
                        || !matches!(guard, NodeGuard::SelectElse { .. }));
                if !target_is_select || wrong_self {
                    diagnostics.push(Diagnostic {
                        code: DiagnosticCode::SelectGuardInvalid,
                        node_id: Some(node.node_id.clone()),
                        message: format!(
                            "节点 {} 的守卫引用 {} 的 {} 分支，但 {} 不是该节点的 Select 条件",
                            node.node_id,
                            guard.select_node(),
                            guard.branch(),
                            guard.select_node()
                        ),
                        blocking: true,
                    });
                }
            }
        }
    }
    diagnostics
}

fn draft_title(nodes: &[DraftNode]) -> String {
    if nodes.is_empty() {
        return "空草稿".to_string();
    }
    let steps: Vec<String> = nodes.iter().map(|node| node.title.clone()).collect();
    steps.join(" → ")
}
