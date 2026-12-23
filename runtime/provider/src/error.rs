//! 结构化错误（spec/07 形状）与 Provider 可产生的错误码。
//!
//! Provider handler 只能通过受限构造函数产生 `invalid_argument` / `execution_failed` /
//! `cancelled` / `internal`；运行时自身还会产生 manifest/contract 相关的宿主错误。
//! 所有错误的 `code`、`layer`、`retryable` 都回查 `kitx_standard::error` 的单一错误码表。

use std::fmt;

use kitx_standard::error::{lookup_code, KitxError};
use kitx_standard::json::JsonValue;

/// error.message 上限（spec/07：1..=512 个 Unicode 标量、单行）。
const MAX_MESSAGE_CHARS: usize = 512;

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderError {
    code: String,
    message: String,
    details: Option<JsonValue>,
}

fn sanitize_message(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for ch in raw.chars() {
        if count >= MAX_MESSAGE_CHARS {
            break;
        }
        let normalized = if ch == '\n' || ch == '\r' { ' ' } else { ch };
        out.push(normalized);
        count += 1;
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn default_message(code: &str) -> &'static str {
    match code {
        "invalid_argument" => "invalid argument",
        "execution_failed" => "provider execution failed",
        "cancelled" => "invocation cancelled",
        "internal" => "provider internal error",
        "capability_unavailable" => "capability unavailable",
        "version_not_supported" => "version not supported",
        "contract_mismatch" => "contract mismatch",
        "lifecycle.unsupported_operation" => "unsupported operation",
        _ => "provider error",
    }
}

fn put_detail(existing: Option<JsonValue>, key: &str, value: JsonValue) -> JsonValue {
    let mut pairs = match existing {
        Some(JsonValue::Object(pairs)) => pairs,
        _ => Vec::new(),
    };
    if let Some(entry) = pairs.iter_mut().find(|(name, _)| name == key) {
        entry.1 = value;
    } else {
        pairs.push((key.to_string(), value));
    }
    JsonValue::Object(pairs)
}

impl ProviderError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        let raw = message.into();
        Self {
            code: code.to_string(),
            message: sanitize_message(&raw, default_message(code)),
            details: None,
        }
    }

    /// 输入不满足契约（缺参、类型不符、约束不满足、未知字段、null 等）。
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new("invalid_argument", message)
    }

    /// 输入合法但执行阶段失败。
    pub fn execution_failed(message: impl Into<String>) -> Self {
        Self::new("execution_failed", message)
    }

    /// Provider 在检查点确认已按要求停止且未产生权威结果。
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new("cancelled", message)
    }

    /// Provider 适配层/运行时内部错误（例如输出违反契约、panic 被隔离）。
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("internal", message)
    }

    /// 平台/runtime 不支持某操作（例如未知 runtime 绑定）。
    pub fn unsupported_operation(message: impl Into<String>) -> Self {
        Self::new("lifecycle.unsupported_operation", message)
    }

    /// 宿主层：没有可用实现（注册/目录查询时由运行时或适配器构造）。
    pub fn capability_unavailable(message: impl Into<String>) -> Self {
        Self::new("capability_unavailable", message)
    }

    /// 宿主层：契约主版本不被支持。
    pub fn version_not_supported(message: impl Into<String>) -> Self {
        Self::new("version_not_supported", message)
    }

    /// 宿主层：契约摘要不符。
    pub fn contract_mismatch(message: impl Into<String>) -> Self {
        Self::new("contract_mismatch", message)
    }

    /// 从 `kitx-standard` 校验错误映射：保留 code（未知码归 internal）与 reason（放进 details.reason）。
    pub fn from_kitx(error: &KitxError) -> Self {
        let mut mapped = Self::new(&error.code, error.message.clone());
        if let Some(reason) = error.reason.as_deref() {
            mapped = mapped.with_reason(reason);
        }
        mapped
    }

    /// 合并一个 details 键（已有则替换）。
    pub fn with_detail(mut self, key: &str, value: JsonValue) -> Self {
        self.details = Some(put_detail(self.details.take(), key, value));
        self
    }

    /// 写入 `details.reason`（规范 reason 词表见 spec/07 §6.1）。
    pub fn with_reason(self, reason: &str) -> Self {
        self.with_detail("reason", JsonValue::String(reason.to_string()))
    }

    /// 整体替换 details；非对象值会被忽略（details 必须是对象）。
    pub fn with_details(mut self, details: JsonValue) -> Self {
        if details.as_object().is_some() {
            self.details = Some(details);
        }
        self
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn layer(&self) -> &'static str {
        lookup_code(&self.code)
            .map(|info| info.layer)
            .unwrap_or("contract")
    }

    pub fn retryable(&self) -> bool {
        lookup_code(&self.code)
            .map(|info| info.retryable)
            .unwrap_or(false)
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn details(&self) -> Option<&JsonValue> {
        self.details.as_ref()
    }

    /// spec/07 的错误对象：`{code, layer, retryable, message, details?}`。
    pub fn to_error_object(&self) -> JsonValue {
        let mut fields: Vec<(String, JsonValue)> = vec![
            ("code".to_string(), JsonValue::String(self.code.clone())),
            (
                "layer".to_string(),
                JsonValue::String(self.layer().to_string()),
            ),
            ("retryable".to_string(), JsonValue::Bool(self.retryable())),
            (
                "message".to_string(),
                JsonValue::String(self.message.clone()),
            ),
        ];
        if let Some(details) = &self.details {
            fields.push(("details".to_string(), details.clone()));
        }
        JsonValue::Object(fields)
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ProviderError {}

impl From<KitxError> for ProviderError {
    fn from(error: KitxError) -> Self {
        Self::from_kitx(&error)
    }
}
