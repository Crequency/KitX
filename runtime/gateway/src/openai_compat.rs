//! OpenAI-compatible Chat Completions ModelBackend（AI-G1；AI-G3 增加 SSE 整批聚合）。
//!
//! 只支持 **loopback HTTP**、Local descriptor、文本内容；不接 Remote/Cloud、不接 image。
//! 支持 `stream=true` 的 SSE **整批聚合**（不回调增量）；默认 \`ModelBackend\` 仍是
//! \`DeterministicMockBackend\`，本实现只在显式构造时启用。
//!
//! 请求映射：messages（system/user/assistant/tool）、tools、tool_choice、max_tokens、
//! 可选 response_format=json_object。响应映射：content 文本、tool_calls、usage、finish_reason。
//! 错误不回显 token、请求正文、响应正文。

use std::fmt;
use std::sync::Arc;

use kitx_standard::json::{parse_json, JsonValue, Number};

use crate::budget::Usage;
use crate::control::CallControl;
use crate::error::{ErrorCode, GatewayError};
use crate::http_transport::{
    validate_loopback_base_url, HttpRequest, HttpTransport, LoopbackHttpTransport,
    DEFAULT_HTTP_TIMEOUT_MS,
};
use crate::message::{
    ContentPart, FinishReason, Message, ModelRequest, Role, ToolCall, ToolChoice, ToolDefinition,
};
use crate::model::{ModelBinding, ModelLocality};
use crate::provider::ModelBackend;
use crate::response::{ModelOutput, ModelStreamOutput, StreamEvent};

/// 只给 loopback OpenAI-compatible 后端用的配置。
#[derive(Clone)]
pub struct OpenAiCompatConfig {
    base_url: String,
    model_id: String,
    api_key: Option<String>,
    api_key_env: Option<String>,
    timeout_ms: u64,
    response_format_json: bool,
}

impl fmt::Debug for OpenAiCompatConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiCompatConfig")
            .field("base_url", &self.base_url)
            .field("model_id", &self.model_id)
            .field(
                "api_key",
                &if self.api_key.is_some() {
                    "<redacted>"
                } else {
                    "<none>"
                },
            )
            .field("api_key_env", &self.api_key_env)
            .field("timeout_ms", &self.timeout_ms)
            .field("response_format_json", &self.response_format_json)
            .finish()
    }
}

impl OpenAiCompatConfig {
    pub fn new(base_url: impl Into<String>, model_id: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            model_id: model_id.into(),
            api_key: None,
            api_key_env: Some("KITX_OPENAI_API_KEY".to_string()),
            timeout_ms: DEFAULT_HTTP_TIMEOUT_MS,
            response_format_json: false,
        }
    }

    /// 可选：宿主 secret store 直接注入。优先于 env；Debug 始终脱敏。
    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        let value = api_key.into();
        self.api_key = if value.trim().is_empty() {
            None
        } else {
            Some(value)
        };
        self
    }

    /// 默认 KITX_OPENAI_API_KEY；传空字符串可关闭 env 读取。
    pub fn with_api_key_env(mut self, name: impl Into<String>) -> Self {
        let value = name.into();
        self.api_key_env = if value.trim().is_empty() {
            None
        } else {
            Some(value)
        };
        self
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms.max(1);
        self
    }

    /// Agent 的 JSON 决定协议可能需要 assistant 输出 JSON；默认关闭。
    pub fn with_response_format_json(mut self, enabled: bool) -> Self {
        self.response_format_json = enabled;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }

    pub fn response_format_json(&self) -> bool {
        self.response_format_json
    }

    fn resolve_api_key(&self) -> Option<String> {
        if let Some(value) = &self.api_key {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        let name = self.api_key_env.as_ref()?;
        let value = std::env::var(name.as_str()).ok()?;
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

/// OpenAI-compatible Chat Completions backend；一个实例固定一个 model。
pub struct OpenAiCompatBackend {
    provider_id: String,
    config: OpenAiCompatConfig,
    transport: Arc<dyn HttpTransport>,
}

impl fmt::Debug for OpenAiCompatBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiCompatBackend")
            .field("provider_id", &self.provider_id)
            .field("config", &self.config)
            .field("transport", &"<dyn HttpTransport>")
            .finish()
    }
}

