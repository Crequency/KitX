//! 统一错误类型与稳定错误码。
//!
//! 本 crate 同时服务会话存储与长期记忆存储；错误码前缀区分 session / memory。

use std::fmt;
use std::path::{Path, PathBuf};

/// 会话 / 长期记忆存储错误。
#[derive(Debug)]
pub enum SessionError {
    /// 文件系统 I/O 失败；op 为稳定的操作名。
    Io {
        op: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
    /// 标识符不合法（例如会话 id 含路径分隔符）。
    InvalidId {
        kind: &'static str,
        value: String,
        reason: String,
    },
    /// 调用参数不合法（空 kind、超长字段等）。
    InvalidArgument(String),
    /// 请求的实体不存在。
    NotFound { entity: &'static str, id: String },
    /// 创建时已存在同 id 的实体。
    AlreadyExists { entity: &'static str, id: String },
    /// 会话正被其他写者占用（LockMode::Reject）。
    Locked { resource: String },
    /// 排队等待锁超时（LockMode::Queue）。
    LockTimeout { resource: String, timeout_ms: u64 },
    /// 持久化数据损坏，或缺少必要的伴随文件。fail-closed；需要显式恢复。
    Corrupt {
        file: PathBuf,
        line: Option<usize>,
        offset: Option<u64>,
        detail: String,
    },
    /// 同一 entryId 重放，但 kind / payload / group 等不一致。
    IdempotencyConflict { entry_id: String },
    /// active turn lease 冲突 / 缺失 / 过期 / leaseId 不匹配；fail-closed。
    TurnLeaseConflict { detail: String },
    /// 复合失败：主操作失败且清理动作也失败，保留双错上下文（code 沿用主错）。
    Compound {
        primary: Box<SessionError>,
        secondary: Box<SessionError>,
    },
    /// expected_revision 与当前时间线不一致。
    RevisionConflict { expected: u64, actual: u64 },
    /// 工作流草稿确认状态不允许该动作（例如已确认后再拒绝）。
    InvalidTransition {
        entity: String,
        from: &'static str,
        action: &'static str,
    },
    /// 确认凭证被拒绝：不可审计确认的唯一失败出口。
    ///
    /// `reason` 是稳定子码（见 confirm::REASON_*），日志 / UI 可据此分支；
    /// `detail` 只描述事实，不含 token。
    ConfirmationRejected {
        reason: &'static str,
        detail: String,
    },
    /// redaction hook 返回错误：写入被中止（fail-closed）。
    RedactionRejected { detail: String },
    /// 内部编码失败（不应发生）。
    Serialization { detail: String },
}

impl SessionError {
    /// 稳定错误码；日志 / UI 可据此分支，不依赖 Display 文本。
    pub fn code(&self) -> &'static str {
        match self {
            SessionError::Io { .. } => "session.io",
            SessionError::InvalidId { .. } => "session.invalid_id",
            SessionError::InvalidArgument(_) => "session.invalid_argument",
            SessionError::NotFound { .. } => "session.not_found",
            SessionError::AlreadyExists { .. } => "session.already_exists",
            SessionError::Locked { .. } => "session.locked",
            SessionError::LockTimeout { .. } => "session.lock_timeout",
            SessionError::Corrupt { .. } => "session.corrupt",
            SessionError::IdempotencyConflict { .. } => "session.idempotency_conflict",
            SessionError::TurnLeaseConflict { .. } => "session.turn_lease_conflict",
            SessionError::Compound { primary, .. } => primary.code(),
            SessionError::RevisionConflict { .. } => "session.revision_conflict",
            SessionError::InvalidTransition { .. } => "memory.invalid_transition",
            SessionError::ConfirmationRejected { .. } => "session.confirmation_rejected",
            SessionError::RedactionRejected { .. } => "session.redaction_rejected",
            SessionError::Serialization { .. } => "session.serialization",
        }
    }

    pub(crate) fn io(op: &'static str, path: &Path, source: std::io::Error) -> Self {
        SessionError::Io {
            op,
            path: path.to_path_buf(),
            source,
        }
    }

    /// 确认凭证的稳定拒绝子码（非确认类错误返回 None）。
    pub fn confirmation_reason(&self) -> Option<&'static str> {
        match self {
            // `self` 是引用：字段绑定会多一层引用，解引用后类型才是 &'static str。
            SessionError::ConfirmationRejected { reason, .. } => Some(*reason),
            SessionError::Compound { primary, .. } => primary.confirmation_reason(),
            _ => None,
        }
    }

    /// 是否属于锁竞争类错误（可直接重试）。
    pub fn is_lock_contention(&self) -> bool {
        match self {
            SessionError::Locked { .. } | SessionError::LockTimeout { .. } => true,
            SessionError::Compound { primary, .. } => primary.is_lock_contention(),
            _ => false,
        }
    }
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::Io { op, path, source } => {
                write!(f, "{op} failed at {}: {source}", path.display())
            }
            SessionError::InvalidId {
                kind,
                value,
                reason,
            } => {
                write!(f, "invalid {kind} id {value:?}: {reason}")
            }
            SessionError::InvalidArgument(detail) => write!(f, "invalid argument: {detail}"),
            SessionError::NotFound { entity, id } => write!(f, "{entity} {id:?} does not exist"),
            SessionError::AlreadyExists { entity, id } => {
                write!(f, "{entity} {id:?} already exists")
            }
            SessionError::Locked { resource } => {
                write!(f, "resource {resource:?} is locked by another writer")
            }
            SessionError::LockTimeout {
                resource,
                timeout_ms,
            } => write!(
                f,
                "timed out after {timeout_ms} ms waiting for lock on {resource:?}"
            ),
            SessionError::Corrupt {
                file,
                line,
                offset,
                detail,
            } => match (line, offset) {
                (Some(line), Some(offset)) => write!(
                    f,
                    "corrupt data in {} at line {line} (byte offset {offset}): {detail}",
                    file.display()
                ),
                _ => write!(f, "corrupt data in {}: {detail}", file.display()),
            },
            SessionError::IdempotencyConflict { entry_id } => {
                write!(f, "entryId {entry_id:?} was reused with different content")
            }
            SessionError::TurnLeaseConflict { detail } => {
                write!(f, "turn lease conflict: {detail}")
            }
            SessionError::Compound { primary, secondary } => {
                write!(f, "{primary}; additionally: {secondary}")
            }
            SessionError::RevisionConflict { expected, actual } => {
                write!(f, "revision conflict: expected {expected}, actual {actual}")
            }
            SessionError::InvalidTransition {
                entity,
                from,
                action,
            } => write!(f, "cannot {action} {entity} from state {from:?}"),
            SessionError::ConfirmationRejected { reason, detail } => {
                write!(f, "confirmation rejected ({reason}): {detail}")
            }
            SessionError::RedactionRejected { detail } => {
                write!(f, "redaction hook rejected the write: {detail}")
            }
            SessionError::Serialization { detail } => write!(f, "serialization error: {detail}"),
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SessionError::Io { source, .. } => Some(source),
            SessionError::Compound { primary, .. } => primary.source(),
            _ => None,
        }
    }
}
