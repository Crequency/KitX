//! harness Workflow → `kitx_workflow::Workflow` 导出（P1-6）。
//!
//! `NodeRole::Select` 不是引擎的内建特例：引擎的 `Select` 只做值汇合，未选分支的源节点仍会执行。
//! 因此导出时把每个 Select 节点展开为规范四件套：
//!
//! ```text
//! compare(id="<n>__provided", op=IsProvided, left=Input("image")) → result: Bool
//! branch(id="<n>__gate", condition=ref(<n>__provided, "result")) → then / else
//! <capability node n>.when = ref(<n>__gate, "else")      // 关键守卫：显式输入时不执行取数节点
//! select(id="<n>__pick", condition=ref(<n>__gate, "then"),
//!        ifTrue=Input("image"), ifFalse=ref(<n>, <output pin>), type=<pin 类型>)
//! ```
//!
//! 下游连线从 `<n>.<pin>` 改指 `<n>__pick.value`；缺守卫的 Select 节点在导出前直接报错
//! （草稿阶段对应的阻塞诊断是 `select.unselected_branch_runs`）。
//!
//! 写副作用 / 需审批节点（`flags.writes_side_effects`、`requires_approval` 且非读/模型、
//! 或 effects 形如 `writes|write:*|external|destructive`）会额外生成 `<n>__approval`：
//! `NodeKind::Approval` 的 `approvalCapability` 指向该能力，`<n>.when = ref(<n>__approval, "approved")`。
//! 若该节点原本有 `when` 守卫（例如 SelectElse），守卫改挂到 Approval 上：守卫不成立时审批也跳过，
//! 节点再依赖 `approval.approved`。这样引擎的 `node.missing_approval_gate` 不会命中导出的写节点。

use std::collections::HashMap;

use kitx_workflow::{
    CapabilityRef as EngineCapabilityRef, CompareOp, InputDecl, Node, NodeKind, OutputDecl,
    PortType, Source, Workflow as EngineWorkflow,
};

use crate::draft::{
    DraftEdge, DraftNode, NodeGuard, NodeRole, Selector, WiringSource, WorkflowDraft, WorkflowInput,
};
use crate::value::Value;
use crate::workflow::{Workflow, WorkflowNode};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportError {
    /// Select 的缺省取数节点没有 when 守卫（显式输入时仍会执行）。
    MissingGuard { node_id: String },
    /// 守卫引用的 Select 节点不存在。
    MissingGuardTarget {
        node_id: String,
        select_node: String,
    },
    /// 守卫引用的节点不是 Select。
    GuardTargetNotSelect {
        node_id: String,
        select_node: String,
    },
    /// Select 节点的守卫必须引用它自己的条件（`gallery.when = gate.else`）。
    GuardNotOwnSelect {
        node_id: String,
        select_node: String,
    },
    /// Select 节点没有可用于 ifFalse 的输出引脚。
    MissingOutput { node_id: String },
    /// 草稿节点没有绑定（未确认的草稿可能还没补全绑定）。
    DraftMissingBinding { node_id: String },
    /// 参数里仍有脱敏占位，不能导出为字面量。
    UnresolvedRedacted { node_id: String, param: String },
}

impl ExportError {
    pub fn message(&self) -> String {
        match self {
            ExportError::MissingGuard { node_id } => format!(
                "节点 {node_id} 是 Select 的缺省取数节点但没有 when 守卫（select.unselected_branch_runs）；导出被拒绝"
            ),
            ExportError::MissingGuardTarget {
                node_id,
                select_node,
            } => format!("节点 {node_id} 的守卫引用了不存在的 Select 节点 {select_node}"),
            ExportError::GuardTargetNotSelect {
                node_id,
                select_node,
            } => format!("节点 {node_id} 的守卫引用的 {select_node} 不是 Select 节点"),
            ExportError::GuardNotOwnSelect {
                node_id,
                select_node,
            } => format!("Select 节点 {node_id} 的守卫必须引用自己的条件，而不是 {select_node}"),
            ExportError::MissingOutput { node_id } => {
                format!("Select 节点 {node_id} 没有输出引脚，无法生成 ifFalse")
            }
            ExportError::DraftMissingBinding { node_id } => {
                format!("草稿节点 {node_id} 没有绑定，无法导出")
            }
            ExportError::UnresolvedRedacted { node_id, param } => format!(
                "节点 {node_id} 的参数 {param} 是脱敏占位，不能导出为字面量；请重新提供该值"
            ),
        }
    }
}

