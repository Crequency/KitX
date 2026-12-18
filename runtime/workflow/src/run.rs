//! 运行结果、每节点记录与 Trace 事件。
//!
//! 与 pandecta 06 §6、08 §7 对齐：运行记录必须能回答「谁发起了什么、锁定了什么、
//! 每个节点拿到的输入与输出是什么、失败了为什么」，Trace 能被 m4-trace-harness
//! 直接提取成 Workflow 草稿。

use kitx_standard::json::JsonValue;

use crate::ir::Source;
use crate::json_util::{num_u32, num_u64, string_array, Obj};
use crate::ports::{BindingSnapshot, Usage};
use crate::validate::{ValidationIssue, ValidationReport};

// ---------------------------------------------------------------------------
// 状态
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    /// 全部节点成功且输出齐全。
    Succeeded,
    /// 有节点按 onError=continue 失败，其余完成。
    PartialFailure,
    Failed,
    Cancelled,
    DeadlineExceeded,
    BudgetExceeded,
    /// 图没通过校验，未执行任何节点。
    Invalid,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Succeeded => "succeeded",
            RunStatus::PartialFailure => "partial_failure",
            RunStatus::Failed => "failed",
            RunStatus::Cancelled => "cancelled",
            RunStatus::DeadlineExceeded => "deadline_exceeded",
            RunStatus::BudgetExceeded => "budget_exceeded",
            RunStatus::Invalid => "invalid",
        }
    }

    pub fn is_success(self) -> bool {
        matches!(self, RunStatus::Succeeded)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeStatus {
    NotExecuted,
    Succeeded,
    Failed,
    /// 条件为假或上游未产出数据。
    Skipped,
    Cancelled,
    DeadlineExceeded,
    BudgetExceeded,
}

impl NodeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeStatus::NotExecuted => "not_executed",
            NodeStatus::Succeeded => "succeeded",
            NodeStatus::Failed => "failed",
            NodeStatus::Skipped => "skipped",
            NodeStatus::Cancelled => "cancelled",
            NodeStatus::DeadlineExceeded => "deadline_exceeded",
            NodeStatus::BudgetExceeded => "budget_exceeded",
        }
    }
}

impl Default for NodeStatus {
    fn default() -> Self {
        NodeStatus::NotExecuted
    }
}

// ---------------------------------------------------------------------------
// 错误
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunError {
    pub code: String,
    pub message: String,
    pub node_id: Option<String>,
}

impl RunError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        RunError {
            code: code.into(),
            message: message.into(),
            node_id: None,
        }
    }

    pub fn at_node(mut self, node_id: impl Into<String>) -> Self {
        self.node_id = Some(node_id.into());
        self
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("code", self.code.clone())
            .str("message", self.message.clone())
            .opt_str("nodeId", self.node_id.clone())
            .build()
    }
}

// ---------------------------------------------------------------------------
// Trace
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceEventKind {
    RunStarted,
    NodeStarted,
    NodeSucceeded,
    NodeFailed,
    NodeSkipped,
    NodeCancelled,
    NodeRetried,
    NodeDeadlineOverran,
    ApprovalRequested,
    ApprovalDecided,
    RunFinished,
}

impl TraceEventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TraceEventKind::RunStarted => "run.started",
            TraceEventKind::NodeStarted => "node.started",
            TraceEventKind::NodeSucceeded => "node.succeeded",
            TraceEventKind::NodeFailed => "node.failed",
            TraceEventKind::NodeSkipped => "node.skipped",
            TraceEventKind::NodeCancelled => "node.cancelled",
            TraceEventKind::NodeRetried => "node.retried",
            TraceEventKind::NodeDeadlineOverran => "node.deadline_overran",
            TraceEventKind::ApprovalRequested => "approval.requested",
            TraceEventKind::ApprovalDecided => "approval.decided",
            TraceEventKind::RunFinished => "run.finished",
        }
    }
}

/// 结构化 Trace 事件（m4-trace-harness 的输入）。
///
/// detail 里放**结构化事实**（capability、端口、耗时、错误码），不放整段自由文本；
/// 敏感输入的脱敏由生成方（Node 的审计层）负责，本 crate 只保证字段规范。
#[derive(Debug, Clone, PartialEq)]
pub struct TraceEvent {
    pub seq: u64,
    pub at_ms: u64,
    pub run_id: String,
    pub trace_id: String,
    pub kind: TraceEventKind,
    pub node_id: Option<String>,
    pub capability: Option<String>,
    pub detail: JsonValue,
}

