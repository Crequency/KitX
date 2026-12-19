//! 执行引擎：依赖调度、数据传递、失败/取消/超时/预算、每节点输入输出与运行记录。
//!
//! 引擎是**确定性串行执行器**：不拥有线程、定时器和传输（与 kernel 的取舍一致，
//! pandecta/08 §2）。同一张图、同一份输入、同一个目录与时钟，得到的调度顺序、
//! 每节点输入输出与 Trace 完全一致；并行度作为声明交给 Node 排期。
//!
//! 对外只有两个类型：Engine（注入四个 trait）与 RunOptions。

use std::collections::{HashMap, HashSet};

use kitx_standard::json::JsonValue;

use crate::ir::{
    CapabilityRef, CompareOp, Node, NodeKind, NodeSignature, OnError, PortBinding, Source, Workflow,
};
use crate::json_util::{num_u64, to_text, Obj};
use crate::ports::{
    approval_id_for, ActorRef, ApprovalBroker, ApprovalDecision, ApprovalInputSummary,
    ApprovalRequest, ApprovalResourceSummary, Budget, CancelToken, CapabilityCatalog,
    CapabilityInvoker, Clock, DenyAllBroker, InvokeContext, InvokeError, SystemClock, Usage,
};
use crate::run::{
    next_run_id, ports_to_object, NodeRunRecord, NodeStatus, RunError, RunRecord, RunResult,
    RunStatus, TraceEvent, TraceEventKind,
};
use crate::types::PortType;
use crate::validate::{validate, ValidationReport};

// ---------------------------------------------------------------------------
// 运行选项
// ---------------------------------------------------------------------------

/// 一次运行的输入与约束。
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// 显式 runId；缺省按时钟与进程内序号生成。
    pub run_id: Option<String>,
    /// 显式 traceId；缺省由 runId 派生。
    pub trace_id: Option<String>,
    pub actor: ActorRef,
    pub inputs: Vec<(String, JsonValue)>,
    pub cancel: CancelToken,
    /// 运行级绝对期限（Unix 毫秒）。
    pub deadline_ms: Option<u64>,
    /// 声明的并行度上限（本引擎串行执行，仅记录进 Trace 供 Node 排期核对）。
    pub max_concurrency: Option<u32>,
    /// 是否记录 Trace（默认 true；高频内部运行时可以关掉）。
    pub record_trace: bool,
}

impl RunOptions {
    pub fn new(actor: ActorRef) -> Self {
        RunOptions {
            run_id: None,
            trace_id: None,
            actor,
            inputs: Vec::new(),
            cancel: CancelToken::new(),
            deadline_ms: None,
            max_concurrency: None,
            record_trace: true,
        }
    }

    pub fn with_input(mut self, name: impl Into<String>, value: JsonValue) -> Self {
        self.inputs.push((name.into(), value));
        self
    }

    pub fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = Some(run_id.into());
        self
    }

    pub fn with_trace_id(mut self, trace_id: impl Into<String>) -> Self {
        self.trace_id = Some(trace_id.into());
        self
    }

    pub fn with_deadline_ms(mut self, deadline_ms: u64) -> Self {
        self.deadline_ms = Some(deadline_ms);
        self
    }

    pub fn with_cancel(mut self, cancel: CancelToken) -> Self {
        self.cancel = cancel;
        self
    }

    pub fn with_max_concurrency(mut self, max_concurrency: u32) -> Self {
        self.max_concurrency = Some(max_concurrency);
        self
    }

    pub fn without_trace(mut self) -> Self {
        self.record_trace = false;
        self
    }
}

impl Default for RunOptions {
    fn default() -> Self {
        RunOptions::new(ActorRef::default())
    }
}

// ---------------------------------------------------------------------------
// 引擎
// ---------------------------------------------------------------------------

static DEFAULT_BROKER: DenyAllBroker = DenyAllBroker;
static DEFAULT_CLOCK: SystemClock = SystemClock;

/// 执行引擎。四个接缝都由调用方注入，因此本 crate 不依赖 kernel / provider / remote。
pub struct Engine<'a> {
    invoker: &'a dyn CapabilityInvoker,
    catalog: &'a dyn CapabilityCatalog,
    broker: &'a dyn ApprovalBroker,
    clock: &'a dyn Clock,
}

impl<'a> Engine<'a> {
    pub fn new(
        invoker: &'a dyn CapabilityInvoker,
        catalog: &'a dyn CapabilityCatalog,
        broker: &'a dyn ApprovalBroker,
        clock: &'a dyn Clock,
    ) -> Self {
        Engine {
            invoker,
            catalog,
            broker,
            clock,
        }
    }

    /// 默认审批者（一律拒绝）与系统时钟。
    pub fn with_defaults(
        invoker: &'a dyn CapabilityInvoker,
        catalog: &'a dyn CapabilityCatalog,
    ) -> Self {
        Engine::new(invoker, catalog, &DEFAULT_BROKER, &DEFAULT_CLOCK)
    }

    /// 执行一张图。
    ///
    /// 顺序：**校验原始图**（先看冲突边，normalize 会去重）→ 规范化 → 补齐输入缺省 →
    /// 按拓扑序逐节点求值 → 收集输出 → 生成记录与 Trace。
    ///
    /// 注意顺序：不能先 normalize 再 validate，否则作者/AI 写下的重复数据边会在规范化时
    /// 被静默丢弃，`edge.duplicate_input` 在主执行路径上永远看不到。
    pub fn run(&self, workflow: &Workflow, options: &RunOptions) -> RunResult {
        let report = validate(workflow, self.catalog);
        let mut prepared = workflow.clone();
        prepared.normalize();
        let now = self.clock.now_ms();
        let run_id = options.run_id.clone().unwrap_or_else(|| next_run_id(now));
        let trace_id = options
            .trace_id
            .clone()
            .unwrap_or_else(|| format!("trace-{}", run_id));

        if !report.is_valid() {
            let error = RunError::new(
                "workflow.invalid",
                report
                    .first_error()
                    .unwrap_or_else(|| "图未通过校验".to_string()),
            );
            return invalid_result(&prepared, report, run_id, trace_id, now, error);
        }

        let explicit_inputs: Vec<String> = options
            .inputs
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let mut inputs: Vec<(String, JsonValue)> = Vec::new();
        let mut missing: Option<String> = None;
        for declaration in prepared.inputs.iter() {
            if let Some((_, value)) = options
                .inputs
                .iter()
                .find(|(name, _)| name == &declaration.name)
            {
                inputs.push((declaration.name.clone(), value.clone()));
                continue;
            }
            if let Some(default) = &declaration.default {
                inputs.push((declaration.name.clone(), default.clone()));
            } else if declaration.required {
                missing = Some(declaration.name.clone());
                break;
            }
        }
        for (name, value) in options.inputs.iter() {
            if !inputs.iter().any(|(existing, _)| existing == name) {
                inputs.push((name.clone(), value.clone()));
            }
        }
        if let Some(name) = missing {
            let error = RunError::new(
                "workflow.missing_input",
                format!("缺少必填的工作流输入 {}", name),
            );
            return invalid_result(&prepared, report, run_id, trace_id, now, error);
        }

        let policy_deadline = prepared
            .policy
            .max_duration_ms
            .map(|duration| now.saturating_add(duration));
        let run_deadline = match (options.deadline_ms, policy_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };

        let mut runner = Runner {
            invoker: self.invoker,
            catalog: self.catalog,
            broker: self.broker,
            clock: self.clock,
            run_id,
            trace_id,
            actor: options.actor.clone(),
            cancel: options.cancel.clone(),
            inputs,
            explicit_inputs,
            variables: Vec::new(),
            budget: prepared.policy.budget,
            run_deadline,
            order: report.order.clone(),
            states: HashMap::new(),
            records: Vec::new(),
            record_index: HashMap::new(),
            trace: Vec::new(),
            seq: 0,
            usage: Usage::default(),
            record_trace: options.record_trace,
            max_concurrency: options.max_concurrency,
        };
        runner.execute(&prepared, report)
    }
}

