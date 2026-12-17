//! Remote 层结构化错误：沿用 kitx-kernel 的 31 个标准错误码与 `ErrorObject` 形状。
//!
//! 远程特有失败不发明新错误码，而是给标准错误码加稳定的 `details.reason`：
//! - `protocol.error` + `replay_detected` / `invalid_nonce` / `unexpected_frame`
//! - `permission.denied` + `remote_authentication_failed` / `session_binding_mismatch` / `peer_identity_mismatch`
//! - `timed_out` + `deadline_exceeded`（入站信封已过 deadline）
//! - `capability_unavailable` + `no_remote_candidate`
//!
//! 这样调用方既能按标准错误码做决策，也能拿到可审计的稳定原因。

use std::fmt;

use kitx_governance::GovernanceError;
use kitx_kernel::{ErrorCode, ErrorObject, KernelError};
use kitx_standard::json::JsonValue;
use kitx_standard::KitxError;

use crate::util::{obj, opt_u64, req_str};

#[derive(Clone, Debug, PartialEq)]
pub struct RemoteError {
    pub code: ErrorCode,
    pub message: String,
    pub details: Option<JsonValue>,
    pub retry_after_ms: Option<u64>,
}

impl RemoteError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
            retry_after_ms: None,
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::INVALID_ARGUMENT, message)
    }

    pub fn invalid(reason: &str, message: impl Into<String>) -> Self {
        Self::invalid_argument(message).with_reason(reason)
    }

    pub fn protocol(reason: &str, message: impl Into<String>) -> Self {
        Self::new(ErrorCode::PROTOCOL_ERROR, message).with_reason(reason)
    }

    pub fn permission_denied(reason: &str, message: impl Into<String>) -> Self {
        Self::new(ErrorCode::PERMISSION_DENIED, message).with_reason(reason)
    }

    pub fn scope_exceeded(reason: &str, message: impl Into<String>) -> Self {
        Self::new(ErrorCode::PERMISSION_SCOPE_EXCEEDED, message).with_reason(reason)
    }

    pub fn timed_out(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::TIMED_OUT, message)
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::CANCELLED, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::INTERNAL, message)
    }

    pub fn transport_unreachable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::TRANSPORT_UNREACHABLE, message)
    }

    pub fn resource(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(code, message)
    }

    pub fn with_details(mut self, details: JsonValue) -> Self {
        self.details = Some(details);
        self
    }

    pub fn with_detail(mut self, key: &str, value: JsonValue) -> Self {
        let existing = self.details.take();
        self.details = Some(match existing {
            Some(JsonValue::Object(mut pairs)) => {
                pairs.push((key.to_string(), value));
                JsonValue::Object(pairs)
            }
            Some(other) => obj(vec![("detail", other), (key, value)]),
            None => obj(vec![(key, value)]),
        });
        self
    }

    pub fn with_reason(self, reason: &str) -> Self {
        self.with_detail("reason", JsonValue::String(reason.to_string()))
    }

    pub fn with_retry_after_ms(mut self, retry_after_ms: u64) -> Self {
        self.retry_after_ms = Some(retry_after_ms);
        self
    }

    /// 用于日志与审计的稳定原因（`details.reason`）。
    pub fn reason(&self) -> Option<&str> {
        self.details
            .as_ref()
            .and_then(|details| details.lookup("reason"))
            .and_then(|value| value.as_str())
    }

    pub fn to_error_object(&self) -> ErrorObject {
        let mut object = ErrorObject::new(self.code, self.message.clone());
        if let Some(details) = &self.details {
            object = object.with_details(details.clone());
        }
        if let Some(retry_after_ms) = self.retry_after_ms {
            object = object.with_retry_after_ms(retry_after_ms);
        }
        object
    }

    pub fn to_json(&self) -> JsonValue {
        self.to_error_object().to_json()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, RemoteError> {
        let code_text = req_str(value, "code")?;
        let code = ErrorCode::parse(&code_text).ok_or_else(|| {
            RemoteError::protocol(
                "unknown_error_code",
                format!("unknown error code `{code_text}`"),
            )
        })?;
        let message = req_str(value, "message")?;
        let details = match value.lookup("details") {
            None | Some(JsonValue::Null) => None,
            Some(details) => Some(details.clone()),
        };
        let retry_after_ms = opt_u64(value, "retryAfterMs")?;
        Ok(Self {
            code,
            message,
            details,
            retry_after_ms,
        })
    }
}

impl fmt::Display for RemoteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for RemoteError {}

impl From<KernelError> for RemoteError {
    fn from(error: KernelError) -> Self {
        Self {
            code: error.code,
            message: error.message,
            details: error.details,
            retry_after_ms: None,
        }
    }
}

impl From<GovernanceError> for RemoteError {
    fn from(error: GovernanceError) -> Self {
        let code = ErrorCode::parse(error.code_str()).unwrap_or(ErrorCode::INTERNAL);
        let details = kitx_standard::json::parse_json(&error.to_json_string())
            .ok()
            .and_then(|value| value.lookup("details").cloned());
        Self {
            code,
            message: error.message().to_string(),
            details,
            retry_after_ms: None,
        }
    }
}

impl From<KitxError> for RemoteError {
    fn from(error: KitxError) -> Self {
        let code = ErrorCode::parse(&error.code).unwrap_or(ErrorCode::INTERNAL);
        let mut converted = Self {
            code,
            message: error.message,
            details: None,
            retry_after_ms: None,
        };
        if let Some(reason) = error.reason {
            converted = converted.with_reason(&reason);
        }
        converted
    }
}