impl TraceEvent {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .u64("seq", self.seq)
            .u64("atMs", self.at_ms)
            .str("runId", self.run_id.clone())
            .str("traceId", self.trace_id.clone())
            .str("kind", self.kind.as_str())
            .opt_str("nodeId", self.node_id.clone())
            .opt_str("capability", self.capability.clone())
            .value("detail", self.detail.clone())
            .build()
    }
}

// ---------------------------------------------------------------------------
// 每节点记录
// ---------------------------------------------------------------------------

/// 一个节点的运行记录：输入、输出、状态、绑定、耗时。
#[derive(Debug, Clone, PartialEq)]
pub struct NodeRunRecord {
    pub node_id: String,
    pub status: NodeStatus,
    pub attempts: u32,
    /// 实际喂给该节点的输入（端口名 → 值）。
    pub inputs: Vec<(String, JsonValue)>,
    /// 每个输入的**来源**（端口名 → Source）：upstream{node,port} / input{name} /
    /// constant / var / template。Trace→Workflow 提取靠它把「自由参数」与「常量」分开。
    pub sources: Vec<(String, Source)>,
    /// 该节点产出的端口值（端口名 → 值）。
    pub ports: Vec<(String, JsonValue)>,
    /// 产出的对象形态（端口聚合），便于上层直接展示与比对。
    pub output: Option<JsonValue>,
    pub error: Option<RunError>,
    pub invocation_id: Option<String>,
    pub binding: Option<BindingSnapshot>,
    pub started_at_ms: Option<u64>,
    pub ended_at_ms: Option<u64>,
    /// 结果已拿到但超过了节点期限：如实记录，不丢弃结果（pandecta/08 §3 的 Unknown 边界）。
    pub deadline_overran: bool,
    pub skipped_reason: Option<String>,
}

impl NodeRunRecord {
    pub fn new(node_id: impl Into<String>) -> Self {
        NodeRunRecord {
            node_id: node_id.into(),
            status: NodeStatus::NotExecuted,
            attempts: 0,
            inputs: Vec::new(),
            sources: Vec::new(),
            ports: Vec::new(),
            output: None,
            error: None,
            invocation_id: None,
            binding: None,
            started_at_ms: None,
            ended_at_ms: None,
            deadline_overran: false,
            skipped_reason: None,
        }
    }

    pub fn succeeded(&self) -> bool {
        self.status == NodeStatus::Succeeded
    }

    /// 某个输入从哪来（upstream / input / constant / var / template）。
    pub fn source_of(&self, port: &str) -> Option<&Source> {
        self.sources
            .iter()
            .find(|(name, _)| name == port)
            .map(|(_, source)| source)
    }

    pub fn duration_ms(&self) -> Option<u64> {
        match (self.started_at_ms, self.ended_at_ms) {
            (Some(start), Some(end)) => Some(end.saturating_sub(start)),
            _ => None,
        }
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("nodeId", self.node_id.clone())
            .str("status", self.status.as_str())
            .u32("attempts", self.attempts)
            .value("inputs", JsonValue::Object(self.inputs.clone()))
            .value(
                "sources",
                JsonValue::Array(
                    self.sources
                        .iter()
                        .map(|(name, source)| {
                            Obj::new()
                                .str("port", name.clone())
                                .value("source", source.to_json())
                                .build()
                        })
                        .collect(),
                ),
            )
            .value("ports", JsonValue::Object(self.ports.clone()))
            .opt_value("output", self.output.clone())
            .opt_value("error", self.error.as_ref().map(|e| e.to_json()))
            .opt_str("invocationId", self.invocation_id.clone())
            .opt_value("binding", self.binding.as_ref().map(|b| b.to_json()))
            .opt_value("startedAtMs", self.started_at_ms.map(num_u64))
            .opt_value("endedAtMs", self.ended_at_ms.map(num_u64))
            .bool("deadlineOverran", self.deadline_overran)
            .opt_str("skippedReason", self.skipped_reason.clone())
            .build()
    }
}

// ---------------------------------------------------------------------------
// 运行记录
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct RunRecord {
    pub run_id: String,
    pub trace_id: String,
    pub workflow_id: String,
    pub workflow_revision: u32,
    pub status: RunStatus,
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    /// 每个节点一条（含未执行节点），顺序与图中声明顺序一致。
    pub nodes: Vec<NodeRunRecord>,
    pub outputs: Vec<(String, JsonValue)>,
    pub usage: Usage,
    pub error: Option<RunError>,
    pub trace: Vec<TraceEvent>,
}

impl RunRecord {
    pub fn node(&self, node_id: &str) -> Option<&NodeRunRecord> {
        self.nodes.iter().find(|record| record.node_id == node_id)
    }

