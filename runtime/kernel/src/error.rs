//! 结构化错误与稳定 wire code。
//!
//! 7 个 code 与 `examples/hello-kitx/contract/manifests/error-codes.json` 一致：
//! `invalid_argument` / `capability_unavailable` / `version_not_supported` / `execution_failed` /
//! `cancelled` / `timed_out` / `internal`。其中 `timed_out` 在 M0 是保留码（Node 不主动产生），
//! M2 由 Kernel 的调用截止时间产生。

use std::fmt;

use crate::json::JsonValue;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    InvalidArgument,
    CapabilityUnavailable,
    VersionNotSupported,
    ExecutionFailed,
    Cancelled,
    TimedOut,
    Internal,
}

impl ErrorCode {
    pub const ALL: [ErrorCode; 7] = [
        ErrorCode::InvalidArgument,
        ErrorCode::CapabilityUnavailable,
        ErrorCode::VersionNotSupported,
        ErrorCode::ExecutionFailed,
        ErrorCode::Cancelled,
        ErrorCode::TimedOut,
        ErrorCode::Internal,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidArgument => "invalid_argument",
            ErrorCode::CapabilityUnavailable => "capability_unavailable",
            ErrorCode::VersionNotSupported => "version_not_supported",
            ErrorCode::ExecutionFailed => "execution_failed",
            ErrorCode::Cancelled => "cancelled",
            ErrorCode::TimedOut => "timed_out",
            ErrorCode::Internal => "internal",
        }
    }

    pub fn exit_code(self) -> i32 {
        match self {
            ErrorCode::InvalidArgument => 2,
            ErrorCode::CapabilityUnavailable => 3,
            ErrorCode::VersionNotSupported => 4,
            ErrorCode::ExecutionFailed => 5,
            ErrorCode::Cancelled => 6,
            ErrorCode::TimedOut => 7,
            ErrorCode::Internal => 70,
        }
    }

    pub fn from_wire(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|code| code.as_str() == value)
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvocationError {
    code: ErrorCode,
    message: String,
}

impl InvocationError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgument, message)
    }

    pub fn capability_unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::CapabilityUnavailable, message)
    }

    pub fn version_not_supported(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::VersionNotSupported, message)
    }

    pub fn execution_failed(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ExecutionFailed, message)
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Cancelled, message)
    }

    pub fn timed_out(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::TimedOut, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    pub fn code(&self) -> ErrorCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn exit_code(&self) -> i32 {
        self.code.exit_code()
    }

    pub fn to_json(&self) -> JsonValue {
        JsonValue::object()
            .with("code", JsonValue::String(self.code.as_str().to_string()))
            .with("message", JsonValue::String(self.message.clone()))
    }
}

impl fmt::Display for InvocationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for InvocationError {}
