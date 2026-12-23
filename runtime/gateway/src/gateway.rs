//! ModelGateway：目录/路由 → 校验 → 调用 ModelBackend → 预算/超时/取消复核 → Trace。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::budget::Usage;
use crate::capability::{NoToolSchemas, ToolSchema, ToolSchemaSource};
use crate::catalog::{FirstRegisteredRouter, ModelCatalog, ModelRouter};
use crate::control::{CallControl, Clock, SystemClock};
use crate::error::{ErrorCode, GatewayError};
use crate::message::{FinishReason, ModelRequest, ToolChoice, ToolDefinition};
use crate::model::{ModelBinding, ModelTarget};
use crate::provider::ModelBackend;
use crate::response::{
    ModelOutput, ModelResponse, ModelStreamOutput, ModelStreamResponse, StreamEvent,
};
use crate::trace::{CallOutcome, ModelCallRecord, NoopTraceSink, TraceSink};

/// 分布式 AI Gateway 的门面（进程内编排；真实网络/模型由注入的 ModelBackend 实现）。
///
/// - 路由：ModelRef 显式定位；ModelRequirement 经注入的 ModelRouter（默认第一匹配）。
/// - 执行：读取目录绑定 → 校验请求 → 调 backend → 复核取消/期限/预算 → 写 Trace。
/// - 绑定快照在本次调用内固定，不静默换成其它模型/provider/设备。
pub struct ModelGateway {
    clock: Arc<dyn Clock>,
    catalog: ModelCatalog,
    router: Arc<dyn ModelRouter>,
    backends: HashMap<String, Arc<dyn ModelBackend>>,
    tool_schemas: Arc<dyn ToolSchemaSource>,
    trace_sink: Arc<dyn TraceSink>,
    next_call: AtomicU64,
}