struct SelectExpansion {
    provided: String,
    gate: String,
    pick: String,
    pin: String,
}

impl Workflow {
    /// 导出为引擎 IR（类型化 `kitx_workflow::Workflow`）。
    ///
    /// 只导出图语义与类型；绑定策略与实际绑定仍由 harness 的 `Workflow` 保存与复验。
    /// 缺守卫的 Select 节点会返回 `ExportError::MissingGuard`（不会悄悄生成一张会取照片的图）。
    pub fn to_engine_workflow(&self) -> Result<EngineWorkflow, ExportError> {
        export_graph(
            &self.workflow_id,
            &self.title,
            &self.intent,
            &self.nodes,
            &self.inputs,
            &self.edges,
        )
    }
}

/// 从节点与输入直接导出引擎 IR（不要求「已确认」的审批事实）。
///
/// 给 `WorkflowDraft::to_engine_workflow_unconfirmed` 与会话草稿存储使用；确认仍由
/// 宿主权威 + `WorkflowDraft::confirm` 负责。
pub fn export_graph(
    workflow_id: &str,
    title: &str,
    intent: &str,
    nodes: &[WorkflowNode],
    inputs: &[WorkflowInput],
    edges: &[DraftEdge],
) -> Result<EngineWorkflow, ExportError> {
    let mut used_ids: Vec<String> = nodes.iter().map(|node| node.node_id.clone()).collect();
    let mut expansions: HashMap<String, SelectExpansion> = HashMap::new();

    for node in nodes {
        for param in &node.params {
            if param.value.contains_redacted() {
                return Err(ExportError::UnresolvedRedacted {
                    node_id: node.node_id.clone(),
                    param: param.name.clone(),
                });
            }
        }
        if let NodeRole::Select { input } = &node.role {
            if node.guard.is_none() {
                return Err(ExportError::MissingGuard {
                    node_id: node.node_id.clone(),
                });
            }
            let pin = node
                .outputs
                .iter()
                .find(|pin| pin.name == *input)
                .or_else(|| node.outputs.first())
                .ok_or_else(|| ExportError::MissingOutput {
                    node_id: node.node_id.clone(),
                })?;
            let provided = derived_node_id(&node.node_id, "__provided", &mut used_ids);
            let gate = derived_node_id(&node.node_id, "__gate", &mut used_ids);
            let pick = derived_node_id(&node.node_id, "__pick", &mut used_ids);
            expansions.insert(
                node.node_id.clone(),
                SelectExpansion {
                    provided,
                    gate,
                    pick,
                    pin: pin.name.clone(),
                },
            );
        }
    }

    for node in nodes {
        let Some(guard) = &node.guard else {
            continue;
        };
        let target = nodes
            .iter()
            .find(|candidate| candidate.node_id == guard.select_node())
            .ok_or_else(|| ExportError::MissingGuardTarget {
                node_id: node.node_id.clone(),
                select_node: guard.select_node().to_string(),
            })?;
        if !matches!(target.role, NodeRole::Select { .. }) {
            return Err(ExportError::GuardTargetNotSelect {
                node_id: node.node_id.clone(),
                select_node: guard.select_node().to_string(),
            });
        }
        if matches!(node.role, NodeRole::Select { .. })
            && (guard.select_node() != node.node_id
                || !matches!(guard, NodeGuard::SelectElse { .. }))
        {
            return Err(ExportError::GuardNotOwnSelect {
                node_id: node.node_id.clone(),
                select_node: guard.select_node().to_string(),
            });
        }
    }

    let mut engine = EngineWorkflow::new(workflow_id.to_string(), title.to_string());
    if !intent.is_empty() {
        engine = engine.with_description(intent.to_string());
    }
    for input in inputs {
        let mut decl = InputDecl::new(input.name.clone(), port_type(&input.ty));
        if input.produced_by.is_some() || !matches!(input.default_selector, Selector::Explicit) {
            // 默认来源在图上（Select 的 if_false）；显式提供与否由 IsProvided 判定。
            decl = decl.into_optional();
        }
        if !input.description.is_empty() {
            decl = decl.with_description(input.description.clone());
        }
        engine = engine.with_input(decl);
    }

    for node in nodes {
        // 写副作用/需审批节点：引擎新规则要求 effectful 节点有 Approval 祖先。
        // 若节点本来有 when 守卫（如 SelectElse），把守卫挪到 Approval 上：
        // 条件不成立时审批也跳过，节点改为依赖 approval.approved（不再直接引用 gate.else）。
        let approval_id = if node_requires_approval(node) {
            let approval_id = derived_node_id(&node.node_id, "__approval", &mut used_ids);
            let mut approval = Node::approval(approval_id.clone(), approval_prompt(node));
            if let NodeKind::Approval {
                capability: target, ..
            } = &mut approval.kind
            {
                *target = Some(EngineCapabilityRef::new(
                    node.capability.clone(),
                    node.major,
                ));
            }
            if let Some(guard) = &node.guard {
                approval = approval.with_when(guard_source(node, guard, &expansions)?);
            }
            engine = engine.with_node(approval);
            Some(approval_id)
        } else {
            None
        };

        if let Some(expansion) = expansions.get(&node.node_id) {
            let input = select_input(node);
            engine = engine.with_node(
                Node::compare(
                    expansion.provided.clone(),
                    CompareOp::IsProvided,
                    Source::input(input.clone()),
                    None,
                )
                .with_label(format!("{}：是否显式提供 {}", node.node_id, input)),
            );
            engine = engine.with_node(
                Node::branch(
                    expansion.gate.clone(),
                    Source::reference(expansion.provided.clone(), "result"),
                )
                .with_label(format!("{}：IsProvided 分支", node.node_id)),
            );
        }

        let mut capability = Node::capability(
            node.node_id.clone(),
            EngineCapabilityRef::new(node.capability.clone(), node.major),
        )
        .with_label(node.title.clone());
        for param in &node.params {
            capability = capability.with_binding(
                param.name.clone(),
                Source::Literal(value_to_engine_json(&param.value)),
            );
        }
        for wiring in &node.wiring {
            let source = match &wiring.source {
                WiringSource::Input(name) => Source::input(name.clone()),
                WiringSource::Node { node_id, field } => match expansions.get(node_id) {
                    Some(expansion) => Source::reference(expansion.pick.clone(), "value"),
                    None => Source::reference(node_id.clone(), field.clone()),
                },
            };
            capability = capability.with_binding(wiring.field.clone(), source);
        }
        if let Some(approval_id) = &approval_id {
            capability = capability.with_when(Source::reference(approval_id.clone(), "approved"));
        } else if let Some(guard) = &node.guard {
            capability = capability.with_when(guard_source(node, guard, &expansions)?);
        }
        engine = engine.with_node(capability);

        if let Some(expansion) = expansions.get(&node.node_id) {
            let input = select_input(node);
            let pin_ty = node
                .outputs
                .iter()
                .find(|pin| pin.name == expansion.pin)
                .map(|pin| pin.ty.clone())
                .unwrap_or_else(|| "Json".to_string());
            let pick = Node::select(
                expansion.pick.clone(),
                Source::reference(expansion.gate.clone(), "then"),
                Source::input(input.clone()),
                Source::reference(node.node_id.clone(), expansion.pin.clone()),
            )
            .with_select_type(port_type(&pin_ty))
            .with_label(format!("{}：汇合显式 {} 与默认取数", node.node_id, input));
            engine = engine.with_node(pick);
        }
    }

    let consumed: Vec<(String, String)> = edges
        .iter()
        .map(|edge| (edge.from_node.clone(), edge.from_field.clone()))
        .collect();
    let mut output_names: Vec<String> = Vec::new();
    for node in nodes {
        if let Some(expansion) = expansions.get(&node.node_id) {
            let pin = node
                .outputs
                .iter()
                .find(|pin| pin.name == expansion.pin)
                .ok_or_else(|| ExportError::MissingOutput {
                    node_id: node.node_id.clone(),
                })?;
            if consumed.contains(&(node.node_id.clone(), pin.name.clone())) {
                continue;
            }
            let name = unique_output_name(&pin.name, &node.node_id, &mut output_names);
            engine = engine.with_output(OutputDecl::new(
                name,
                port_type(&pin.ty),
                expansion.pick.clone(),
                "value",
            ));
            continue;
        }
        for pin in &node.outputs {
            if consumed.contains(&(node.node_id.clone(), pin.name.clone())) {
                continue;
            }
            let name = unique_output_name(&pin.name, &node.node_id, &mut output_names);
            engine = engine.with_output(OutputDecl::new(
                name,
                port_type(&pin.ty),
                node.node_id.clone(),
                pin.name.clone(),
            ));
        }
    }

    Ok(engine)
}

