//! KXP 安装层的结构化错误。
//!
//! 形状与 standard/spec/07 的错误对象一致；`code` 为 M2 新拟的宿主层码
//! `lifecycle.package_*`（spec/07 允许新增宿主层码；细分原因放 details.reason）。

use std::fmt;

use kitx_standard::json::JsonValue;

use crate::jsonutil::{bool_value, object, string};

pub const CODE_INVALID: &str = "lifecycle.package_invalid";
pub const CODE_DIGEST_MISMATCH: &str = "lifecycle.package_digest_mismatch";
pub const CODE_UNSUPPORTED_VERSION: &str = "lifecycle.package_unsupported_version";
pub const CODE_SIGNATURE_REQUIRED: &str = "lifecycle.package_signature_required";
pub const CODE_NOT_FOUND: &str = "lifecycle.package_not_found";
pub const CODE_CONFLICT: &str = "lifecycle.package_conflict";
pub const CODE_IO: &str = "lifecycle.package_io_error";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageError {
    /// 稳定的跨端错误码，例如 lifecycle.package_invalid。
    pub code: &'static str,
    /// 机器可读的细分原因，对应错误对象的 details.reason。
    pub reason: &'static str,
    /// 单行英文稳定短语；不含绝对路径、主机名或凭据。
    pub message: String,
}

impl PackageError {
    pub fn new(code: &'static str, reason: &'static str, message: impl Into<String>) -> Self {
        PackageError {
            code,
            reason,
            message: message.into(),
        }
    }

    pub fn invalid(reason: &'static str, message: impl Into<String>) -> Self {
        Self::new(CODE_INVALID, reason, message)
    }

    pub fn digest_mismatch(reason: &'static str, message: impl Into<String>) -> Self {
        Self::new(CODE_DIGEST_MISMATCH, reason, message)
    }

    pub fn unsupported(reason: &'static str, message: impl Into<String>) -> Self {
        Self::new(CODE_UNSUPPORTED_VERSION, reason, message)
    }

    pub fn signature_required(reason: &'static str, message: impl Into<String>) -> Self {
        Self::new(CODE_SIGNATURE_REQUIRED, reason, message)
    }

    pub fn not_found(reason: &'static str, message: impl Into<String>) -> Self {
        Self::new(CODE_NOT_FOUND, reason, message)
    }

    pub fn conflict(reason: &'static str, message: impl Into<String>) -> Self {
        Self::new(CODE_CONFLICT, reason, message)
    }

    pub fn io(error: std::io::Error) -> Self {
        Self::new(
            CODE_IO,
            "io_error",
            format!("package store i/o error ({:?})", error.kind()),
        )
    }

    /// 与 standard/spec/07 的 layer 字段对齐：安装层归属 lifecycle。
    pub fn layer(&self) -> &'static str {
        "lifecycle"
    }

    pub fn retryable(&self) -> bool {
        false
    }

    /// standard/spec/07 的错误对象：{code, layer, retryable, message, details:{reason}}。
    pub fn to_json_value(&self) -> JsonValue {
        object(vec![
            ("code", string(self.code)),
            ("layer", string(self.layer())),
            ("retryable", bool_value(self.retryable())),
            ("message", string(self.message.clone())),
            ("details", object(vec![("reason", string(self.reason))])),
        ])
    }

    pub fn to_json_string(&self) -> String {
        kitx_standard::json::to_json_string(&self.to_json_value())
    }
}

impl fmt::Display for PackageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} [{}]: {}", self.code, self.reason, self.message)
    }
}

impl std::error::Error for PackageError {}

impl From<std::io::Error> for PackageError {
    fn from(error: std::io::Error) -> Self {
        PackageError::io(error)
    }
}