    pub fn output(&self, name: &str) -> Option<&JsonValue> {
        self.outputs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    pub fn duration_ms(&self) -> u64 {
        self.ended_at_ms.saturating_sub(self.started_at_ms)
    }

    pub fn to_json(&self) -> JsonValue {
        let mut outputs = Obj::new();
        for (name, value) in self.outputs.iter() {
            outputs = outputs.value(name, value.clone());
        }
        Obj::new()
            .str("runId", self.run_id.clone())
            .str("traceId", self.trace_id.clone())
            .str("workflowId", self.workflow_id.clone())
            .u32("workflowRevision", self.workflow_revision)
            .str("status", self.status.as_str())
            .u64("startedAtMs", self.started_at_ms)
            .u64("endedAtMs", self.ended_at_ms)
            .u64("durationMs", self.duration_ms())
            .value(
                "nodes",
                JsonValue::Array(self.nodes.iter().map(|record| record.to_json()).collect()),
            )
            .value("outputs", outputs.build())
            .value("usage", self.usage.to_json())
            .opt_value("error", self.error.as_ref().map(|e| e.to_json()))
            .value(
                "trace",
                JsonValue::Array(self.trace.iter().map(|event| event.to_json()).collect()),
            )
            .build()
    }
}

// ---------------------------------------------------------------------------
// 运行结果
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct RunResult {
    pub run_id: String,
    pub status: RunStatus,
    pub outputs: Vec<(String, JsonValue)>,
    pub record: RunRecord,
    /// 执行前（规范化之后）的校验报告，含权能/权限/资源需求清单。
    pub validation: ValidationReport,
    pub error: Option<RunError>,
}

impl RunResult {
    pub fn succeeded(&self) -> bool {
        self.status.is_success()
    }

    pub fn output(&self, name: &str) -> Option<&JsonValue> {
        self.outputs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    pub fn trace(&self) -> &[TraceEvent] {
        &self.record.trace
    }

    pub fn node(&self, node_id: &str) -> Option<&NodeRunRecord> {
        self.record.node(node_id)
    }

    pub fn validation_errors(&self) -> Vec<&ValidationIssue> {
        self.validation.errors()
    }

    /// 失败原因的可读摘要（成功时为空）。
    pub fn failure_summary(&self) -> Option<String> {
        self.error.as_ref().map(|error| match &error.node_id {
            Some(node_id) => format!("{}: {} ({})", error.code, error.message, node_id),
            None => format!("{}: {}", error.code, error.message),
        })
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("runId", self.run_id.clone())
            .str("status", self.status.as_str())
            .value("outputs", {
                let mut outputs = Obj::new();
                for (name, value) in self.outputs.iter() {
                    outputs = outputs.value(name, value.clone());
                }
                outputs.build()
            })
            .value("record", self.record.to_json())
            .value("validation", self.validation.to_json())
            .opt_value("error", self.error.as_ref().map(|e| e.to_json()))
            .build()
    }
}

/// 声明式 runId 生成器（不引入随机源）。同一毫秒内多次运行靠进程内序号区分。
pub(crate) fn next_run_id(now_ms: u64) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::SeqCst);
    format!("run-{}-{}", now_ms, sequence)
}

/// 把 (端口名, 值) 列表渲染成对象（Trace 与输出用）。
pub(crate) fn ports_to_object(ports: &[(String, JsonValue)]) -> JsonValue {
    JsonValue::Object(ports.to_vec())
}

/// 端口名列表（Trace 里记录「哪些端口被绑定」，不含值本身）。
pub(crate) fn port_names(ports: &[(String, JsonValue)]) -> JsonValue {
    let names: Vec<String> = ports.iter().map(|(name, _)| name.clone()).collect();
    string_array(&names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_record_reports_duration() {
        let mut record = NodeRunRecord::new("n1");
        assert_eq!(record.duration_ms(), None);
        record.started_at_ms = Some(1000);
        record.ended_at_ms = Some(1120);
        assert_eq!(record.duration_ms(), Some(120));
        assert!(!record.succeeded());
        record.status = NodeStatus::Succeeded;
        assert!(record.succeeded());
    }

    #[test]
    fn run_error_json_keeps_node_id() {
        let error = RunError::new("execution_failed", "boom").at_node("n2");
        let json = error.to_json();
        assert_eq!(
            json.lookup("code").and_then(|v| v.as_str()),
            Some("execution_failed")
        );
        assert_eq!(json.lookup("nodeId").and_then(|v| v.as_str()), Some("n2"));
    }

    #[test]
    fn run_ids_are_unique_within_the_same_millisecond() {
        let first = next_run_id(42);
        let second = next_run_id(42);
        assert_ne!(first, second);
        assert!(first.starts_with("run-42-"));
    }
}
