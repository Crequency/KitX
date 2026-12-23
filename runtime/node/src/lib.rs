//! KitX Node（M2/M3）：无头、无 UI 的本地 Node 外壳 + M3 网络监听入口 / Account Resolver。
//!
//! 分层（M2 起）：
//! - `kitx-kernel`：能力目录/路由、Invocation 状态机、错误模型（`runtime/kernel`）；
//! - `kitx-node`（本 crate）：生命周期、并发线程、requestId→invocationId 映射、
//!   期限看门狗、取消、关闭，以及 stdio NDJSON 本地 IPC（协议 1）；
//! - `clients/cli`：组合根（Kernel + provider runtime + governance + packages）与 CLI。
//!
//! Node 自己不做业务判断、不直接认识任何 Provider 或 UI；Provider 通过 `kitx_kernel::Provider`
//! 注册进 Kernel，由组合根负责。

#![forbid(unsafe_code)]

pub mod account;
pub mod agent;
pub mod agent_run;
pub mod approval;
pub mod approvals;
pub mod confirmation;
pub mod console_api;
pub mod convert;
pub mod lap;
pub mod listener;
pub mod node;
pub mod operator_grant;
pub mod package;
pub mod protocol;
pub mod server;
pub mod session_bridge;
pub mod time;
pub mod toolcall_bridge;
pub mod ulid;
pub mod wire;
pub mod workflow;
pub mod workflow_run;

pub use account::{AccountResolver, ReplicaAccountResolver};
pub use lap::{LapStore, LAP_STATE_FILE, LAP_STATUS_SCHEMA};
pub use listener::{ListenerConfig, ListenerError, ListenerReport, ListenerSnapshot, NodeListener};
pub use node::{
    CancelOutcome, Node, NodeBuilder, NodeConfig, NodeError, NodeState, PendingInvocation,
    ShutdownReport,
};
pub use package::{NoPackageHost, PackageHost};
pub use session_bridge::{
    agent_event_kind_to_session_kind, load_session_context_window, record_agent_run_to_session,
    trace_event_to_new_entry, AgentRunSessionReport, AgentSessionRecorder, SESSION_EVENT_SCHEMA,
};
pub use toolcall_bridge::{
    build_gateway_messages, decode_tool_name, encode_tool_name, enforce_gateway_context_budget,
    evaluate_tool_failure, format_tool_observation, gateway_context_chars,
    isolated_tool_to_gateway_schema, isolated_tools_to_gateway_definitions,
    isolated_tools_to_gateway_schemas, BridgedToolCall, NativeToolCallGatewayModel,
    RetryDisposition, SanitizedObservation, SanitizedToolFailure, ToolCallBatch, ToolRetryPolicy,
};

/// 本地 IPC 协议版本（与 `standard/spec/10-versioning.md` 的 protocol 一致）。
pub const PROTOCOL_VERSION: u64 = wire::PROTOCOL_VERSION;
/// 本实现所实施的标准版本。
pub const STANDARD_VERSION: &str = wire::STANDARD_VERSION;
