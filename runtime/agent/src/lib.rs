//! KitX Agent Runtime（M4）：AI 原生运行时中「目标 → 计划 → 工具调用 → 观察 → 继续/完成」的最小状态机。
//!
//! 设计依据：
//! - `06-ai-native-runtime.md` §3/§4/§6：能力索引驱动的动态工具发现、AutonomyLevel 三档、
//!   结构化 Trace → Workflow 草稿；
//! - `capability-and-workflow.md` §4：AI 是 Workflow 作者，不能虚构能力，能力缺口要显式报告；
//! - `08-kernel-execution-roadmap.md` §7：Agent 只做语义理解与候选计划，类型检查/绑定/权限/
//!   预算/持久化归 Node；审批三档是 Forbidden / Ask / ModelDecides。
//!
//! 分层边界（本 crate 只做 Agent 自己该做的部分）：
//! - **不做**权限判定、Grant 签发、绑定解析、Provider 安装、资源传输：这些分别由
//!   `kitx-kernel` / `kitx-governance` / Node 完成，本 crate 只通过 trait 请求它们。
//! - **不做**模型 HTTP 调用：`ModelClient` 由 `runtime/gateway`（模型网关）适配；
//! - **不做**能力检索算法：`CapabilityIndex` 由 `runtime/capability-index` 适配；
//! - **不做** Trace 持久化与 Workflow 提取：`TraceSink` 交给 `runtime/harness`。
//!
//! 关键不变量：
//! 1. Agent 永远不能给自己发 Grant：`GrantRequest` 没有 issuer 字段，签发只能由宿主完成；
//!    Grant 动作无条件逐次审批，宿主只接受 Runtime 构造的不可伪造 `GrantApproval` 凭证；
//! 2. 三类状态必须分开：Permission/Grant（有没有资格，Node 判定）、AutonomyLevel（要不要问人，
//!    本 crate 判定）、系统底线（签名/吊销/平台兼容，`BaselineGuard` 判定）；
//! 3. 模型不输出私有思维链：`ModelDecision` 是结构化决定 + 可展示的理由（`reason`）；
//! 4. 能力缺口不假装成功：索引无该契约时生成 `CapabilityGap`，由模型显式申请安装或换路；
//! 5. 取消是请求、预算与期限在每一步检查；达到上限给出明确终态，不静默截断。
#![forbid(unsafe_code)]

mod approval;
mod autonomy;
mod baseline;
mod budget;
mod capability;
mod error;
mod goal;
mod host;
mod json;
mod model;
mod observability;
mod runtime;
mod state;
mod trace;

pub use approval::{
    ActionKey, ActionRequest, ApprovalMemory, ApprovalRequest, ApprovalResolution, ApprovalScope,
    GrantApproval, PendingQuestion,
};
pub use autonomy::{
    ActionClass, AutonomyAdvice, AutonomyJudgment, AutonomyLevel, AutonomyPolicy, PolicySource,
    PolicyVerdict,
};
pub use baseline::{
    evaluate_baseline, host_arch_for_manifest, host_os_for_manifest, provider_base_id,
    BaselineCheck, BaselineFactSource, BaselineFacts, BaselineReport, EvaluatedBaselineGuard,
    PermissionFacts, PlatformFacts, ProviderOrigin, RevocationFacts, SignatureFacts,
};
pub use budget::{BudgetSnapshot, LimitKind, RunBudget, RunLimits};
pub use capability::{
    CapabilityCard, CapabilityGap, CapabilityIndex, CapabilityQuery, CapabilityRef,
    CapabilitySchema, GrantOutcome, GrantRequest, InstallOutcome, InstallRequest, ToolBinding,
    ToolCall, ToolFailure, ToolInvoker, ToolOutcome, ToolStatus,
};
pub use error::{AgentError, AgentErrorCode, AgentResult};
pub use goal::Goal;
pub use host::{BaselineGuard, HostBridge};
/// 共享 JSONL sink（gateway 定义）的便捷再导出，供 Node/CLI 直接调用。
pub use kitx_model_gateway::observability::JsonlTraceEnvelopeSink;
pub use model::{
    AutonomyRequest, LocationEvidence, LocationEvidenceSource, ModelClient, ModelDecision,
    ModelLocality, ModelLocation, ModelPurpose, ModelRequest, ModelRequirement, ModelTurn,
    ModelUsage, TranscriptEntry,
};
pub use observability::{
    agent_trace_envelopes_document, emit_trace_log_envelopes, sanitized_trace_json,
    trace_event_envelope, trace_event_envelope_with, trace_log_envelope, trace_log_envelope_with,
    trace_log_envelopes, trace_log_envelopes_with, write_trace_log_jsonl, SanitizedTraceSink,
    AGENT_TRACE_ENVELOPE_KIND,
};
pub use runtime::{
    is_valid_trace_id, AgentRunResult, AgentRuntime, AgentRuntimeConfig, BlockedOutcome,
    CancelToken, Clock, RunOutcome, RunStateSummary, RunStatus, SystemClock,
};
pub use state::{AgentPhase, AgentStateMachine};
pub use trace::{TraceEvent, TraceEventKind, TraceLog, TraceSink};

/// 本 crate 对应的 M4 模块版本。
pub const AGENT_RUNTIME_VERSION: &str = "0.1.0-m4";
