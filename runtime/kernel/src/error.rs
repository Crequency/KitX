//! 统一错误模型（spec/07）：全 31 码、layer、retryable、exitCode、details。
//!
//! 错误码表不在这里另存一份：`layer` / `retryable` / `exit_code` 每次都查
//! `kitx_standard::error::lookup_code`，保证与 M1 标准单一事实源一致。

use std::fmt;

use kitx_standard::error::lookup_code;
use kitx_standard::json::JsonValue;

use crate::util::{merge_details, Obj};

/// 跨端错误码常量。只能由 `parse` 或预定义常量得到，不会出现未知字符串。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ErrorCode(&'static str);

impl ErrorCode {
    pub const INVALID_ARGUMENT: Self = Self("invalid_argument");
    pub const CAPABILITY_UNAVAILABLE: Self = Self("capability_unavailable");
    pub const VERSION_NOT_SUPPORTED: Self = Self("version_not_supported");
    pub const CONTRACT_MISMATCH: Self = Self("contract_mismatch");
    pub const EXECUTION_FAILED: Self = Self("execution_failed");
    pub const CANCELLED: Self = Self("cancelled");
    pub const TIMED_OUT: Self = Self("timed_out");
    pub const IDEMPOTENCY_CONFLICT: Self = Self("idempotency_conflict");
    pub const OUTCOME_UNKNOWN: Self = Self("outcome_unknown");
    pub const BUDGET_EXCEEDED: Self = Self("budget_exceeded");
    pub const INTERNAL: Self = Self("internal");
    pub const PROTOCOL_ERROR: Self = Self("protocol.error");
    pub const PROTOCOL_FRAME_TOO_LARGE: Self = Self("protocol.frame_too_large");
    pub const PROTOCOL_DUPLICATE_KEY: Self = Self("protocol.duplicate_key");
    pub const PROTOCOL_VERSION_UNSUPPORTED: Self = Self("protocol.version_unsupported");
    pub const TRANSPORT_CLOSED: Self = Self("transport.closed");
    pub const TRANSPORT_TIMEOUT: Self = Self("transport.timeout");
    pub const TRANSPORT_UNREACHABLE: Self = Self("transport.unreachable");
    pub const LIFECYCLE_NOT_READY: Self = Self("lifecycle.not_ready");
    pub const LIFECYCLE_STOPPING: Self = Self("lifecycle.stopping");
    pub const LIFECYCLE_SHUTDOWN_TIMEOUT: Self = Self("lifecycle.shutdown_timeout");
    pub const LIFECYCLE_UNSUPPORTED_OPERATION: Self = Self("lifecycle.unsupported_operation");
    pub const PERMISSION_DENIED: Self = Self("permission.denied");
    pub const PERMISSION_REVOKED: Self = Self("permission.revoked");
    pub const PERMISSION_SCOPE_EXCEEDED: Self = Self("permission.scope_exceeded");
    pub const PERMISSION_APPROVAL_DENIED: Self = Self("permission.approval_denied");
    pub const RESOURCE_NOT_FOUND: Self = Self("resource.not_found");
    pub const RESOURCE_EXPIRED: Self = Self("resource.expired");
    pub const RESOURCE_DENIED: Self = Self("resource.denied");
    pub const RESOURCE_UNAVAILABLE: Self = Self("resource.unavailable");
    pub const RESOURCE_DIGEST_MISMATCH: Self = Self("resource.digest_mismatch");

