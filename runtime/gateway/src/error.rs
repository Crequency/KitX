//! Gateway 结构化错误：字段对齐 KitX spec/07 ErrorObject。
//!
//! 只使用已冻结的 wire 码；网关特有语义放在 details.reason（稳定 snake_case 词表见 README）。
//! 不依赖 serde：提供 to_json_string()，由 Kernel/Node 适配到自己的 JsonValue。

use std::fmt;

/// 规范单行 JSON 字符串转义（不引入 serde）。
pub(crate) fn escape_json(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// 网关能够产生的 KitX wire 错误码子集。名称、layer、retryable、exit_code 与
/// sdk/rust/src/error.rs 的冻结码表保持一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    InvalidArgument,
    CapabilityUnavailable,
    ExecutionFailed,
    BudgetExceeded,
    Cancelled,
    TimedOut,
    Internal,
    ProtocolError,
    TransportClosed,
    TransportTimeout,
    TransportUnreachable,
}

impl ErrorCode {
    pub const ALL: [ErrorCode; 11] = [
        ErrorCode::InvalidArgument,
        ErrorCode::CapabilityUnavailable,
        ErrorCode::ExecutionFailed,
        ErrorCode::BudgetExceeded,
        ErrorCode::Cancelled,
        ErrorCode::TimedOut,
        ErrorCode::Internal,
        ErrorCode::ProtocolError,
        ErrorCode::TransportClosed,
        ErrorCode::TransportTimeout,
        ErrorCode::TransportUnreachable,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidArgument => "invalid_argument",
            ErrorCode::CapabilityUnavailable => "capability_unavailable",
            ErrorCode::ExecutionFailed => "execution_failed",
            ErrorCode::BudgetExceeded => "budget_exceeded",
            ErrorCode::Cancelled => "cancelled",
            ErrorCode::TimedOut => "timed_out",
            ErrorCode::Internal => "internal",
            ErrorCode::ProtocolError => "protocol.error",
            ErrorCode::TransportClosed => "transport.closed",
            ErrorCode::TransportTimeout => "transport.timeout",
            ErrorCode::TransportUnreachable => "transport.unreachable",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|code| code.as_str() == value)
    }

    /// spec/07 的 layer。
    pub fn layer(self) -> &'static str {
        match self {
            ErrorCode::ProtocolError => "protocol",
            ErrorCode::TransportClosed
            | ErrorCode::TransportTimeout
            | ErrorCode::TransportUnreachable => "transport",
            _ => "contract",
        }
    }

    /// spec/07 的 retryable（transport.* 才可重试；网关不自动重试）。
    pub fn retryable(self) -> bool {
        matches!(
            self,
            ErrorCode::TransportClosed
                | ErrorCode::TransportTimeout
                | ErrorCode::TransportUnreachable
        )
    }

    /// spec/07 §8 的退出码。
    pub fn exit_code(self) -> i32 {
        match self {
            ErrorCode::InvalidArgument => 2,
            ErrorCode::CapabilityUnavailable => 3,
            ErrorCode::ExecutionFailed | ErrorCode::BudgetExceeded => 5,
            ErrorCode::Cancelled => 6,
            ErrorCode::TimedOut => 7,
            ErrorCode::ProtocolError
            | ErrorCode::TransportClosed
            | ErrorCode::TransportTimeout
            | ErrorCode::TransportUnreachable => 10,
            ErrorCode::Internal => 70,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// details.limit 的数值约束项，name 例如 maxTotalTokens / maxOutputTokens / maxCostMicros。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ErrorLimit {
    pub name: &'static str,
    pub value: u64,
}
/// 兼容别名：调用方可按需写成 ErrorDetailsLimit。
pub type ErrorDetailsLimit = ErrorLimit;

/// spec/07 ErrorObject 的 details 已知键子集；reason 只用 README 列出的冻结词表。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrorDetails {
    /// 网关特有的稳定原因码，例如 model_ref_not_found / tools_not_supported / deadline_exceeded。
    pub reason: Option<&'static str>,
    /// 命中的配额约束。
    pub limit: Option<ErrorLimit>,
    /// 超限时的实际值（如超限 usage 的 token/成本）。
    pub actual: Option<u64>,
    /// 缺失的 model/capability id（绝不包含输入正文或凭据）。
    pub missing: Vec<String>,
}

