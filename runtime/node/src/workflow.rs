//! M4 Node 接线：把 `kitx_workflow` 的图校验/执行引擎接到真实的 Kernel 与
//! `kitx-capability-index`。
//!
//! 这一层只做薄适配，不复制任何业务语义：
//! - `IndexCatalog` 实现 `kitx_workflow::CapabilityCatalog`：从 capability-index 的
//!   `ContractRecord` 读出类型、摘要、副作用、权限与资源，映射成 workflow 的
//!   `CapabilitySignature`；
//! - 调用端复用 `kitx_workflow::kernel_adapter::KernelInvoker`：每个能力节点的调用都变成
//!   `Kernel::invoke`（真实 `GovernanceAuthorizer`、期限、幂等、Provider 绑定与错误模型）；
//! - `run_workflow` 使用 `Engine` + `DenyAllBroker` + `SystemClock`：未接审批面前，图里的
//!   Approval 节点一律拒绝（fail-closed）。
//!
//! 本 crate 的 M4 代码不改变 M2/M3 Node 的生命周期与协议；只有 CLI 的 `kitx workflow` /
//! `kitx capabilities search` 会走到这里。

use std::path::Path;

use kitx_capability_index::{
    CapabilityGap, CapabilityIndex, CapabilityKey, CapabilityMatch, FieldBrief, PermissionSpec,
};
use kitx_kernel::Kernel;
use kitx_model_gateway::observability::{TraceRedactionPolicy, TraceRedactor};
use kitx_standard::json::JsonValue;
use kitx_workflow::kernel_adapter::KernelInvoker;
use kitx_workflow::{
    validate, ActorRef, ApprovalBroker, CapabilityCatalog, CapabilitySignature, DenyAllBroker,
    Engine, PortType, RunOptions, RunResult, SystemClock, ValidationReport, Workflow,
};

use crate::wire;

/// 从 Kernel 当前契约目录 + 本机 catalogue 观察构造能力索引。
///
/// 契约文档逐条走 capability-index 自己的校验与 schema 生成；本机 offer 只把
/// `Kernel::catalogue()` 的可用性事实原样汇入（没有 Provider 的契约仍在索引中，只是无可用 offer）。
pub fn capability_index(kernel: &Kernel) -> Result<CapabilityIndex, String> {
    let mut index = CapabilityIndex::new(kernel.node_id());
    let catalogue = kernel.catalogue();
    for entry in &catalogue {
        let Some(contract) = kernel.contract(&entry.capability, entry.major) else {
            return Err(format!(
                "kernel catalogue entry {}@{} has no contract",
                entry.capability, entry.major
            ));
        };
        index
            .ingest_contract_document(&contract.document)
            .map_err(|error| {
                format!(
                    "capability-index rejected contract {}@{}: {error}",
                    entry.capability, entry.major
                )
            })?;
    }
    index.ingest_local_catalogue(&catalogue);
    Ok(index)
}

/// workflow 的 `CapabilityCatalog`：只读 capability-index 里的契约记录。
///
/// 这是 M4 类型冲突的适配层：不改写两边各自的类型，在这里把 `ContractRecord` 映射成
/// `CapabilitySignature`。`approval` 也一并带过去（既有 KernelCatalog 没有带它）。
pub struct IndexCatalog<'a> {
    index: &'a CapabilityIndex,
}

impl<'a> IndexCatalog<'a> {
    pub fn new(index: &'a CapabilityIndex) -> Self {
        IndexCatalog { index }
    }
}

impl CapabilityCatalog for IndexCatalog<'_> {
    fn resolve(&self, capability: &str, major: u32) -> Option<CapabilitySignature> {
        let key = CapabilityKey::new(capability, major);
        let record = self.index.get_contract(&key)?;
        let request = PortType::from_json(&record.request_type).ok()?;
        let response = PortType::from_json(&record.response_type).ok()?;

        let mut permissions: Vec<String> = Vec::new();
        for permission in record.permissions.iter() {
            if !permission.scope.is_empty()
                && !permissions.iter().any(|scope| scope == &permission.scope)
            {
                permissions.push(permission.scope.clone());
            }
        }
        let mut resources: Vec<String> = Vec::new();
        for resource in record.resources.iter() {
            if !resource.kind.is_empty() && !resources.iter().any(|kind| kind == &resource.kind) {
                resources.push(resource.kind.clone());
            }
        }
        let effects: [&str; 1] = [record.semantics.effects.as_str()];
        let permission_refs: Vec<&str> = permissions.iter().map(String::as_str).collect();
        let resource_refs: Vec<&str> = resources.iter().map(String::as_str).collect();
        Some(
            CapabilitySignature::new(
                record.key.capability.clone(),
                record.key.major,
                request,
                response,
            )
            .with_contract_digest(record.digest.clone())
            .with_effects(&effects)
            .with_idempotency(record.semantics.idempotency.as_str())
            .with_cancellable(record.semantics.cancellation.is_cancellable())
            .with_approval(record.semantics.approval.as_str())
            .with_permissions(&permission_refs)
            .with_resources(&resource_refs),
        )
    }
}

