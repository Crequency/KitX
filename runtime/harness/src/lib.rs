#![forbid(unsafe_code)]
//! KitX M4 最小 Harness（自动化技术预览）。
//!
//! 本 crate 只做两件事，且都能独立验证：
//! 1. **Trace → WorkflowDraft**：从真实执行轨迹里提炼可复用工作流草稿
//!    （capability 调用、参数绑定、设备目标 → 输入/连线/常量；敏感与非确定性步骤显式标注；路径与个人数据脱敏），
//!    用户确认后才提升为 Workflow（[`draft::WorkflowDraft::confirm`]）。
//! 2. **最小 Harness**：把 Agent 规划、能力索引、绑定解析、模型网关、安装器、Grant、审批、执行器、
//!    会话与 Trace 用 trait 串起来，跑通 roadmap M4 的验收句
//!    「把手机最新照片用电脑本地模型处理成水彩画，设为电脑壁纸」，并换一张照片重复运行。
//!
//! 边界（重要）：
//! - 本轮是**接口 + 内存假实现**，没有接 `kitx-kernel` / Provider Runtime / AI Gateway；
//!   trait 是给真实模块接线用的缝，映射表见 `README.md` §7。
//! - 没有真实密码学：资源摘要用 FNV-1a 64 位模拟（`value::DIGEST_SCHEME`），包签名只是一个字符串。
//! - 所有实现都是单线程 + `RefCell`，不是线程安全的；真实实现必须自己保证并发。
//! - 用户确认（P1-5）不再有 `user_confirmed: bool`：`WorkflowDraft::confirm` 必须拿到宿主
//!   权威校验过的一次性凭证（[`ConfirmationAuthority`]），并把批准事实绑进 `Workflow.approval`；
//!   生产权威实现是 Node 适配器 → `kitx-agent-session` 的可审计确认（见 README §6.8）。
//! - 本 crate 依赖 `kitx-workflow`（导出/对拍用 Type 与引擎 IR）与 `kitx-model-gateway`（第三波：统一 Trace 信封/默认脱敏），是根 workspace 成员。
//!
//! 入口：`scenario::run_acceptance_demo()`（演示程序 `cargo run --bin kitx-harness-demo`）。

pub mod autonomy;
pub mod capability;
pub mod draft;
pub mod export;
pub mod fakes;
pub mod harness;
pub mod import;
pub mod json;
pub mod model;
pub mod observability;
pub mod scenario;
pub mod trace;
pub mod traits;
pub mod value;
pub mod workflow;

pub use autonomy::{
    ActionClass, ActionFacts, ApprovalDecision, ApprovalRequest, ApprovalScope, AutonomyLevel,
    AutonomyPolicySet,
};
pub use capability::{
    BindingInfo, BindingPolicy, CapabilityCard, CapabilityTraits, Device, DeviceRole, PinSpec,
    Requirement, Resolution,
};
pub use draft::{
    ConfirmRequest, ConfirmedApproval, Diagnostic, DraftError, ExtractionOptions, NodeGuard,
    NodeRole, ReviewKind, Selector, Sensitivity, WorkflowDraft, WorkflowInput, DRAFT_CONFIRM_SCOPE,
};
pub use export::{export_graph, ExportError};
pub use harness::{Agent, Harness, Intent, KeywordAgent, Plan, PlanExecution};
pub use import::{
    card_from_engine_signature, import_agent_trace_json, import_agent_trace_jsonl, import_run_json,
    import_run_result, import_trace_jsonl, index_for_trace, index_for_workflow,
    CatalogCapabilityIndex, ImportError, ImportOptions, ImportReport, ImportedRun,
    AGENT_TRACE_ENVELOPE_KIND,
};
pub use model::{ModelLocation, ModelPlacement};
pub use observability::{
    emit_trace_envelope, emit_trace_envelopes, sanitized_harness_trace_json, span_envelope,
    trace_envelope, trace_span_envelopes, HARNESS_SPAN_ENVELOPE_KIND_PREFIX,
    HARNESS_TRACE_ENVELOPE_KIND,
};
pub use scenario::{run_acceptance, run_acceptance_demo, AcceptanceReport, Check};
pub use trace::{Origin, Span, SpanKind, SpanStatus, Trace};
pub use traits::{
    confirm_reason, ApprovalClaims, ConfirmationAuthority, ConfirmationCredential,
    ConfirmationRejection,
};
pub use value::{ResourceRef, Value};
pub use workflow::{
    RunContext, RunError, RunInputs, RunOutcome, Workflow, WorkflowInstance, WorkflowNode,
};

/// 本 crate 在 roadmap 中的位置。
pub const MILESTONE: &str = "M4 Intelligence · Trace→Workflow + 最小 Harness";