fn invalid_result(
    workflow: &Workflow,
    report: ValidationReport,
    run_id: String,
    trace_id: String,
    now: u64,
    error: RunError,
) -> RunResult {
    let mut nodes: Vec<NodeRunRecord> = Vec::new();
    for node in workflow.nodes.iter() {
        nodes.push(NodeRunRecord::new(node.id.clone()));
    }
    let record = RunRecord {
        run_id: run_id.clone(),
        trace_id,
        workflow_id: workflow.id.clone(),
        workflow_revision: workflow.revision,
        status: RunStatus::Invalid,
        started_at_ms: now,
        ended_at_ms: now,
        nodes,
        outputs: Vec::new(),
        usage: Usage::default(),
        error: Some(error.clone()),
        trace: Vec::new(),
    };
    RunResult {
        run_id,
        status: RunStatus::Invalid,
        outputs: Vec::new(),
        record,
        validation: report,
        error: Some(error),
    }
}

// ---------------------------------------------------------------------------
// 内部执行器
// ---------------------------------------------------------------------------

struct NodeState {
    status: NodeStatus,
    ports: Vec<(String, JsonValue)>,
}

impl NodeState {
    fn new() -> Self {
        NodeState {
            status: NodeStatus::NotExecuted,
            ports: Vec::new(),
        }
    }
}

struct Runner<'a> {
    invoker: &'a dyn CapabilityInvoker,
    catalog: &'a dyn CapabilityCatalog,
    broker: &'a dyn ApprovalBroker,
    clock: &'a dyn Clock,
    run_id: String,
    trace_id: String,
    actor: ActorRef,
    cancel: CancelToken,
    inputs: Vec<(String, JsonValue)>,
    /// 只含 RunOptions 里显式给出的输入名（不含引擎补的默认值），供 IsProvided 判定。
    explicit_inputs: Vec<String>,
    variables: Vec<(String, JsonValue)>,
    budget: Budget,
    run_deadline: Option<u64>,
    order: Vec<String>,
    states: HashMap<String, NodeState>,
    records: Vec<NodeRunRecord>,
    record_index: HashMap<String, usize>,
    trace: Vec<TraceEvent>,
    seq: u64,
    usage: Usage,
    record_trace: bool,
    max_concurrency: Option<u32>,
}

impl<'a> Runner<'a> {
    fn now(&self) -> u64 {
        self.clock.now_ms()
    }

    fn emit(
        &mut self,
        kind: TraceEventKind,
        node_id: Option<&str>,
        capability: Option<&str>,
        detail: JsonValue,
    ) {
        if !self.record_trace {
            return;
        }
        self.seq += 1;
        self.trace.push(TraceEvent {
            seq: self.seq,
            at_ms: self.now(),
            run_id: self.run_id.clone(),
            trace_id: self.trace_id.clone(),
            kind,
            node_id: node_id.map(|value| value.to_string()),
            capability: capability.map(|value| value.to_string()),
            detail,
        });
    }

    fn state_mut(&mut self, node_id: &str) -> Option<&mut NodeState> {
        self.states.get_mut(node_id)
    }

    fn record_mut(&mut self, node_id: &str) -> Option<&mut NodeRunRecord> {
        let index = self.record_index.get(node_id).copied()?;
        self.records.get_mut(index)
    }

    /// 节点对应契约的权限 / 副作用 / 审批语义（Trace 自证，不依赖 catalog 再查一次）。
    fn capability_meta(&self, node: &Node) -> (Vec<String>, Vec<String>, Option<String>) {
        match node.capability_ref().and_then(|capability| {
            self.catalog
                .resolve(&capability.capability, capability.major)
        }) {
            Some(signature) => (signature.permissions, signature.effects, signature.approval),
            None => (Vec::new(), Vec::new(), None),
        }
    }

    fn record_error(&self, node_id: &str) -> Option<RunError> {
        let index = self.record_index.get(node_id).copied()?;
        self.records
            .get(index)
            .and_then(|record| record.error.clone())
    }

    // -- 取值 --------------------------------------------------------------

    fn resolve(&self, source: &Source) -> Result<JsonValue, String> {
        match source {
            Source::Literal(value) => Ok(value.clone()),
            Source::Ref { node, port } => {
                let state = self
                    .states
                    .get(node)
                    .ok_or_else(|| format!("不存在的节点 {}", node))?;
                if state.status != NodeStatus::Succeeded {
                    return Err(format!("节点 {} 的状态是 {}", node, state.status.as_str()));
                }
                state
                    .ports
                    .iter()
                    .find(|(name, _)| name == port)
                    .map(|(_, value)| value.clone())
                    .ok_or_else(|| format!("节点 {} 没有产出端口 {}", node, port))
            }
            Source::Var { name } => self
                .variables
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .ok_or_else(|| format!("不存在的变量 {}", name)),
            Source::Input { name } => self
                .inputs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .ok_or_else(|| format!("缺少工作流输入 {}", name)),
            Source::Template { template } => self.render_template(template),
            Source::Default => Ok(JsonValue::Null),
        }
    }

    fn render_template(&self, template: &str) -> Result<JsonValue, String> {
        let chars: Vec<char> = template.chars().collect();
        let mut out = String::new();
        let mut index = 0usize;
        while index < chars.len() {
            if chars[index] == '{' && index + 1 < chars.len() && chars[index + 1] == '{' {
                let mut cursor = index + 2;
                let mut expression = String::new();
                let mut closed = false;
                while cursor + 1 < chars.len() {
                    if chars[cursor] == '}' && chars[cursor + 1] == '}' {
                        closed = true;
                        break;
                    }
                    expression.push(chars[cursor]);
                    cursor += 1;
                }
                if !closed {
                    return Err("模板占位符没有闭合".to_string());
                }
                let value = self.resolve_placeholder(expression.trim())?;
                out.push_str(&text_of(&value));
                index = cursor + 2;
                continue;
            }
            out.push(chars[index]);
            index += 1;
        }
        Ok(JsonValue::String(out))
    }

    fn resolve_placeholder(&self, expression: &str) -> Result<JsonValue, String> {
        if let Some(name) = expression.strip_prefix("input.") {
            return self
                .inputs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .ok_or_else(|| format!("模板引用了不存在的工作流输入 {}", name));
        }
        if let Some(name) = expression.strip_prefix("var.") {
            return self
                .variables
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .ok_or_else(|| format!("模板引用了不存在的变量 {}", name));
        }
        match expression.split_once('.') {
            Some((node, port)) => self.resolve(&Source::Ref {
                node: node.to_string(),
                port: port.to_string(),
            }),
            None => Err(format!("模板占位符格式不对：{}", expression)),
        }
    }

