//! 模型响应与流式块（stream 为可选能力；本轮 stream 结果整批返回，不做异步线程/定时器）。

use std::collections::BTreeMap;

use crate::budget::Usage;
use crate::error::{ErrorCode, GatewayError};
use crate::message::{ContentPart, FinishReason, ToolCall};
use crate::model::{LocationEvidence, ModelBinding};

/// ModelBackend 返回的原始模型输出（不含绑定/耗时/调用 id，由 Gateway 包装）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelOutput {
    pub content: Vec<ContentPart>,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: FinishReason,
    pub usage: Usage,
}

impl ModelOutput {
    pub fn text(text: impl Into<String>, usage: Usage) -> Self {
        Self {
            content: vec![ContentPart::Text { text: text.into() }],
            tool_calls: Vec::new(),
            finish_reason: FinishReason::Stop,
            usage,
        }
    }

    pub fn tool_calls(tool_calls: Vec<ToolCall>, usage: Usage) -> Self {
        Self {
            content: Vec::new(),
            tool_calls,
            finish_reason: FinishReason::ToolCalls,
            usage,
        }
    }

    pub fn with_finish_reason(mut self, finish_reason: FinishReason) -> Self {
        self.finish_reason = finish_reason;
        self
    }

    pub fn with_usage(mut self, usage: Usage) -> Self {
        self.usage = usage;
        self
    }

    pub fn text_content(&self) -> String {
        self.content
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }
}

/// Gateway 返回的完整模型响应：含实际绑定（位置/模型/模板版本）与 trace 可关联的 call_id。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelResponse {
    pub content: Vec<ContentPart>,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: FinishReason,
    pub usage: Usage,
    /// 实际使用的模型绑定快照（用于核对模型位置 / 权限 / 绑定）。
    pub binding: ModelBinding,
    /// 与 ModelCallRecord.call_id 一一对应。
    pub call_id: String,
    pub duration_ms: u64,
    /// 执行端给出的位置证据（来自实际绑定快照 + call id；不是模型自述）。
    pub location_evidence: LocationEvidence,
}

impl ModelResponse {
    pub fn text_content(&self) -> String {
        self.content
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }
}

/// 可选流式输出的事件（适配层可映射成 SSE/通道帧；本 crate 不实现异步 I/O）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    TextDelta(String),
    ToolCallDelta {
        index: u32,
        id: Option<String>,
        name: Option<String>,
        arguments_delta: String,
    },
}

/// ModelBackend::stream 返回的原始流式输出（发生于一次调用内的有序事件）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelStreamOutput {
    pub events: Vec<StreamEvent>,
    pub finish_reason: FinishReason,
    pub usage: Usage,
}

impl ModelStreamOutput {
    pub fn text(text: impl Into<String>, usage: Usage) -> Self {
        Self {
            events: vec![StreamEvent::TextDelta(text.into())],
            finish_reason: FinishReason::Stop,
            usage,
        }
    }

    /// 把增量事件还原为一次性输出；工具调用按 index 合并 id/name/arguments。
    pub fn aggregate(&self) -> Result<ModelOutput, GatewayError> {
        aggregate_stream_events(&self.events, self.finish_reason, self.usage.clone())
    }
}

/// Gateway::stream 的返回：事件整批 + 与 invoke 同形的绑定、usage、时长。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelStreamResponse {
    pub events: Vec<StreamEvent>,
    pub finish_reason: FinishReason,
    pub usage: Usage,
    pub binding: ModelBinding,
    pub call_id: String,
    pub duration_ms: u64,
    /// 执行端给出的位置证据（来自实际绑定快照 + call id；不是模型自述）。
    pub location_evidence: LocationEvidence,
}

impl ModelStreamResponse {
    /// 把本页事件还原为一次性输出（含 content/tool_calls/usage）。
    pub fn aggregate(&self) -> Result<ModelOutput, GatewayError> {
        aggregate_stream_events(&self.events, self.finish_reason, self.usage.clone())
    }

    /// 流式结果的最终形态：与 `ModelGateway::invoke` 的 `ModelResponse` 同形，
    /// 保留实际绑定、call_id、duration 与位置证据。
    pub fn to_model_response(&self) -> Result<ModelResponse, GatewayError> {
        let output = self.aggregate()?;
        Ok(ModelResponse {
            content: output.content,
            tool_calls: output.tool_calls,
            finish_reason: output.finish_reason,
            usage: output.usage,
            binding: self.binding.clone(),
            call_id: self.call_id.clone(),
            duration_ms: self.duration_ms,
            location_evidence: self.location_evidence.clone(),
        })
    }
}

#[derive(Default)]
struct PartialToolCall {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

/// 将有序的 `StreamEvent` 聚合为一次性 `ModelOutput`。
/// 空文本不会产出空 Text 片段；工具调用按 index 升序，缺 id/name 视为协议错误。
pub fn aggregate_stream_events(
    events: &[StreamEvent],
    finish_reason: FinishReason,
    usage: Usage,
) -> Result<ModelOutput, GatewayError> {
    let mut text = String::new();
    let mut partial_calls: BTreeMap<u32, PartialToolCall> = BTreeMap::new();
    for event in events {
        match event {
            StreamEvent::TextDelta(delta) => text.push_str(delta),
            StreamEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
            } => {
                let partial = partial_calls.entry(*index).or_default();
                if let Some(id) = id {
                    partial.id = Some(id.clone());
                }
                if let Some(name) = name {
                    partial.name = Some(name.clone());
                }
                partial.arguments.push_str(arguments_delta);
            }
        }
    }
    let mut tool_calls = Vec::with_capacity(partial_calls.len());
    for (_, partial) in partial_calls {
        let id = partial.id.ok_or_else(|| {
            GatewayError::new(ErrorCode::ProtocolError, "streamed tool call is missing id")
                .with_reason("provider_stream_tool_call_incomplete")
        })?;
        let name = partial.name.ok_or_else(|| {
            GatewayError::new(
                ErrorCode::ProtocolError,
                "streamed tool call is missing name",
            )
            .with_reason("provider_stream_tool_call_incomplete")
        })?;
        tool_calls.push(ToolCall::new(id, name, partial.arguments));
    }
    let content = if text.is_empty() {
        Vec::new()
    } else {
        vec![ContentPart::Text { text }]
    };
    Ok(ModelOutput {
        content,
        tool_calls,
        finish_reason,
        usage,
    })
}
