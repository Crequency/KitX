//! 每次模型调用的结构化 Trace（含模型位置、模板版本与用时/usage）。
//!
//! 每次已经解析出绑定的调用（成功、预算超限、取消、超时、backend 错误）都会写一条
//! ModelCallRecord；ModelResponse.call_id / ModelStreamResponse.call_id 可与之关联。
//! 不记录 prompt/响应正文，也不记录凭据。

use std::sync::Mutex;

use crate::budget::Usage;
use crate::error::{escape_json, ErrorCode};
use crate::message::FinishReason;
use crate::model::{LocationEvidence, LocationEvidenceSource, ModelLocality};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallOutcome {
    Succeeded,
    Failed {
        code: ErrorCode,
        reason: Option<&'static str>,
    },
}

impl CallOutcome {
    pub fn is_success(&self) -> bool {
        matches!(self, CallOutcome::Succeeded)
    }

    pub fn error_code(&self) -> Option<ErrorCode> {
        match self {
            CallOutcome::Succeeded => None,
            CallOutcome::Failed { code, .. } => Some(*code),
        }
    }

    pub fn error_reason(&self) -> Option<&'static str> {
        match self {
            CallOutcome::Succeeded => None,
            CallOutcome::Failed { reason, .. } => *reason,
        }
    }
}

/// 模型调用的 Trace 事实。位置字段来自实际绑定快照（不是需求）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelCallRecord {
    pub call_id: String,
    pub trace_id: Option<String>,
    pub request_id: Option<String>,
    pub model_id: String,
    pub provider_id: String,
    pub locality: ModelLocality,
    pub device_id: Option<String>,
    pub gateway_id: Option<String>,
    pub context_window: u32,
    pub prompt_template_id: String,
    pub prompt_template_version: String,
    pub started_at_ms: u64,
    pub duration_ms: u64,
    pub usage: Usage,
    pub outcome: CallOutcome,
    pub finish_reason: Option<FinishReason>,
    /// 响应中 tool_calls 的工具名（顺序保持）。参数/结果正文不入 Trace。
    pub tool_calls: Vec<String>,
    pub streamed: bool,
}

impl ModelCallRecord {
    pub fn is_success(&self) -> bool {
        self.outcome.is_success()
    }

    /// 从已落盘 Trace 事实还原的执行端位置证据（`source = Trace`，不是模型自述）。
    pub fn location_evidence(&self) -> LocationEvidence {
        LocationEvidence {
            source: LocationEvidenceSource::Trace,
            gateway: self.gateway_id.clone(),
            node: self.device_id.clone(),
            provider: Some(self.provider_id.clone()),
            model: Some(self.model_id.clone()),
            locality: Some(self.locality),
            binding_source: None,
            binding_digest: None,
            call_id: Some(self.call_id.clone()),
        }
    }

    /// 稳定 camelCase JSON（供 Trace 存储 / harness / 测试断言用）。
    pub fn to_json_string(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        parts.push(format!("\"callId\":\"{}\"", escape_json(&self.call_id)));
        if let Some(value) = &self.trace_id {
            parts.push(format!("\"traceId\":\"{}\"", escape_json(value)));
        }
        if let Some(value) = &self.request_id {
            parts.push(format!("\"requestId\":\"{}\"", escape_json(value)));
        }
        parts.push(format!(
            "\"modelId\":\"{}\",\"providerId\":\"{}\",\"locality\":\"{}\"",
            escape_json(&self.model_id),
            escape_json(&self.provider_id),
            self.locality.as_str()
        ));
        if let Some(value) = &self.device_id {
            parts.push(format!("\"deviceId\":\"{}\"", escape_json(value)));
        }
        if let Some(value) = &self.gateway_id {
            parts.push(format!("\"gatewayId\":\"{}\"", escape_json(value)));
        }
        parts.push(format!(
            "\"contextWindow\":{},\"promptTemplateId\":\"{}\",\"promptTemplateVersion\":\"{}\"",
            self.context_window,
            escape_json(&self.prompt_template_id),
            escape_json(&self.prompt_template_version)
        ));
        parts.push(format!(
            "\"startedAtMs\":{},\"durationMs\":{}",
            self.started_at_ms, self.duration_ms
        ));
        parts.push(format!(
            "\"usage\":{{\"promptTokens\":{},\"completionTokens\":{},\"totalTokens\":{},\"costMicros\":{}}}",
            self.usage.prompt_tokens,
            self.usage.completion_tokens,
            self.usage.total_tokens(),
            self.usage.cost_micros
        ));
        match &self.outcome {
            CallOutcome::Succeeded => parts.push("\"outcome\":\"succeeded\"".to_string()),
            CallOutcome::Failed { code, reason } => {
                let mut error_parts = vec![
                    format!("\"code\":\"{}\"", code.as_str()),
                    format!("\"retryable\":{}", code.retryable()),
                ];
                if let Some(reason) = reason {
                    error_parts.push(format!("\"reason\":\"{}\"", escape_json(reason)));
                }
                parts.push(format!(
                    "\"outcome\":\"failed\",\"error\":{{{}}}",
                    error_parts.join(",")
                ));
            }
        }
        if let Some(finish_reason) = self.finish_reason {
            parts.push(format!("\"finishReason\":\"{}\"", finish_reason.as_str()));
        }
        let tool_names: Vec<String> = self
            .tool_calls
            .iter()
            .map(|name| format!("\"{}\"", escape_json(name)))
            .collect();
        parts.push(format!("\"toolCalls\":[{}]", tool_names.join(",")));
        parts.push(format!("\"streamed\":{}", self.streamed));
        format!("{{{}}}", parts.join(","))
    }
}

/// Trace 接缝：harness / Trace Store 实现并注入；或使用随包 InMemoryTraceSink。
pub trait TraceSink: Send + Sync {
    fn record(&self, record: &ModelCallRecord);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NoopTraceSink;

impl TraceSink for NoopTraceSink {
    fn record(&self, _record: &ModelCallRecord) {}
}

#[derive(Debug, Default)]
pub struct InMemoryTraceSink {
    records: Mutex<Vec<ModelCallRecord>>,
}

impl InMemoryTraceSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn records(&self) -> Vec<ModelCallRecord> {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn len(&self) -> usize {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn last(&self) -> Option<ModelCallRecord> {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last()
            .cloned()
    }

    pub fn clear(&self) {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

impl TraceSink for InMemoryTraceSink {
    fn record(&self, record: &ModelCallRecord) {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(record.clone());
    }
}