    /// 全部 31 码，顺序与 `spec/07` §3/§4 一致。
    pub const ALL: [Self; 31] = [
        Self::INVALID_ARGUMENT,
        Self::CAPABILITY_UNAVAILABLE,
        Self::VERSION_NOT_SUPPORTED,
        Self::CONTRACT_MISMATCH,
        Self::EXECUTION_FAILED,
        Self::CANCELLED,
        Self::TIMED_OUT,
        Self::IDEMPOTENCY_CONFLICT,
        Self::OUTCOME_UNKNOWN,
        Self::BUDGET_EXCEEDED,
        Self::INTERNAL,
        Self::PROTOCOL_ERROR,
        Self::PROTOCOL_FRAME_TOO_LARGE,
        Self::PROTOCOL_DUPLICATE_KEY,
        Self::PROTOCOL_VERSION_UNSUPPORTED,
        Self::TRANSPORT_CLOSED,
        Self::TRANSPORT_TIMEOUT,
        Self::TRANSPORT_UNREACHABLE,
        Self::LIFECYCLE_NOT_READY,
        Self::LIFECYCLE_STOPPING,
        Self::LIFECYCLE_SHUTDOWN_TIMEOUT,
        Self::LIFECYCLE_UNSUPPORTED_OPERATION,
        Self::PERMISSION_DENIED,
        Self::PERMISSION_REVOKED,
        Self::PERMISSION_SCOPE_EXCEEDED,
        Self::PERMISSION_APPROVAL_DENIED,
        Self::RESOURCE_NOT_FOUND,
        Self::RESOURCE_EXPIRED,
        Self::RESOURCE_DENIED,
        Self::RESOURCE_UNAVAILABLE,
        Self::RESOURCE_DIGEST_MISMATCH,
    ];

    pub fn as_str(self) -> &'static str {
        self.0
    }

    /// 解析 wire 码；未知码返回 `None`。
    pub fn parse(value: &str) -> Option<Self> {
        lookup_code(value).map(|info| Self(info.code))
    }

    pub fn layer(self) -> ErrorLayer {
        lookup_code(self.0)
            .and_then(|info| ErrorLayer::parse(info.layer))
            .unwrap_or(ErrorLayer::Contract)
    }

    pub fn retryable(self) -> bool {
        lookup_code(self.0)
            .map(|info| info.retryable)
            .unwrap_or(false)
    }

    pub fn exit_code(self) -> i32 {
        lookup_code(self.0)
            .map(|info| info.exit_code as i32)
            .unwrap_or(70)
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorLayer {
    Contract,
    Protocol,
    Lifecycle,
    Permission,
    Resource,
    Transport,
}

impl ErrorLayer {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorLayer::Contract => "contract",
            ErrorLayer::Protocol => "protocol",
            ErrorLayer::Lifecycle => "lifecycle",
            ErrorLayer::Permission => "permission",
            ErrorLayer::Resource => "resource",
            ErrorLayer::Transport => "transport",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "contract" => Some(ErrorLayer::Contract),
            "protocol" => Some(ErrorLayer::Protocol),
            "lifecycle" => Some(ErrorLayer::Lifecycle),
            "permission" => Some(ErrorLayer::Permission),
            "resource" => Some(ErrorLayer::Resource),
            "transport" => Some(ErrorLayer::Transport),
            _ => None,
        }
    }
}

/// Kernel / Provider 使用的错误构建器；转成 `ErrorObject` 后可直接进结果信封。
#[derive(Clone, Debug, PartialEq)]
pub struct KernelError {
    pub code: ErrorCode,
    pub message: String,
    pub details: Option<JsonValue>,
}

