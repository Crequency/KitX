//! 结构化错误：仅覆盖治理层会产生的码，字段与 standard/spec/07 的 ErrorObject 对齐。
//!
//! 本 crate 不依赖 serde 或 kitx-standard；提供访问器与 JSON 字符串输出，
//! 由 Kernel/Node 适配到自己的 JsonValue。

use std::fmt;

/// 治理层能够产生的错误码。其余码由 Kernel/Provider 产生。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    InvalidArgument,
    PermissionDenied,
    PermissionRevoked,
    PermissionScopeExceeded,
    PermissionApprovalDenied,
    ResourceNotFound,
    ResourceExpired,
    ResourceDenied,
    ResourceUnavailable,
    ResourceDigestMismatch,
    TimedOut,
    Internal,
}

impl ErrorCode {
    pub const ALL: [ErrorCode; 12] = [
        ErrorCode::InvalidArgument,
        ErrorCode::PermissionDenied,
        ErrorCode::PermissionRevoked,
        ErrorCode::PermissionScopeExceeded,
        ErrorCode::PermissionApprovalDenied,
        ErrorCode::ResourceNotFound,
        ErrorCode::ResourceExpired,
        ErrorCode::ResourceDenied,
        ErrorCode::ResourceUnavailable,
        ErrorCode::ResourceDigestMismatch,
        ErrorCode::TimedOut,
        ErrorCode::Internal,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidArgument => "invalid_argument",
            ErrorCode::PermissionDenied => "permission.denied",
            ErrorCode::PermissionRevoked => "permission.revoked",
            ErrorCode::PermissionScopeExceeded => "permission.scope_exceeded",
            ErrorCode::PermissionApprovalDenied => "permission.approval_denied",
            ErrorCode::ResourceNotFound => "resource.not_found",
            ErrorCode::ResourceExpired => "resource.expired",
            ErrorCode::ResourceDenied => "resource.denied",
            ErrorCode::ResourceUnavailable => "resource.unavailable",
            ErrorCode::ResourceDigestMismatch => "resource.digest_mismatch",
            ErrorCode::TimedOut => "timed_out",
            ErrorCode::Internal => "internal",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|code| code.as_str() == value)
    }

    /// spec/07 §2 的 layer。
    pub fn layer(self) -> &'static str {
        match self {
            ErrorCode::InvalidArgument | ErrorCode::TimedOut | ErrorCode::Internal => "contract",
            ErrorCode::PermissionDenied
            | ErrorCode::PermissionRevoked
            | ErrorCode::PermissionScopeExceeded
            | ErrorCode::PermissionApprovalDenied => "permission",
            ErrorCode::ResourceNotFound
            | ErrorCode::ResourceExpired
            | ErrorCode::ResourceDenied
            | ErrorCode::ResourceUnavailable
            | ErrorCode::ResourceDigestMismatch => "resource",
        }
    }

    /// spec/07 §3/§4 的 retryable。治理层的不可用/摘要不符可重试，其余不可。
    pub fn retryable(self) -> bool {
        matches!(
            self,
            ErrorCode::ResourceUnavailable | ErrorCode::ResourceDigestMismatch
        )
    }

    /// spec/07 §8 的退出码（permission.*=8，resource.*=9，invalid_argument=2）。
    pub fn exit_code(self) -> i32 {
        match self {
            ErrorCode::InvalidArgument => 2,
            ErrorCode::TimedOut => 7,
            ErrorCode::PermissionDenied
            | ErrorCode::PermissionRevoked
            | ErrorCode::PermissionScopeExceeded
            | ErrorCode::PermissionApprovalDenied => 8,
            ErrorCode::ResourceNotFound
            | ErrorCode::ResourceExpired
            | ErrorCode::ResourceDenied
            | ErrorCode::ResourceUnavailable
            | ErrorCode::ResourceDigestMismatch => 9,
            ErrorCode::Internal => 70,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// details.limit 的值：数字或短文本（不得放敏感数据）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LimitValue {
    Number(u64),
    Text(String),
}

impl LimitValue {
    fn to_json(&self) -> String {
        match self {
            LimitValue::Number(value) => value.to_string(),
            LimitValue::Text(value) => format!("\"{}\"", escape_json(value)),
        }
    }
}

/// details.limit：命中的约束项。name 取自 spec/09 的约束字段名。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limit {
    pub name: &'static str,
    pub value: LimitValue,
}

