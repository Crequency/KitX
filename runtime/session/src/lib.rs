//! KitX M4 Agent Runtime 会话与记忆（crate 名 kitx-agent-session）。
//!
//! 范围（对齐 06 §5、08 §7、capability-and-workflow）：
//! - 会话时间线 transcript.jsonl：单写者会话锁、显式 seq、entryId 幂等重放、只读快照；
//! - 会话语义：SessionId、创建 / 恢复、上下文窗口裁剪、敏感字段 redaction hook；
//! - 长期记忆：用户偏好、Workflow 草稿（pending / confirmed / rejected）、来源与时间、查询与清除；
//! - 可审计确认（P1-5）：宿主签发一次性凭证 → `confirm_draft` 逐项校验（token 摘要 / 一次性 /
//!   过期 / principal / 草稿内容 / scope）→ confirmed 事实带 confirmationId 落盘；旧布尔式路径
//!   降级为 `confirm_draft_unverified`，其确认事实标成 legacy-unverified、不可用于验收；
//! - 损坏恢复：尾行断裂自动截断；完整行损坏显式 recover_session 隔离后续字节；记忆快照损坏 fail-closed。
//!
//! 明确不做：
//! - 不实现 host Node 所有权鉴权 / 跨设备写入限制（hostNodeId 只是元数据；kitx-fs 只读暴露）；
//! - 不实现模型 tokenizer、模型调用、权限 Grant、Workflow IR 校验 / 保存；
//! - 不提供安全擦除（clear 只是逻辑删除 + 原子覆盖快照）；
//! - 不自动确认草稿，不自动把 Trace 变成 Workflow 或自动授予权限；
//! - 不鉴权：本 crate 不判断「谁有权调用 begin_confirmation」，那是 host（Node / CLI）的职责；
//!   凭证不可自签靠的是「32 字节随机 token 只出现在 begin_confirmation 的返回值里」。
//!
//! 存储目录（两个根由 Node 数据目录派生；本 crate 不写死 Node 路径）：
//! - <node-data>/sessions/<id>/{session.json, transcript.jsonl, session.lock, quarantine/}
//! - <node-data>/memory/{memory.json, memory.lock}

#![forbid(unsafe_code)]

pub mod clock;
pub mod confirm;
pub mod context;
pub mod error;
pub mod ids;
pub mod lock;
pub mod memory;
pub mod redact;
pub mod store;
pub mod transcript;

mod fsutil;
mod jsonutil;
#[cfg(test)]
mod test_support;

pub use clock::{Clock, ManualClock, SystemClock};
pub use confirm::{
    ConfirmationChallenge, ConfirmationCredential, ConfirmationEvidence, ConfirmationRecord,
    ConfirmationState, NewConfirmation, CONFIRMATION_TOKEN_HEX_CHARS, CONFIRM_DRAFT_SCOPE,
    DEFAULT_CONFIRMATION_TTL_MS, MAX_CONFIRMATION_ID_LEN, MAX_CONFIRMATION_SCOPE_CHARS,
    MAX_CONFIRMATION_TTL_MS, MAX_DISPLAY_DIGEST_CHARS, REASON_DRAFT, REASON_DRAFT_CHANGED,
    REASON_EXPIRED, REASON_FORGED, REASON_PRINCIPAL, REASON_REPLAYED, REASON_REVOKED, REASON_SCOPE,
    REASON_UNKNOWN,
};
pub use context::{
    context_window, entry_token_cost, estimate_tokens, ContextWindow, ContextWindowPolicy,
};
pub use error::SessionError;
pub use ids::{SessionId, MAX_DRAFT_ID_LEN, MAX_ENTRY_ID_LEN, MAX_SESSION_ID_LEN};
pub use lock::{FileLockBackend, LockBackend, LockGuard, LockMode, LOCK_POLL_INTERVAL_MS};
pub use memory::{
    ClearOutcome, DraftConfirmation, DraftStatus, DraftWrite, MemoryItem, MemoryKind, MemoryQuery,
    MemorySnapshot, MemorySource, MemoryStore, MemoryStoreConfig, NewDraft, Preference,
    PreferenceWrite, WorkflowDraft, MAX_ACTOR_CHARS, MAX_PREFERENCE_KEY_CHARS, MEMORY_FILE,
    MEMORY_LOCK_FILE, MEMORY_SCHEMA_VERSION,
};
pub use redact::{
    RedactionHook, RedactionPolicy, RedactionReport, RedactionSurface, DEFAULT_SENSITIVE_FRAGMENTS,
    REDACTED,
};
pub use store::{
    AppendOutcome, CreateSessionRequest, RecoveryReport, RecoveryStrategy, SessionHandle,
    SessionLoadReport, SessionStore, SessionStoreConfig,
};
pub use transcript::{
    kinds, validate_entry_id, validate_group, validate_kind, validate_title, ActiveTurnLease,
    AppendRequest, NewEntry, SessionMeta, SessionSnapshot, SessionSummary, TranscriptEntry,
    MAX_GROUP_CHARS, MAX_KIND_CHARS, MAX_TITLE_CHARS, QUARANTINE_DIR, SESSION_LOCK_FILE,
    SESSION_META_FILE, SESSION_SCHEMA_VERSION, TRANSCRIPT_FILE,
};
