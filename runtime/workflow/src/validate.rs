//! 图校验：结构、端口、类型、引用、权能、资源、无环。
//!
//! 这是 Workflow Runtime 的守门员（pandecta 08 §7「Node 完成类型检查、绑定、权限复核、
//! 预算」）。它只做**离线可判定**的检查，不调用任何 Provider；运行期仍需复核权限与预算。
//!
//! 校验不修改调用方的图：内部先 clone + normalize，再在规范化后的图上检查，
//! 因此 order 与执行引擎看到的图完全一致。

use std::collections::{HashMap, VecDeque};

use kitx_standard::json::JsonValue;

use crate::ir::{
    Node, NodeKind, NodeSignature, OnError, Source, Workflow, MAX_EDGES, MAX_NODES, WORKFLOW_SCHEMA,
};
use crate::json_util::{string_array, Obj};
use crate::ports::CapabilityCatalog;
use crate::text::template_placeholders;
use crate::types::PortType;

/// 一条校验结论的严重程度。只有 Error 会阻止执行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationIssue {
    pub code: String,
    pub severity: Severity,
    pub message: String,
    pub node_id: Option<String>,
    pub edge_id: Option<String>,
    /// 定位串，例如 nodes[2].bindings[0].source。
    pub path: Option<String>,
}

impl ValidationIssue {
    pub fn new(code: impl Into<String>, severity: Severity, message: impl Into<String>) -> Self {
        ValidationIssue {
            code: code.into(),
            severity,
            message: message.into(),
            node_id: None,
            edge_id: None,
            path: None,
        }
    }

    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        ValidationIssue::new(code, Severity::Error, message)
    }

    pub fn warning(code: impl Into<String>, message: impl Into<String>) -> Self {
        ValidationIssue::new(code, Severity::Warning, message)
    }

    pub fn info(code: impl Into<String>, message: impl Into<String>) -> Self {
        ValidationIssue::new(code, Severity::Info, message)
    }

    pub fn at_node(mut self, node_id: impl Into<String>) -> Self {
        self.node_id = Some(node_id.into());
        self
    }

    pub fn at_edge(mut self, edge_id: impl Into<String>) -> Self {
        self.edge_id = Some(edge_id.into());
        self
    }

    pub fn at_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("code", self.code.clone())
            .str("severity", self.severity.as_str())
            .str("message", self.message.clone())
            .opt_str("nodeId", self.node_id.clone())
            .opt_str("edgeId", self.edge_id.clone())
            .opt_str("path", self.path.clone())
            .build()
    }
}

/// 执行这张图「需要什么」——直接服务 M4 验收里「指出缺失实现，按策略申请安装和授权」。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Requirements {
    /// 引用到的能力契约（kitx.ns.name@1），保持出现顺序。
    pub capabilities: Vec<String>,
    /// 需要的权限 scope。
    pub permissions: Vec<String>,
    /// 声明的副作用类别。
    pub effects: Vec<String>,
    /// 涉及资源种类（image / file / ...）。
    pub resources: Vec<String>,
    /// 图里显式的 Approval 节点 id。
    pub approvals: Vec<String>,
    /// 契约 semantics.approval = required 的能力（kitx.ns.name@1）。
    ///
    /// 只是事实：要不要弹窗、按什么档位询问，由 AutonomyLevel / BaselineGuard 决定。
    pub contract_approval: Vec<String>,
    /// 目录里还解析不到的能力（能力缺口）。
    pub unresolved: Vec<String>,
}

impl Requirements {
    pub fn needs_approval(&self) -> bool {
        !self.approvals.is_empty() || !self.contract_approval.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.capabilities.is_empty()
            && self.permissions.is_empty()
            && self.effects.is_empty()
            && self.resources.is_empty()
            && self.approvals.is_empty()
            && self.contract_approval.is_empty()
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .value("capabilities", string_array(&self.capabilities))
            .value("permissions", string_array(&self.permissions))
            .value("effects", string_array(&self.effects))
            .value("resources", string_array(&self.resources))
            .value("approvals", string_array(&self.approvals))
            .value("contractApproval", string_array(&self.contract_approval))
            .value("unresolved", string_array(&self.unresolved))
            .build()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ValidationReport {
    pub issues: Vec<ValidationIssue>,
    /// 拓扑序（无环时非空）；执行引擎按它调度。
    pub order: Vec<String>,
    pub requirements: Requirements,
    /// normalize 自动补全的边数（>0 说明作者漏写了边，但图仍可执行）。
    pub normalized_edges: usize,
}

impl ValidationReport {
    pub fn new() -> Self {
        ValidationReport::default()
    }

    pub fn push(&mut self, issue: ValidationIssue) {
        self.issues.push(issue);
    }

    pub fn is_valid(&self) -> bool {
        !self
            .issues
            .iter()
            .any(|issue| issue.severity == Severity::Error)
    }

    pub fn error_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.severity == Severity::Warning)
            .count()
    }

    pub fn errors(&self) -> Vec<&ValidationIssue> {
        self.issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
            .collect()
    }

    pub fn warnings(&self) -> Vec<&ValidationIssue> {
        self.issues
            .iter()
            .filter(|issue| issue.severity == Severity::Warning)
            .collect()
    }

    pub fn has_code(&self, code: &str) -> bool {
        self.issues.iter().any(|issue| issue.code == code)
    }