impl KernelError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
        }
    }

    /// 带 `details.reason` 的规范错误。
    pub fn invalid(reason: &str, message: impl Into<String>) -> Self {
        Self::new(ErrorCode::INVALID_ARGUMENT, message)
            .with_detail("reason", JsonValue::String(reason.to_string()))
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::INVALID_ARGUMENT, message)
    }

    pub fn capability_unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::CAPABILITY_UNAVAILABLE, message)
    }

    pub fn version_not_supported(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::VERSION_NOT_SUPPORTED, message)
    }

    pub fn execution_failed(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::EXECUTION_FAILED, message)
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::CANCELLED, message)
    }

    pub fn timed_out(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::TIMED_OUT, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::INTERNAL, message)
    }

    pub fn with_detail(mut self, key: &str, value: JsonValue) -> Self {
        self.details = Some(merge_details(self.details.take(), key, value));
        self
    }

    pub fn with_reason(self, reason: &str) -> Self {
        self.with_detail("reason", JsonValue::String(reason.to_string()))
    }

    pub fn with_details(mut self, details: JsonValue) -> Self {
        self.details = Some(details);
        self
    }

    pub fn code(&self) -> ErrorCode {
        self.code
    }
    pub fn layer(&self) -> ErrorLayer {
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
    pub fn details(&self) -> Option<&JsonValue> {
        self.details.as_ref()
    }

    /// 转成 spec/07 的错误对象。`retryAfterMs` 只有构造错误后显式补充时才有。
    pub fn to_error_object(&self) -> ErrorObject {
        ErrorObject {
            code: self.code,
            layer: self.code.layer(),
            retryable: self.code.retryable(),
            message: self.message.clone(),
            details: self.details.clone(),
            retry_after_ms: None,
        }
    }

    pub fn to_json(&self) -> JsonValue {
        self.to_error_object().to_json()
    }

    /// 把 M1 标准校验错误转为 Kernel 错误（码 + 可选 details.reason）。
    pub fn from_kitx(error: kitx_standard::KitxError) -> Self {
        let code = ErrorCode::parse(&error.code).unwrap_or(ErrorCode::INTERNAL);
        let mut converted = Self::new(code, error.message);
        if let Some(reason) = error.reason {
            converted = converted.with_reason(&reason);
        }
        converted
    }
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for KernelError {}

/// spec/07 的错误对象（wire 形状）。
#[derive(Clone, Debug, PartialEq)]
pub struct ErrorObject {
    pub code: ErrorCode,
    pub layer: ErrorLayer,
    pub retryable: bool,
    pub message: String,
    pub details: Option<JsonValue>,
    pub retry_after_ms: Option<u64>,
}

impl ErrorObject {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            layer: code.layer(),
            retryable: code.retryable(),
            message: message.into(),
            details: None,
            retry_after_ms: None,
        }
    }

    pub fn from_error(error: &KernelError) -> Self {
        error.to_error_object()
    }

    pub fn with_details(mut self, details: JsonValue) -> Self {
        self.details = Some(details);
        self
    }

    pub fn with_retry_after_ms(mut self, ms: u64) -> Self {
        self.retry_after_ms = Some(ms);
        self
    }

    pub fn to_json(&self) -> JsonValue {
        let mut obj = Obj::new()
            .str("code", self.code.as_str())
            .str("layer", self.layer.as_str())
            .bool("retryable", self.retryable)
            .str("message", self.message.clone());
        if let Some(details) = &self.details {
            obj = obj.value("details", details.clone());
        }
        if let Some(ms) = self.retry_after_ms {
            obj = obj.u64("retryAfterMs", ms);
        }
        obj.build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_standard::error_object::validate_error_object;

    #[test]
    fn codes_cover_the_whole_spec_table() {
        assert_eq!(ErrorCode::ALL.len(), 31);
        let mut names: Vec<&str> = ErrorCode::ALL.iter().map(|c| c.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 31);
        for code in ErrorCode::ALL {
            assert_eq!(ErrorCode::parse(code.as_str()), Some(code));
        }
        assert_eq!(ErrorCode::INVALID_ARGUMENT.exit_code(), 2);
        assert_eq!(ErrorCode::PERMISSION_DENIED.exit_code(), 8);
        assert_eq!(ErrorCode::OUTCOME_UNKNOWN.exit_code(), 13);
        assert_eq!(ErrorCode::INTERNAL.exit_code(), 70);
        assert_eq!(ErrorCode::PERMISSION_DENIED.layer(), ErrorLayer::Permission);
        assert!(ErrorCode::TRANSPORT_UNREACHABLE.retryable());
        assert!(ErrorCode::parse("not_a_code").is_none());
    }

    #[test]
    fn error_objects_validate_against_the_standard() {
        for code in ErrorCode::ALL {
            let error = KernelError::new(code, "synthetic failure");
            let json = error.to_json();
            validate_error_object(&json).expect("error object must validate");
            assert_eq!(
                json.lookup("layer").and_then(|v| v.as_str()),
                Some(code.layer().as_str())
            );
        }
        let detailed = KernelError::invalid("missing", "missing required parameter: name")
            .with_detail("parameter", JsonValue::String("name".to_string()));
        let json = detailed.to_json();
        validate_error_object(&json).unwrap();
        assert_eq!(
            json.lookup("details")
                .and_then(|d| d.lookup("reason"))
                .and_then(|v| v.as_str()),
            Some("missing")
        );
    }
}