impl ModelGateway {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            catalog: ModelCatalog::new(),
            router: Arc::new(FirstRegisteredRouter),
            backends: HashMap::new(),
            tool_schemas: Arc::new(NoToolSchemas),
            trace_sink: Arc::new(NoopTraceSink),
            next_call: AtomicU64::new(0),
        }
    }

    pub fn with_router(mut self, router: Arc<dyn ModelRouter>) -> Self {
        self.router = router;
        self
    }

    pub fn with_tool_schema_source(mut self, source: Arc<dyn ToolSchemaSource>) -> Self {
        self.tool_schemas = source;
        self
    }

    pub fn with_trace_sink(mut self, sink: Arc<dyn TraceSink>) -> Self {
        self.trace_sink = sink;
        self
    }

    pub fn catalog(&self) -> &ModelCatalog {
        &self.catalog
    }

    pub fn register_model(
        &mut self,
        descriptor: crate::model::ModelDescriptor,
    ) -> Result<(), GatewayError> {
        self.catalog.register(descriptor)
    }

    /// provider_id 必须非空且唯一；同一 provider 的多个模型共用一个 backend。
    pub fn register_backend(&mut self, backend: Arc<dyn ModelBackend>) -> Result<(), GatewayError> {
        let provider_id = backend.provider_id().to_string();
        if provider_id.trim().is_empty() {
            return Err(
                GatewayError::invalid_argument("backend provider_id must not be empty")
                    .with_reason("missing_provider_id"),
            );
        }
        if self.backends.contains_key(&provider_id) {
            return Err(GatewayError::invalid_argument(format!(
                "backend already registered for provider '{}'",
                provider_id
            ))
            .with_reason("duplicate_backend"));
        }
        self.backends.insert(provider_id, backend);
        Ok(())
    }

    /// capability-index 的 schema 查询入口（原样，含审计字段）。
    pub fn tool_schemas_for(&self, capability_ids: &[String]) -> Vec<ToolSchema> {
        self.tool_schemas.tool_schemas(capability_ids)
    }

    /// 把能力 id 投影成模型 visible 的 ToolDefinition 列表（顺序 = 入参顺序，未知跳过）。
    /// 用法：request.with_tools(gateway.tool_definitions_for(&capability_ids))。
    pub fn tool_definitions_for(&self, capability_ids: &[String]) -> Vec<ToolDefinition> {
        self.tool_schemas
            .tool_schemas(capability_ids)
            .iter()
            .map(ToolSchema::to_tool_definition)
            .collect()
    }

    fn next_call_id(&self) -> String {
        let sequence = self
            .next_call
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        format!("call-{}", sequence)
    }

    fn resolve_binding(&self, target: &ModelTarget) -> Result<ModelBinding, GatewayError> {
        match target {
            ModelTarget::Reference(reference) => self.catalog.resolve_reference(reference),
            ModelTarget::Requirement(requirement) => {
                self.router.route(requirement, self.catalog.models())
            }
        }
    }

    /// 一次模型调用（unary）。
    ///
    /// 错误优先级：调用前取消 > 调用前期限到期 > backend 执行 → 返回后取消 > 返回后超时 >
    /// 预算超限 > backend 自身错误。任何已解析绑定后的失败也会写一条 trace（含 duration/usage）。
    pub fn invoke(
        &self,
        request: &ModelRequest,
        control: &CallControl,
    ) -> Result<ModelResponse, GatewayError> {
        let binding = self.resolve_binding(&request.target)?;
        validate_before_dispatch(request, &binding)?;

        let call_id = self.next_call_id();
        let started_at_ms = self.clock.now_ms();
        let deadline_ms = control
            .timeout_ms
            .map(|timeout_ms| started_at_ms.saturating_add(timeout_ms));

        let mut observed_usage = Usage::default();
        let mut observed_finish: Option<FinishReason> = None;
        let mut observed_tool_names: Vec<String> = Vec::new();
        let mut success_output: Option<ModelOutput> = None;
        let mut error: Option<GatewayError> = None;

        if control.cancel.is_cancelled() {
            error = Some(cancelled_error());
        } else if deadline_ms.map_or(false, |deadline| started_at_ms >= deadline) {
            error = Some(timeout_error());
        } else {
            match self.backends.get(&binding.descriptor.provider_id) {
                None => {
                    error = Some(
                        GatewayError::new(
                            ErrorCode::CapabilityUnavailable,
                            format!(
                                "no backend is registered for provider '{}'",
                                binding.descriptor.provider_id
                            ),
                        )
                        .with_reason("backend_not_registered"),
                    );
                }
                Some(backend) => {
                    let dispatched = backend.invoke(request, &binding, control);
                    let now_ms = self.clock.now_ms();
                    match dispatched {
                        Ok(output) => {
                            observed_usage = output.usage.clone();
                            observed_finish = Some(output.finish_reason);
                            observed_tool_names = output
                                .tool_calls
                                .iter()
                                .map(|tool_call| tool_call.name.clone())
                                .collect();
                            if control.cancel.is_cancelled() {
                                error = Some(cancelled_error());
                            } else if deadline_ms.map_or(false, |deadline| now_ms > deadline) {
                                error = Some(timeout_error());
                            } else if let Err(budget_error) =
                                request.budget.check_usage(&output.usage)
                            {
                                error = Some(budget_error);
                            } else {
                                success_output = Some(output);
                            }
                        }
                        Err(dispatched_error) => {
                            error = Some(normalize_dispatch_error(
                                dispatched_error,
                                control,
                                deadline_ms,
                                now_ms,
                            ));
                        }
                    }
                }
            }
        }

        let duration_ms = self.clock.now_ms().saturating_sub(started_at_ms);
        let outcome = match &error {
            None => CallOutcome::Succeeded,
            Some(current) => CallOutcome::Failed {
                code: current.code(),
                reason: current.details().reason,
            },
        };
        let record = build_record(
            &call_id,
            &binding,
            control,
            started_at_ms,
            duration_ms,
            observed_usage.clone(),
            outcome,
            observed_finish,
            observed_tool_names,
            false,
        );
        self.trace_sink.record(&record);

        match success_output {
            Some(output) => Ok(ModelResponse {
                content: output.content,
                tool_calls: output.tool_calls,
                finish_reason: output.finish_reason,
                usage: output.usage,
                location_evidence: binding.location_evidence(Some(&call_id)),
                binding,
                call_id,
                duration_ms,
            }),
            None => Err(error.unwrap_or_else(|| {
                GatewayError::internal("model call produced neither a response nor an error")
            })),
        }
    }

    /// 可选流式调用（事件整批返回；本 crate 不实现异步通道）。
    /// 模型未声明 supports_streaming → invalid_argument / streaming_not_supported（不调 backend）。
    pub fn stream(
        &self,
        request: &ModelRequest,
        control: &CallControl,
    ) -> Result<ModelStreamResponse, GatewayError> {
        let binding = self.resolve_binding(&request.target)?;
        validate_before_dispatch(request, &binding)?;
        if !binding.descriptor.supports_streaming {
            return Err(GatewayError::invalid_argument(format!(
                "model '{}' does not declare streaming support",
                binding.descriptor.model_id
            ))
            .with_reason("streaming_not_supported"));
        }

        let call_id = self.next_call_id();
        let started_at_ms = self.clock.now_ms();
        let deadline_ms = control
            .timeout_ms
            .map(|timeout_ms| started_at_ms.saturating_add(timeout_ms));

        let mut observed_usage = Usage::default();
        let mut observed_finish: Option<FinishReason> = None;
        let mut observed_tool_names: Vec<String> = Vec::new();
        let mut success_output: Option<ModelStreamOutput> = None;
        let mut error: Option<GatewayError> = None;

        if control.cancel.is_cancelled() {
            error = Some(cancelled_error());
        } else if deadline_ms.map_or(false, |deadline| started_at_ms >= deadline) {
            error = Some(timeout_error());
        } else {
            match self.backends.get(&binding.descriptor.provider_id) {
                None => {
                    error = Some(
                        GatewayError::new(
                            ErrorCode::CapabilityUnavailable,
                            format!(
                                "no backend is registered for provider '{}'",
                                binding.descriptor.provider_id
                            ),
                        )
                        .with_reason("backend_not_registered"),
                    );
                }
                Some(backend) => {
                    let dispatched = backend.stream(request, &binding, control);
                    let now_ms = self.clock.now_ms();
                    match dispatched {
                        Ok(output) => {
                            observed_usage = output.usage.clone();
                            observed_finish = Some(output.finish_reason);
                            for event in &output.events {
                                if let StreamEvent::ToolCallDelta {
                                    name: Some(name), ..
                                } = event
                                {
                                    if !name.is_empty() && !observed_tool_names.contains(name) {
                                        observed_tool_names.push(name.clone());
                                    }
                                }
                            }
                            if control.cancel.is_cancelled() {
                                error = Some(cancelled_error());
                            } else if deadline_ms.map_or(false, |deadline| now_ms > deadline) {
                                error = Some(timeout_error());
                            } else if let Err(budget_error) =
                                request.budget.check_usage(&output.usage)
                            {
                                error = Some(budget_error);
                            } else {
                                success_output = Some(output);
                            }
                        }
                        Err(dispatched_error) => {
                            error = Some(normalize_dispatch_error(
                                dispatched_error,
                                control,
                                deadline_ms,
                                now_ms,
                            ));
                        }
                    }
                }
            }
        }

        let duration_ms = self.clock.now_ms().saturating_sub(started_at_ms);
        let outcome = match &error {
            None => CallOutcome::Succeeded,
            Some(current) => CallOutcome::Failed {
                code: current.code(),
                reason: current.details().reason,
            },
        };
        let record = build_record(
            &call_id,
            &binding,
            control,
            started_at_ms,
            duration_ms,
            observed_usage.clone(),
            outcome,
            observed_finish,
            observed_tool_names,
            true,
        );
        self.trace_sink.record(&record);

        match success_output {
            Some(output) => Ok(ModelStreamResponse {
                events: output.events,
                finish_reason: output.finish_reason,
                usage: output.usage,
                location_evidence: binding.location_evidence(Some(&call_id)),
                binding,
                call_id,
                duration_ms,
            }),
            None => Err(error.unwrap_or_else(|| {
                GatewayError::internal("model stream produced neither a response nor an error")
            })),
        }
    }
}