impl ErrorDetails {
    pub fn is_empty(&self) -> bool {
        self.reason.is_none()
            && self.limit.is_none()
            && self.actual.is_none()
            && self.missing.is_empty()
    }

    fn to_json(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(reason) = self.reason {
            parts.push(format!("\"reason\":\"{}\"", escape_json(reason)));
        }
        if let Some(limit) = &self.limit {
            parts.push(format!(
                "\"limit\":{{\"name\":\"{}\",\"value\":{}}}",
                escape_json(limit.name),
                limit.value
            ));
        }
        if let Some(actual) = self.actual {
            parts.push(format!("\"actual\":{}", actual));
        }
        if !self.missing.is_empty() {
            let items: Vec<String> = self
                .missing
                .iter()
                .map(|item| format!("\"{}\"", escape_json(item)))
                .collect();
            parts.push(format!("\"missing\":[{}]", items.join(",")));
        }
        format!("{{{}}}", parts.join(","))
    }
}

/// 网关拒绝/失败原因，可直接输出为 spec/07 错误对象。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayError {
    code: ErrorCode,
    message: String,
    details: ErrorDetails,
    retry_after_ms: Option<u64>,
}

impl GatewayError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: normalize_message(message.into()),
            details: ErrorDetails::default(),
            retry_after_ms: None,
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgument, message)
    }

    pub fn capability_unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::CapabilityUnavailable, message)
    }

    pub fn execution_failed(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ExecutionFailed, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    pub fn with_reason(mut self, reason: &'static str) -> Self {
        self.details.reason = Some(reason);
        self
    }

    pub fn with_limit(mut self, name: &'static str, value: u64) -> Self {
        self.details.limit = Some(ErrorLimit { name, value });
        self
    }

    pub fn with_actual(mut self, actual: u64) -> Self {
        self.details.actual = Some(actual);
        self
    }

    pub fn with_missing(mut self, missing: Vec<String>) -> Self {
        self.details.missing = missing;
        self
    }

    pub fn with_retry_after_ms(mut self, ms: u64) -> Self {
        self.retry_after_ms = Some(ms);
        self
    }

    pub fn code(&self) -> ErrorCode {
        self.code
    }

    pub fn code_str(&self) -> &'static str {
        self.code.as_str()
    }

    pub fn layer(&self) -> &'static str {
        self.code.layer()
    }

    pub fn retryable(&self) -> bool {
        self.code.retryable()
    }

    pub fn exit_code(&self) -> i32 {
        self.code.exit_code()
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn details(&self) -> &ErrorDetails {
        &self.details
    }

    pub fn retry_after_ms(&self) -> Option<u64> {
        self.retry_after_ms
    }

    /// 输出 spec/07 §1 的错误对象（details 为空时省略该键）。
    pub fn to_json_string(&self) -> String {
        let mut parts: Vec<String> = vec![
            format!("\"code\":\"{}\"", self.code.as_str()),
            format!("\"layer\":\"{}\"", self.code.layer()),
            format!("\"retryable\":{}", self.code.retryable()),
            format!("\"message\":\"{}\"", escape_json(&self.message)),
        ];
        if !self.details.is_empty() {
            parts.push(format!("\"details\":{}", self.details.to_json()));
        }
        if let Some(retry_after_ms) = self.retry_after_ms {
            parts.push(format!("\"retryAfterMs\":{}", retry_after_ms));
        }
        format!("{{{}}}", parts.join(","))
    }
}

impl fmt::Display for GatewayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for GatewayError {}

/// ErrorObject.message 必须是单行、1..=512 字符；这里统一规范化入参。
fn normalize_message(message: String) -> String {
    let mut out: String = message
        .chars()
        .map(|ch| {
            if ch == '\n' || ch == '\r' || ch == '\t' || ch.is_control() {
                ' '
            } else {
                ch
            }
        })
        .collect();
    if out.chars().count() > 512 {
        out = out.chars().take(512).collect();
    }
    if out.trim().is_empty() {
        out = "model gateway error".to_string();
    }
    out
}
