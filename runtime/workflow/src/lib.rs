//! KitX M4 · Workflow IR 与执行引擎（自动化技术预览）
//!
//! 设计依据（pandecta）：
//! - capability-and-workflow.md 「3.1 图模型」：节点是能力实例或少量内建控制节点，
//!   连线是「输出字段 → 输入字段」的类型化数据流，编译期按契约 schema 检查类型，
//!   不做隐式转换；Workflow IR 是唯一真相，蓝图与 AI 都只是它的创作入口。
//! - 06-ai-native-runtime.md 「6 从对话轨迹到可复用 Workflow」：Trace 只能生成**草稿**，
//!   用户预览、试运行、确认之后才保存；自动生成不得绕过权限确认。
//! - 08-kernel-execution-roadmap.md 「7 AI：规划、执行与经验沉淀」：Node 侧完成类型检查、
//!   绑定、权限复核、预算与记录；运行时记录 Trace，经验沉淀为 IR 草稿。
//!
//! 三个入口：
//! - 图与校验：Workflow / Node / Source / PortType / validate
//! - 执行：Engine（注入 CapabilityInvoker + CapabilityCatalog + ApprovalBroker + Clock）
//! - 草稿：WorkflowDraft（Trace/Agent 提取的候选图，确认后才 accept）
//!
//! 边界（这些不做，交给别的模块）：
//! - 不拥有线程、定时器与传输：引擎是确定性串行执行器，墙钟超时由 invoker 协作实现。
//! - 不复制授权：权限由 Kernel/governance 判定，这里只汇总「需要什么」。
//! - 不实现能力检索：能力目录由 CapabilityCatalog 注入（见 m4-capability-index）。
//! - 不做自由文本 Planner：图内不允许环，循环只有 map，临场判断请用显式 agent 节点。

#![forbid(unsafe_code)]

mod codec;
mod draft;
mod engine;
mod error;
mod ir;
mod json_util;
pub mod observability;
mod ports;
mod run;
mod text;
mod types;
mod validate;

#[cfg(feature = "kernel-adapter")]
pub mod kernel_adapter;

pub use draft::{DraftOrigin, WorkflowDraft};
pub use engine::{Engine, RunOptions};
pub use error::IrError;
pub use ir::{
    BindingDecl, BindingPolicy, CapabilityRef, CompareOp, Edge, InputDecl, Node, NodeKind,
    NodeSignature, OnError, OutputDecl, PortBinding, Provenance, RetryPolicy, RunPolicy, Source,
    VariableDecl, Workflow, DEP_PORT, MAX_EDGES, MAX_NODES, MAX_NODE_ID, WHEN_PORT,
    WORKFLOW_SCHEMA,
};
pub use observability::{
    emit_run_result_envelope, emit_run_result_envelopes, run_record_envelope,
    run_record_trace_envelopes, run_result_envelope, run_result_trace_envelopes,
    sanitized_run_record_json, sanitized_run_result_json, sanitized_workflow_trace_json,
    trace_event_envelope, trace_event_envelope_with, WORKFLOW_RECORD_ENVELOPE_KIND,
    WORKFLOW_RUN_ENVELOPE_KIND,
};
pub use ports::{
    approval_id_for, ActorRef, ApprovalBroker, ApprovalDecision, ApprovalInputSummary,
    ApprovalReport, ApprovalRequest, ApprovalResourceSummary, BindingSnapshot, Budget, CancelToken,
    CapabilityCatalog, CapabilityInvoker, CapabilitySignature, Clock, DenyAllBroker, InvokeContext,
    InvokeError, InvokeOutcome, ModelSnapshot, StaticCatalog, SystemClock, Usage,
};

/// 无条件批准者：仅测试/演示用，默认构建里不存在（feature `test-support` 或 crate 内测试）。
#[cfg(any(test, feature = "test-support"))]
pub use ports::AllowAllBroker;
pub use run::{
    NodeRunRecord, NodeStatus, RunError, RunRecord, RunResult, RunStatus, TraceEvent,
    TraceEventKind,
};
pub use types::{assignable, PortType, RecordField, PRIMITIVES};
pub use validate::{
    describe_requirements, validate, Requirements, Severity, ValidationIssue, ValidationReport,
};

/// M1 标准参考实现（JSON、KTM 类型校验、KCJ 摘要）。
pub use kitx_standard;
pub use kitx_standard::json::JsonValue;

/// 本 crate 实施的标准版本。
pub const STANDARD_VERSION: &str = kitx_standard::STANDARD_VERSION;

/// Workflow IR 版本别名。
pub const WORKFLOW_IR_VERSION: &str = WORKFLOW_SCHEMA;