/// 用真实 Kernel 契约 + capability-index 校验一张图（不执行、不授权）。
pub fn validate_workflow(kernel: &Kernel, workflow: &Workflow) -> Result<ValidationReport, String> {
    let index = capability_index(kernel)?;
    let catalog = IndexCatalog::new(&index);
    Ok(validate(workflow, &catalog))
}

/// 在真实 Kernel 上执行一张图。
///
/// 每个能力节点都经 `KernelInvoker` → `Kernel::invoke`：主体（`RunOptions.actor` 的
/// kind + id）必须拥有 governance Grant，否则节点失败为 `permission.*`；期限由引擎
/// 计算后交给 Kernel 夹取/判定；幂等 key 由引擎经 `InvokeContext` 提供（当前引擎不生成，
/// 因此只对 `idempotency != caller_key` 的能力可执行）。
pub fn run_workflow(
    kernel: &Kernel,
    workflow: &Workflow,
    options: &RunOptions,
) -> Result<RunResult, String> {
    // 默认 fail-closed：不显式给 broker 时任何 Approval 节点都拒绝。
    run_workflow_with_broker(kernel, workflow, options, &DenyAllBroker)
}

/// 可注入 ApprovalBroker 的 workflow 执行入口（P1-R4-C）。
///
/// 除 broker 外的所有环节与 run_workflow 相同：真实 Kernel 契约 + capability-index +
/// KernelInvoker。CLI 的 --approve-node / --approval-script / --approval-env /
/// --approval-interactive 会构造对应 broker 传给这里；默认路径仍是 DenyAllBroker。
pub fn run_workflow_with_broker(
    kernel: &Kernel,
    workflow: &Workflow,
    options: &RunOptions,
    broker: &dyn ApprovalBroker,
) -> Result<RunResult, String> {
    let index = capability_index(kernel)?;
    let catalog = IndexCatalog::new(&index);
    let invoker = KernelInvoker::new(kernel);
    let engine = Engine::new(&invoker, &catalog, broker, &SystemClock);
    Ok(engine.run(workflow, options))
}

/// 默认脱敏后的 workflow 定义（第五波 draft extract 需要原图定义但不得回传 raw 敏感值）。
///
/// 这是与 run 输出同一套 `TraceRedactionPolicy`：命中敏感键/值模式的字符串会被
/// 替换为 `[REDACTED]` 占位（只用于结构化提取，不用于执行授权）。
pub fn sanitized_workflow_definition_json(workflow: &Workflow) -> Result<JsonValue, String> {
    let mut value = workflow.to_json();
    let policy = TraceRedactionPolicy::default();
    policy
        .redact(&mut value)
        .map_err(|failure| format!("{}: {}", failure.code, failure.message))?;
    Ok(value)
}

/// 把 workflow 运行 Trace 写成 JSONL TraceEnvelope（第四波 CLI --trace-out；第五波嵌入原图定义）。
///
/// 每行一个已脱敏的 kitx.trace/v1 信封：先逐事件（workflow 的 trace 数组），最后整次
/// 运行聚合的 workflow.run 信封。聚合 payload 增加脱敏后的 workflowDefinition（仅结构 +
/// 已脱敏值）供 `kitx draft extract` 还原能力图表；不含 raw 敏感输入。
/// 全部经默认脱敏器；任一条脱敏/写入失败即 Err（调用方不得回退 raw）。返回写入信封条数。
pub fn write_workflow_trace_jsonl(
    result: &RunResult,
    workflow: &Workflow,
    path: &Path,
) -> Result<usize, String> {
    let sink = kitx_model_gateway::observability::JsonlTraceEnvelopeSink::new(path);
    let events = kitx_workflow::emit_run_result_envelopes(result, &sink)
        .map_err(|error| format!("{}: {}", error.code, error.message))?;
    let mut envelope = kitx_workflow::run_result_envelope(result)
        .map_err(|failure| format!("{}: {}", failure.code, failure.message))?;
    let definition = sanitized_workflow_definition_json(workflow)?;
    if let JsonValue::Object(pairs) = &mut envelope.payload {
        pairs.push(("workflowDefinition".to_string(), definition));
    }
    sink.write_all(&[envelope])
        .map_err(|error| format!("{}: {}", error.code, error.message))?;
    Ok(events.saturating_add(1))
}

/// 从 Node 的默认 principal JSON（`Node::principal_json()`）取 `ActorRef`。
///
/// 与 Kernel 的 `Principal` 共享 kind/id 形状；完整 principal（accountId/deviceId/
/// onBehalfOf）由既有 `KernelInvoker` 在边界上只保留 kind+id（本 CLI 入口的 `--identity`
/// 均为 local_user，不含附加字段）。
pub fn actor_from_principal(principal: &JsonValue) -> Option<ActorRef> {
    let kind = principal.lookup("kind")?.as_str()?.to_string();
    let id = principal.lookup("id")?.as_str()?.to_string();
    Some(ActorRef::new(kind, id))
}