    fn effective_deadline(&self, node: &Node) -> Option<u64> {
        let now = self.now();
        let node_deadline = node.timeout_ms.map(|timeout| now.saturating_add(timeout));
        match (node_deadline, self.run_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    // -- 记录 --------------------------------------------------------------

    fn finish_success(
        &mut self,
        node: &Node,
        ports: Vec<(String, JsonValue)>,
        attempts: u32,
        started: u64,
    ) {
        self.finish_success_with(node, ports, attempts, started, None);
    }

    /// 同 `finish_success`，额外带一条 detail 字段（例如汇合节点选中了哪个分支）。
    fn finish_success_with(
        &mut self,
        node: &Node,
        ports: Vec<(String, JsonValue)>,
        attempts: u32,
        started: u64,
        extra: Option<(&str, JsonValue)>,
    ) {
        let ended = self.now();
        let output = ports_to_object(&ports);
        if let Some(record) = self.record_mut(&node.id) {
            record.status = NodeStatus::Succeeded;
            record.attempts = attempts;
            record.ports = ports.clone();
            record.output = Some(output);
            record.started_at_ms = Some(started);
            record.ended_at_ms = Some(ended);
            record.error = None;
        }
        if let Some(state) = self.state_mut(&node.id) {
            state.status = NodeStatus::Succeeded;
            state.ports = ports.clone();
        }
        let names: Vec<String> = ports.iter().map(|(name, _)| name.clone()).collect();
        let mut detail = Obj::new()
            .u64("durationMs", ended.saturating_sub(started))
            .u32("attempts", attempts)
            .value("ports", crate::json_util::string_array(&names));
        if let Some((key, value)) = extra {
            detail = detail.value(key, value);
        }
        self.emit(
            TraceEventKind::NodeSucceeded,
            Some(&node.id),
            node.capability_ref()
                .map(|c| c.capability.clone())
                .as_deref(),
            detail.build(),
        );
    }

    fn finish_node(
        &mut self,
        node: &Node,
        status: NodeStatus,
        code: &str,
        message: String,
        started: u64,
    ) -> NodeStatus {
        let ended = self.now();
        let error = RunError::new(code.to_string(), message.clone()).at_node(node.id.clone());
        if let Some(record) = self.record_mut(&node.id) {
            record.status = status;
            record.error = Some(error);
            record.started_at_ms = Some(started);
            record.ended_at_ms = Some(ended);
        }
        if let Some(state) = self.state_mut(&node.id) {
            state.status = status;
            state.ports = Vec::new();
        }
        let kind = match status {
            NodeStatus::Cancelled => TraceEventKind::NodeCancelled,
            NodeStatus::Skipped => TraceEventKind::NodeSkipped,
            NodeStatus::DeadlineExceeded => TraceEventKind::NodeFailed,
            NodeStatus::BudgetExceeded => TraceEventKind::NodeFailed,
            _ => TraceEventKind::NodeFailed,
        };
        self.emit(
            kind,
            Some(&node.id),
            None,
            Obj::new()
                .str("code", code.to_string())
                .str("message", message)
                .build(),
        );
        status
    }

    fn skip_node(&mut self, node: &Node, reason: &str) {
        let ended = self.now();
        // 尽力解析还能拿到的入参：提取器（m4-trace-harness）要把下游输入写成显式实参，
        // 只有 reason 而没有值就只能记 unresolved。
        let bindings = node.flattened_bindings();
        let mut resolved: Vec<(String, JsonValue)> = Vec::new();
        for binding in bindings.iter() {
            if let Ok(value) = self.resolve(&binding.source) {
                resolved.push((binding.port.clone(), value));
            }
        }
        if let Some(record) = self.record_mut(&node.id) {
            record.status = NodeStatus::Skipped;
            record.skipped_reason = Some(reason.to_string());
            record.ended_at_ms = Some(ended);
            record.inputs = resolved.clone();
            record.sources = bindings
                .iter()
                .map(|binding| (binding.port.clone(), binding.source.clone()))
                .collect();
        }
        if let Some(state) = self.state_mut(&node.id) {
            state.status = NodeStatus::Skipped;
            state.ports = Vec::new();
        }
        let mut detail = Obj::new().str("reason", reason.to_string());
        let mut resolved_object = Obj::new();
        for (port, value) in resolved.iter() {
            resolved_object = resolved_object.value(port, value.clone());
        }
        detail = detail.value("resolvedInputs", resolved_object.build());
        self.emit(
            TraceEventKind::NodeSkipped,
            Some(&node.id),
            None,
            detail.build(),
        );
    }

    fn mark_remaining(&mut self, status: NodeStatus) {
        for record in self.records.iter_mut() {
            if record.status == NodeStatus::NotExecuted {
                record.status = status;
            }
        }
        for state in self.states.values_mut() {
            if state.status == NodeStatus::NotExecuted {
                state.status = status;
            }
        }
    }

    // -- 调度 --------------------------------------------------------------

    fn upstream_block(&self, workflow: &Workflow, node: &Node) -> Option<String> {
        // 汇合节点只要求「条件来源 + 被选中分支」就绪：未选分支的节点即使没跑
        // （被 when 守卫跳过），也不应阻断汇合本身。这条与 validate 的
        // select.unselected_branch_runs 告警配套：想不执行，请给取数节点加守卫。
        if let NodeKind::Select {
            condition,
            if_true,
            if_false,
            ..
        } = &node.kind
        {
            if let Some(reason) = self.source_block(condition) {
                return Some(reason);
            }
            let branch = match self
                .resolve(condition)
                .ok()
                .and_then(|value| value.as_bool())
            {
                Some(true) => Some(if_true),
                Some(false) => Some(if_false),
                // 条件本身求不出来：交给执行阶段报 workflow.condition_*，不在这里假装 skip。
                None => None,
            };
            if let Some(branch) = branch {
                if let Some(reason) = self.source_block(branch) {
                    return Some(reason);
                }
            }
            return None;
        }

        for edge in workflow.edges.iter() {
            if edge.to_node != node.id {
                continue;
            }
            match self.states.get(&edge.from_node) {
                Some(state) if state.status == NodeStatus::Succeeded => {}
                Some(state) => {
                    return Some(format!(
                        "upstream_not_ready:{}:{}",
                        edge.from_node,
                        state.status.as_str()
                    ))
                }
                None => return Some(format!("upstream_missing:{}", edge.from_node)),
            }
        }
        None
    }

    /// 某个取值来源依赖的节点是否还没就绪（只对静态引用与模板里的引用有效）。
    fn source_block(&self, source: &Source) -> Option<String> {
        let mut references: Vec<(String, String)> = Vec::new();
        match source {
            Source::Ref { node, port } => references.push((node.clone(), port.clone())),
            Source::Template { template } => {
                for placeholder in crate::text::template_placeholders(template) {
                    let trimmed = placeholder.trim();
                    if trimmed.starts_with("input.") || trimmed.starts_with("var.") {
                        continue;
                    }
                    if let Some((node, port)) = trimmed.split_once('.') {
                        references.push((node.to_string(), port.to_string()));
                    }
                }
            }
            _ => {}
        }
        for (node_id, _port) in references {
            match self.states.get(&node_id) {
                Some(state) if state.status == NodeStatus::Succeeded => {}
                Some(state) => {
                    return Some(format!(
                        "upstream_not_ready:{}:{}",
                        node_id,
                        state.status.as_str()
                    ))
                }
                None => return Some(format!("upstream_missing:{}", node_id)),
            }
        }
        None
    }

    fn gate_node(&mut self, workflow: &Workflow, node: &Node) -> Result<bool, NodeStatus> {
        if let Some(reason) = self.upstream_block(workflow, node) {
            self.skip_node(node, &reason);
            return Ok(false);
        }
        if let Some(condition) = node.when_.clone() {
            match self.resolve(&condition) {
                Ok(JsonValue::Bool(true)) => {}
                Ok(JsonValue::Bool(false)) => {
                    self.skip_node(node, "condition_false");
                    return Ok(false);
                }
                Ok(other) => {
                    let started = self.now();
                    return Err(self.finish_node(
                        node,
                        NodeStatus::Failed,
                        "workflow.condition_type",
                        format!("when 必须是 Bool，实际是 {}", other.type_name()),
                        started,
                    ));
                }
                Err(message) => {
                    let started = self.now();
                    return Err(self.finish_node(
                        node,
                        NodeStatus::Failed,
                        "workflow.condition_unresolved",
                        format!("when 无法求值：{}", message),
                        started,
                    ));
                }
            }
        }
        Ok(true)
    }

    fn execute(&mut self, workflow: &Workflow, report: ValidationReport) -> RunResult {
        for (index, node) in workflow.nodes.iter().enumerate() {
            self.records.push(NodeRunRecord::new(node.id.clone()));
            self.record_index.insert(node.id.clone(), index);
            self.states.insert(node.id.clone(), NodeState::new());
        }
        for variable in workflow.variables.iter() {
            self.variables
                .push((variable.name.clone(), variable.initial.clone()));
        }

        let started = self.now();
        {
            let input_names: Vec<String> =
                self.inputs.iter().map(|(name, _)| name.clone()).collect();
            self.emit(
                TraceEventKind::RunStarted,
                None,
                None,
                Obj::new()
                    .str("workflowId", workflow.id.clone())
                    .u32("workflowRevision", workflow.revision)
                    .value("inputs", crate::json_util::string_array(&input_names))
                    .opt_value(
                        "maxConcurrency",
                        self.max_concurrency.map(|n| num_u64(u64::from(n))),
                    )
                    .opt_value("deadlineMs", self.run_deadline.map(num_u64))
                    .build(),
            );
        }

        let mut status: Option<RunStatus> = None;
        let mut error: Option<RunError> = None;
        let mut partial = false;

        for node_id in self.order.clone() {
            let node = match workflow.node(&node_id) {
                Some(node) => node.clone(),
                None => continue,
            };

            if self.cancel.is_cancelled() {
                self.mark_remaining(NodeStatus::Cancelled);
                status = Some(RunStatus::Cancelled);
                error = Some(RunError::new(
                    "workflow.cancelled",
                    "运行在节点边界观察到取消请求",
                ));
                break;
            }
            if let Some(limit) = self.run_deadline {
                if self.now() >= limit {
                    self.mark_remaining(NodeStatus::DeadlineExceeded);
                    status = Some(RunStatus::DeadlineExceeded);
                    error = Some(RunError::new(
                        "workflow.deadline_exceeded",
                        format!("运行期限 {} 已到", limit),
                    ));
                    break;
                }
            }

            let node_status = match self.gate_node(workflow, &node) {
                Ok(false) => continue,
                Ok(true) => self.execute_node(workflow, &node),
                Err(node_status) => node_status,
            };

            match node_status {
                NodeStatus::Failed => {
                    if node.on_error == OnError::Continue {
                        partial = true;
                        continue;
                    }
                    status = Some(RunStatus::Failed);
                    error = self
                        .record_error(&node.id)
                        .or_else(|| Some(RunError::new("workflow.node_failed", "节点失败")));
                    break;
                }
                NodeStatus::Cancelled => {
                    self.mark_remaining(NodeStatus::Cancelled);
                    status = Some(RunStatus::Cancelled);
                    error = self.record_error(&node.id);
                    break;
                }
                NodeStatus::DeadlineExceeded => {
                    self.mark_remaining(NodeStatus::DeadlineExceeded);
                    status = Some(RunStatus::DeadlineExceeded);
                    error = self.record_error(&node.id);
                    break;
                }
                NodeStatus::BudgetExceeded => {
                    self.mark_remaining(NodeStatus::BudgetExceeded);
                    status = Some(RunStatus::BudgetExceeded);
                    error = self.record_error(&node.id);
                    break;
                }
                _ => {}
            }
        }

        let mut outputs: Vec<(String, JsonValue)> = Vec::new();
        let final_status = match status {
            Some(value) => value,
            None => match self.collect_outputs(workflow) {
                Ok(collected) => {
                    outputs = collected;
                    if partial {
                        RunStatus::PartialFailure
                    } else {
                        RunStatus::Succeeded
                    }
                }
                Err(run_error) => {
                    error = Some(run_error);
                    RunStatus::Failed
                }
            },
        };

        let ended = self.now();
        self.emit(
            TraceEventKind::RunFinished,
            None,
            None,
            Obj::new()
                .str("status", final_status.as_str())
                .u64("durationMs", ended.saturating_sub(started))
                .value("usage", self.usage.to_json())
                .build(),
        );

        let record = RunRecord {
            run_id: self.run_id.clone(),
            trace_id: self.trace_id.clone(),
            workflow_id: workflow.id.clone(),
            workflow_revision: workflow.revision,
            status: final_status,
            started_at_ms: started,
            ended_at_ms: ended,
            nodes: self.records.clone(),
            outputs: outputs.clone(),
            usage: self.usage,
            error: error.clone(),
            trace: self.trace.clone(),
        };

        RunResult {
            run_id: self.run_id.clone(),
            status: final_status,
            outputs,
            record,
            validation: report,
            error,
        }
    }

    fn collect_outputs(
        &mut self,
        workflow: &Workflow,
    ) -> Result<Vec<(String, JsonValue)>, RunError> {
        let mut out: Vec<(String, JsonValue)> = Vec::new();
        for declaration in workflow.outputs.iter() {
            let state = match self.states.get(&declaration.from_node) {
                Some(state) => state,
                None => {
                    return Err(RunError::new(
                        "workflow.output_missing",
                        format!(
                            "输出 {} 的源节点 {} 不存在",
                            declaration.name, declaration.from_node
                        ),
                    ))
                }
            };
            let value = match state
                .ports
                .iter()
                .find(|(name, _)| name == &declaration.from_port)
            {
                Some((_, value)) => value.clone(),
                None => {
                    return Err(RunError::new(
                        "workflow.output_missing",
                        format!(
                            "输出 {} 的源端口 {}.{} 没有产出（上游可能被跳过或失败）",
                            declaration.name, declaration.from_node, declaration.from_port
                        ),
                    )
                    .at_node(declaration.from_node.clone()))
                }
            };
            if let Err(message) = declaration.ty.check_value(&value) {
                return Err(RunError::new(
                    "workflow.output_type_mismatch",
                    format!("输出 {} 与声明类型不符：{}", declaration.name, message),
                )
                .at_node(declaration.from_node.clone()));
            }
            out.push((declaration.name.clone(), value));
        }
        Ok(out)
    }

    // -- 审批卡材料 --------------------------------------------------------

    /// 被这张 Approved 门禁的节点：从 approval 节点沿边可达、且需要审批的节点
    /// （effectful = 非 pure/reads 或空 effects，或契约 `approval=required`）。
    fn approval_gate_targets<'w>(
        &self,
        workflow: &'w Workflow,
        approval_id: &str,
    ) -> Vec<&'w Node> {
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        for edge in workflow.edges.iter() {
            children
                .entry(edge.from_node.as_str())
                .or_default()
                .push(edge.to_node.as_str());
        }
        let mut seen: HashSet<&str> = HashSet::new();
        let mut stack: Vec<&str> = vec![approval_id];
        while let Some(current) = stack.pop() {
            if let Some(next_nodes) = children.get(current) {
                for next in next_nodes.iter() {
                    if seen.insert(*next) {
                        stack.push(*next);
                    }
                }
            }
        }
        let mut targets: Vec<&Node> = Vec::new();
        for node in workflow.nodes.iter() {
            if !seen.contains(node.id.as_str()) {
                continue;
            }
            let capability = match node.capability_ref() {
                Some(capability) => capability,
                None => continue,
            };
            let needs_approval = match self
                .catalog
                .resolve(&capability.capability, capability.major)
            {
                Some(signature) => {
                    let contract_required = signature.requires_contract_approval();
                    let effectful = signature.effects.is_empty()
                        || signature
                            .effects
                            .iter()
                            .any(|effect| !matches!(effect.as_str(), "pure" | "reads"));
                    contract_required || effectful
                }
                None => false,
            };
            if needs_approval {
                targets.push(node);
            }
        }
        targets
    }