fn select_input(node: &WorkflowNode) -> String {
    match &node.role {
        NodeRole::Select { input } => input.clone(),
        NodeRole::Step => String::new(),
    }
}

fn guard_source(
    node: &WorkflowNode,
    guard: &NodeGuard,
    expansions: &HashMap<String, SelectExpansion>,
) -> Result<Source, ExportError> {
    let target =
        expansions
            .get(guard.select_node())
            .ok_or_else(|| ExportError::MissingGuardTarget {
                node_id: node.node_id.clone(),
                select_node: guard.select_node().to_string(),
            })?;
    Ok(Source::reference(target.gate.clone(), guard.branch()))
}

/// 写副作用 / 需审批的节点：引擎会要求它有一个 Approval 祖先。
///
/// 读个人数据与模型调用在 harness 里也会 `requires_approval`（Grant / ModelDecides），
/// 但不属于引擎的 effectful 写门禁；这里只给写类节点注入 Approval，避免改变 Select 的跳过原因
/// 以及把模型自动放行误变成人工 denial。
fn node_requires_approval(node: &WorkflowNode) -> bool {
    node.flags.writes_side_effects
        || node
            .effects
            .iter()
            .any(|effect| effect_requires_approval(effect))
        || (node.flags.requires_approval
            && !node.flags.reads_personal_data
            && !node.flags.uses_model)
}