// ---------------------------------------------------------------------------
// capabilities search（capability-index）
// ---------------------------------------------------------------------------

fn strings_json(values: &[String]) -> JsonValue {
    JsonValue::Array(
        values
            .iter()
            .map(|value| JsonValue::String(value.clone()))
            .collect(),
    )
}

fn field_brief_json(field: &FieldBrief) -> JsonValue {
    wire::object(vec![
        ("name", wire::string(&field.name)),
        ("type", wire::string(&field.type_summary)),
        ("required", wire::boolean(field.required)),
    ])
}

fn permission_json(permission: &PermissionSpec) -> JsonValue {
    let mut entries: Vec<(&str, JsonValue)> = vec![("scope", wire::string(&permission.scope))];
    if let Some(resource) = &permission.resource {
        entries.push(("resource", wire::string(resource)));
    }
    if let Some(reason) = &permission.reason {
        entries.push(("reason", wire::string(reason)));
    }
    wire::object(entries)
}

fn match_json(found: &CapabilityMatch) -> JsonValue {
    let card = &found.card;
    wire::object(vec![
        ("capabilityId", wire::string(&card.capability_id)),
        ("summary", wire::string(&card.summary)),
        ("score", wire::number(found.score as i64)),
        ("matchedTerms", strings_json(&found.matched_terms)),
        ("effects", wire::string(card.effects.as_str())),
        ("approval", wire::string(card.approval.as_str())),
        ("status", wire::string(card.status.as_str())),
        ("available", wire::boolean(card.available)),
        ("availableDevices", strings_json(&card.available_devices)),
        ("providers", strings_json(&card.providers)),
        ("platforms", strings_json(&card.platforms)),
        (
            "permissions",
            JsonValue::Array(card.permissions.iter().map(permission_json).collect()),
        ),
        (
            "inputFields",
            JsonValue::Array(card.input_fields.iter().map(field_brief_json).collect()),
        ),
        (
            "outputFields",
            JsonValue::Array(card.output_fields.iter().map(field_brief_json).collect()),
        ),
        ("contractDigest", wire::string(&card.contract_digest)),
        ("deprecated", wire::boolean(card.deprecated)),
    ])
}

fn gap_json(gap: &CapabilityGap) -> JsonValue {
    let mut entries: Vec<(&str, JsonValue)> = vec![
        ("intent", wire::string(&gap.intent)),
        ("reason", wire::string(gap.reason.as_str())),
        ("description", wire::string(&gap.description)),
        ("neededInputs", strings_json(&gap.needed_inputs)),
        ("neededOutputs", strings_json(&gap.needed_outputs)),
        ("suggestions", strings_json(&gap.suggestions)),
    ];
    if let Some(capability) = &gap.capability {
        entries.push(("capability", wire::string(capability)));
    }
    wire::object(entries)
}

/// 用 capability-index 做确定性的能力检索，返回可直接序列化的结果对象。
///
/// `limit == 0` 使用 capability-index 的默认上限（8）；`include_unavailable = true`
/// 让契约存在但无可用实现的能力也出现在 matches（仍会带 available 事实）。
/// `include_test_only = true` 允许 flags.testOnly 的 offer 进入 matches（仅显式 opt-in 时传）。
pub fn search_capabilities(
    kernel: &Kernel,
    intent: &str,
    limit: usize,
    include_unavailable: bool,
    include_test_only: bool,
) -> Result<JsonValue, String> {
    let index = capability_index(kernel)?;
    let query = kitx_capability_index::CapabilityQuery::new(intent)
        .with_limit(limit)
        .with_include_unavailable(include_unavailable)
        .with_include_test_only(include_test_only);
    let result = index.search_capabilities(&query);
    Ok(wire::object(vec![
        ("query", wire::string(&result.query)),
        ("totalScored", wire::number(result.total_scored as i64)),
        (
            "matches",
            JsonValue::Array(result.matches.iter().map(match_json).collect()),
        ),
        (
            "gaps",
            JsonValue::Array(result.gaps.iter().map(gap_json).collect()),
        ),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_standard::json::parse_json;

    #[test]
    fn actor_from_principal_reads_kind_and_id() {
        let principal =
            parse_json(r#"{"kind":"local_user","id":"u-kitx-test-tester"}"#).expect("json");
        let actor = actor_from_principal(&principal).expect("actor");
        assert_eq!(actor.kind, "local_user");
        assert_eq!(actor.id, "u-kitx-test-tester");
        assert!(actor_from_principal(&parse_json("{}").expect("json")).is_none());
    }
}