    /// 审批卡材料：被门禁节点的输入**摘要**（不含原文）。
    ///
    /// 每个输入一条：类型 / 来源 / 是否已求出 / 摘要（KCJ 规范化 sha256）/ 结构描述；
    /// 是 ResourceRef 的输入另抽一份资源摘要（fileId / mediaType / size / revision / digest）。
    /// 审批时来源节点还没成功的，只记引用（resolved=false）。
    fn approval_material(&self, workflow: &Workflow, approval_id: &str) -> ApprovalMaterial {
        let mut gates: Vec<String> = Vec::new();
        let mut inputs: Vec<ApprovalInputSummary> = Vec::new();
        let mut resources: Vec<ApprovalResourceSummary> = Vec::new();
        for node in self.approval_gate_targets(workflow, approval_id) {
            gates.push(node.id.clone());
            let signature = node.resolved_signature(self.catalog);
            for binding in node.flattened_bindings() {
                let source = describe_approval_source(&binding.source);
                match self.resolve(&binding.source) {
                    Ok(value) => {
                        if let Some(resource) =
                            approval_resource_summary(&value, &node.id, &binding.port)
                        {
                            resources.push(resource);
                        }
                        let (type_name, description) = summarize_approval_value(&value);
                        inputs.push(ApprovalInputSummary {
                            node: node.id.clone(),
                            port: binding.port.clone(),
                            type_name,
                            source,
                            resolved: true,
                            digest: Some(approval_value_digest(&value)),
                            description,
                        });
                    }
                    Err(_) => {
                        let declared = signature
                            .as_ref()
                            .and_then(|signature| signature.request_port(&binding.port))
                            .map(|ty| ty.describe())
                            .unwrap_or_default();
                        inputs.push(ApprovalInputSummary {
                            node: node.id.clone(),
                            port: binding.port.clone(),
                            type_name: declared,
                            source,
                            resolved: false,
                            digest: None,
                            description: "未求出（来源节点尚未成功）".to_string(),
                        });
                    }
                }
            }
        }
        let digest = if gates.is_empty() {
            None
        } else {
            let material = Obj::new()
                .value("gates", crate::json_util::string_array(&gates))
                .value(
                    "inputs",
                    JsonValue::Array(inputs.iter().map(|input| input.to_json()).collect()),
                )
                .value(
                    "resources",
                    JsonValue::Array(
                        resources
                            .iter()
                            .map(|resource| resource.to_json())
                            .collect(),
                    ),
                )
                .build();
            Some(approval_value_digest(&material))
        };
        ApprovalMaterial {
            gates,
            inputs,
            resources,
            digest,
        }
    }