/// spec/07 §6 的 details 已知键子集；reason 只使用 §6.1 冻结词表。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrorDetails {
    /// 冻结词表之一：quota_exceeded / outside_time_window / principal_disabled / ...
    pub reason: Option<&'static str>,
    /// 缺的能力（"capability@major"）或资源模式（"kind:pattern"）。
    pub missing: Vec<String>,
    /// 超限项：{"name":"maxCalls","value":1}。
    pub limit: Option<Limit>,
    /// 相关 Grant（绝不包含输入原文）。
    pub grant_id: Option<String>,
    /// 失效的转授权链跳（delegationChain 中的 grantId）。
    pub chain_grant_id: Option<String>,
    pub parameter: Option<String>,
    pub field: Option<String>,
}

impl ErrorDetails {
    pub fn is_empty(&self) -> bool {
        self.reason.is_none()
            && self.missing.is_empty()
            && self.limit.is_none()
            && self.grant_id.is_none()
            && self.chain_grant_id.is_none()
            && self.parameter.is_none()
            && self.field.is_none()
    }

    fn to_json(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(reason) = self.reason {
            parts.push(format!("\"reason\":\"{}\"", escape_json(reason)));
        }
        if !self.missing.is_empty() {
            let items: Vec<String> = self
                .missing
                .iter()
                .map(|item| format!("\"{}\"", escape_json(item)))
                .collect();
            parts.push(format!("\"missing\":[{}]", items.join(",")));
        }
        if let Some(limit) = &self.limit {
            parts.push(format!(
                "\"limit\":{{\"name\":\"{}\",\"value\":{}}}",
                escape_json(limit.name),
                limit.value.to_json()
            ));
        }
        if let Some(grant_id) = &self.grant_id {
            parts.push(format!("\"grantId\":\"{}\"", escape_json(grant_id)));
        }
        if let Some(chain_grant_id) = &self.chain_grant_id {
            parts.push(format!(
                "\"chainGrantId\":\"{}\"",
                escape_json(chain_grant_id)
            ));
        }
        if let Some(parameter) = &self.parameter {
            parts.push(format!("\"parameter\":\"{}\"", escape_json(parameter)));
        }
        if let Some(field) = &self.field {
            parts.push(format!("\"field\":\"{}\"", escape_json(field)));
        }
        format!("{{{}}}", parts.join(","))
    }
}

/// 治理层拒绝/失败原因。可直接映射为 spec/07 的错误对象。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GovernanceError {
    code: ErrorCode,
    message: String,
    details: ErrorDetails,
}

impl GovernanceError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: ErrorDetails::default(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgument, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    pub fn permission_denied(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::PermissionDenied, message)
    }

    pub fn permission_revoked(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::PermissionRevoked, message)
    }

    pub fn scope_exceeded(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::PermissionScopeExceeded, message)
    }

    pub fn resource(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(code, message)
    }

    pub fn with_reason(mut self, reason: &'static str) -> Self {
        self.details.reason = Some(reason);
        self
    }

    pub fn with_missing(mut self, missing: Vec<String>) -> Self {
        self.details.missing = missing;
        self
    }

    pub fn with_limit(mut self, name: &'static str, value: LimitValue) -> Self {
        self.details.limit = Some(Limit { name, value });
        self
    }

    pub fn with_limit_number(self, name: &'static str, value: u64) -> Self {
        self.with_limit(name, LimitValue::Number(value))
    }

    pub fn with_limit_text(self, name: &'static str, value: impl Into<String>) -> Self {
        self.with_limit(name, LimitValue::Text(value.into()))
    }

    pub fn with_grant_id(mut self, grant_id: impl Into<String>) -> Self {
        self.details.grant_id = Some(grant_id.into());
        self
    }

    pub fn with_chain_grant_id(mut self, grant_id: impl Into<String>) -> Self {
        self.details.chain_grant_id = Some(grant_id.into());
        self
    }

    pub fn with_parameter(mut self, parameter: impl Into<String>) -> Self {
        self.details.parameter = Some(parameter.into());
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

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn exit_code(&self) -> i32 {
        self.code.exit_code()
    }

    pub fn details(&self) -> &ErrorDetails {
        &self.details
    }

    /// 输出 spec/07 §1 的错误对象（details 为空时省略该键）。
    pub fn to_json_string(&self) -> String {
        let mut out = format!(
            "{{\"code\":\"{}\",\"layer\":\"{}\",\"retryable\":{},\"message\":\"{}\"",
            self.code.as_str(),
            self.code.layer(),
            self.code.retryable(),
            escape_json(&self.message)
        );
        if !self.details.is_empty() {
            out.push_str(&format!(",\"details\":{}", self.details.to_json()));
        }
        out.push('}');
        out
    }
}

impl fmt::Display for GovernanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for GovernanceError {}

/// 最小 JSON 字符串转义（不引入 serde）。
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