fn effect_requires_approval(effect: &str) -> bool {
    let effect = effect.trim();
    matches!(effect, "writes" | "external" | "destructive")
        || effect.starts_with("write:")
        || effect.starts_with("external:")
        || effect.starts_with("destructive:")
}

fn approval_prompt(node: &WorkflowNode) -> String {
    format!(
        "允许执行「{}」（{}@{}）？",
        node.title, node.capability, node.major
    )
}

fn derived_node_id(base: &str, suffix: &str, used: &mut Vec<String>) -> String {
    let max_base = kitx_workflow::MAX_NODE_ID.saturating_sub(suffix.chars().count());
    let stem: String = base.chars().take(max_base).collect();
    let mut candidate = format!("{stem}{suffix}");
    let mut counter = 2u32;
    while used.contains(&candidate) {
        let tail = format!("{suffix}{counter}");
        let max_base = kitx_workflow::MAX_NODE_ID.saturating_sub(tail.chars().count());
        let stem: String = base.chars().take(max_base).collect();
        candidate = format!("{stem}{tail}");
        counter += 1;
    }
    used.push(candidate.clone());
    candidate
}

fn unique_output_name(base: &str, node_id: &str, used: &mut Vec<String>) -> String {
    if !used.iter().any(|existing| existing == base) {
        used.push(base.to_string());
        return base.to_string();
    }
    let candidate = format!("{base}_{node_id}");
    if !used.iter().any(|existing| existing == &candidate) {
        used.push(candidate.clone());
        return candidate;
    }
    let mut counter = 2u32;
    loop {
        let candidate = format!("{base}_{node_id}_{counter}");
        if !used.iter().any(|existing| existing == &candidate) {
            used.push(candidate.clone());
            return candidate;
        }
        counter += 1;
    }
}