    // -- 节点执行 ----------------------------------------------------------

    fn execute_node(&mut self, workflow: &Workflow, node: &Node) -> NodeStatus {
        let started = self.now();
        if self.budget.max_nodes > 0 && self.usage.nodes >= self.budget.max_nodes {
            return self.finish_node(
                node,
                NodeStatus::BudgetExceeded,
                "workflow.budget_exceeded",
                format!("节点预算 {} 已用尽", self.budget.max_nodes),
                started,
            );
        }
        self.usage.nodes += 1;

        let signature = node.resolved_signature(self.catalog);
        let bindings = node.flattened_bindings();
        // Compare(IsProvided) 只看显式输入名单，不解析 left；Select 只解析选中的分支
        // （未选分支可能是缺失的可选输入，不能预解析失败）。
        let compare_is_provided = matches!(
            &node.kind,
            NodeKind::Compare { op, .. } if op.needs_input_operand()
        );
        let is_select = matches!(&node.kind, NodeKind::Select { .. });
        let mut inputs: Vec<(String, JsonValue)> = Vec::new();
        for binding in bindings.iter() {
            if let Source::Default = &binding.source {
                continue;
            }
            if compare_is_provided && binding.port == "left" {
                continue;
            }
            if is_select && (binding.port == "if_true" || binding.port == "if_false") {
                continue;
            }
            match self.resolve(&binding.source) {
                Ok(value) => {
                    if let Some(signature) = &signature {
                        if let Some(expected) = request_port_type(signature, &binding.port) {
                            if let Err(message) = expected.check_value(&value) {
                                return self.finish_node(
                                    node,
                                    NodeStatus::Failed,
                                    "workflow.input_type_mismatch",
                                    format!("输入 {} 类型不符：{}", binding.port, message),
                                    started,
                                );
                            }
                        }
                    }
                    inputs.push((binding.port.clone(), value));
                }
                Err(message) => {
                    return self.finish_node(
                        node,
                        NodeStatus::Failed,
                        "workflow.input_unresolved",
                        format!("输入 {} 无法求值：{}", binding.port, message),
                        started,
                    )
                }
            }
        }
        if let Some(record) = self.record_mut(&node.id) {
            record.inputs = inputs.clone();
            record.sources = bindings
                .iter()
                .map(|binding| (binding.port.clone(), binding.source.clone()))
                .collect();
            record.started_at_ms = Some(started);
        }
        {
            let (permissions, effects, approval) = self.capability_meta(node);
            let port_names: Vec<String> = inputs.iter().map(|(name, _)| name.clone()).collect();
            self.emit(
                TraceEventKind::NodeStarted,
                Some(&node.id),
                node.capability_ref()
                    .map(|c| c.capability.clone())
                    .as_deref(),
                Obj::new()
                    .value("inputs", crate::json_util::string_array(&port_names))
                    .value("permissions", crate::json_util::string_array(&permissions))
                    .value("effects", crate::json_util::string_array(&effects))
                    .opt_str("approval", approval)
                    .build(),
            );
        }

        match &node.kind {
            NodeKind::Select {
                condition,
                if_true,
                if_false,
                ty,
            } => {
                let condition_value = match self.resolve(condition) {
                    Ok(value) => value,
                    Err(message) => {
                        return self.finish_node(
                            node,
                            NodeStatus::Failed,
                            "workflow.input_unresolved",
                            message,
                            started,
                        )
                    }
                };
                let flag = match condition_value.as_bool() {
                    Some(flag) => flag,
                    None => {
                        return self.finish_node(
                            node,
                            NodeStatus::Failed,
                            "workflow.condition_type",
                            format!(
                                "汇合条件必须是 Bool，实际是 {}",
                                condition_value.type_name()
                            ),
                            started,
                        )
                    }
                };
                // 只解析被选中的那一支：另一边可以暂时不可用（例如取数节点被跳过）。
                let (label, source) = if flag {
                    ("if_true", if_true)
                } else {
                    ("if_false", if_false)
                };
                let value = match self.resolve(source) {
                    Ok(value) => value,
                    Err(message) => {
                        return self.finish_node(
                            node,
                            NodeStatus::Failed,
                            "workflow.input_unresolved",
                            message,
                            started,
                        )
                    }
                };
                if let Some(expected) = ty {
                    if let Err(message) = expected.check_value(&value) {
                        return self.finish_node(
                            node,
                            NodeStatus::Failed,
                            "workflow.output_type_mismatch",
                            format!("汇合输出与声明类型不符：{}", message),
                            started,
                        );
                    }
                }
                self.finish_success_with(
                    node,
                    vec![("value".to_string(), value)],
                    1,
                    started,
                    Some(("selected", JsonValue::String(label.to_string()))),
                );
                NodeStatus::Succeeded
            }
            NodeKind::Constant { value, .. } => {
                self.finish_success(node, vec![("value".to_string(), value.clone())], 1, started);
                NodeStatus::Succeeded
            }
            NodeKind::Compare { op, left, right } => {
                if op.needs_input_operand() {
                    let name = match left {
                        Source::Input { name } => name.clone(),
                        _ => String::new(),
                    };
                    if name.is_empty() {
                        return self.finish_node(
                            node,
                            NodeStatus::Failed,
                            "workflow.compare_failed",
                            "is_provided 的左操作数必须是工作流输入".to_string(),
                            started,
                        );
                    }
                    // 只看 RunOptions 显式给了什么：默认值不算"提供"。
                    let provided = self
                        .explicit_inputs
                        .iter()
                        .any(|existing| existing == &name);
                    self.finish_success(
                        node,
                        vec![("result".to_string(), JsonValue::Bool(provided))],
                        1,
                        started,
                    );
                    return NodeStatus::Succeeded;
                }
                let left_value = match self.resolve(left) {
                    Ok(value) => value,
                    Err(message) => {
                        return self.finish_node(
                            node,
                            NodeStatus::Failed,
                            "workflow.input_unresolved",
                            message,
                            started,
                        )
                    }
                };
                let right_value = match right {
                    Some(source) => match self.resolve(source) {
                        Ok(value) => Some(value),
                        Err(message) => {
                            return self.finish_node(
                                node,
                                NodeStatus::Failed,
                                "workflow.input_unresolved",
                                message,
                                started,
                            )
                        }
                    },
                    None => None,
                };
                match compare_values(*op, &left_value, right_value.as_ref()) {
                    Ok(result) => {
                        self.finish_success(
                            node,
                            vec![("result".to_string(), JsonValue::Bool(result))],
                            1,
                            started,
                        );
                        NodeStatus::Succeeded
                    }
                    Err(message) => self.finish_node(
                        node,
                        NodeStatus::Failed,
                        "workflow.compare_failed",
                        message,
                        started,
                    ),
                }
            }
            NodeKind::Branch { condition } => {
                let value = match self.resolve(condition) {
                    Ok(value) => value,
                    Err(message) => {
                        return self.finish_node(
                            node,
                            NodeStatus::Failed,
                            "workflow.condition_unresolved",
                            message,
                            started,
                        )
                    }
                };
                match value.as_bool() {
                    Some(flag) => {
                        self.finish_success(
                            node,
                            vec![
                                ("then".to_string(), JsonValue::Bool(flag)),
                                ("else".to_string(), JsonValue::Bool(!flag)),
                            ],
                            1,
                            started,
                        );
                        NodeStatus::Succeeded
                    }
                    None => self.finish_node(
                        node,
                        NodeStatus::Failed,
                        "workflow.condition_type",
                        format!("分支条件必须是 Bool，实际是 {}", value.type_name()),
                        started,
                    ),
                }
            }
            NodeKind::Approval { prompt, capability } => {
                let signature_info = capability
                    .as_ref()
                    .and_then(|target| self.catalog.resolve(&target.capability, target.major));
                let permissions = signature_info
                    .as_ref()
                    .map(|signature| signature.permissions.clone())
                    .unwrap_or_default();
                let effects = signature_info
                    .as_ref()
                    .map(|signature| signature.effects.clone())
                    .unwrap_or_default();
                let capability_key = capability.as_ref().map(|target| target.key());
                // 审批实例 id + 审批卡材料（被门禁节点的输入摘要；不复制原文）。
                let approval_id = approval_id_for(&self.run_id, &node.id);
                let material = self.approval_material(workflow, &node.id);
                let material_digest = material.digest.clone();
                let request = ApprovalRequest {
                    approval_id: approval_id.clone(),
                    run_id: self.run_id.clone(),
                    trace_id: self.trace_id.clone(),
                    node_id: node.id.clone(),
                    prompt: prompt.clone(),
                    capability: capability_key.clone(),
                    permissions,
                    effects,
                    gates: material.gates,
                    inputs: material.inputs,
                    resources: material.resources,
                    material_digest: material_digest.clone(),
                };
                self.emit(
                    TraceEventKind::ApprovalRequested,
                    Some(&node.id),
                    capability_key.as_deref(),
                    request.to_json(),
                );
                let approval = {
                    let context = InvokeContext {
                        run_id: &self.run_id,
                        trace_id: &self.trace_id,
                        node_id: &node.id,
                        actor: &self.actor,
                        cancel: &self.cancel,
                        deadline_ms: self.effective_deadline(node),
                        now_ms: self.now(),
                        parent_invocation_id: None,
                        idempotency_key: None,
                    };
                    let decision = self.broker.decide(&request, &context);
                    // 审计信息（scope / automatic / reason）由 broker 决定；默认只带结论。
                    // 引擎把同一个 approvalId 写进 report（approval.decided 的 detail 里就有）。
                    self.broker
                        .report(&request, &context, decision)
                        .with_approval_id(approval_id.clone())
                };
                let approved = approval.is_approved();
                // approval.decided 也带同一个 approvalId（+ materialDigest），可与 requested 对账。
                let mut decided_detail = approval.to_json();
                if let JsonValue::Object(pairs) = &mut decided_detail {
                    if let Some(digest) = &material_digest {
                        pairs.push((
                            "materialDigest".to_string(),
                            JsonValue::String(digest.clone()),
                        ));
                    }
                }
                self.emit(
                    TraceEventKind::ApprovalDecided,
                    Some(&node.id),
                    capability_key.as_deref(),
                    decided_detail,
                );
                if approved {
                    self.finish_success(
                        node,
                        vec![("approved".to_string(), JsonValue::Bool(true))],
                        1,
                        started,
                    );
                    NodeStatus::Succeeded
                } else {
                    self.finish_node(
                        node,
                        NodeStatus::Failed,
                        "workflow.approval_denied",
                        "人工确认被拒绝".to_string(),
                        started,
                    )
                }
            }
            NodeKind::Capability {
                capability,
                binding_policy,
                ..
            } => self.invoke_capability(
                node,
                capability,
                binding_policy,
                &inputs,
                signature.as_ref(),
                started,
            ),
            NodeKind::Map {
                item_port,
                body_capability,
                body_signature,
                body_bindings,
                max_items,
                concurrency,
                ..
            } => {
                let over = inputs
                    .iter()
                    .find(|(name, _)| name == "over")
                    .map(|(_, value)| value.clone());
                let _ = concurrency;
                let _ = workflow;
                self.run_map(
                    node,
                    over,
                    item_port,
                    body_capability,
                    body_signature.as_ref(),
                    body_bindings,
                    *max_items,
                    started,
                )
            }
        }
    }