impl OpenAiCompatBackend {
    pub fn new(
        provider_id: impl Into<String>,
        config: OpenAiCompatConfig,
    ) -> Result<Self, GatewayError> {
        let provider_id = provider_id.into();
        if provider_id.trim().is_empty() {
            return Err(GatewayError::invalid_argument(
                "OpenAI-compatible backend provider_id must not be empty",
            )
            .with_reason("missing_provider_id"));
        }
        if config.model_id.trim().is_empty() {
            return Err(GatewayError::invalid_argument(
                "OpenAI-compatible backend model_id must not be empty",
            )
            .with_reason("missing_model_id"));
        }
        let base_url = validate_loopback_base_url(&config.base_url)?;
        let mut config = config;
        config.base_url = base_url;
        config.timeout_ms = config.timeout_ms.max(1);
        Ok(Self {
            provider_id,
            config,
            transport: Arc::new(LoopbackHttpTransport),
        })
    }

    /// 测试或未来远端/云端注入；默认是 LoopbackHttpTransport。
    pub fn with_transport(mut self, transport: Arc<dyn HttpTransport>) -> Self {
        self.transport = transport;
        self
    }
}

impl ModelBackend for OpenAiCompatBackend {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    fn invoke(
        &self,
        request: &ModelRequest,
        binding: &ModelBinding,
        control: &CallControl,
    ) -> Result<ModelOutput, GatewayError> {
        self.validate_dispatch(request, binding, control)?;
        let response = self.send_chat_request(request, control, false)?;
        if control.cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        if !(200..300).contains(&response.status) {
            return Err(map_http_status(&response));
        }
        parse_chat_completion(&response.body)
    }

    fn stream(
        &self,
        request: &ModelRequest,
        binding: &ModelBinding,
        control: &CallControl,
    ) -> Result<ModelStreamOutput, GatewayError> {
        self.validate_dispatch(request, binding, control)?;
        if !binding.descriptor.supports_streaming {
            return Err(GatewayError::invalid_argument(format!(
                "model '{}' does not declare streaming support",
                binding.descriptor.model_id
            ))
            .with_reason("streaming_not_supported"));
        }
        let response = self.send_chat_request(request, control, true)?;
        if control.cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        if !(200..300).contains(&response.status) {
            return Err(map_http_status(&response));
        }
        parse_sse_stream(&response.body)
    }
}

impl OpenAiCompatBackend {
    fn validate_dispatch(
        &self,
        request: &ModelRequest,
        binding: &ModelBinding,
        control: &CallControl,
    ) -> Result<(), GatewayError> {
        validate_binding(self, binding)?;
        if request.messages.is_empty() {
            return Err(GatewayError::invalid_argument(
                "model request must contain at least one message",
            )
            .with_reason("empty_messages"));
        }
        reject_unsupported_content(request)?;
        if control.cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        Ok(())
    }

    fn send_chat_request(
        &self,
        request: &ModelRequest,
        control: &CallControl,
        stream: bool,
    ) -> Result<crate::http_transport::HttpResponse, GatewayError> {
        let body = build_chat_request(&self.config, request, stream)?;
        let body_bytes = kitx_standard::json::to_json_string(&body).into_bytes();
        let endpoint = format!("{}/chat/completions", self.config.base_url);
        let timeout_ms = self
            .config
            .timeout_ms
            .min(control.timeout_ms.unwrap_or(u64::MAX))
            .max(1);
        let mut http_request = HttpRequest::new("POST", endpoint)
            .with_body(body_bytes)
            .with_timeout_ms(timeout_ms)
            .with_cancel(control.cancel.clone());
        if let Some(token) = self.config.resolve_api_key() {
            if has_control_characters(&token) {
                return Err(GatewayError::invalid_argument(
                    "model provider API key contains control characters",
                )
                .with_reason("invalid_api_key"));
            }
            http_request = http_request.with_header("Authorization", format!("Bearer {}", token));
        }
        self.transport.send(&http_request)
    }
}

