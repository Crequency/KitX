//! 确认后的 Workflow（唯一事实来源的 IR 子集）与「换一张照片重复运行」。
//!
//! 关键语义（对齐 01 §3.2 / 08 §5）：
//! - Workflow 只引用**能力契约**与**绑定策略**，不写 IP / 端口；节点保存确认时的实际绑定用于核验。
//! - 每次运行都重新解析输入、重验绑定、重查 Grant，并把实际绑定写回 Trace。
//! - 绑定不匹配 → `NeedsRebind`/`Unavailable`，**绝不静默换实现**。
//! - `NodeRole::Select`（如「取最新照片」）只做值汇合：输入已提供 → `if_true`，否则 → `if_false`。
//!   要让它默认的取数节点在 `if_true` 时不执行，节点必须带 `guard=SelectElse(自己)`
//!   （导出即 `gallery.when = gate.else`）；没有守卫时取数节点照常执行。

use std::collections::{HashMap, HashSet};

use crate::autonomy::{
    ActionClass, ActionFacts, ActionRequest, ApprovalDecision, ApprovalKind, ApprovalOutcome,
    ApprovalRequest, ApprovalScope, PolicyOutcome,
};
use crate::capability::{BindingInfo, BindingPolicy, PinSpec};
use crate::draft::{
    ConfirmedApproval, DeviceHint, DraftEdge, NodeFlags, NodeGuard, NodeRole, NodeWiring,
    ReviewItem, Selector, Sensitivity, WiringSource, WorkflowInput,
};
use crate::json::Json;
use crate::model::ModelLocation;
use crate::trace::{
    ApprovalRef, CapabilityRef, InputSource, Origin, Span, SpanKind, SpanStatus, Trace, TraceInput,
    TraceOutput,
};
use crate::traits::{
    Approver, AutonomyPolicy, BindingStatus, ExecuteRequest, Executor, GrantRecord, GrantStatus,
    GrantStore,
};
use crate::value::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowParam {
    pub name: String,
    pub value: Value,
    pub derived_from_utterance: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowNode {
    pub node_id: String,
    pub capability: String,
    pub major: u32,
    pub revision: String,
    pub title: String,
    pub role: NodeRole,
    /// 条件执行守卫：Select 的缺省取数节点应为 `SelectElse { select_node: 自己 }`。
    pub guard: Option<NodeGuard>,
    pub params: Vec<WorkflowParam>,
    pub wiring: Vec<NodeWiring>,
    pub outputs: Vec<PinSpec>,
    pub permissions: Vec<String>,
    pub effects: Vec<String>,
    pub flags: NodeFlags,
    pub binding: BindingInfo,
    pub device: Option<DeviceHint>,
}

impl WorkflowNode {
    pub fn capability_ref(&self) -> CapabilityRef {
        CapabilityRef {
            capability: self.capability.clone(),
            major: self.major,
            revision: self.revision.clone(),
        }
    }

    pub fn param(&self, name: &str) -> Option<&Value> {
        self.params
            .iter()
            .find(|param| param.name == name)
            .map(|param| &param.value)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Workflow {
    pub workflow_id: String,
    pub version: u32,
    pub title: String,
    pub intent: String,
    pub from_draft: String,
    pub from_trace: String,
    pub inputs: Vec<WorkflowInput>,
    pub nodes: Vec<WorkflowNode>,
    pub edges: Vec<DraftEdge>,
    pub policy: BindingPolicy,
    pub review: Vec<ReviewItem>,
    pub created_at_ms: u64,
    /// 批准事实：确认凭证 id、确认主体、时间与过期时间。
    ///
    /// 由 `WorkflowDraft::confirm` 在宿主权威校验凭证之后写入；重跑时它仍是
    /// 「这份工作流是被谁在什么时候确认的」的唯一证据。
    pub approval: ConfirmedApproval,
}

impl Workflow {
    pub fn node(&self, node_id: &str) -> Option<&WorkflowNode> {
        self.nodes.iter().find(|node| node.node_id == node_id)
    }

    pub fn input(&self, name: &str) -> Option<&WorkflowInput> {
        self.inputs.iter().find(|input| input.name == name)
    }

    pub fn bindings(&self) -> Vec<(String, &BindingInfo)> {
        self.nodes
            .iter()
            .map(|node| (node.node_id.clone(), &node.binding))
            .collect()
    }

    /// 换参数/换输入实例化一次运行。输入在实例化时校验，避免半途失败。
    pub fn instantiate<'a>(
        &'a self,
        run_id: impl Into<String>,
        inputs: RunInputs,
    ) -> Result<WorkflowInstance<'a>, RunError> {
        WorkflowInstance::new(self, run_id, inputs)
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("workflowId", Json::str(self.workflow_id.clone())),
            ("version", Json::int(i64::from(self.version))),
            ("title", Json::str(self.title.clone())),
            ("fromDraft", Json::str(self.from_draft.clone())),
            ("fromTrace", Json::str(self.from_trace.clone())),
            ("policy", Json::str(self.policy.as_str())),
            ("approval", self.approval.to_json()),
            (
                "inputs",
                Json::arr(self.inputs.iter().map(WorkflowInput::to_json).collect()),
            ),
            (
                "nodes",
                Json::arr(
                    self.nodes
                        .iter()
                        .map(|node| {
                            Json::obj(vec![
                                ("nodeId", Json::str(node.node_id.clone())),
                                ("capability", Json::str(node.capability.clone())),
                                ("role", Json::str(node.role.as_str())),
                                (
                                    "guard",
                                    node.guard
                                        .as_ref()
                                        .map(NodeGuard::to_json)
                                        .unwrap_or(Json::Null),
                                ),
                                ("binding", node.binding.to_json()),
                                (
                                    "params",
                                    Json::object(
                                        node.params
                                            .iter()
                                            .map(|param| {
                                                (param.name.clone(), param.value.to_json())
                                            })
                                            .collect(),
                                    ),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "edges",
                Json::arr(self.edges.iter().map(DraftEdge::to_json).collect()),
            ),
        ])
    }

    pub fn render_text(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "Workflow {} v{}（策略 {}）",
            self.workflow_id,
            self.version,
            self.policy.as_str()
        )];
        lines.push(format!("  标题：{}", self.title));
        lines.push(format!(
            "  确认：{} by {}（确认时间 {}，凭证有效至 {}，草稿 {}）",
            self.approval.confirmation_id(),
            self.approval.principal(),
            self.approval.approved_at_ms(),
            self.approval.expires_at_ms(),
            self.approval.draft_id()
        ));
        for input in &self.inputs {
            lines.push(format!(
                "  输入 {}: {}（默认 {}）",
                input.name,
                input.ty,
                input.default_selector.describe()
            ));
        }
        for node in &self.nodes {
            let role = match &node.role {
                NodeRole::Step => String::new(),
                NodeRole::Select { input } => format!("［select→{input}］"),
            };
            lines.push(format!(
                "  {} {} {}{}",
                node.node_id,
                node.capability,
                role,
                match &node.binding.model {
                    Some(model) => format!("  模型 {}", model.describe()),
                    None => String::new(),
                }
            ));
        }
        lines
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunInputs {
    values: Vec<(String, Value)>,
}

impl RunInputs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(mut self, name: impl Into<String>, value: Value) -> Self {
        let name = name.into();
        self.values.retain(|(existing, _)| existing != &name);
        self.values.push((name, value));
        self
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.values
            .iter()
            .find(|(existing, _)| existing == name)
            .map(|(_, value)| value)
    }

    pub fn names(&self) -> Vec<String> {
        self.values.iter().map(|(name, _)| name.clone()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PermissionCheck {
    pub device_id: String,
    pub permission: String,
    pub status: GrantStatus,
    pub approval_id: Option<String>,
    pub auto: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelCheck {
    pub node_id: String,
    pub model_id: String,
    pub device_id: String,
    pub location: ModelLocation,
    pub expected: crate::model::ModelPlacement,
    pub matched: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunChecks {
    pub bindings_verified: bool,
    pub binding_notes: Vec<String>,
    pub model: Option<ModelCheck>,
    pub permissions: Vec<PermissionCheck>,
    /// 需要用户点确认的审批（不含 ModelDecides 自动决定）。
    pub manual_approvals: Vec<String>,
    /// ModelDecides 自动放行（留痕）。
    pub auto_approvals: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunOutcome {
    pub run_id: String,
    pub workflow_id: String,
    pub trace_id: String,
    pub outputs: Vec<(String, Value)>,
    pub span_ids: Vec<String>,
    /// select 节点当次选中的分支（node_id, "if_true" | "if_false"）。
    pub selected: Vec<(String, String)>,
    /// 未执行的能力节点：**只由 skip 事实得出**（记录为 SpanStatus::Skipped 的节点），
    /// 不由 select 分支推断；没有守卫时 if_true 的取数节点仍执行，不在本列表里。
    pub not_executed: Vec<String>,
    pub checks: RunChecks,
    pub cost_units: u64,
    pub started_ms: u64,
    pub finished_ms: u64,
}

impl RunOutcome {
    pub fn output(&self, name: &str) -> Option<&Value> {
        self.outputs
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, value)| value)
    }

    pub fn render_text(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "运行 {}（工作流 {}，{} ms，{} 个 span）",
            self.run_id,
            self.workflow_id,
            self.finished_ms.saturating_sub(self.started_ms),
            self.span_ids.len()
        )];
        for (name, value) in &self.outputs {
            lines.push(format!("  输出 {} = {}", name, value.describe()));
        }
        if !self.selected.is_empty() {
            let branches = self
                .selected
                .iter()
                .map(|(node_id, branch)| format!("{node_id}→{branch}"))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("  select 分支：{branches}"));
        }
        if let Some(model) = &self.checks.model {
            lines.push(format!(
                "  模型：{} @ {}（{}，pin={}，matched={}）",
                model.model_id,
                model.device_id,
                model.location.as_str(),
                model.expected.model_id,
                model.matched
            ));
        }
        for permission in &self.checks.permissions {
            lines.push(format!(
                "  权限：{} @ {} → {}{}",
                permission.permission,
                permission.device_id,
                match permission.status {
                    GrantStatus::Granted => "已授予",
                    GrantStatus::NotGranted => "未授予",
                    GrantStatus::Revoked => "已撤销",
                },
                match &permission.approval_id {
                    Some(id) => format!(
                        "（审批 {id}{}）",
                        if permission.auto { "，自动" } else { "" }
                    ),
                    None => "（复用既有 Grant）".to_string(),
                }
            ));
        }
        lines
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunError {
    UnknownInput(String),
    MissingInput(String),
    MissingUpstream { node_id: String, field: String },
    NeedsRebind { node_id: String, reason: String },
    Unavailable { node_id: String, reason: String },
    ApprovalDenied { node_id: String, details: String },
    Blocked { node_id: String, reason: String },
    ExecutionFailed { node_id: String, message: String },
}

impl RunError {
    pub fn message(&self) -> String {
        match self {
            RunError::UnknownInput(name) => format!("工作流没有输入 {name}"),
            RunError::MissingInput(name) => format!("缺少输入 {name}，且没有默认选择器"),
            RunError::MissingUpstream { node_id, field } => {
                format!("节点 {node_id} 的输入 {field} 没有可用的上游值")
            }
            RunError::NeedsRebind { node_id, reason } => {
                format!("节点 {node_id} 需要重绑：{reason}")
            }
            RunError::Unavailable { node_id, reason } => {
                format!("节点 {node_id} 的实现不可用：{reason}")
            }
            RunError::ApprovalDenied { node_id, details } => {
                format!("节点 {node_id} 的审批被拒绝：{details}")
            }
            RunError::Blocked { node_id, reason } => {
                format!("节点 {node_id} 被自主性策略阻止：{reason}")
            }
            RunError::ExecutionFailed { node_id, message } => {
                format!("节点 {node_id} 执行失败：{message}")
            }
        }
    }
}

pub struct RunContext<'a> {
    pub session_id: String,
    pub principal: String,
    pub now_ms: u64,
    pub grants: &'a dyn GrantStore,
    pub autonomy: &'a dyn AutonomyPolicy,
    pub approver: &'a mut dyn Approver,
    pub executor: &'a dyn Executor,
    pub trace: &'a mut Trace,
}

#[derive(Debug)]
pub struct WorkflowInstance<'a> {
    pub workflow: &'a Workflow,
    pub run_id: String,
    pub inputs: RunInputs,
}

impl<'a> WorkflowInstance<'a> {
    pub fn new(
        workflow: &'a Workflow,
        run_id: impl Into<String>,
        inputs: RunInputs,
    ) -> Result<Self, RunError> {
        for name in inputs.names() {
            if workflow.input(&name).is_none() {
                return Err(RunError::UnknownInput(name));
            }
        }
        for input in &workflow.inputs {
            let provided = inputs.get(&input.name).is_some();
            let selectable = input.produced_by.is_some()
                || !matches!(input.default_selector, Selector::Explicit);
            if !provided && !selectable {
                return Err(RunError::MissingInput(input.name.clone()));
            }
        }
        Ok(Self {
            workflow,
            run_id: run_id.into(),
            inputs,
        })
    }

    /// 执行一次：每个节点都重验绑定、重查权限、记录 Trace。
    pub fn run(&self, ctx: &mut RunContext) -> Result<RunOutcome, RunError> {
        let started_ms = ctx.now_ms;
        let mut cursor = ctx.now_ms;
        let mut produced: HashMap<(String, String), Value> = HashMap::new();
        let mut checks = RunChecks::default();
        let mut span_ids: Vec<String> = Vec::new();
        let mut selected: Vec<(String, String)> = Vec::new();
        let mut not_executed: Vec<String> = Vec::new();
        let mut value_source: HashMap<String, (String, String)> = HashMap::new();
        let mut cost_units = 0u64;
        let mut seq = 0u32;

        for node in &self.workflow.nodes {
            let select_input = match &node.role {
                NodeRole::Select { input } => Some(input.clone()),
                NodeRole::Step => None,
            };
            let provided_value = select_input
                .as_ref()
                .and_then(|input| self.inputs.get(input))
                .cloned();
            let guard_passed = match &node.guard {
                None => true,
                Some(guard) => self.guard_passes(guard),
            };
            if !guard_passed {
                // when=false：不执行能力、不解析输入。Skipped 事实是「未执行」的唯一来源。
                let mut span = Span::capability(
                    format!("{}-{}", self.run_id, node.node_id),
                    Origin::Workflow,
                    node.capability_ref(),
                    cursor,
                )
                .with_binding(node.binding.clone())
                .with_status(SpanStatus::Skipped)
                .with_skip_reason("condition_false")
                .note(format!(
                    "when=false（guard={:?}）：节点 {} 被跳过，未调用执行器",
                    node.guard, node.node_id
                ));
                span.ended_ms = cursor;
                span_ids.push(ctx.trace.record(span));
                not_executed.push(node.node_id.clone());

                if let (Some(input), Some(value)) = (&select_input, &provided_value) {
                    let control_span_id = self.record_select_control(
                        ctx,
                        &mut cursor,
                        node,
                        input,
                        "if_true",
                        value.clone(),
                        None,
                        &mut span_ids,
                    );
                    selected.push((node.node_id.clone(), "if_true".to_string()));
                    for pin in &node.outputs {
                        // Select 只汇合被选中的那个端口；gallery 的其它输出（capturedAt）
                        // 在 if_true（取数节点被跳过）时没有值，不能用 input 的图像冒充。
                        if pin.name == *input {
                            produced
                                .insert((node.node_id.clone(), pin.name.clone()), value.clone());
                        }
                    }
                    value_source
                        .insert(node.node_id.clone(), (control_span_id, "value".to_string()));
                }
                continue;
            }

            match ctx.executor.binding_status(&node.binding) {
                BindingStatus::Ready => {}
                BindingStatus::NeedsRebind { reason } => {
                    return Err(RunError::NeedsRebind {
                        node_id: node.node_id.clone(),
                        reason,
                    })
                }
                BindingStatus::Unavailable { reason } => {
                    return Err(RunError::Unavailable {
                        node_id: node.node_id.clone(),
                        reason,
                    })
                }
            }
            checks.bindings_verified = true;
            checks
                .binding_notes
                .push(format!("{}：{}", node.node_id, node.binding.describe()));

            let mut inputs: Vec<(String, Value)> = Vec::new();
            for wiring in &node.wiring {
                let value = match &wiring.source {
                    WiringSource::Input(name) => self
                        .inputs
                        .get(name)
                        .cloned()
                        .ok_or_else(|| RunError::MissingInput(name.clone()))?,
                    WiringSource::Node { node_id, field } => produced
                        .get(&(node_id.clone(), field.clone()))
                        .cloned()
                        .ok_or_else(|| RunError::MissingUpstream {
                            node_id: node.node_id.clone(),
                            field: wiring.field.clone(),
                        })?,
                };
                inputs.push((wiring.field.clone(), value));
            }

            for permission in &node.permissions {
                let status =
                    ctx.grants
                        .status(&node.binding.device_id, permission, &ctx.session_id);
                match status {
                    GrantStatus::Granted => checks.permissions.push(PermissionCheck {
                        device_id: node.binding.device_id.clone(),
                        permission: permission.clone(),
                        status,
                        approval_id: None,
                        auto: false,
                    }),
                    GrantStatus::Revoked => {
                        return Err(RunError::ApprovalDenied {
                            node_id: node.node_id.clone(),
                            details: format!("权限 {permission} 已被撤销"),
                        })
                    }
                    GrantStatus::NotGranted => {
                        let facts = node_facts(node, Some(permission.clone()));
                        let title = format!(
                            "工作流运行需要 {} 上的权限 {permission}",
                            node.binding.device_label
                        );
                        let decision = request_approval(
                            ctx,
                            &mut seq,
                            &mut cursor,
                            &node.node_id,
                            ApprovalKind::Permission,
                            ActionClass::GrantPermission,
                            title,
                            &facts,
                        )?;
                        if !decision.approved {
                            return Err(RunError::ApprovalDenied {
                                node_id: node.node_id.clone(),
                                details: decision.reason,
                            });
                        }
                        ctx.grants.record(GrantRecord {
                            device_id: node.binding.device_id.clone(),
                            permission: permission.clone(),
                            scope: decision.scope,
                            session_id: Some(ctx.session_id.clone()),
                            approval_id: decision.approval_id.clone(),
                            granted_at_ms: decision.decided_at_ms,
                        });
                        let approval_id = decision.approval_id.clone();
                        if decision.auto {
                            checks.auto_approvals.push(approval_id.clone());
                        } else {
                            checks.manual_approvals.push(approval_id.clone());
                        }
                        checks.permissions.push(PermissionCheck {
                            device_id: node.binding.device_id.clone(),
                            permission: permission.clone(),
                            status: GrantStatus::Granted,
                            approval_id: Some(approval_id),
                            auto: decision.auto,
                        });
                    }
                }
            }

            if node.flags.uses_model {
                let facts = node_facts(node, None);
                let title = format!("执行模型推理（{}）", node.title);
                let decision = request_approval(
                    ctx,
                    &mut seq,
                    &mut cursor,
                    &node.node_id,
                    ApprovalKind::ModelInvocation,
                    ActionClass::ModelInvocation,
                    title,
                    &facts,
                )?;
                if !decision.approved {
                    return Err(RunError::ApprovalDenied {
                        node_id: node.node_id.clone(),
                        details: decision.reason,
                    });
                }
                if decision.auto {
                    checks.auto_approvals.push(decision.approval_id.clone());
                } else {
                    checks.manual_approvals.push(decision.approval_id.clone());
                }
                if let Some(model) = &node.binding.model {
                    checks.model = Some(ModelCheck {
                        node_id: node.node_id.clone(),
                        model_id: model.model_id.clone(),
                        device_id: model.node_id.clone(),
                        location: model.location,
                        expected: model.clone(),
                        matched: model.location == ModelLocation::Local
                            && model.node_id == node.binding.device_id,
                    });
                }
            }

            let request = ExecuteRequest {
                capability: node.capability.clone(),
                major: node.major,
                revision: node.revision.clone(),
                binding: node.binding.clone(),
                inputs: inputs.clone(),
                run_id: self.run_id.clone(),
                principal: ctx.principal.clone(),
                deadline_ms: Some(cursor + 30_000),
            };
            let response =
                ctx.executor
                    .execute(request)
                    .map_err(|error| RunError::ExecutionFailed {
                        node_id: node.node_id.clone(),
                        message: error.message(),
                    })?;
            cost_units += response.cost_units;
            cursor = response.ended_ms.max(cursor + 1);

            let trace_inputs: Vec<TraceInput> = inputs
                .iter()
                .map(|(field, value)| {
                    let source = node
                        .wiring
                        .iter()
                        .find(|wiring| &wiring.field == field)
                        .map(|wiring| match &wiring.source {
                            // 工作流输入的值是调用方显式给的（选择器若执行过，会以 Upstream 出现）。
                            WiringSource::Input(_) => InputSource::UserChosen,
                            WiringSource::Node { node_id, field } => {
                                // select 之后，值从控制节点的 value 端口流出；否则来自能力节点输出。
                                let (span_id, port) =
                                    value_source.get(node_id).cloned().unwrap_or_else(|| {
                                        (format!("{}-{}", self.run_id, node_id), field.clone())
                                    });
                                InputSource::Upstream {
                                    span_id,
                                    field: port,
                                }
                            }
                        })
                        .unwrap_or(InputSource::Constant);
                    TraceInput::literal(field.clone(), value.clone(), source)
                })
                .collect();

            let mut span = Span::capability(
                format!("{}-{}", self.run_id, node.node_id),
                Origin::Workflow,
                node.capability_ref(),
                response.started_ms,
            )
            .with_binding(node.binding.clone())
            .with_end(response.ended_ms)
            .with_cost(response.cost_units)
            .with_inputs(trace_inputs)
            .with_outputs(
                response
                    .outputs
                    .iter()
                    .map(|(name, value)| TraceOutput::new(name.clone(), value.clone()))
                    .collect(),
            );
            if let Some(usage) = &response.model_usage {
                span = span.with_model_usage(usage.clone());
                if let Some(model) = &node.binding.model {
                    checks.model = Some(ModelCheck {
                        node_id: node.node_id.clone(),
                        model_id: usage.model_id.clone(),
                        device_id: usage.node_id.clone(),
                        location: usage.location,
                        expected: model.clone(),
                        matched: usage.model_id == model.model_id
                            && usage.node_id == model.node_id
                            && usage.location == model.location,
                    });
                }
            }
            for note in &response.notes {
                span = span.note(note.clone());
            }
            span_ids.push(ctx.trace.record(span));
            let output_span_id = format!("{}-{}", self.run_id, node.node_id);
            let first_pin = node
                .outputs
                .first()
                .map(|pin| pin.name.clone())
                .unwrap_or_default();
            value_source.insert(
                node.node_id.clone(),
                (output_span_id.clone(), first_pin.clone()),
            );

            for (name, value) in response.outputs {
                produced.insert((node.node_id.clone(), name), value);
            }

            // select 只做值汇合：if_true 时若没有 when 守卫，取数节点已经执行过；
            // 无论它跑没跑，被选中的值都由 control span 的 value 端口流向下游。
            if let NodeRole::Select { input } = &node.role {
                let (selected_branch, value, upstream) = match &provided_value {
                    Some(value) => ("if_true", value.clone(), None),
                    None => {
                        let value = produced
                            .get(&(node.node_id.clone(), first_pin.clone()))
                            .cloned()
                            .unwrap_or(Value::Unit);
                        (
                            "if_false",
                            value,
                            Some((output_span_id.clone(), first_pin.clone())),
                        )
                    }
                };
                let control_span_id = self.record_select_control(
                    ctx,
                    &mut cursor,
                    node,
                    input,
                    selected_branch,
                    value.clone(),
                    upstream,
                    &mut span_ids,
                );
                selected.push((node.node_id.clone(), selected_branch.to_string()));
                if selected_branch == "if_true" {
                    // 终端输出也必须是 select 汇合后的值（而不是刚执行过的取数结果）。
                    for pin in &node.outputs {
                        if pin.name == *input {
                            produced
                                .insert((node.node_id.clone(), pin.name.clone()), value.clone());
                        }
                    }
                }
                value_source.insert(node.node_id.clone(), (control_span_id, "value".to_string()));
            }
        }

        // 终止节点（输出没人消费）的产物就是本次运行的输出。
        let consumed: HashSet<(String, String)> = self
            .workflow
            .edges
            .iter()
            .map(|edge| (edge.from_node.clone(), edge.from_field.clone()))
            .collect();
        let mut outputs: Vec<(String, Value)> = Vec::new();
        for node in &self.workflow.nodes {
            for pin in &node.outputs {
                if consumed.contains(&(node.node_id.clone(), pin.name.clone())) {
                    continue;
                }
                if let Some(value) = produced.get(&(node.node_id.clone(), pin.name.clone())) {
                    outputs.push((pin.name.clone(), value.clone()));
                }
            }
        }

        Ok(RunOutcome {
            run_id: self.run_id.clone(),
            workflow_id: self.workflow.workflow_id.clone(),
            trace_id: ctx.trace.trace_id.clone(),
            outputs,
            span_ids,
            selected,
            not_executed,
            checks,
            cost_units,
            started_ms,
            finished_ms: cursor,
        })
    }

    /// 守卫求值：`SelectElse` 在输入**未显式提供**时为 true（默认取数节点执行），
    /// `SelectThen` 在输入显式提供时为 true。引用缺失/非 Select 节点一律按 false（校验会先阻塞）。
    fn guard_passes(&self, guard: &NodeGuard) -> bool {
        let select_node = match self.workflow.node(guard.select_node()) {
            Some(node) => node,
            None => return false,
        };
        let provided = match &select_node.role {
            NodeRole::Select { input } => self.inputs.get(input).is_some(),
            NodeRole::Step => return false,
        };
        match guard {
            NodeGuard::SelectElse { .. } => !provided,
            NodeGuard::SelectThen { .. } => provided,
        }
    }

    /// 记录 Select 控制节点的 `selected` 事实（与引擎 `node.succeeded.detail.selected` 同形）。
    /// 被跳过的取数节点另有 `SpanStatus::Skipped`；本 span 不是跳过事实。
    #[allow(clippy::too_many_arguments)]
    fn record_select_control(
        &self,
        ctx: &mut RunContext,
        cursor: &mut u64,
        node: &WorkflowNode,
        input: &str,
        selected: &str,
        value: Value,
        upstream: Option<(String, String)>,
        span_ids: &mut Vec<String>,
    ) -> String {
        let mut span = Span::control(
            format!("{}-select-{}", self.run_id, node.node_id),
            Origin::Workflow,
            *cursor,
            input,
            selected,
        )
        .with_outputs(vec![TraceOutput::new("value", value.clone())]);
        span = match upstream {
            Some((span_id, field)) => {
                span.with_inputs(vec![TraceInput::upstream(selected, span_id, field, value)])
            }
            None => span.with_inputs(vec![TraceInput::literal(
                selected,
                value,
                InputSource::UserChosen,
            )]),
        };
        span = span.note(format!(
            "select = {}（{}）：输入 {} {}",
            selected,
            node.capability,
            input,
            if selected == "if_true" {
                "由调用方显式提供"
            } else {
                "未提供，取默认来源"
            }
        ));
        span.ended_ms = *cursor;
        let span_id = span.span_id.clone();
        span_ids.push(ctx.trace.record(span));
        *cursor += 1;
        span_id
    }
}

fn node_facts(node: &WorkflowNode, permission: Option<String>) -> ActionFacts {
    let mut permissions = Vec::new();
    match permission {
        Some(permission) => permissions.push(permission),
        None => permissions.extend(node.permissions.iter().cloned()),
    }
    ActionFacts {
        capability: Some(format!("{}@{}", node.capability, node.major)),
        device_id: Some(node.binding.device_id.clone()),
        device_label: Some(node.binding.device_label.clone()),
        permissions,
        effects: node.effects.clone(),
        cost_units: 0,
        trust: None,
        model_location: node.binding.model.as_ref().map(|model| model.location),
        detail: vec![("工作流节点".to_string(), node.title.clone())],
    }
}

fn request_approval(
    ctx: &mut RunContext,
    seq: &mut u32,
    cursor: &mut u64,
    node_id: &str,
    kind: ApprovalKind,
    class: ActionClass,
    title: String,
    facts: &ActionFacts,
) -> Result<ApprovalDecision, RunError> {
    let level = ctx.autonomy.level(class);
    let decision = match ctx.autonomy.decide(class, facts) {
        PolicyOutcome::Forbidden { reason } => {
            return Err(RunError::Blocked {
                node_id: node_id.to_string(),
                reason,
            })
        }
        PolicyOutcome::Ask => {
            *seq += 1;
            let approval_id = format!("appr-{}-{}", ctx.session_id, seq);
            let request = ApprovalRequest {
                approval_id: approval_id.clone(),
                action: ActionRequest::new(class, title).with_facts(facts.clone()),
                level,
                requested_at_ms: *cursor,
            };
            let decision = ctx.approver.review(&request);
            *cursor = decision.decided_at_ms.max(*cursor) + 1;
            record_approval_span(ctx, &decision, kind, *cursor);
            decision
        }
        PolicyOutcome::AutoAllow { reason } => {
            *seq += 1;
            let decision = ApprovalDecision::auto_allow(
                format!("appr-auto-{}-{}", ctx.session_id, seq),
                ApprovalScope::Session,
                *cursor,
                reason,
            );
            *cursor += 1;
            record_approval_span(ctx, &decision, kind, *cursor);
            decision
        }
    };
    Ok(decision)
}

fn record_approval_span(
    ctx: &mut RunContext,
    decision: &ApprovalDecision,
    kind: ApprovalKind,
    at_ms: u64,
) {
    let mut span = Span::new(
        format!(
            "{}-{}-{}",
            ctx.trace.trace_id, "approval", decision.approval_id
        ),
        SpanKind::Approval,
        Origin::Workflow,
        at_ms,
    )
    .with_approval(ApprovalRef {
        approval_id: decision.approval_id.clone(),
        kind,
        outcome: if decision.approved {
            ApprovalOutcome::Approved
        } else {
            ApprovalOutcome::Denied
        },
        scope: decision.scope,
        auto: decision.auto,
    })
    .note(decision.reason.clone());
    span.ended_ms = at_ms;
    ctx.trace.record(span);
}

/// 兼容：把运行期输入转成 JSON（演示输出与测试断言用）。
pub fn inputs_to_json(inputs: &RunInputs) -> Json {
    Json::object(
        inputs
            .values
            .iter()
            .map(|(name, value)| (name.clone(), value.to_json()))
            .collect(),
    )
}

/// 供场景代码复用：输入的含义（选择器 / 显式）。
pub fn input_is_selector(input: &WorkflowInput) -> bool {
    !matches!(input.default_selector, Selector::Explicit)
}

/// 供场景代码复用：敏感输入判定。
pub fn input_is_personal(input: &WorkflowInput) -> bool {
    input.sensitivity == Sensitivity::PersonalData
}
