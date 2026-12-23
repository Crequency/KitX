//! KitX M4｜分布式 AI Gateway 抽象（06 §2）。
//!
//! 负责：模型目录与路由（ModelRequirement / ModelRef）、模型/提供者/设备位置绑定、
//! 请求与响应、消息与 function calling、usage 与预算、超时/取消、统一错误、调用 Trace。
//!
//! 不负责：加载模型、供应商凭据管理、真实计费/额度持久化、异步流式调度、
//! prompt 渲染与 tokenizer。所有执行面都经 ModelBackend trait 抽象；随包有
//! DeterministicMockBackend（默认测试夹具）与 AI-G1 的 OpenAiCompatBackend
//! （显式构造、只允许 loopback HTTP、默认不注册）。
//!
//! 本轮只落盘设计与代码，未编译、未运行测试。

#![forbid(unsafe_code)]

mod budget;
mod capability;
mod catalog;
mod control;
mod error;
mod gateway;
mod http_transport;
mod message;
mod model;
pub mod observability;
mod openai_compat;
mod provider;
mod response;
mod trace;

pub use budget::{Budget, Usage};
pub use capability::{NoToolSchemas, StaticToolSchemaSource, ToolSchema, ToolSchemaSource};
pub use catalog::{FirstRegisteredRouter, ModelCatalog, ModelRouter};
pub use control::{CallControl, CancelToken, Clock, ManualClock, SystemClock};
pub use error::{ErrorCode, ErrorDetails, ErrorLimit, GatewayError};
pub use gateway::ModelGateway;
pub use http_transport::{
    validate_loopback_base_url, HttpRequest, HttpResponse, HttpTransport, LoopbackHttpTransport,
    DEFAULT_HTTP_TIMEOUT_MS, MAX_HTTP_RESPONSE_BYTES,
};
pub use message::{
    ContentPart, FinishReason, Message, ModelRequest, Role, ToolCall, ToolChoice, ToolDefinition,
};
pub use model::{
    BindingSource, LocationEvidence, LocationEvidenceSource, Modality, ModelBinding,
    ModelDescriptor, ModelLocality, ModelRef, ModelRequirement, ModelTarget, PrivacyClass,
};
pub use observability::{
    append_trace_envelopes_jsonl, model_call_envelope, model_call_envelope_with,
    InMemoryTraceEnvelopeSink, JsonlTraceEnvelopeSink, RedactionFailure, RedactionReport,
    SanitizedModelTraceSink, TraceEnvelope, TraceEnvelopeSink, TraceRedactionPolicy, TraceRedactor,
    TraceSinkError, DEFAULT_REDACTION_POLICY_ID, DEFAULT_SENSITIVE_FRAGMENTS, REDACTED,
    TRACE_SCHEMA_ID, TRACE_SCHEMA_VERSION,
};
pub use openai_compat::{OpenAiCompatBackend, OpenAiCompatConfig};
pub use provider::{DeterministicMockBackend, ModelBackend, ScriptedBackend};
pub use response::{
    aggregate_stream_events, ModelOutput, ModelResponse, ModelStreamOutput, ModelStreamResponse,
    StreamEvent,
};
pub use trace::{CallOutcome, InMemoryTraceSink, ModelCallRecord, NoopTraceSink, TraceSink};

/// 本文档约定形状的协议版本（不是 wire 标准；M1 Invocation 协议仍是 \`protocol=1\`）。
pub const GATEWAY_PROTOCOL_VERSION: u32 = 1;