fn validate_binding(
    backend: &OpenAiCompatBackend,
    binding: &ModelBinding,
) -> Result<(), GatewayError> {
    if binding.descriptor.provider_id != backend.provider_id {
        return Err(GatewayError::invalid_argument(
            "model binding provider does not match OpenAI-compatible backend",
        )
        .with_reason("backend_provider_mismatch"));
    }
    if binding.descriptor.model_id != backend.config.model_id {
        return Err(GatewayError::invalid_argument(
            "model binding model_id does not match OpenAI-compatible backend config",
        )
        .with_reason("backend_model_mismatch"));
    }
    if binding.descriptor.locality != ModelLocality::Local {
        return Err(GatewayError::capability_unavailable(
            "OpenAI-compatible loopback backend only supports Local model descriptors",
        )
        .with_reason("locality_unsupported"));
    }
    Ok(())
}

fn reject_unsupported_content(request: &ModelRequest) -> Result<(), GatewayError> {
    for message in &request.messages {
        for part in &message.content {
            if matches!(part, ContentPart::Image { .. }) {
                return Err(GatewayError::invalid_argument(
                    "OpenAI-compatible backend supports text content only in AI-G1",
                )
                .with_reason("image_unsupported"));
            }
        }
    }
    Ok(())
}

fn build_chat_request(
    config: &OpenAiCompatConfig,
    request: &ModelRequest,
    stream: bool,
) -> Result<JsonValue, GatewayError> {
    let mut top: Vec<(&str, JsonValue)> = Vec::new();
    top.push(("model", JsonValue::string(config.model_id.clone())));
    top.push(("messages", messages_json(&request.messages)?));
    top.push(("stream", JsonValue::bool_value(stream)));
    if stream {
        top.push((
            "stream_options",
            object(vec![("include_usage", JsonValue::bool_value(true))]),
        ));
    }
    if let Some(max_output_tokens) = request.max_output_tokens {
        top.push((
            "max_tokens",
            JsonValue::Number(Number::new(max_output_tokens.to_string())),
        ));
    }
    if !request.tools.is_empty() {
        top.push(("tools", tools_json(&request.tools)?));
    }
    if let Some(choice) = &request.tool_choice {
        top.push(("tool_choice", tool_choice_json(choice)));
    }
    if config.response_format_json {
        top.push((
            "response_format",
            object(vec![("type", JsonValue::string("json_object"))]),
        ));
    }
    Ok(object(top))
}

fn messages_json(messages: &[Message]) -> Result<JsonValue, GatewayError> {
    let mut output = Vec::with_capacity(messages.len());
    for message in messages {
        let text = text_content(&message.content)?;
        let mut entry: Vec<(&str, JsonValue)> = Vec::new();
        entry.push(("role", JsonValue::string(message.role.as_str())));
        if message.role == Role::Tool {
            let tool_call_id = message.tool_call_id.as_deref().ok_or_else(|| {
                GatewayError::invalid_argument("tool message requires tool_call_id")
                    .with_reason("tool_call_id_missing")
            })?;
            entry.push(("content", JsonValue::string(text)));
            entry.push(("tool_call_id", JsonValue::string(tool_call_id)));
            if let Some(name) = &message.name {
                entry.push(("name", JsonValue::string(name.clone())));
            }
        } else if !message.tool_calls.is_empty() {
            entry.push((
                "content",
                if text.is_empty() {
                    JsonValue::Null
                } else {
                    JsonValue::string(text)
                },
            ));
            entry.push(("tool_calls", tool_calls_json(&message.tool_calls)));
            if let Some(name) = &message.name {
                entry.push(("name", JsonValue::string(name.clone())));
            }
        } else {
            entry.push(("content", JsonValue::string(text)));
            if let Some(name) = &message.name {
                entry.push(("name", JsonValue::string(name.clone())));
            }
        }
        output.push(object(entry));
    }
    Ok(JsonValue::Array(output))
}

fn text_content(content: &[ContentPart]) -> Result<String, GatewayError> {
    let mut parts = Vec::with_capacity(content.len());
    for part in content {
        match part {
            ContentPart::Text { text } => parts.push(text.as_str()),
            ContentPart::Image { .. } => {
                return Err(GatewayError::invalid_argument(
                    "OpenAI-compatible backend supports text content only in AI-G1",
                )
                .with_reason("image_unsupported"));
            }
        }
    }
    Ok(parts.join(""))
}

fn tool_calls_json(tool_calls: &[ToolCall]) -> JsonValue {
    let calls = tool_calls
        .iter()
        .map(|call| {
            object(vec![
                ("id", JsonValue::string(call.id.clone())),
                ("type", JsonValue::string("function")),
                (
                    "function",
                    object(vec![
                        ("name", JsonValue::string(call.name.clone())),
                        ("arguments", JsonValue::string(call.arguments_json.clone())),
                    ]),
                ),
            ])
        })
        .collect();
    JsonValue::Array(calls)
}