impl Default for ModelGateway {
    fn default() -> Self {
        Self::new(Arc::new(SystemClock))
    }
}

/// 调用前（不消耗 backend 调用）的请求校验。返回 invalid_argument + 稳定 reason。
fn validate_before_dispatch(
    request: &ModelRequest,
    binding: &ModelBinding,
) -> Result<(), GatewayError> {
    let descriptor = &binding.descriptor;

    if request.messages.is_empty() {
        return Err(GatewayError::invalid_argument(
            "model request must contain at least one message",
        )
        .with_reason("empty_messages"));
    }

    if !request.tools.is_empty() && !descriptor.supports_tools {
        return Err(GatewayError::invalid_argument(format!(
            "model '{}' does not declare tool calling support",
            descriptor.model_id
        ))
        .with_reason("tools_not_supported"));
    }

    if matches!(
        request.tool_choice,
        Some(ToolChoice::Required) | Some(ToolChoice::Named(_))
    ) && request.tools.is_empty()
    {
        return Err(GatewayError::invalid_argument(
            "tool_choice Required/Named needs at least one tool definition",
        )
        .with_reason("tool_choice_without_tools"));
    }

    for (index, tool) in request.tools.iter().enumerate() {
        if tool.name.trim().is_empty() {
            return Err(
                GatewayError::invalid_argument("tool definition name must not be empty")
                    .with_reason("empty_tool_name"),
            );
        }
        if tool.input_schema_json.trim().is_empty() {
            return Err(GatewayError::invalid_argument(format!(
                "tool '{}' has an empty input schema",
                tool.name
            ))
            .with_reason("empty_tool_schema"));
        }
        if request.tools[..index]
            .iter()
            .any(|earlier| earlier.name == tool.name)
        {
            return Err(GatewayError::invalid_argument(format!(
                "tool '{}' is defined more than once",
                tool.name
            ))
            .with_reason("duplicate_tool_name"));
        }
    }

    for message in &request.messages {
        for part in &message.content {
            let modality = part.modality();
            if !descriptor.input_modalities.contains(&modality) {
                return Err(GatewayError::invalid_argument(format!(
                    "model '{}' does not accept {} input",
                    descriptor.model_id,
                    modality.as_str()
                ))
                .with_reason("input_modality_not_supported"));
            }
        }
    }

    if let Some(pinned_version) = &request.prompt_template_version {
        if pinned_version != &descriptor.prompt_template_version {
            return Err(GatewayError::invalid_argument(format!(
                "request pins prompt template version '{}' but model '{}' is bound to '{}'",
                pinned_version, descriptor.model_id, descriptor.prompt_template_version
            ))
            .with_reason("prompt_template_version_mismatch"));
        }
    }

    if let Some(estimated_prompt_tokens) = request.estimated_prompt_tokens {
        let reserved_output = request.max_output_tokens.unwrap_or(0);
        let needed = (estimated_prompt_tokens as u64).saturating_add(reserved_output as u64);
        if needed > descriptor.context_window as u64 {
            return Err(GatewayError::invalid_argument(format!(
                "estimated prompt {} + max_output_tokens {} exceeds context_window {}",
                estimated_prompt_tokens, reserved_output, descriptor.context_window
            ))
            .with_reason("context_window_exceeded"));
        }
    }

    Ok(())
}