    fn invoke_capability(
        &mut self,
        node: &Node,
        capability: &CapabilityRef,
        binding_policy: &crate::ir::BindingPolicy,
        inputs: &[(String, JsonValue)],
        signature: Option<&NodeSignature>,
        started: u64,
    ) -> NodeStatus {
        let _ = binding_policy;
        let input_object = JsonValue::Object(inputs.to_vec());
        let attempts = node
            .retry
            .map(|policy| policy.max_attempts.max(1))
            .unwrap_or(1);
        let deadline = self.effective_deadline(node);
        if let Some(limit) = deadline {
            if self.now() >= limit {
                return self.finish_node(
                    node,
                    NodeStatus::DeadlineExceeded,
                    "workflow.node_deadline_exceeded",
                    format!("节点期限 {} 在调用前已到", limit),
                    started,
                );
            }
        }

        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            if let Some(record) = self.record_mut(&node.id) {
                record.attempts = attempt;
            }
            if self.cancel.is_cancelled() {
                return self.finish_node(
                    node,
                    NodeStatus::Cancelled,
                    "workflow.cancelled",
                    "调用前观察到取消请求".to_string(),
                    started,
                );
            }
            if self.budget.max_calls > 0 && self.usage.calls >= self.budget.max_calls {
                return self.finish_node(
                    node,
                    NodeStatus::BudgetExceeded,
                    "workflow.budget_exceeded",
                    format!("调用预算 {} 已用尽", self.budget.max_calls),
                    started,
                );
            }

            let outcome = {
                let context = InvokeContext {
                    run_id: &self.run_id,
                    trace_id: &self.trace_id,
                    node_id: &node.id,
                    actor: &self.actor,
                    cancel: &self.cancel,
                    deadline_ms: deadline,
                    now_ms: self.now(),
                    parent_invocation_id: None,
                    idempotency_key: None,
                };
                self.invoker.invoke_capability(
                    &context,
                    &capability.capability,
                    capability.major,
                    &input_object,
                )
            };

            match outcome {
                Ok(outcome) => {
                    self.usage.calls += 1 + outcome.usage.calls;
                    self.usage.bytes = self.usage.bytes.saturating_add(outcome.usage.bytes);
                    self.usage.tokens = self.usage.tokens.saturating_add(outcome.usage.tokens);
                    self.usage.cost_units = self
                        .usage
                        .cost_units
                        .saturating_add(outcome.usage.cost_units);
                    if self.budget.max_bytes > 0 && self.usage.bytes > self.budget.max_bytes {
                        return self.finish_node(
                            node,
                            NodeStatus::BudgetExceeded,
                            "workflow.budget_exceeded",
                            format!("字节预算 {} 已超", self.budget.max_bytes),
                            started,
                        );
                    }
                    if let Some(signature) = signature {
                        if let Err(message) = signature.response.check_value(&outcome.output) {
                            return self.finish_node(
                                node,
                                NodeStatus::Failed,
                                "workflow.output_type_mismatch",
                                format!("输出与契约 {} 不符：{}", capability.key(), message),
                                started,
                            );
                        }
                    }
                    let ports = ports_from_output(&outcome.output);
                    let overran = match deadline {
                        Some(limit) => self.now() > limit,
                        None => false,
                    };
                    self.finish_success(node, ports, attempt, started);
                    if let Some(record) = self.record_mut(&node.id) {
                        record.invocation_id = outcome.invocation_id.clone();
                        record.binding = outcome.binding.clone();
                        record.deadline_overran = overran;
                    }
                    if overran {
                        self.emit(
                            TraceEventKind::NodeDeadlineOverran,
                            Some(&node.id),
                            Some(&capability.capability),
                            Obj::new()
                                .opt_value("deadlineMs", deadline.map(num_u64))
                                .build(),
                        );
                    }
                    return NodeStatus::Succeeded;
                }
                Err(InvokeError::Cancelled) => {
                    self.usage.calls += 1;
                    self.emit(
                        TraceEventKind::NodeCancelled,
                        Some(&node.id),
                        Some(&capability.capability),
                        Obj::new().str("code", "workflow.cancelled").build(),
                    );
                    return self.finish_node(
                        node,
                        NodeStatus::Cancelled,
                        "workflow.cancelled",
                        "执行方确认取消".to_string(),
                        started,
                    );
                }
                Err(InvokeError::DeadlineExceeded) => {
                    self.usage.calls += 1;
                    return self.finish_node(
                        node,
                        NodeStatus::DeadlineExceeded,
                        "workflow.node_deadline_exceeded",
                        "执行方观察到期限已到".to_string(),
                        started,
                    );
                }
                Err(failure) => {
                    self.usage.calls += 1;
                    if failure.retryable() && attempt < attempts {
                        self.emit(
                            TraceEventKind::NodeRetried,
                            Some(&node.id),
                            Some(&capability.capability),
                            Obj::new()
                                .u32("attempt", attempt)
                                .str("code", failure.code().to_string())
                                .build(),
                        );
                        continue;
                    }
                    return self.finish_node(
                        node,
                        NodeStatus::Failed,
                        failure.code(),
                        failure.message().to_string(),
                        started,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_map(
        &mut self,
        node: &Node,
        over: Option<JsonValue>,
        item_port: &str,
        body_capability: &CapabilityRef,
        body_signature: Option<&NodeSignature>,
        body_bindings: &[PortBinding],
        max_items: u32,
        started: u64,
    ) -> NodeStatus {
        let items = match over {
            Some(JsonValue::Array(items)) => items,
            Some(other) => {
                return self.finish_node(
                    node,
                    NodeStatus::Failed,
                    "workflow.map_input_not_list",
                    format!("map 的 over 必须是数组，实际是 {}", other.type_name()),
                    started,
                )
            }
            None => {
                return self.finish_node(
                    node,
                    NodeStatus::Failed,
                    "workflow.map_input_missing",
                    "map 缺少 over 输入".to_string(),
                    started,
                )
            }
        };
        if items.len() as u64 > max_items as u64 {
            return self.finish_node(
                node,
                NodeStatus::Failed,
                "workflow.map_limit_exceeded",
                format!("列表长度 {} 超过 maxItems {}", items.len(), max_items),
                started,
            );
        }

        let deadline = self.effective_deadline(node);
        let mut results: Vec<JsonValue> = Vec::new();
        for (index, item) in items.iter().enumerate() {
            if self.cancel.is_cancelled() {
                return self.finish_node(
                    node,
                    NodeStatus::Cancelled,
                    "workflow.cancelled",
                    format!("第 {} 项之前观察到取消请求", index),
                    started,
                );
            }
            if let Some(limit) = deadline {
                if self.now() >= limit {
                    return self.finish_node(
                        node,
                        NodeStatus::DeadlineExceeded,
                        "workflow.node_deadline_exceeded",
                        format!("第 {} 项之前期限已到", index),
                        started,
                    );
                }
            }
            if self.budget.max_calls > 0 && self.usage.calls >= self.budget.max_calls {
                return self.finish_node(
                    node,
                    NodeStatus::BudgetExceeded,
                    "workflow.budget_exceeded",
                    format!("第 {} 项之前调用预算已用尽", index),
                    started,
                );
            }

            let mut input_pairs: Vec<(String, JsonValue)> =
                vec![(item_port.to_string(), item.clone())];
            let mut resolution_error: Option<String> = None;
            for binding in body_bindings.iter() {
                match self.resolve(&binding.source) {
                    Ok(value) => input_pairs.push((binding.port.clone(), value)),
                    Err(message) => {
                        resolution_error = Some(format!(
                            "第 {} 项的输入 {} 无法求值：{}",
                            index, binding.port, message
                        ));
                        break;
                    }
                }
            }
            if let Some(message) = resolution_error {
                return self.finish_node(
                    node,
                    NodeStatus::Failed,
                    "workflow.input_unresolved",
                    message,
                    started,
                );
            }

            let input_object = JsonValue::Object(input_pairs);
            let outcome = {
                let context = InvokeContext {
                    run_id: &self.run_id,
                    trace_id: &self.trace_id,
                    node_id: &node.id,
                    actor: &self.actor,
                    cancel: &self.cancel,
                    deadline_ms: deadline,
                    now_ms: self.now(),
                    parent_invocation_id: None,
                    idempotency_key: None,
                };
                self.invoker.invoke_capability(
                    &context,
                    &body_capability.capability,
                    body_capability.major,
                    &input_object,
                )
            };

            match outcome {
                Ok(outcome) => {
                    self.usage.calls += 1 + outcome.usage.calls;
                    self.usage.bytes = self.usage.bytes.saturating_add(outcome.usage.bytes);
                    self.usage.tokens = self.usage.tokens.saturating_add(outcome.usage.tokens);
                    self.usage.cost_units = self
                        .usage
                        .cost_units
                        .saturating_add(outcome.usage.cost_units);
                    if let Some(signature) = body_signature {
                        if let Err(message) = signature.response.check_value(&outcome.output) {
                            return self.finish_node(
                                node,
                                NodeStatus::Failed,
                                "workflow.output_type_mismatch",
                                format!("第 {} 项输出与契约不符：{}", index, message),
                                started,
                            );
                        }
                    }
                    results.push(outcome.output);
                }
                Err(InvokeError::Cancelled) => {
                    self.usage.calls += 1;
                    return self.finish_node(
                        node,
                        NodeStatus::Cancelled,
                        "workflow.cancelled",
                        format!("第 {} 项执行方确认取消", index),
                        started,
                    );
                }
                Err(InvokeError::DeadlineExceeded) => {
                    self.usage.calls += 1;
                    return self.finish_node(
                        node,
                        NodeStatus::DeadlineExceeded,
                        "workflow.node_deadline_exceeded",
                        format!("第 {} 项期限已到", index),
                        started,
                    );
                }
                Err(failure) => {
                    self.usage.calls += 1;
                    return self.finish_node(
                        node,
                        NodeStatus::Failed,
                        failure.code(),
                        format!("第 {} 项失败：{}", index, failure.message()),
                        started,
                    );
                }
            }
        }

        let count = results.len() as u64;
        self.finish_success(
            node,
            vec![
                ("items".to_string(), JsonValue::Array(results)),
                ("count".to_string(), num_u64(count)),
            ],
            1,
            started,
        );
        NodeStatus::Succeeded
    }
}

// ---------------------------------------------------------------------------
// 纯函数助手
// ---------------------------------------------------------------------------

fn request_port_type(signature: &NodeSignature, port: &str) -> Option<PortType> {
    if signature.request.is_record() {
        signature.request_port(port)
    } else if signature.request.is_unit() {
        None
    } else {
        Some(PortType::json())
    }
}

/// 能力输出展开成端口：对象按字段展开，非对象收敛到 value 端口（与 validate 一致）。
fn ports_from_output(value: &JsonValue) -> Vec<(String, JsonValue)> {
    match value.as_object() {
        Some(pairs) => pairs.clone(),
        None => vec![("value".to_string(), value.clone())],
    }
}

fn text_of(value: &JsonValue) -> String {
    match value.as_str() {
        Some(text) => text.to_string(),
        None => to_text(value),
    }
}

fn compare_values(
    op: CompareOp,
    left: &JsonValue,
    right: Option<&JsonValue>,
) -> Result<bool, String> {
    fn right_operand(op: CompareOp, right: Option<&JsonValue>) -> Result<JsonValue, String> {
        match right {
            Some(value) => Ok(value.clone()),
            None => Err(format!("谓词 {} 需要 right 操作数", op.as_str())),
        }
    }

    match op {
        CompareOp::Equals => Ok(left == &right_operand(op, right)?),
        CompareOp::NotEquals => Ok(!(left == &right_operand(op, right)?)),
        CompareOp::IsNull => Ok(left.is_null()),
        CompareOp::IsNotNull => Ok(!left.is_null()),
        CompareOp::GreaterThan => compare_numbers(left, &right_operand(op, right)?, true),
        CompareOp::LessThan => compare_numbers(left, &right_operand(op, right)?, false),
        CompareOp::Contains => contains(left, &right_operand(op, right)?),
        CompareOp::StartsWith => {
            let needle = right_operand(op, right)?;
            match (left.as_str(), needle.as_str()) {
                (Some(haystack), Some(prefix)) => Ok(haystack.starts_with(prefix)),
                _ => Err("starts_with 需要两个字符串".to_string()),
            }
        }
        CompareOp::IsEmpty => Ok(is_empty_value(left)),
        CompareOp::IsNotEmpty => Ok(!is_empty_value(left)),
        // is_provided 由引擎按"显式输入"求值，不进入通用比较路径。
        CompareOp::IsProvided => Err("is_provided 由引擎按显式输入求值".to_string()),
    }
}

fn compare_numbers(left: &JsonValue, right: &JsonValue, greater: bool) -> Result<bool, String> {
    let left_number = left
        .as_number()
        .and_then(|number| number.as_f64())
        .ok_or_else(|| "greater_than / less_than 需要数字".to_string())?;
    let right_number = right
        .as_number()
        .and_then(|number| number.as_f64())
        .ok_or_else(|| "greater_than / less_than 需要数字".to_string())?;
    Ok(if greater {
        left_number > right_number
    } else {
        left_number < right_number
    })
}

fn contains(left: &JsonValue, right: &JsonValue) -> Result<bool, String> {
    match left {
        JsonValue::String(text) => match right.as_str() {
            Some(needle) => Ok(text.contains(needle)),
            None => Err("contains 的 right 必须是字符串".to_string()),
        },
        JsonValue::Array(items) => Ok(items.iter().any(|item| item == right)),
        _ => Err("contains 只支持字符串或数组".to_string()),
    }
}

fn is_empty_value(value: &JsonValue) -> bool {
    match value {
        JsonValue::Null => true,
        JsonValue::String(text) => text.is_empty(),
        JsonValue::Array(items) => items.is_empty(),
        JsonValue::Object(pairs) => pairs.is_empty(),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// 审批卡材料：摘要而不是原文
// ---------------------------------------------------------------------------

/// 一张审批卡的材料的内部装配结果（对外的字段在 `ApprovalRequest` 上）。
struct ApprovalMaterial {
    gates: Vec<String>,
    inputs: Vec<ApprovalInputSummary>,
    resources: Vec<ApprovalResourceSummary>,
    digest: Option<String>,
}

fn describe_approval_source(source: &Source) -> String {
    match source {
        Source::Literal(_) => "literal".to_string(),
        Source::Input { name } => format!("input.{name}"),
        Source::Ref { node, port } => format!("{node}.{port}"),
        Source::Var { name } => format!("var.{name}"),
        Source::Template { .. } => "template".to_string(),
        Source::Default => "default".to_string(),
    }
}

/// 值的摘要：KCJ 规范化 JSON 的 sha256（`sha256:…`）；规范化失败时退回紧凑 JSON 的 sha256。
fn approval_value_digest(value: &JsonValue) -> String {
    match kitx_standard::kcj::canonicalize(value) {
        Ok(canonical) => kitx_standard::kcj::digest_canonical(&canonical),
        Err(_) => format!(
            "sha256:{}",
            kitx_standard::sha256::sha256_hex(to_text(value).as_bytes())
        ),
    }
}

/// 输入值的结构描述（**不复制原文**）。
fn summarize_approval_value(value: &JsonValue) -> (String, String) {
    match value {
        JsonValue::Null => ("null".to_string(), "null".to_string()),
        JsonValue::Bool(flag) => ("boolean".to_string(), format!("boolean · {flag}")),
        JsonValue::Number(_) => ("number".to_string(), "number".to_string()),
        JsonValue::String(text) => (
            "string".to_string(),
            format!("string · {} 字符", text.chars().count()),
        ),
        JsonValue::Array(items) => ("array".to_string(), format!("array · {} 项", items.len())),
        JsonValue::Object(pairs) => {
            if is_resource_ref(value) {
                ("resourceRef".to_string(), describe_resource_ref(value))
            } else {
                (
                    "object".to_string(),
                    format!(
                        "object · 字段 {}",
                        pairs
                            .iter()
                            .map(|(key, _)| key.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                )
            }
        }
    }
}

/// 粗判：像 ResourceRef 的对象（有 fileId 或 content digest）。
fn is_resource_ref(value: &JsonValue) -> bool {
    matches!(value, JsonValue::Object(_))
        && (value.lookup("fileId").is_some() || value.lookup("digest").is_some())
}

fn approval_text_field(value: &JsonValue, key: &str) -> Option<String> {
    match value.lookup(key) {
        Some(JsonValue::String(text)) => Some(text.clone()),
        Some(JsonValue::Number(number)) => Some(number.raw.clone()),
        _ => None,
    }
}

fn describe_resource_ref(value: &JsonValue) -> String {
    let mut parts: Vec<String> = vec!["resourceRef".to_string()];
    if let Some(media_type) = approval_text_field(value, "mediaType") {
        parts.push(media_type);
    }
    if let Some(size) = approval_text_field(value, "size") {
        parts.push(format!("{size} bytes"));
    }
    if let Some(revision) = approval_text_field(value, "revision") {
        parts.push(format!("revision {revision}"));
    }
    if let Some(digest) = approval_text_field(value, "digest") {
        parts.push(format!("digest {digest}"));
    }
    parts.join(" · ")
}

fn approval_resource_summary(
    value: &JsonValue,
    node: &str,
    port: &str,
) -> Option<ApprovalResourceSummary> {
    if !is_resource_ref(value) {
        return None;
    }
    Some(ApprovalResourceSummary {
        node: node.to_string(),
        port: port.to_string(),
        file_id: approval_text_field(value, "fileId"),
        media_type: approval_text_field(value, "mediaType"),
        size: approval_text_field(value, "size"),
        revision: approval_text_field(value, "revision"),
        digest: approval_text_field(value, "digest"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_predicates_cover_the_minimum_set() {
        let text = JsonValue::String("hello".to_string());
        assert_eq!(
            compare_values(
                CompareOp::Contains,
                &text,
                Some(&JsonValue::String("ell".to_string()))
            ),
            Ok(true)
        );
        assert_eq!(
            compare_values(
                CompareOp::StartsWith,
                &text,
                Some(&JsonValue::String("he".to_string()))
            ),
            Ok(true)
        );
        assert_eq!(compare_values(CompareOp::IsEmpty, &text, None), Ok(false));
        assert_eq!(
            compare_values(CompareOp::IsNull, &JsonValue::Null, None),
            Ok(true)
        );
        assert!(compare_values(CompareOp::Equals, &text, None).is_err());
    }

    #[test]
    fn ports_flatten_objects_and_collapse_scalars() {
        let object = JsonValue::Object(vec![(
            "os".to_string(),
            JsonValue::String("windows".to_string()),
        )]);
        assert_eq!(ports_from_output(&object).len(), 1);
        let scalar = JsonValue::String("x".to_string());
        let ports = ports_from_output(&scalar);
        assert_eq!(ports[0].0, "value");
    }
}