fn tools_json(tools: &[ToolDefinition]) -> Result<JsonValue, GatewayError> {
    let mut output = Vec::with_capacity(tools.len());
    for tool in tools {
        let schema = parse_json(&tool.input_schema_json).map_err(|_| {
            GatewayError::invalid_argument("tool input_schema_json is not valid JSON")
                .with_reason("tool_schema_invalid")
        })?;
        if !schema.is_object() {
            return Err(GatewayError::invalid_argument(
                "tool input_schema_json must be a JSON object",
            )
            .with_reason("tool_schema_invalid"));
        }
        output.push(object(vec![
            ("type", JsonValue::string("function")),
            (
                "function",
                object(vec![
                    ("name", JsonValue::string(tool.name.clone())),
                    ("description", JsonValue::string(tool.description.clone())),
                    ("parameters", schema),
                ]),
            ),
        ]));
    }
    Ok(JsonValue::Array(output))
}

fn tool_choice_json(choice: &ToolChoice) -> JsonValue {
    match choice {
        ToolChoice::Auto => JsonValue::string("auto"),
        ToolChoice::None => JsonValue::string("none"),
        ToolChoice::Required => JsonValue::string("required"),
        ToolChoice::Named(name) => object(vec![
            ("type", JsonValue::string("function")),
            (
                "function",
                object(vec![("name", JsonValue::string(name.clone()))]),
            ),
        ]),
    }
}

fn object(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

fn parse_chat_completion(body: &[u8]) -> Result<ModelOutput, GatewayError> {
    let text =
        std::str::from_utf8(body).map_err(|_| response_error("provider response is not UTF-8"))?;
    let value =
        parse_json(text).map_err(|_| response_error("provider response is not valid JSON"))?;
    if value.lookup("error").is_some() {
        return Err(
            GatewayError::execution_failed("model provider returned an error object")
                .with_reason("provider_error"),
        );
    }
    let choices = value
        .lookup("choices")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| response_error("provider response has no choices"))?;
    if choices.len() > 1 {
        return Err(provider_multiple_choices_error());
    }
    let first = choices
        .first()
        .ok_or_else(|| response_error("provider response has an empty choices array"))?;
    let message = first
        .lookup("message")
        .ok_or_else(|| response_error("provider response has no message"))?;
    if !message.is_object() {
        return Err(response_error("provider response message is not an object"));
    }
    let content = parse_content(message.lookup("content"))?;
    let tool_calls = parse_tool_calls(message.lookup("tool_calls"))?;
    let usage = parse_usage(value.lookup("usage"))?;
    let finish_reason = parse_finish_reason(first.lookup("finish_reason"), !tool_calls.is_empty());
    Ok(ModelOutput {
        content,
        tool_calls,
        finish_reason,
        usage,
    })
}

fn parse_sse_stream(body: &[u8]) -> Result<ModelStreamOutput, GatewayError> {
    let text =
        std::str::from_utf8(body).map_err(|_| stream_error("provider SSE is not valid UTF-8"))?;
    let mut events = Vec::new();
    let mut usage = Usage::default();
    let mut finish: Option<FinishReason> = None;
    let mut data = String::new();
    let mut done = false;
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if !data.is_empty() {
                let payload = std::mem::take(&mut data);
                if payload.trim() == "[DONE]" {
                    done = true;
                    break;
                }
                apply_sse_data(&payload, &mut events, &mut usage, &mut finish)?;
            }
            continue;
        }
        let Some(rest) = line.strip_prefix("data:") else {
            continue;
        };
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        if !data.is_empty() {
            data.push('\n');
        }
        data.push_str(rest);
    }
    if !done && !data.is_empty() {
        let payload = std::mem::take(&mut data);
        if payload.trim() == "[DONE]" {
            done = true;
        } else {
            apply_sse_data(&payload, &mut events, &mut usage, &mut finish)?;
        }
    }
    if !done {
        return Err(GatewayError::new(
            ErrorCode::ProtocolError,
            "provider SSE ended before [DONE]",
        )
        .with_reason("provider_stream_incomplete"));
    }
    let finish_reason = finish.unwrap_or_else(|| {
        if events
            .iter()
            .any(|event| matches!(event, &StreamEvent::ToolCallDelta { .. }))
        {
            FinishReason::ToolCalls
        } else {
            FinishReason::Stop
        }
    });
    Ok(ModelStreamOutput {
        events,
        finish_reason,
        usage,
    })
}