    /// 首条错误的可读摘要。
    pub fn first_error(&self) -> Option<String> {
        self.errors()
            .first()
            .map(|issue| format!("{}: {}", issue.code, issue.message))
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .bool("valid", self.is_valid())
            .u64("errorCount", self.error_count() as u64)
            .u64("warningCount", self.warning_count() as u64)
            .u64("normalizedEdges", self.normalized_edges as u64)
            .value(
                "issues",
                JsonValue::Array(self.issues.iter().map(|issue| issue.to_json()).collect()),
            )
            .value("order", string_array(&self.order))
            .value("requirements", self.requirements.to_json())
            .build()
    }
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

/// 校验一张图。内部会先规范化（补数据边），再在规范化后的图上检查。
pub fn validate(workflow: &Workflow, catalog: &dyn CapabilityCatalog) -> ValidationReport {
    let mut report = ValidationReport::new();
    // normalize 会按“同一输入端口先到先得”去重；因此显式重复边必须在此之前报错，
    // 否则错误接线会被静默丢弃。
    check_raw_duplicate_edges(workflow, &mut report);
    let mut normalized = workflow.clone();
    let added = normalized.normalize();
    report.normalized_edges = added;
    if added > 0 {
        report.push(ValidationIssue::info(
            "workflow.normalized",
            format!("按绑定补全了 {} 条缺失的数据边", added),
        ));
    }
    validate_normalized(&normalized, catalog, &mut report);
    report
}

fn check_raw_duplicate_edges(workflow: &Workflow, report: &mut ValidationReport) {
    let mut used_inputs: Vec<(String, String)> = Vec::new();
    for (index, edge) in workflow.edges.iter().enumerate() {
        if edge.to_port == crate::ir::WHEN_PORT || edge.to_port == crate::ir::DEP_PORT {
            continue;
        }
        let key = (edge.to_node.clone(), edge.to_port.clone());
        if used_inputs.iter().any(|existing| existing == &key) {
            report.push(
                ValidationIssue::error(
                    "edge.duplicate_input",
                    format!("输入端口 {}.{} 有多条数据边", edge.to_node, edge.to_port),
                )
                .at_edge(edge.id.clone())
                .at_path(format!("edges[{index}]")),
            );
        } else {
            used_inputs.push(key);
        }
    }
}

fn validate_normalized(
    workflow: &Workflow,
    catalog: &dyn CapabilityCatalog,
    report: &mut ValidationReport,
) {
    check_header(workflow, report);
    check_nodes(workflow, report);
    check_declarations(workflow, report);
    let signatures = collect_signatures(workflow, catalog, report);
    check_bindings(workflow, &signatures, report);
    check_edges(workflow, &signatures, report);
    check_outputs(workflow, &signatures, report);
    check_conditions(workflow, &signatures, report);
    check_selects(workflow, &signatures, report);
    check_approval_gates(workflow, catalog, report);
    check_policies(workflow, report);
    check_on_error(workflow, report);
    collect_requirements(workflow, catalog, report);

    match topological_order(workflow) {
        Ok(order) => report.order = order,
        Err(remaining) => report.push(
            ValidationIssue::error(
                "edge.cycle",
                format!("数据流图存在环，以下节点无法排序：{}", remaining.join(", ")),
            )
            .at_path("edges"),
        ),
    }
}

// ---------------------------------------------------------------------------
// 各项检查
// ---------------------------------------------------------------------------

fn check_header(workflow: &Workflow, report: &mut ValidationReport) {
    if workflow.schema != WORKFLOW_SCHEMA {
        report.push(ValidationIssue::error(
            "workflow.schema",
            format!(
                "不支持的 workflow schema：{}（期望 {}）",
                workflow.schema, WORKFLOW_SCHEMA
            ),
        ));
    }
    if workflow.id.trim().is_empty() {
        report.push(ValidationIssue::error(
            "workflow.id",
            "workflow.id 不能为空",
        ));
    }
    if workflow.nodes.is_empty() {
        report.push(ValidationIssue::error("workflow.empty", "图里没有任何节点"));
    }
    if workflow.nodes.len() > MAX_NODES {
        report.push(ValidationIssue::error(
            "workflow.too_many_nodes",
            format!("节点数 {} 超过上限 {}", workflow.nodes.len(), MAX_NODES),
        ));
    }
    if workflow.edges.len() > MAX_EDGES {
        report.push(ValidationIssue::error(
            "workflow.too_many_edges",
            format!("数据边数 {} 超过上限 {}", workflow.edges.len(), MAX_EDGES),
        ));
    }
}

fn check_nodes(workflow: &Workflow, report: &mut ValidationReport) {
    let mut seen: Vec<String> = Vec::new();
    for (index, node) in workflow.nodes.iter().enumerate() {
        let path = format!("nodes[{}]", index);
        if node.id.trim().is_empty() {
            report
                .push(ValidationIssue::error("node.id", "节点 id 不能为空").at_path(path.clone()));
            continue;
        }
        if node.id.chars().count() > crate::ir::MAX_NODE_ID {
            report.push(
                ValidationIssue::error(
                    "node.id_too_long",
                    format!("节点 id 超过 {} 个字符", crate::ir::MAX_NODE_ID),
                )
                .at_node(node.id.clone())
                .at_path(path.clone()),
            );
        }
        if seen.iter().any(|existing| existing == &node.id) {
            report.push(
                ValidationIssue::error("node.duplicate_id", format!("节点 id 重复：{}", node.id))
                    .at_node(node.id.clone())
                    .at_path(path.clone()),
            );
        } else {
            seen.push(node.id.clone());
        }
        if let Some(timeout) = node.timeout_ms {
            if timeout == 0 {
                report.push(
                    ValidationIssue::error("node.timeout", "timeoutMs 必须大于 0")
                        .at_node(node.id.clone()),
                );
            }
        }
        if let Some(retry) = node.retry {
            if retry.max_attempts == 0 || retry.max_attempts > 8 {
                report.push(
                    ValidationIssue::error(
                        "node.retry",
                        format!(
                            "retry.maxAttempts 必须在 1..=8，当前 {}",
                            retry.max_attempts
                        ),
                    )
                    .at_node(node.id.clone()),
                );
            }
        }
        if let NodeKind::Map {
            max_items,
            concurrency,
            item_port,
            ..
        } = &node.kind
        {
            if *max_items == 0 || *max_items > 1024 {
                report.push(
                    ValidationIssue::error(
                        "map.max_items",
                        format!("map.maxItems 必须在 1..=1024，当前 {}", max_items),
                    )
                    .at_node(node.id.clone()),
                );
            }
            if *concurrency == 0 || *concurrency > 16 {
                report.push(
                    ValidationIssue::error(
                        "map.concurrency",
                        format!("map.concurrency 必须在 1..=16，当前 {}", concurrency),
                    )
                    .at_node(node.id.clone()),
                );
            }
            if item_port.trim().is_empty() {
                report.push(
                    ValidationIssue::error("map.item_port", "map.itemPort 不能为空")
                        .at_node(node.id.clone()),
                );
            }
        }
        if let NodeKind::Compare {
            op, left, right, ..
        } = &node.kind
        {
            if op.needs_right() && right.is_none() {
                report.push(
                    ValidationIssue::error(
                        "compare.missing_right",
                        format!("谓词 {} 需要 right 操作数", op.as_str()),
                    )
                    .at_node(node.id.clone()),
                );
            }
            if op.needs_input_operand() {
                if !matches!(left, Source::Input { .. }) {
                    report.push(
                        ValidationIssue::error(
                            "compare.is_provided_requires_input",
                            format!(
                                "谓词 {} 的左操作数必须是工作流输入（Source::Input），节点 {} 给的不是",
                                op.as_str(),
                                node.id
                            ),
                        )
                        .at_node(node.id.clone()),
                    );
                }
                if right.is_some() {
                    report.push(
                        ValidationIssue::error(
                            "compare.is_provided_takes_no_right",
                            format!("谓词 {} 不接受 right 操作数", op.as_str()),
                        )
                        .at_node(node.id.clone()),
                    );
                }
            }
        }

        if let NodeKind::Select { ty, .. } = &node.kind {
            if ty.is_none() {
                report.push(
                    ValidationIssue::info(
                        "select.untyped_output",
                        format!(
                            "汇合节点 {} 未声明输出类型，value 端口按 Json 处理；下游需要具体类型时请用 with_select_type 声明",
                            node.id
                        ),
                    )
                    .at_node(node.id.clone()),
                );
            }
        }
        if let NodeKind::Approval { prompt, .. } = &node.kind {
            if prompt.trim().is_empty() {
                report.push(
                    ValidationIssue::error("approval.prompt", "审批节点的 prompt 不能为空")
                        .at_node(node.id.clone()),
                );
            }
        }
    }
}

fn check_declarations(workflow: &Workflow, report: &mut ValidationReport) {
    let mut input_names: Vec<String> = Vec::new();
    for (index, input) in workflow.inputs.iter().enumerate() {
        let path = format!("inputs[{}]", index);
        if input.name.trim().is_empty() {
            report.push(ValidationIssue::error("input.name", "输入名不能为空").at_path(path));
            continue;
        }
        if input_names.iter().any(|existing| existing == &input.name) {
            report.push(
                ValidationIssue::error(
                    "input.duplicate_name",
                    format!("工作流输入名重复：{}", input.name),
                )
                .at_path(path.clone()),
            );
        } else {
            input_names.push(input.name.clone());
        }
        if let Some(default) = &input.default {
            if let Err(message) = input.ty.check_value(default) {
                report.push(
                    ValidationIssue::error(
                        "input.default_type",
                        format!("输入 {} 的默认值与类型不符：{}", input.name, message),
                    )
                    .at_path(path.clone()),
                );
            }
            if input.required {
                report.push(ValidationIssue::warning(
                    "input.required_with_default",
                    format!(
                        "输入 {} 声明必填又给了默认值，默认值只有在缺省时才会用到",
                        input.name
                    ),
                ));
            }
        }
    }

    let mut variable_names: Vec<String> = Vec::new();
    for (index, variable) in workflow.variables.iter().enumerate() {
        let path = format!("variables[{}]", index);
        if variable.name.trim().is_empty() {
            report.push(ValidationIssue::error("variable.name", "变量名不能为空").at_path(path));
            continue;
        }
        if variable_names
            .iter()
            .any(|existing| existing == &variable.name)
        {
            report.push(
                ValidationIssue::error(
                    "variable.duplicate_name",
                    format!("变量名重复：{}", variable.name),
                )
                .at_path(path.clone()),
            );
        } else {
            variable_names.push(variable.name.clone());
        }
        if let Err(message) = variable.ty.check_value(&variable.initial) {
            report.push(
                ValidationIssue::error(
                    "variable.initial_type",
                    format!("变量 {} 的初值与类型不符：{}", variable.name, message),
                )
                .at_path(path),
            );
        }
    }

    let mut output_names: Vec<String> = Vec::new();
    for (index, output) in workflow.outputs.iter().enumerate() {
        let path = format!("outputs[{}]", index);
        if output.name.trim().is_empty() {
            report.push(ValidationIssue::error("output.name", "输出名不能为空").at_path(path));
            continue;
        }
        if output_names.iter().any(|existing| existing == &output.name) {
            report.push(
                ValidationIssue::error(
                    "output.duplicate_name",
                    format!("输出名重复：{}", output.name),
                )
                .at_path(path),
            );
        } else {
            output_names.push(output.name.clone());
        }
    }

    let mut binding_keys: Vec<String> = Vec::new();
    for binding in workflow.bindings.iter() {
        let key = binding.capability.key();
        if binding_keys.iter().any(|existing| existing == &key) {
            report.push(ValidationIssue::error(
                "binding.duplicate",
                format!("同一能力出现了多条绑定声明：{}", key),
            ));
        } else {
            binding_keys.push(key);
        }
        if binding.policy == crate::ir::BindingPolicy::Pinned
            && (binding.provider_id.is_none() || binding.contract_digest.is_none())
        {
            report.push(ValidationIssue::warning(
                "binding.pinned_incomplete",
                format!(
                    "绑定 {} 声明 pinned 但缺少 providerId 或 contractDigest，运行期只能降级为 needs_rebind",
                    binding.capability.key()
                ),
            ));
        }
    }
}

fn collect_signatures(
    workflow: &Workflow,
    catalog: &dyn CapabilityCatalog,
    report: &mut ValidationReport,
) -> HashMap<String, NodeSignature> {
    let mut signatures: HashMap<String, NodeSignature> = HashMap::new();
    for node in workflow.nodes.iter() {
        match &node.kind {
            NodeKind::Capability {
                capability,
                signature: declared,
                ..
            } => match catalog.resolve(&capability.capability, capability.major) {
                Some(actual) => {
                    if let Some(declared) = declared {
                        if declared.request != actual.request
                            || declared.response != actual.response
                        {
                            report.push(
                                ValidationIssue::error(
                                    "capability.signature_mismatch",
                                    format!(
                                        "节点 {} 声明的签名与目录契约 {} 不一致",
                                        node.id,
                                        capability.key()
                                    ),
                                )
                                .at_node(node.id.clone()),
                            );
                        }
                    }
                    if let Some(binding) = workflow.binding(capability) {
                        check_binding_digest(binding, &actual, report);
                    }
                }
                None => match declared {
                    Some(_) => {
                        report.push(
                            ValidationIssue::warning(
                                "capability.unresolved",
                                format!(
                                    "目录里还没有契约 {}，按作者声明的签名校验（草稿状态）",
                                    capability.key()
                                ),
                            )
                            .at_node(node.id.clone()),
                        );
                        push_unique(&mut report.requirements.unresolved, &capability.key());
                    }
                    None => {
                        report.push(
                            ValidationIssue::error(
                                "capability.unknown",
                                format!(
                                    "能力缺口：目录里没有契约 {}（AI 不能虚构能力）",
                                    capability.key()
                                ),
                            )
                            .at_node(node.id.clone()),
                        );
                        push_unique(&mut report.requirements.unresolved, &capability.key());
                    }
                },
            },
            NodeKind::Map {
                body_capability,
                body_signature,
                ..
            } => match catalog.resolve(&body_capability.capability, body_capability.major) {
                Some(actual) => {
                    if let Some(declared) = body_signature {
                        if declared.request != actual.request
                            || declared.response != actual.response
                        {
                            report.push(
                                ValidationIssue::error(
                                    "capability.signature_mismatch",
                                    format!(
                                        "节点 {} 的 body 签名与目录契约 {} 不一致",
                                        node.id,
                                        body_capability.key()
                                    ),
                                )
                                .at_node(node.id.clone()),
                            );
                        }
                    }
                    if let Some(binding) = workflow.binding(body_capability) {
                        check_binding_digest(binding, &actual, report);
                    }
                }
                None => match body_signature {
                    Some(_) => {
                        report.push(
                            ValidationIssue::warning(
                                "capability.unresolved",
                                format!(
                                    "目录里还没有契约 {}，按作者声明的 body 签名校验",
                                    body_capability.key()
                                ),
                            )
                            .at_node(node.id.clone()),
                        );
                        push_unique(&mut report.requirements.unresolved, &body_capability.key());
                    }
                    None => {
                        report.push(
                            ValidationIssue::error(
                                "capability.unknown",
                                format!("能力缺口：目录里没有契约 {}", body_capability.key()),
                            )
                            .at_node(node.id.clone()),
                        );
                        push_unique(&mut report.requirements.unresolved, &body_capability.key());
                    }
                },
            },
            _ => {}
        }
        if let Some(signature) = node.resolved_signature(catalog) {
            signatures.insert(node.id.clone(), signature);
        }
    }
    signatures
}

fn check_binding_digest(
    binding: &crate::ir::BindingDecl,
    actual: &crate::ports::CapabilitySignature,
    report: &mut ValidationReport,
) {
    if let (Some(declared), Some(current)) = (&binding.contract_digest, &actual.contract_digest) {
        if declared != current {
            report.push(ValidationIssue::error(
                "binding.contract_mismatch",
                format!(
                    "绑定 {} 的契约摘要与目录不一致：图里 {}，目录 {}",
                    binding.capability.key(),
                    declared,
                    current
                ),
            ));
        }
    }
}

fn request_port_type(signature: &NodeSignature, port: &str) -> Option<PortType> {
    if signature.request.is_record() {
        signature.request_port(port)
    } else if signature.request.is_unit() {
        None
    } else {
        // 非 record 的非 Unit 请求（例如 json）：允许任意端口名，按 Json 处理。
        Some(PortType::json())
    }
}

fn response_port_type(signature: &NodeSignature, port: &str) -> Option<PortType> {
    if signature.response.is_record() {
        signature.response_port(port)
    } else if port == "value" {
        Some(signature.response.clone())
    } else {
        None
    }
}

fn check_bindings(
    workflow: &Workflow,
    signatures: &HashMap<String, NodeSignature>,
    report: &mut ValidationReport,
) {
    for (node_index, node) in workflow.nodes.iter().enumerate() {
        let signature = match signatures.get(&node.id) {
            Some(signature) => signature,
            None => continue,
        };
        let bindings = node.flattened_bindings();
        let request_is_record = signature.request.is_record();

        // 重复绑定
        for (index, binding) in bindings.iter().enumerate() {
            if bindings[..index]
                .iter()
                .any(|existing| existing.port == binding.port)
            {
                report.push(
                    ValidationIssue::error(
                        "node.duplicate_binding",
                        format!("节点 {} 的端口 {} 被绑定了两次", node.id, binding.port),
                    )
                    .at_node(node.id.clone())
                    .at_path(format!("nodes[{}].bindings[{}]", node_index, index)),
                );
            }
            if request_is_record && request_port_type(signature, &binding.port).is_none() {
                report.push(
                    ValidationIssue::error(
                        "node.unknown_port",
                        format!(
                            "节点 {} 没有输入端口 {}（契约 {} 的 request 是 {}）",
                            node.id,
                            binding.port,
                            node.label.clone().unwrap_or_else(|| node.id.clone()),
                            signature.request.describe()
                        ),
                    )
                    .at_node(node.id.clone())
                    .at_path(format!("nodes[{}].bindings[{}]", node_index, index)),
                );
            }
        }

        // 必填端口
        if request_is_record {
            for field in signature.request_fields() {
                if !field.required {
                    continue;
                }
                if !bindings.iter().any(|binding| binding.port == field.name) {
                    report.push(
                        ValidationIssue::error(
                            "node.missing_input",
                            format!(
                                "节点 {} 缺少必填输入 {}（{}）",
                                node.id,
                                field.name,
                                field.ty.describe()
                            ),
                        )
                        .at_node(node.id.clone())
                        .at_path(format!("nodes[{}]", node_index)),
                    );
                }
            }
        }

        // 逐绑定检查取值来源
        for (index, binding) in bindings.iter().enumerate() {
            let path = format!("nodes[{}].bindings[{}]", node_index, index);
            let expected = request_port_type(signature, &binding.port);
            check_source(
                workflow,
                signatures,
                node,
                &binding.source,
                expected.as_ref(),
                &path,
                report,
            );
        }
    }
}

fn check_source(
    workflow: &Workflow,
    signatures: &HashMap<String, NodeSignature>,
    node: &Node,
    source: &Source,
    expected: Option<&PortType>,
    path: &str,
    report: &mut ValidationReport,
) {
    match source {
        Source::Literal(value) => {
            if let Some(expected) = expected {
                if let Err(message) = expected.check_value(value) {
                    report.push(
                        ValidationIssue::error(
                            "type.literal_mismatch",
                            format!(
                                "节点 {} 的字面量与端口类型 {} 不符：{}",
                                node.id,
                                expected.describe(),
                                message
                            ),
                        )
                        .at_node(node.id.clone())
                        .at_path(path.to_string()),
                    );
                }
            }
            check_resource_literal(value, node, path, report);
        }
        Source::Ref {
            node: from_node,
            port,
        } => {
            if workflow.node(from_node).is_none() {
                report.push(
                    ValidationIssue::error(
                        "node.unknown_ref",
                        format!("节点 {} 引用了不存在的节点 {}", node.id, from_node),
                    )
                    .at_node(node.id.clone())
                    .at_path(path.to_string()),
                );
                return;
            }
            let from_signature = match signatures.get(from_node) {
                Some(signature) => signature,
                None => return,
            };
            match response_port_type(from_signature, port) {
                Some(from_type) => {
                    if let Some(expected) = expected {
                        if !expected.accepts(&from_type) {
                            report.push(
                                ValidationIssue::error(
                                    "type.mismatch",
                                    format!(
                                        "节点 {} 到 {} 的类型不匹配：{} 不能赋给 {}（需要显式转换节点）",
                                        from_node,
                                        node.id,
                                        from_type.describe(),
                                        expected.describe()
                                    ),
                                )
                                .at_node(node.id.clone())
                                .at_path(path.to_string()),
                            );
                        }
                    }
                }
                None => report.push(
                    ValidationIssue::error(
                        "port.unknown_output",
                        format!(
                            "节点 {} 没有输出端口 {}（{} 的 response 是 {}）",
                            from_node,
                            port,
                            from_node,
                            from_signature.response.describe()
                        ),
                    )
                    .at_node(node.id.clone())
                    .at_path(path.to_string()),
                ),
            }
        }
        Source::Var { name } => match workflow.variable(name) {
            Some(variable) => {
                if let Some(expected) = expected {
                    if !expected.accepts(&variable.ty) {
                        report.push(
                            ValidationIssue::error(
                                "type.mismatch",
                                format!(
                                    "变量 {} 的类型 {} 不能赋给 {}",
                                    name,
                                    variable.ty.describe(),
                                    expected.describe()
                                ),
                            )
                            .at_node(node.id.clone())
                            .at_path(path.to_string()),
                        );
                    }
                }
            }
            None => report.push(
                ValidationIssue::error(
                    "variable.unknown",
                    format!("节点 {} 引用了不存在的变量 {}", node.id, name),
                )
                .at_node(node.id.clone())
                .at_path(path.to_string()),
            ),
        },
        Source::Input { name } => match workflow.input(name) {
            Some(input) => {
                if let Some(expected) = expected {
                    if !expected.accepts(&input.ty) {
                        report.push(
                            ValidationIssue::error(
                                "type.mismatch",
                                format!(
                                    "输入 {} 的类型 {} 不能赋给 {}",
                                    name,
                                    input.ty.describe(),
                                    expected.describe()
                                ),
                            )
                            .at_node(node.id.clone())
                            .at_path(path.to_string()),
                        );
                    }
                }
            }
            None => report.push(
                ValidationIssue::error(
                    "input.unknown",
                    format!("节点 {} 引用了不存在的工作流输入 {}", node.id, name),
                )
                .at_node(node.id.clone())
                .at_path(path.to_string()),
            ),
        },
        Source::Template { template } => {
            if let Some(expected) = expected {
                if !expected.accepts(&PortType::string()) {
                    report.push(
                        ValidationIssue::error(
                            "type.template_requires_string",
                            format!("模板只能产出 String，但端口类型是 {}", expected.describe()),
                        )
                        .at_node(node.id.clone())
                        .at_path(path.to_string()),
                    );
                }
            }
            check_template(workflow, signatures, node, template, path, report);
        }
        Source::Default => {
            if let Some(expected) = expected {
                if expected.is_optional() {
                    return;
                }
                report.push(
                    ValidationIssue::error(
                        "type.default_on_required",
                        format!(
                            "端口类型 {} 不是 optional，不能用 default 占位",
                            expected.describe()
                        ),
                    )
                    .at_node(node.id.clone())
                    .at_path(path.to_string()),
                );
            }
        }
    }
}

/// 资源引用（ResourceRef）的最小结构检查：不替 Resource System 做授权判断，
/// 只确认字面量至少带了定位与版本所需的字段。
fn check_resource_literal(
    value: &JsonValue,
    node: &Node,
    path: &str,
    report: &mut ValidationReport,
) {
    if !value.is_object() {
        return;
    }
    if value.lookup("fileId").is_none() && value.lookup("digest").is_none() {
        return;
    }
    for key in ["fileId", "revision", "digest"] {
        if value.lookup(key).is_none() {
            report.push(
                ValidationIssue::error(
                    "resource.ref_incomplete",
                    format!("资源引用缺少字段 {}", key),
                )
                .at_node(node.id.clone())
                .at_path(path.to_string()),
            );
        }
    }
}

fn check_template(
    workflow: &Workflow,
    signatures: &HashMap<String, NodeSignature>,
    node: &Node,
    template: &str,
    path: &str,
    report: &mut ValidationReport,
) {
    for placeholder in template_placeholders(template) {
        let trimmed = placeholder.trim();
        if trimmed.is_empty() {
            report.push(
                ValidationIssue::error("template.empty_placeholder", "模板里有空的占位符")
                    .at_node(node.id.clone())
                    .at_path(path.to_string()),
            );
            continue;
        }
        if let Some(name) = trimmed.strip_prefix("input.") {
            if workflow.input(name).is_none() {
                report.push(
                    ValidationIssue::error(
                        "template.unknown_input",
                        format!("模板引用了不存在的工作流输入 {}", name),
                    )
                    .at_node(node.id.clone())
                    .at_path(path.to_string()),
                );
            }
            continue;
        }
        if let Some(name) = trimmed.strip_prefix("var.") {
            if workflow.variable(name).is_none() {
                report.push(
                    ValidationIssue::error(
                        "template.unknown_variable",
                        format!("模板引用了不存在的变量 {}", name),
                    )
                    .at_node(node.id.clone())
                    .at_path(path.to_string()),
                );
            }
            continue;
        }
        match trimmed.split_once('.') {
            Some((from_node, port)) => {
                let signature = match signatures.get(from_node) {
                    Some(signature) => signature,
                    None => {
                        report.push(
                            ValidationIssue::error(
                                "template.unknown_node",
                                format!("模板引用了不存在的节点 {}", from_node),
                            )
                            .at_node(node.id.clone())
                            .at_path(path.to_string()),
                        );
                        continue;
                    }
                };
                if response_port_type(signature, port).is_none() {
                    report.push(
                        ValidationIssue::error(
                            "template.unknown_port",
                            format!("模板引用了 {} 上不存在的端口 {}", from_node, port),
                        )
                        .at_node(node.id.clone())
                        .at_path(path.to_string()),
                    );
                }
            }
            None => report.push(
                ValidationIssue::error(
                    "template.bad_placeholder",
                    format!(
                        "模板占位符格式不对：{}（期望 input.x / var.x / node.port）",
                        trimmed
                    ),
                )
                .at_node(node.id.clone())
                .at_path(path.to_string()),
            ),
        }
    }
}

fn check_edges(
    workflow: &Workflow,
    signatures: &HashMap<String, NodeSignature>,
    report: &mut ValidationReport,
) {
    let mut used_inputs: Vec<(String, String)> = Vec::new();
    for (index, edge) in workflow.edges.iter().enumerate() {
        let path = format!("edges[{}]", index);
        let is_control =
            edge.to_port == crate::ir::WHEN_PORT || edge.to_port == crate::ir::DEP_PORT;
        if !is_control {
            let key = (edge.to_node.clone(), edge.to_port.clone());
            if used_inputs.iter().any(|existing| existing == &key) {
                report.push(
                    ValidationIssue::error(
                        "edge.duplicate_input",
                        format!("输入端口 {}.{} 有多条数据边", edge.to_node, edge.to_port),
                    )
                    .at_edge(edge.id.clone())
                    .at_path(path),
                );
                continue;
            }
            used_inputs.push(key);
        }

        if workflow.node(&edge.from_node).is_none() {
            report.push(
                ValidationIssue::error(
                    "edge.orphan",
                    format!("数据边的起点节点不存在：{}", edge.from_node),
                )
                .at_edge(edge.id.clone())
                .at_path(path),
            );
            continue;
        }
        if workflow.node(&edge.to_node).is_none() {
            report.push(
                ValidationIssue::error(
                    "edge.orphan",
                    format!("数据边的终点节点不存在：{}", edge.to_node),
                )
                .at_edge(edge.id.clone())
                .at_path(path),
            );
            continue;
        }

        // 控制依赖边（when）：只检查「确实是这个节点 when 引用的那个端口」+ 端口存在，
        // 类型（必须是 Bool）已由 check_conditions 覆盖。
        if edge.to_port == crate::ir::WHEN_PORT {
            let matched = match workflow
                .node(&edge.to_node)
                .and_then(|node| node.when_.as_ref())
            {
                Some(Source::Ref { node, port }) => {
                    node == &edge.from_node && port == &edge.from_port
                }
                _ => false,
            };
            if !matched {
                report.push(
                    ValidationIssue::error(
                        "edge.stray_when",
                        format!(
                            "边 {} 声称是 {} 的条件依赖，但该节点的 when 并没有引用 {}.{}",
                            edge.id, edge.to_node, edge.from_node, edge.from_port
                        ),
                    )
                    .at_edge(edge.id.clone())
                    .at_path(path.clone()),
                );
            }
            let port_exists = signatures
                .get(&edge.from_node)
                .and_then(|signature| response_port_type(signature, &edge.from_port))
                .is_some();
            if !port_exists {
                report.push(
                    ValidationIssue::error(
                        "port.unknown_output",
                        format!("节点 {} 没有输出端口 {}", edge.from_node, edge.from_port),
                    )
                    .at_edge(edge.id.clone())
                    .at_path(path),
                );
            }
            continue;
        }

        // 模板依赖边：只要求源端口存在（顺序依赖），不参与能力输入类型检查。
        if edge.to_port == crate::ir::DEP_PORT {
            let port_exists = signatures
                .get(&edge.from_node)
                .and_then(|signature| response_port_type(signature, &edge.from_port))
                .is_some();
            if !port_exists {
                report.push(
                    ValidationIssue::error(
                        "port.unknown_output",
                        format!("节点 {} 没有输出端口 {}", edge.from_node, edge.from_port),
                    )
                    .at_edge(edge.id.clone())
                    .at_path(path),
                );
            }
            continue;
        }

        let from_type = signatures
            .get(&edge.from_node)
            .and_then(|signature| response_port_type(signature, &edge.from_port));
        let to_type = signatures
            .get(&edge.to_node)
            .and_then(|signature| request_port_type(signature, &edge.to_port));
        match (from_type, to_type) {
            (Some(from_type), Some(to_type)) => {
                if !to_type.accepts(&from_type) {
                    report.push(
                        ValidationIssue::error(
                            "type.mismatch",
                            format!(
                                "边 {} → {} 类型不匹配：{} 不能赋给 {}",
                                edge.from_node,
                                edge.to_node,
                                from_type.describe(),
                                to_type.describe()
                            ),
                        )
                        .at_edge(edge.id.clone())
                        .at_path(path),
                    );
                }
            }
            (None, Some(_)) => report.push(
                ValidationIssue::error(
                    "port.unknown_output",
                    format!("节点 {} 没有输出端口 {}", edge.from_node, edge.from_port),
                )
                .at_edge(edge.id.clone())
                .at_path(path),
            ),
            (Some(_), None) => report.push(
                ValidationIssue::error(
                    "port.unknown_input",
                    format!("节点 {} 没有输入端口 {}", edge.to_node, edge.to_port),
                )
                .at_edge(edge.id.clone())
                .at_path(path),
            ),
            (None, None) => {
                // 两端都解析不到时，各自已被 collect_signatures 报过，这里不重复。
            }
        }
    }
}

fn check_outputs(
    workflow: &Workflow,
    signatures: &HashMap<String, NodeSignature>,
    report: &mut ValidationReport,
) {
    for (index, output) in workflow.outputs.iter().enumerate() {
        let path = format!("outputs[{}]", index);
        if workflow.node(&output.from_node).is_none() {
            report.push(
                ValidationIssue::error(
                    "output.unknown_node",
                    format!(
                        "输出 {} 引用了不存在的节点 {}",
                        output.name, output.from_node
                    ),
                )
                .at_path(path),
            );
            continue;
        }
        match signatures
            .get(&output.from_node)
            .and_then(|signature| response_port_type(signature, &output.from_port))
        {
            Some(from_type) => {
                if !output.ty.accepts(&from_type) {
                    report.push(
                        ValidationIssue::error(
                            "output.type_mismatch",
                            format!(
                                "输出 {} 声明为 {}，但 {}.{} 实际是 {}",
                                output.name,
                                output.ty.describe(),
                                output.from_node,
                                output.from_port,
                                from_type.describe()
                            ),
                        )
                        .at_path(path),
                    );
                }
            }
            None => report.push(
                ValidationIssue::error(
                    "output.unknown_port",
                    format!(
                        "输出 {} 引用了 {} 上不存在的端口 {}",
                        output.name, output.from_node, output.from_port
                    ),
                )
                .at_path(path),
            ),
        }
    }
}

fn check_conditions(
    workflow: &Workflow,
    signatures: &HashMap<String, NodeSignature>,
    report: &mut ValidationReport,
) {
    let boolean = PortType::bool_();
    for node in workflow.nodes.iter() {
        if let Some(source) = &node.when_ {
            if let Some(kind) = source_static_type(source, workflow, signatures) {
                if !boolean.accepts(&kind) {
                    report.push(
                        ValidationIssue::error(
                            "node.when_not_bool",
                            format!(
                                "节点 {} 的 when 必须是 Bool，实际是 {}",
                                node.id,
                                kind.describe()
                            ),
                        )
                        .at_node(node.id.clone()),
                    );
                }
            }
        }
        if let NodeKind::Branch { condition } = &node.kind {
            if let Some(kind) = source_static_type(condition, workflow, signatures) {
                if !boolean.accepts(&kind) {
                    report.push(
                        ValidationIssue::error(
                            "branch.condition_not_bool",
                            format!(
                                "分支节点 {} 的 condition 必须是 Bool，实际是 {}",
                                node.id,
                                kind.describe()
                            ),
                        )
                        .at_node(node.id.clone()),
                    );
                }
            }
        }
    }
}

fn source_static_type(
    source: &Source,
    workflow: &Workflow,
    signatures: &HashMap<String, NodeSignature>,
) -> Option<PortType> {
    match source {
        Source::Literal(value) => Some(PortType::infer(value)),
        Source::Ref { node, port } => signatures
            .get(node)
            .and_then(|signature| response_port_type(signature, port)),
        Source::Var { name } => workflow.variable(name).map(|variable| variable.ty.clone()),
        Source::Input { name } => workflow.input(name).map(|input| input.ty.clone()),
        Source::Template { .. } => Some(PortType::string()),
        Source::Default => None,
    }
}

/// 汇合节点的检查：
/// 1. 分支源若是一个会执行的能力节点且没有 `when` 守卫，就**仍会执行**（Select 只做值汇合），
///    给 Warning 提醒作者加守卫（与 harness 的对齐约定，见记录 §6.6）；
/// 2. 声明了输出类型时，两个分支的静态类型都必须能赋值给它。
fn check_selects(
    workflow: &Workflow,
    signatures: &HashMap<String, NodeSignature>,
    report: &mut ValidationReport,
) {
    for node in workflow.nodes.iter() {
        let (ty, if_true, if_false) = match &node.kind {
            NodeKind::Select {
                ty,
                if_true,
                if_false,
                ..
            } => (ty, if_true, if_false),
            _ => continue,
        };

        for (label, source) in [("ifTrue", if_true), ("ifFalse", if_false)] {
            if let Source::Ref {
                node: from_node, ..
            } = source
            {
                if let Some(upstream) = workflow.node(from_node) {
                    if upstream.capability_ref().is_some() && upstream.when_.is_none() {
                        report.push(
                            ValidationIssue::warning(
                                "select.unselected_branch_runs",
                                format!(
                                    "汇合节点 {} 的 {} 分支来自能力节点 {}，无论选哪支它都会执行（Select 只做值汇合）；若不想执行，请给 {} 加 when 守卫",
                                    node.id, label, from_node, from_node
                                ),
                            )
                            .at_node(node.id.clone()),
                        );
                    }
                }
            }
        }

        let declared = match ty {
            Some(declared) => declared.clone(),
            // 未声明类型时输出是 Json，任何分支都能接住；已由 check_nodes 给出 Info。
            None => continue,
        };
        let branches = [("ifTrue", if_true), ("ifFalse", if_false)];
        for (label, source) in branches {
            if let Some(kind) = source_static_type(source, workflow, signatures) {
                if !declared.accepts(&kind) {
                    report.push(
                        ValidationIssue::error(
                            "select.branch_type_mismatch",
                            format!(
                                "汇合节点 {} 的 {} 分支类型是 {}，不能赋给声明的 {}（需要显式转换节点）",
                                node.id,
                                label,
                                kind.describe(),
                                declared.describe()
                            ),
                        )
                        .at_node(node.id.clone()),
                    );
                }
            }
        }
    }
}

/// 节点自身的副作用画像。
///
/// - `None`：节点没有能力引用（Branch / Compare / Constant / Select / Approval），本身无副作用；
/// - `Some((effects, contract_required))`：能力已在目录中解析。
///
/// 解析不到能力时返回 `None`，另发 `capability.effects_unknown` 警告——不伪造"已审核通过"。
fn node_effect_profile(
    node: &Node,
    catalog: &dyn CapabilityCatalog,
) -> Option<(Vec<String>, bool)> {
    let capability = match &node.kind {
        NodeKind::Capability { capability, .. } => capability,
        NodeKind::Map {
            body_capability, ..
        } => body_capability,
        _ => return None,
    };
    catalog
        .resolve(&capability.capability, capability.major)
        .map(|signature| {
            // 先取布尔再移动 effects，避免"部分移动后再借用整个结构体"。
            let contract_required = signature.requires_contract_approval();
            (signature.effects, contract_required)
        })
}

/// 已知"不改变状态"的 effects（standard/spec/04 的 effects 表）：pure 纯计算、reads 只读。
fn is_benign_effect(effect: &str) -> bool {
    matches!(effect, "pure" | "reads")
}

/// fail-closed 判定：writes / external / destructive / **未知词** / **空列表** 都要求审批祖先。
///
/// 空列表按"契约没声明副作用"处理成未知，宁可多要一次审批，也不要默认放行。
fn requires_approval_for_effects(effects: &[String]) -> bool {
    effects.is_empty() || effects.iter().any(|effect| !is_benign_effect(effect))
}

/// 副作用节点必须有审批祖先（P0-1，Lead 2026-12-18 裁决）。
///
/// "祖先" = 沿任意入边向上可达的 Approval 节点。边即运行期依赖：审批被拒绝时该节点是
/// Failed，下游会被跳过（引擎 `upstream_block`），所以副作用不会发生。
/// 契约 `semantics.approval = required` 的能力必须审批。IR 里**没有豁免字段**：
/// 作者和 AI 都不能在图上给自己开审批后门（评审第二轮 P1-R2-B 的裁决）。
fn check_approval_gates(
    workflow: &Workflow,
    catalog: &dyn CapabilityCatalog,
    report: &mut ValidationReport,
) {
    let order = match topological_order(workflow) {
        Ok(order) => order,
        Err(_) => return,
    };

    let mut approvals_of: HashMap<String, Vec<String>> = HashMap::new();
    for node_id in order {
        let mut inherited: Vec<String> = Vec::new();
        if let Some(node) = workflow.node(&node_id) {
            if let NodeKind::Approval { .. } = &node.kind {
                inherited.push(node_id.clone());
            }
        }
        for edge in workflow.incoming_edges(&node_id) {
            if let Some(upstream) = approvals_of.get(&edge.from_node) {
                for approval in upstream.iter() {
                    if !inherited.iter().any(|existing| existing == approval) {
                        inherited.push(approval.clone());
                    }
                }
            }
        }
        approvals_of.insert(node_id, inherited);
    }

    for node in workflow.nodes.iter() {
        let profile = match node_effect_profile(node, catalog) {
            Some(profile) => profile,
            None => {
                if matches!(
                    &node.kind,
                    NodeKind::Capability { .. } | NodeKind::Map { .. }
                ) {
                    report.push(
                        ValidationIssue::warning(
                            "capability.effects_unknown",
                            format!(
                                "节点 {} 的能力契约解析不到，无法判定副作用与审批要求（执行前必须解析成功）",
                                node.id
                            ),
                        )
                        .at_node(node.id.clone()),
                    );
                }
                continue;
            }
        };
        let (effects, contract_required) = profile;
        if !contract_required && !requires_approval_for_effects(&effects) {
            continue;
        }
        let has_approval = approvals_of
            .get(&node.id)
            .map(|set| !set.is_empty())
            .unwrap_or(false);
        if has_approval {
            // P1-R5-A：带 approvalCapability 的审批只能门禁同一能力（capability + major）。
            // 例：审批声明 kitx.desktop.set-wallpaper@1 却去门禁 kitx.fs.write@1 → Error。
            // approvalCapability 缺省（None）= 通用审批，对任意需要审批的节点有效。
            let capability = match node.capability_ref() {
                Some(capability) => capability,
                None => continue,
            };
            let mut matched = false;
            let mut mismatched: Vec<String> = Vec::new();
            if let Some(ancestors) = approvals_of.get(&node.id) {
                for approval_id in ancestors.iter() {
                    let approval_node = match workflow.node(approval_id) {
                        Some(approval_node) => approval_node,
                        None => continue,
                    };
                    if let NodeKind::Approval {
                        capability: declared,
                        ..
                    } = &approval_node.kind
                    {
                        match declared {
                            None => {
                                matched = true;
                                break;
                            }
                            Some(declared) if declared == capability => {
                                matched = true;
                                break;
                            }
                            Some(declared) => mismatched.push(declared.key()),
                        }
                    }
                }
            }
            if !matched {
                report.push(
                    ValidationIssue::error(
                        "approval.capability_mismatch",
                        format!(
                            "节点 {} 需要门禁的能力是 {}，但它的审批祖先声明的 approvalCapability 对不上：[{}]。带 approvalCapability 的审批只能门禁同一能力（含主版本）；通用审批请省略该字段",
                            node.id,
                            capability.key(),
                            mismatched.join(", ")
                        ),
                    )
                    .at_node(node.id.clone()),
                );
            }
            continue;
        }
        if contract_required {
            report.push(
                ValidationIssue::error(
                    "contract.approval_required",
                    format!(
                        "节点 {} 的能力契约声明 approval=required，但图里没有任何 Approval 节点在它之前",
                        node.id
                    ),
                )
                .at_node(node.id.clone()),
            );
            continue;
        }
        let effect_text = if effects.is_empty() {
            "未声明".to_string()
        } else {
            effects.join(", ")
        };
        report.push(
            ValidationIssue::error(
                "node.missing_approval_gate",
                format!(
                    "副作用节点 {}（effects: {}）没有审批祖先：拒绝审批不会阻止它执行。请在其之前放 Approval 节点并让它依赖该审批节点（when 引用 approved，或任意入边来自审批节点）。effects 为空或未识别时按可能有副作用处理（fail-closed），IR 里没有豁免字段",
                    node.id,
                    effect_text
                ),
            )
            .at_node(node.id.clone()),
        );
    }
}

fn check_policies(workflow: &Workflow, report: &mut ValidationReport) {
    if workflow.policy.max_concurrency == 0 || workflow.policy.max_concurrency > 16 {
        report.push(ValidationIssue::error(
            "policy.max_concurrency",
            format!(
                "policy.maxConcurrency 必须在 1..=16，当前 {}",
                workflow.policy.max_concurrency
            ),
        ));
    }
    if let Some(duration) = workflow.policy.max_duration_ms {
        if duration == 0 {
            report.push(ValidationIssue::error(
                "policy.max_duration",
                "policy.maxDurationMs 必须大于 0",
            ));
        }
    }
    if workflow.policy.budget.max_depth == 0 {
        report.push(ValidationIssue::error(
            "policy.budget_depth",
            "budget.maxDepth 必须至少为 1",
        ));
    }
}

fn check_on_error(workflow: &Workflow, report: &mut ValidationReport) {
    for node in workflow.nodes.iter() {
        if node.on_error != OnError::Continue {
            continue;
        }
        if !workflow.outgoing_edges(&node.id).is_empty() {
            report.push(
                ValidationIssue::error(
                    "node.continue_with_dependents",
                    format!(
                        "节点 {} 声明 onError=continue，但仍有下游依赖它的输出；失败后下游拿不到数据",
                        node.id
                    ),
                )
                .at_node(node.id.clone()),
            );
        }
    }
}

fn collect_requirements(
    workflow: &Workflow,
    catalog: &dyn CapabilityCatalog,
    report: &mut ValidationReport,
) {
    for node in workflow.nodes.iter() {
        match &node.kind {
            NodeKind::Approval { capability, .. } => {
                push_unique(&mut report.requirements.approvals, &node.id);
                if let Some(capability) = capability {
                    push_unique(&mut report.requirements.capabilities, &capability.key());
                    if let Some(signature) =
                        catalog.resolve(&capability.capability, capability.major)
                    {
                        for scope in signature.permissions.iter() {
                            push_unique(&mut report.requirements.permissions, scope);
                        }
                        for effect in signature.effects.iter() {
                            push_unique(&mut report.requirements.effects, effect);
                        }
                        for kind in signature.resources.iter() {
                            push_unique(&mut report.requirements.resources, kind);
                        }
                    }
                }
            }
            NodeKind::Capability { capability, .. } => {
                push_unique(&mut report.requirements.capabilities, &capability.key());
                if let Some(signature) = catalog.resolve(&capability.capability, capability.major) {
                    for scope in signature.permissions.iter() {
                        push_unique(&mut report.requirements.permissions, scope);
                    }
                    for effect in signature.effects.iter() {
                        push_unique(&mut report.requirements.effects, effect);
                    }
                    for kind in signature.resources.iter() {
                        push_unique(&mut report.requirements.resources, kind);
                    }
                    if signature.requires_contract_approval() {
                        push_unique(
                            &mut report.requirements.contract_approval,
                            &capability.key(),
                        );
                    }
                }
            }
            NodeKind::Map {
                body_capability, ..
            } => {
                push_unique(
                    &mut report.requirements.capabilities,
                    &body_capability.key(),
                );
                if let Some(signature) =
                    catalog.resolve(&body_capability.capability, body_capability.major)
                {
                    for scope in signature.permissions.iter() {
                        push_unique(&mut report.requirements.permissions, scope);
                    }
                    for effect in signature.effects.iter() {
                        push_unique(&mut report.requirements.effects, effect);
                    }
                    for kind in signature.resources.iter() {
                        push_unique(&mut report.requirements.resources, kind);
                    }
                    if signature.requires_contract_approval() {
                        push_unique(
                            &mut report.requirements.contract_approval,
                            &body_capability.key(),
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

fn push_unique(items: &mut Vec<String>, value: &str) {
    if !items.iter().any(|existing| existing == value) {
        items.push(value.to_string());
    }
}

// ---------------------------------------------------------------------------
// 拓扑序
// ---------------------------------------------------------------------------

/// 依赖调度用的拓扑序（Kahn）。节点声明顺序即同一就绪层的先后，保证确定性。
/// 有环时返回无法排序的节点 id。
pub(crate) fn topological_order(workflow: &Workflow) -> Result<Vec<String>, Vec<String>> {
    let ids: Vec<String> = workflow.nodes.iter().map(|node| node.id.clone()).collect();
    let mut indegree: Vec<usize> = vec![0; ids.len()];
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); ids.len()];

    for edge in workflow.edges.iter() {
        let from = ids.iter().position(|id| id == &edge.from_node);
        let to = ids.iter().position(|id| id == &edge.to_node);
        if let (Some(from), Some(to)) = (from, to) {
            adjacency[from].push(to);
            indegree[to] += 1;
        }
    }

    let mut queue: VecDeque<usize> = VecDeque::new();
    for (index, degree) in indegree.iter().enumerate() {
        if *degree == 0 {
            queue.push_back(index);
        }
    }

    let mut order: Vec<String> = Vec::new();
    while let Some(index) = queue.pop_front() {
        order.push(ids[index].clone());
        for next in adjacency[index].iter() {
            indegree[*next] -= 1;
            if indegree[*next] == 0 {
                queue.push_back(*next);
            }
        }
    }

    if order.len() == ids.len() {
        return Ok(order);
    }

    let mut remaining: Vec<String> = Vec::new();
    for id in ids.iter() {
        if !order.iter().any(|done| done == id) {
            remaining.push(id.clone());
        }
    }
    Err(remaining)
}

/// 一份「需要什么」的摘要文本，供 UI / 报告直接使用。
pub fn describe_requirements(requirements: &Requirements) -> String {
    let mut lines: Vec<String> = Vec::new();
    if !requirements.capabilities.is_empty() {
        lines.push(format!("能力：{}", requirements.capabilities.join(", ")));
    }
    if !requirements.permissions.is_empty() {
        lines.push(format!("权限：{}", requirements.permissions.join(", ")));
    }
    if !requirements.effects.is_empty() {
        lines.push(format!("副作用：{}", requirements.effects.join(", ")));
    }
    if !requirements.resources.is_empty() {
        lines.push(format!("资源：{}", requirements.resources.join(", ")));
    }
    if !requirements.approvals.is_empty() {
        lines.push(format!(
            "需要人工确认的节点：{}",
            requirements.approvals.join(", ")
        ));
    }
    if !requirements.contract_approval.is_empty() {
        lines.push(format!(
            "契约要求人工确认：{}",
            requirements.contract_approval.join(", ")
        ));
    }
    if !requirements.unresolved.is_empty() {
        lines.push(format!("能力缺口：{}", requirements.unresolved.join(", ")));
    }
    lines.join("；")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{CapabilityRef, Edge, InputDecl, OutputDecl};
    use crate::ports::{CapabilitySignature, StaticCatalog};
    use crate::types::RecordField;

    fn greet() -> CapabilitySignature {
        CapabilitySignature::new(
            "kitx.example.greet",
            1,
            PortType::record(vec![RecordField::new("name", PortType::string())]).unwrap(),
            PortType::record(vec![RecordField::new("message", PortType::string())]).unwrap(),
        )
        .with_effects(&["pure"])
    }

    fn system_info() -> CapabilitySignature {
        CapabilitySignature::new(
            "kitx.system.info",
            1,
            PortType::record(vec![RecordField::optional(
                "includeProcess",
                PortType::bool_(),
            )])
            .unwrap(),
            PortType::record(vec![RecordField::new("os", PortType::string())]).unwrap(),
        )
        .with_effects(&["pure"])
        .with_contract_digest("sha256:abc")
    }

    fn catalog() -> StaticCatalog {
        StaticCatalog::new().with(greet()).with(system_info())
    }

    fn valid_workflow() -> Workflow {
        Workflow::new("wf", "demo")
            .with_input(InputDecl::new("name", PortType::string()))
            .with_node(Node::capability(
                "n1",
                CapabilityRef::new("kitx.system.info", 1),
            ))
            .with_node(
                Node::capability("n2", CapabilityRef::new("kitx.example.greet", 1))
                    .with_binding("name", Source::reference("n1", "os")),
            )
            .with_output(OutputDecl::new(
                "message",
                PortType::string(),
                "n2",
                "message",
            ))
    }

    #[test]
    fn valid_graph_passes_and_orders_nodes() {
        let report = validate(&valid_workflow(), &catalog());
        assert!(report.is_valid(), "issues: {:?}", report.issues);
        assert_eq!(report.order, vec!["n1".to_string(), "n2".to_string()]);
    }

    #[test]
    fn cycle_is_rejected() {
        let workflow = Workflow::new("wf", "cycle")
            .with_node(
                Node::capability("a", CapabilityRef::new("kitx.example.greet", 1))
                    .with_binding("name", Source::reference("b", "message")),
            )
            .with_node(
                Node::capability("b", CapabilityRef::new("kitx.example.greet", 1))
                    .with_binding("name", Source::reference("a", "message")),
            );
        let report = validate(&workflow, &catalog());
        assert!(!report.is_valid());
        assert!(report.has_code("edge.cycle"));
        assert!(report.order.is_empty());
    }

    #[test]
    fn type_mismatch_between_ports_is_reported() {
        let mut workflow = valid_workflow();
        workflow.nodes[1] = Node::capability("n2", CapabilityRef::new("kitx.example.greet", 1))
            .with_binding("name", Source::reference("n1", "includeProcess"));
        let report = validate(&workflow, &catalog());
        assert!(report.has_code("port.unknown_output") || report.has_code("type.mismatch"));
    }

    #[test]
    fn unknown_capability_is_an_error() {
        let workflow = Workflow::new("wf", "gap").with_node(Node::capability(
            "n1",
            CapabilityRef::new("kitx.image.style-transfer", 1),
        ));
        let report = validate(&workflow, &catalog());
        assert!(report.has_code("capability.unknown"));
        assert_eq!(
            report.requirements.unresolved,
            vec!["kitx.image.style-transfer@1".to_string()]
        );
    }

    #[test]
    fn missing_required_input_is_reported() {
        let workflow = Workflow::new("wf", "missing").with_node(Node::capability(
            "n1",
            CapabilityRef::new("kitx.example.greet", 1),
        ));
        let report = validate(&workflow, &catalog());
        assert!(report.has_code("node.missing_input"));
    }

    #[test]
    fn binding_digest_mismatch_is_an_error() {
        let workflow = valid_workflow().with_binding(
            crate::ir::BindingDecl::pinned(CapabilityRef::new("kitx.system.info", 1))
                .with_contract_digest("sha256:deadbeef"),
        );
        let report = validate(&workflow, &catalog());
        assert!(report.has_code("binding.contract_mismatch"));
    }

    #[test]
    fn explicit_edges_are_kept_and_duplicates_rejected() {
        let workflow = Workflow::new("wf", "edges")
            .with_node(Node::capability(
                "n1",
                CapabilityRef::new("kitx.system.info", 1),
            ))
            .with_node(
                Node::capability("n2", CapabilityRef::new("kitx.example.greet", 1))
                    .with_binding("name", Source::reference("n1", "os")),
            )
            // 显式重复边必须在 normalize 去重前被拒绝，而不是静默丢弃。
            .with_edge(Edge::new("e9", "n1", "os", "n2", "name"))
            .with_edge(Edge::new("e10", "n1", "os", "n2", "name"));
        let report = validate(&workflow, &catalog());
        assert!(report.has_code("edge.duplicate_input"));
    }

    #[test]
    fn template_placeholders_are_checked() {
        let workflow = Workflow::new("wf", "template")
            .with_input(InputDecl::new("name", PortType::string()))
            .with_node(
                Node::capability("n1", CapabilityRef::new("kitx.example.greet", 1)).with_binding(
                    "name",
                    Source::template("Hi {{input.name}} / {{var.missing}}"),
                ),
            );
        let report = validate(&workflow, &catalog());
        assert!(report.has_code("template.unknown_variable"));
    }

    #[test]
    fn continue_with_dependents_is_rejected() {
        let workflow = Workflow::new("wf", "continue")
            .with_node(
                Node::capability("n1", CapabilityRef::new("kitx.system.info", 1))
                    .with_on_error(OnError::Continue),
            )
            .with_node(
                Node::capability("n2", CapabilityRef::new("kitx.example.greet", 1))
                    .with_binding("name", Source::reference("n1", "os")),
            );
        let report = validate(&workflow, &catalog());
        assert!(report.has_code("node.continue_with_dependents"));
    }

    #[test]
    fn requirements_collect_permissions_and_effects() {
        let workflow = Workflow::new("wf", "requirements")
            .with_node(
                Node::capability("n1", CapabilityRef::new("kitx.example.greet", 1)).with_binding(
                    "name",
                    Source::literal(JsonValue::String("Alice".to_string())),
                ),
            )
            .with_node(Node::approval("a1", "确认？"));
        let report = validate(&workflow, &catalog());
        assert!(report
            .requirements
            .capabilities
            .contains(&"kitx.example.greet@1".to_string()));
        assert!(report.requirements.needs_approval());
        assert!(!describe_requirements(&report.requirements).is_empty());
    }
}