/// 把 backend 抛出的错误收敛：调用方已取消/已过 deadline 时以网关语义为准；
/// 已是 Cancelled/TimedOut 的原样保留；其它错误原样透传（transport.* 保持 retryable）。
fn normalize_dispatch_error(
    error: GatewayError,
    control: &CallControl,
    deadline_ms: Option<u64>,
    now_ms: u64,
) -> GatewayError {
    if matches!(error.code(), ErrorCode::Cancelled | ErrorCode::TimedOut) {
        return error;
    }
    if control.cancel.is_cancelled() {
        return cancelled_error();
    }
    if deadline_ms.map_or(false, |deadline| now_ms > deadline) {
        return timeout_error();
    }
    error
}

fn cancelled_error() -> GatewayError {
    GatewayError::new(ErrorCode::Cancelled, "model call was cancelled")
        .with_reason("call_cancelled")
}

fn timeout_error() -> GatewayError {
    GatewayError::new(ErrorCode::TimedOut, "model call exceeded its deadline")
        .with_reason("deadline_exceeded")
}

#[allow(clippy::too_many_arguments)]
fn build_record(
    call_id: &str,
    binding: &ModelBinding,
    control: &CallControl,
    started_at_ms: u64,
    duration_ms: u64,
    usage: Usage,
    outcome: CallOutcome,
    finish_reason: Option<FinishReason>,
    tool_calls: Vec<String>,
    streamed: bool,
) -> ModelCallRecord {
    let descriptor = &binding.descriptor;
    ModelCallRecord {
        call_id: call_id.to_string(),
        trace_id: control.trace_id.clone(),
        request_id: control.request_id.clone(),
        model_id: descriptor.model_id.clone(),
        provider_id: descriptor.provider_id.clone(),
        locality: descriptor.locality,
        device_id: descriptor.device_id.clone(),
        gateway_id: descriptor.gateway_id.clone(),
        context_window: descriptor.context_window,
        prompt_template_id: descriptor.prompt_template_id.clone(),
        prompt_template_version: descriptor.prompt_template_version.clone(),
        started_at_ms,
        duration_ms,
        usage,
        outcome,
        finish_reason,
        tool_calls,
        streamed,
    }
}