fn apply_sse_data(
    data: &str,
    events: &mut Vec<StreamEvent>,
    usage: &mut Usage,
    finish: &mut Option<FinishReason>,
) -> Result<(), GatewayError> {
    let value =
        parse_json(data).map_err(|_| stream_error("provider SSE chunk is not valid JSON"))?;
    if value.lookup("error").is_some() {
        return Err(GatewayError::execution_failed(
            "model provider returned an error in the stream",
        )
        .with_reason("provider_error"));
    }
    if let Some(usage_value) = value.lookup("usage") {
        *usage = parse_usage(Some(usage_value))?;
    }
    let Some(choices) = value.lookup("choices").and_then(JsonValue::as_array) else {
        return Ok(());
    };
    if choices.len() > 1 {
        return Err(provider_multiple_choices_error());
    }
    if choices.is_empty() {
        // 标准 usage-only final chunk 会带 choices: []；只更新 usage，不产出事件。
        return Ok(());
    }
    for choice in choices {
        if let Some(delta) = choice.lookup("delta") {
            if !delta.is_object() {
                return Err(stream_error("provider SSE delta is not an object"));
            }
            if let Some(content) = delta.lookup("content").and_then(JsonValue::as_str) {
                if !content.is_empty() {
                    events.push(StreamEvent::TextDelta(content.to_string()));
                }
            }
            if let Some(tool_calls) = delta.lookup("tool_calls").and_then(JsonValue::as_array) {
                for call in tool_calls {
                    events.push(parse_stream_tool_call(call)?);
                }
            }
        }
        if let Some(reason) = choice.lookup("finish_reason").and_then(JsonValue::as_str) {
            if !reason.is_empty() {
                *finish = Some(finish_reason_from_str(reason));
            }
        }
    }
    Ok(())
}

fn parse_stream_tool_call(call: &JsonValue) -> Result<StreamEvent, GatewayError> {
    if !call.is_object() {
        return Err(stream_error("provider SSE tool_call is not an object"));
    }
    let index = call
        .lookup("index")
        .and_then(JsonValue::as_integer)
        .ok_or_else(|| stream_error("provider SSE tool_call index is missing"))?;
    let index = u32::try_from(index)
        .map_err(|_| stream_error("provider SSE tool_call index is invalid"))?;
    let id = call
        .lookup("id")
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    let (name, arguments_delta) = match call.lookup("function") {
        Some(function) => {
            if !function.is_object() {
                return Err(stream_error(
                    "provider SSE tool_call function is not an object",
                ));
            }
            let name = function
                .lookup("name")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
            let arguments_delta = function
                .lookup("arguments")
                .and_then(JsonValue::as_str)
                .map(str::to_string)
                .unwrap_or_default();
            (name, arguments_delta)
        }
        None => (None, String::new()),
    };
    Ok(StreamEvent::ToolCallDelta {
        index,
        id,
        name,
        arguments_delta,
    })
}

fn finish_reason_from_str(reason: &str) -> FinishReason {
    match reason {
        "stop" => FinishReason::Stop,
        "length" => FinishReason::Length,
        "tool_calls" => FinishReason::ToolCalls,
        "content_filter" => FinishReason::ContentFilter,
        _ => FinishReason::Unknown,
    }
}

fn stream_error(message: &'static str) -> GatewayError {
    GatewayError::new(ErrorCode::ProtocolError, message).with_reason("provider_stream_invalid")
}

fn parse_content(value: Option<&JsonValue>) -> Result<Vec<ContentPart>, GatewayError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    match value {
        JsonValue::Null => Ok(Vec::new()),
        JsonValue::String(text) => Ok(vec![ContentPart::Text { text: text.clone() }]),
        JsonValue::Array(parts) => {
            let mut output = Vec::new();
            for part in parts {
                if !part.is_object() {
                    return Err(response_error("provider content part is not an object"));
                }
                let kind = part
                    .lookup("type")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("text");
                if kind != "text" {
                    return Err(response_error("provider content part type is unsupported"));
                }
                let text = part
                    .lookup("text")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| response_error("provider content text is missing"))?;
                output.push(ContentPart::Text {
                    text: text.to_string(),
                });
            }
            Ok(output)
        }
        _ => Err(response_error("provider content has an unsupported type")),
    }
}

