//! 账户副本 / LAP / 同步边界的错误类型。

use std::fmt;

/// 副本、状态合并、LAP 缓存与快照安装的错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplicaError {
    /// 标识字段不合法（空、过长、含空白或控制字符）。
    InvalidIdentifier { field: String, detail: String },
    /// 操作 / 快照 / 请求的 `(issuerId, accountId)` 与本副本不一致。
    ScopeMismatch { expected: String, found: String },
    /// 操作信封结构不合法（缺字段、sequence=0 等）。
    InvalidEnvelope { detail: String },
    /// 已知操作类型的 payload 不合法。
    InvalidPayload { detail: String },
    /// 本库不认识的操作类型（`type`）。
    UnknownOperationKind { kind: String },
    /// 该操作需要权威确认，不允许在离线副本上乐观提交（07 §4）。
    RequiresAuthority { kind: String },
    /// 同一 operationId 出现不同内容（同 ID 异内容必须拒绝，不覆盖）。
    OperationIdReuse { operation_id: String },
    /// 回执 / 查询引用了一个本副本没有记录的操作。
    UnknownOperationId { operation_id: String },
    /// 没有任何可用副本或持久化日志可供新 LAP 恢复。
    NoRecoverySource,
    /// 快照 / 恢复来源的结构不合法。
    InvalidSnapshot { detail: String },
}

impl fmt::Display for ReplicaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReplicaError::InvalidIdentifier { field, detail } => {
                write!(f, "invalid identifier `{field}`: {detail}")
            }
            ReplicaError::ScopeMismatch { expected, found } => {
                write!(
                    f,
                    "account scope mismatch: expected {expected}, found {found}"
                )
            }
            ReplicaError::InvalidEnvelope { detail } => {
                write!(f, "invalid operation envelope: {detail}")
            }
            ReplicaError::InvalidPayload { detail } => {
                write!(f, "invalid operation payload: {detail}")
            }
            ReplicaError::UnknownOperationKind { kind } => {
                write!(f, "unknown operation type: {kind}")
            }
            ReplicaError::RequiresAuthority { kind } => {
                write!(
                    f,
                    "operation type {kind} requires authoritative confirmation"
                )
            }
            ReplicaError::OperationIdReuse { operation_id } => {
                write!(
                    f,
                    "operationId {operation_id} was already used with different content"
                )
            }
            ReplicaError::UnknownOperationId { operation_id } => {
                write!(f, "unknown operationId: {operation_id}")
            }
            ReplicaError::NoRecoverySource => {
                write!(f, "no replica or log available for LAP recovery")
            }
            ReplicaError::InvalidSnapshot { detail } => write!(f, "invalid snapshot: {detail}"),
        }
    }
}

impl std::error::Error for ReplicaError {}

/// CAP 传输 / 协议层错误（HTTP 5xx、断网、响应不合法等）。不是业务拒绝；业务拒绝在 `OperationReceipt`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorityError {
    pub code: String,
    pub message: String,
    /// CAP HTTP 错误对象对应的状态码；非 HTTP 错误为 None。
    pub status: Option<u16>,
    /// CAP 错误对象的 retryable 标志。
    pub retryable: bool,
    /// CAP 错误对象 / `Retry-After` 的退避毫秒数。
    pub retry_after_ms: Option<u64>,
    /// CAP 错误对象 `details.kind`（账户域细分：denied / revoked / device_revoked / account_mismatch ...）。
    pub details_kind: Option<String>,
}

impl AuthorityError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            status: None,
            retryable: false,
            retry_after_ms: None,
            details_kind: None,
        }
    }

    pub fn unsupported(what: impl Into<String>) -> Self {
        Self::new("unsupported", what)
    }

    /// 传输层错误（连接失败、超时、响应不完整、scheme 不支持等）。
    pub fn transport(message: impl Into<String>) -> Self {
        Self::new("transport_error", message)
    }

    pub fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }

    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn with_retry_after(mut self, retry_after_ms: u64) -> Self {
        self.retry_after_ms = Some(retry_after_ms);
        self
    }

    pub fn with_details_kind(mut self, details_kind: impl Into<String>) -> Self {
        self.details_kind = Some(details_kind.into());
        self
    }
}

impl fmt::Display for AuthorityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "authority error ({}): {}", self.code, self.message)
    }
}

impl std::error::Error for AuthorityError {}