/// harness 的字符串类型名 → 引擎 `PortType`。未知类型退化为 `Json`（类型已由 harness 校验过）。
fn port_type(name: &str) -> PortType {
    let trimmed = name.trim();
    match trimmed {
        "Text" | "String" => PortType::string(),
        "Bool" => PortType::bool_(),
        "Int" | "Int64" => PortType::i64_(),
        "UInt32" => PortType::u32_(),
        "UInt64" => PortType::u64_(),
        "Float" | "Float64" => PortType::f64_(),
        "DateTime" => PortType::datetime(),
        "Unit" => PortType::unit(),
        other => match other
            .strip_prefix("ResourceRef<")
            .and_then(|rest| rest.strip_suffix('>'))
        {
            Some(media) => {
                let media_type = if media.contains('/') {
                    media.to_string()
                } else {
                    format!("{media}/*")
                };
                // standard 契约的 image ResourceRef 带 immutable:true（mediaType 是 image/*），
                // 引擎的 PortType 按 KTM 精确比较；只写 mediaType 会与真实 catalog 的类型不相等。
                immutable_resource_type(&media_type)
            }
            None => PortType::json(),
        },
    }
}

fn value_to_engine_json(value: &Value) -> kitx_workflow::JsonValue {
    let text = value.to_plain_json().render();
    kitx_workflow::kitx_standard::json::parse_json(&text).unwrap_or(kitx_workflow::JsonValue::Null)
}

fn immutable_resource_type(media_type: &str) -> PortType {
    let json = kitx_workflow::JsonValue::Object(vec![
        (
            "kind".to_string(),
            kitx_workflow::JsonValue::String("resourceRef".to_string()),
        ),
        (
            "constraints".to_string(),
            kitx_workflow::JsonValue::Object(vec![
                (
                    "mediaType".to_string(),
                    kitx_workflow::JsonValue::String(media_type.to_string()),
                ),
                (
                    "immutable".to_string(),
                    kitx_workflow::JsonValue::Bool(true),
                ),
            ]),
        ),
    ]);
    PortType::from_json(&json).unwrap_or_else(|_| PortType::resource_ref(Some(media_type)))
}

// 让编译器检查 NodeGuard 的两种分支名与引擎端口一致。
#[allow(dead_code)]
fn guard_branch_name(guard: &NodeGuard) -> &'static str {
    guard.branch()
}

impl WorkflowDraft {
    /// 把草稿当前图导出成引擎 IR，**不产生确认事实**。
    ///
    /// 这是给「会话草稿存储 / 预览」用的：草稿尚未确认，导出结果只应放进 pending draft，
    /// 不能被当成 `WorkflowDraft::confirm` 的产物；确认仍必须经宿主权威校验。
    pub fn to_engine_workflow_unconfirmed(&self) -> Result<EngineWorkflow, ExportError> {
        let nodes: Vec<WorkflowNode> = self
            .nodes
            .iter()
            .map(node_from_draft)
            .collect::<Result<Vec<_>, _>>()?;
        export_graph(
            &format!("wf-{}", self.draft_id),
            &self.title,
            &self.intent,
            &nodes,
            &self.inputs,
            &self.edges,
        )
    }
}

fn node_from_draft(node: &DraftNode) -> Result<WorkflowNode, ExportError> {
    let binding = node
        .binding
        .clone()
        .ok_or_else(|| ExportError::DraftMissingBinding {
            node_id: node.node_id.clone(),
        })?;
    Ok(WorkflowNode {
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
            .map(|param| crate::workflow::WorkflowParam {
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
        binding,
        device: node.device.clone(),
    })
}