fn parse_tool_calls(value: Option<&JsonValue>) -> Result<Vec<ToolCall>, GatewayError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    match value {
        JsonValue::Null => Ok(Vec::new()),
        JsonValue::Array(calls) => {
            let mut output = Vec::with_capacity(calls.len());
            for call in calls {
                if !call.is_object() {
                    return Err(response_error("provider tool_call is not an object"));
                }
                let id = call
                    .lookup("id")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| response_error("provider tool_call id is missing"))?;
                let function = call
                    .lookup("function")
                    .ok_or_else(|| response_error("provider tool_call function is missing"))?;
                if !function.is_object() {
                    return Err(response_error(
                        "provider tool_call function is not an object",
                    ));
                }
                let name = function
                    .lookup("name")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| response_error("provider tool_call name is missing"))?;
                let arguments = function
                    .lookup("arguments")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| response_error("provider tool_call arguments is missing"))?;
                output.push(ToolCall::new(id, name, arguments));
            }
            Ok(output)
        }
        _ => Err(response_error(
            "provider tool_calls has an unsupported type",
        )),
    }
}

fn parse_usage(value: Option<&JsonValue>) -> Result<Usage, GatewayError> {
    let Some(value) = value else {
        return Ok(Usage::default());
    };
    let object = value
        .as_object()
        .ok_or_else(|| response_error("provider usage is not an object"))?;
    let prompt_tokens = optional_u64(object, "prompt_tokens")?.unwrap_or(0);
    let completion_tokens = optional_u64(object, "completion_tokens")?.unwrap_or(0);
    Ok(Usage::new(prompt_tokens, completion_tokens, 0))
}

fn optional_u64(object: &[(String, JsonValue)], key: &str) -> Result<Option<u64>, GatewayError> {
    let Some(value) = object
        .iter()
        .find(|(name, _)| name.as_str() == key)
        .map(|(_, value)| value)
    else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let integer = value
        .as_integer()
        .ok_or_else(|| response_error("provider usage token count is not an integer"))?;
    let converted = u64::try_from(integer)
        .map_err(|_| response_error("provider usage token count is negative or too large"))?;
    Ok(Some(converted))
}

fn parse_finish_reason(value: Option<&JsonValue>, has_tool_calls: bool) -> FinishReason {
    match value.and_then(JsonValue::as_str) {
        Some(reason) => finish_reason_from_str(reason),
        _ if has_tool_calls => FinishReason::ToolCalls,
        _ => FinishReason::Unknown,
    }
}

fn map_http_status(response: &crate::http_transport::HttpResponse) -> GatewayError {
    let retry_after_ms = response
        .header("retry-after")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(|seconds| seconds.saturating_mul(1_000));
    match response.status {
        401 | 403 => GatewayError::capability_unavailable("model provider rejected credentials")
            .with_reason("provider_auth_failed"),
        429 => {
            let mut error = GatewayError::execution_failed("model provider rate limited the call")
                .with_reason("provider_rate_limited");
            if let Some(retry_after_ms) = retry_after_ms {
                error = error.with_retry_after_ms(retry_after_ms);
            }
            error
        }
        500..=599 => GatewayError::execution_failed("model provider returned a server error")
            .with_reason("provider_server_error"),
        status => {
            GatewayError::execution_failed(format!("model provider returned HTTP {}", status))
                .with_reason("provider_http_error")
        }
    }
}

fn response_error(message: &'static str) -> GatewayError {
    GatewayError::new(ErrorCode::ProtocolError, message).with_reason("provider_response_invalid")
}

fn provider_multiple_choices_error() -> GatewayError {
    GatewayError::new(
        ErrorCode::ProtocolError,
        "provider response must contain exactly one choice",
    )
    .with_reason("provider_multiple_choices")
}

fn cancelled_error() -> GatewayError {
    GatewayError::new(ErrorCode::Cancelled, "model call was cancelled")
        .with_reason("call_cancelled")
}

fn has_control_characters(value: &str) -> bool {
    value.chars().any(|character| character.is_control())
}
