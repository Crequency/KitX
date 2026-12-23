//! 长期记忆：用户偏好与 Workflow 草稿（pending confirmation）。
//!
//! 与 session transcript 严格分开：会话时间线是 host 私有的逐条对话记录，长期记忆是 node 级的
//! 可查询知识（偏好、从 Trace 提取的 Workflow 草稿与确认状态），按 source 记录来源与时间。
//!
//! 存储目录（root 通常是 <node-data>/memory）：
//!   memory.json   原子重写的快照（preferences + drafts + revision）
//!   memory.lock   写入事务锁（每次 mutation 获取一次，不长期持有）
//!
//! 记忆写入是“短事务”：获取 memory.lock -> 重新加载快照 -> 修改 -> 原子覆盖 -> 释放锁。
//! 因此无丢失更新；Reject / Queue 语义与会话锁相同。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kitx_standard::json::{parse_json, to_json_string, JsonValue};

use crate::clock::{Clock, SystemClock};
use crate::confirm::{
    constant_time_eq, is_hex_token, rejected, token_digest, validate_confirmation_scope,
    validate_display_digest, ConfirmationChallenge, ConfirmationCredential, ConfirmationEvidence,
    ConfirmationRecord, ConfirmationState, NewConfirmation, CONFIRMATION_TOKEN_HEX_CHARS,
    CONFIRM_DRAFT_SCOPE, DEFAULT_CONFIRMATION_TTL_MS, MAX_CONFIRMATION_ID_LEN,
    MAX_CONFIRMATION_TTL_MS, REASON_DRAFT, REASON_DRAFT_CHANGED, REASON_EXPIRED, REASON_FORGED,
    REASON_PRINCIPAL, REASON_REPLAYED, REASON_REVOKED, REASON_SCOPE, REASON_UNKNOWN,
};
use crate::error::SessionError;
use crate::fsutil::atomic_write;
use crate::ids::{fresh_hex, fresh_secret_hex, validate_token_field, SessionId, MAX_DRAFT_ID_LEN};
use crate::jsonutil::{
    bool_value, i64_value, object, opt_bool, opt_i64, opt_str, req_array, req_i64, req_str,
    req_u64, require_object, string, u32_value, u64_value,
};
use crate::lock::{acquire_lock, FileLockBackend, LockBackend, LockMode};
use crate::redact::{RedactionHook, RedactionPolicy, RedactionReport, RedactionSurface};
use crate::transcript::{validate_entry_id, validate_title};

/// 记忆快照格式版本。
pub const MEMORY_SCHEMA_VERSION: u32 = 1;
/// 记忆快照文件名。
pub const MEMORY_FILE: &str = "memory.json";
/// 记忆事务锁文件名。
pub const MEMORY_LOCK_FILE: &str = "memory.lock";
/// 偏好 key 最大字符数。
pub const MAX_PREFERENCE_KEY_CHARS: usize = 128;
/// 确认人 / 拒绝人标识最大字符数。
pub const MAX_ACTOR_CHARS: usize = 128;

/// MemoryStore 的可注入依赖。
#[derive(Clone)]
pub struct MemoryStoreConfig {
    /// 锁后端（默认 FileLockBackend）。
    pub lock_backend: Arc<dyn LockBackend>,
    /// 并发写者策略（默认 Reject）。
    pub lock_mode: LockMode,
    /// 内容 redaction hook（默认 RedactionPolicy）。
    pub redactor: Arc<dyn RedactionHook>,
    /// 写时间戳的时钟（默认 SystemClock）。
    pub clock: Arc<dyn Clock>,
}

impl Default for MemoryStoreConfig {
    fn default() -> Self {
        let lock_backend: Arc<dyn LockBackend> = Arc::new(FileLockBackend);
        let redactor: Arc<dyn RedactionHook> = Arc::new(RedactionPolicy::new());
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        Self {
            lock_backend,
            lock_mode: LockMode::Reject,
            redactor,
            clock,
        }
    }
}

impl MemoryStoreConfig {
    /// 设置并发写者策略。
    pub fn with_lock_mode(mut self, lock_mode: LockMode) -> Self {
        self.lock_mode = lock_mode;
        self
    }

    /// 替换锁后端。
    pub fn with_lock_backend(mut self, lock_backend: Arc<dyn LockBackend>) -> Self {
        self.lock_backend = lock_backend;
        self
    }

    /// 替换 redaction hook。
    pub fn with_redactor(mut self, redactor: Arc<dyn RedactionHook>) -> Self {
        self.redactor = redactor;
        self
    }

    /// 替换时钟。
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }
}

/// 记忆条目的来源。kind 必填（如 user / agent / trace / import）；其余可选。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemorySource {
    /// 来源类别。
    pub kind: String,
    /// 来源会话 id（可定位到 session transcript）。
    pub session_id: Option<String>,
    /// 来源时间线 entryId。
    pub entry_id: Option<String>,
    /// 来源 trace id。
    pub trace_id: Option<String>,
    /// 自由补充说明。
    pub detail: Option<String>,
}

impl MemorySource {
    /// 以来源类别新建。
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            ..Self::default()
        }
    }

    /// 关联会话 id。
    pub fn with_session(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// 关联时间线 entryId。
    pub fn with_entry(mut self, entry_id: impl Into<String>) -> Self {
        self.entry_id = Some(entry_id.into());
        self
    }

    /// 关联 trace id。
    pub fn with_trace(mut self, trace_id: impl Into<String>) -> Self {
        self.trace_id = Some(trace_id.into());
        self
    }

    /// 补充说明。
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    fn validate(&self) -> Result<(), SessionError> {
        let kind_chars = self.kind.chars().count();
        if kind_chars == 0 || kind_chars > 64 || self.kind.chars().any(char::is_control) {
            return Err(SessionError::InvalidArgument(
                "memory source kind must be 1..=64 non-control chars".to_string(),
            ));
        }
        if let Some(session_id) = &self.session_id {
            SessionId::parse(session_id.clone()).map_err(|error| {
                SessionError::InvalidArgument(format!("memory source sessionId: {error}"))
            })?;
        }
        if let Some(entry_id) = &self.entry_id {
            validate_entry_id(entry_id).map_err(|reason| {
                SessionError::InvalidArgument(format!("memory source entryId: {reason}"))
            })?;
        }
        if let Some(trace_id) = &self.trace_id {
            if trace_id.trim().is_empty()
                || trace_id.chars().count() > 256
                || trace_id.chars().any(char::is_control)
            {
                return Err(SessionError::InvalidArgument(
                    "memory source traceId must be 1..=256 non-control chars".to_string(),
                ));
            }
        }
        Ok(())
    }

    fn to_json(&self) -> JsonValue {
        let mut pairs: Vec<(&str, JsonValue)> = vec![("kind", string(self.kind.as_str()))];
        if let Some(session_id) = &self.session_id {
            pairs.push(("sessionId", string(session_id.as_str())));
        }
        if let Some(entry_id) = &self.entry_id {
            pairs.push(("entryId", string(entry_id.as_str())));
        }
        if let Some(trace_id) = &self.trace_id {
            pairs.push(("traceId", string(trace_id.as_str())));
        }
        if let Some(detail) = &self.detail {
            pairs.push(("detail", string(detail.as_str())));
        }
        object(pairs)
    }

    fn from_json(value: &JsonValue) -> Result<Self, String> {
        require_object(value, "memory source")?;
        let kind = req_str(value, "kind")?.to_string();
        let source = Self {
            kind,
            session_id: opt_str(value, "sessionId")?.map(str::to_string),
            entry_id: opt_str(value, "entryId")?.map(str::to_string),
            trace_id: opt_str(value, "traceId")?.map(str::to_string),
            detail: opt_str(value, "detail")?.map(str::to_string),
        };
        source
            .validate()
            .map_err(|error| format!("invalid memory source: {error}"))?;
        Ok(source)
    }
}

/// 用户偏好（按 key 唯一，upsert）。
#[derive(Debug, Clone, PartialEq)]
pub struct Preference {
    /// 偏好 key，例如 image.style。
    pub key: String,
    /// 偏好值（已经过默认策略 / 注入 hook 的 redaction）。
    pub value: JsonValue,
    /// 最近一次写入来源。
    pub source: MemorySource,
    /// 首次写入时间（Unix 毫秒）。
    pub created_at_unix_ms: i64,
    /// 最近更新时间（Unix 毫秒）。
    pub updated_at_unix_ms: i64,
}

impl Preference {
    /// 编码为 JsonValue。
    pub fn to_json(&self) -> JsonValue {
        object(vec![
            ("key", string(self.key.as_str())),
            ("value", self.value.clone()),
            ("source", self.source.to_json()),
            ("createdAtUnixMs", i64_value(self.created_at_unix_ms)),
            ("updatedAtUnixMs", i64_value(self.updated_at_unix_ms)),
        ])
    }

    /// 从 JsonValue 解码并校验。
    pub fn from_json(document: &JsonValue) -> Result<Self, String> {
        require_object(document, "preference")?;
        let key = req_str(document, "key")?.to_string();
        validate_preference_key(&key)?;
        let value = document
            .lookup("value")
            .cloned()
            .ok_or_else(|| "preference is missing the value field".to_string())?;
        let source_value = document
            .lookup("source")
            .ok_or_else(|| "preference is missing the source field".to_string())?;
        let source = MemorySource::from_json(source_value)?;
        let created_at_unix_ms = req_i64(document, "createdAtUnixMs")?;
        let updated_at_unix_ms = req_i64(document, "updatedAtUnixMs")?;
        Ok(Self {
            key,
            value,
            source,
            created_at_unix_ms,
            updated_at_unix_ms,
        })
    }
}

/// 工作流草稿的确认状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DraftStatus {
    /// 草稿已生成，等待用户预览 / 试运行 / 确认。
    Pending,
    /// 用户已确认（仅记录确认事实；保存 Workflow、发权限由对应模块处理）。
    Confirmed,
    /// 用户已拒绝。
    Rejected,
}

impl DraftStatus {
    /// 稳定字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            DraftStatus::Pending => "pending",
            DraftStatus::Confirmed => "confirmed",
            DraftStatus::Rejected => "rejected",
        }
    }
}

/// 草稿确认状态的完整记录（含确认人 / 时间 / 备注）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftConfirmation {
    /// 待确认。
    Pending,
    /// 已确认。
    Confirmed {
        /// 确认时间（Unix 毫秒）。
        at_unix_ms: i64,
        /// 确认人 / 主体标识（由宿主传入，本 crate 不鉴权）。
        by: String,
        /// 可选备注。
        note: Option<String>,
        /// 确认事实的来源：Credential 才是可审计确认。
        evidence: ConfirmationEvidence,
    },
    /// 已拒绝。
    Rejected {
        /// 拒绝时间（Unix 毫秒）。
        at_unix_ms: i64,
        /// 拒绝人 / 主体标识。
        by: String,
        /// 可选原因。
        reason: Option<String>,
    },
}

impl DraftConfirmation {
    /// 状态枚举。
    pub fn status(&self) -> DraftStatus {
        match self {
            DraftConfirmation::Pending => DraftStatus::Pending,
            DraftConfirmation::Confirmed { .. } => DraftStatus::Confirmed,
            DraftConfirmation::Rejected { .. } => DraftStatus::Rejected,
        }
    }

    /// 决策时间（pending 为 None）。
    pub fn decided_at_unix_ms(&self) -> Option<i64> {
        match self {
            DraftConfirmation::Pending => None,
            DraftConfirmation::Confirmed { at_unix_ms, .. }
            | DraftConfirmation::Rejected { at_unix_ms, .. } => Some(*at_unix_ms),
        }
    }

    /// 决策人（pending 为 None）。
    pub fn decided_by(&self) -> Option<&str> {
        match self {
            DraftConfirmation::Pending => None,
            DraftConfirmation::Confirmed { by, .. } | DraftConfirmation::Rejected { by, .. } => {
                Some(by.as_str())
            }
        }
    }

    /// 确认事实的来源（pending / rejected 为 None）。
    pub fn evidence(&self) -> Option<&ConfirmationEvidence> {
        match self {
            DraftConfirmation::Confirmed { evidence, .. } => Some(evidence),
            _ => None,
        }
    }

    /// 这次确认是否可审计（必须由一次性凭证校验通过后写入）。
    pub fn is_audited(&self) -> bool {
        self.evidence()
            .map(ConfirmationEvidence::is_audited)
            .unwrap_or(false)
    }

    /// 编码为 JsonValue（快照 / 审计展示用；缺少 `evidence` 的旧快照按 legacy 读入）。
    pub fn to_json(&self) -> JsonValue {
        match self {
            DraftConfirmation::Pending => object(vec![("state", string("pending"))]),
            DraftConfirmation::Confirmed {
                at_unix_ms,
                by,
                note,
                evidence,
            } => {
                let mut pairs: Vec<(&str, JsonValue)> = vec![
                    ("state", string("confirmed")),
                    ("atUnixMs", i64_value(*at_unix_ms)),
                    ("by", string(by.as_str())),
                    ("evidence", encode_confirmation_evidence(evidence)),
                ];
                if let Some(note) = note {
                    pairs.push(("note", string(note.as_str())));
                }
                object(pairs)
            }
            DraftConfirmation::Rejected {
                at_unix_ms,
                by,
                reason,
            } => {
                let mut pairs: Vec<(&str, JsonValue)> = vec![
                    ("state", string("rejected")),
                    ("atUnixMs", i64_value(*at_unix_ms)),
                    ("by", string(by.as_str())),
                ];
                if let Some(reason) = reason {
                    pairs.push(("reason", string(reason.as_str())));
                }
                object(pairs)
            }
        }
    }

    /// 从 JsonValue 解码；旧快照（没有 `evidence` 字段）一律按 `LegacyUnverified` 读入。
    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        require_object(value, "draft confirmation")?;
        let state = req_str(value, "state")?;
        match state {
            "pending" => Ok(DraftConfirmation::Pending),
            "confirmed" => {
                let at_unix_ms = req_i64(value, "atUnixMs")?;
                let by = req_str(value, "by")?.to_string();
                validate_actor(&by)?;
                let note = opt_str(value, "note")?.map(str::to_string);
                // 旧快照没有 evidence 字段：按 legacy 读入，不伪造可审计性。
                let evidence = match value.lookup("evidence") {
                    None | Some(JsonValue::Null) => ConfirmationEvidence::LegacyUnverified,
                    Some(field) => decode_confirmation_evidence(field)?,
                };
                Ok(DraftConfirmation::Confirmed {
                    at_unix_ms,
                    by,
                    note,
                    evidence,
                })
            }
            "rejected" => {
                let at_unix_ms = req_i64(value, "atUnixMs")?;
                let by = req_str(value, "by")?.to_string();
                validate_actor(&by)?;
                let reason = opt_str(value, "reason")?.map(str::to_string);
                Ok(DraftConfirmation::Rejected {
                    at_unix_ms,
                    by,
                    reason,
                })
            }
            other => Err(format!("unknown draft confirmation state {other:?}")),
        }
    }
}

/// 从 Trace 提取的 Workflow 草稿（IR 对 session 模块不透明，由 Workflow 引擎校验类型）。
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowDraft {
    /// 稳定草稿 id。
    pub draft_id: String,
    /// 展示标题。
    pub title: String,
    /// Workflow IR 草稿（JSON；本 crate 不解释其内部结构）。
    pub workflow: JsonValue,
    /// 确认状态。
    pub confirmation: DraftConfirmation,
    /// 来源（通常 trace + session）。
    pub source: MemorySource,
    /// 创建时间（Unix 毫秒）。
    pub created_at_unix_ms: i64,
    /// 最近更新时间（Unix 毫秒）。
    pub updated_at_unix_ms: i64,
}

impl WorkflowDraft {
    /// 当前状态。
    pub fn status(&self) -> DraftStatus {
        self.confirmation.status()
    }

    /// 编码为 JsonValue。
    pub fn to_json(&self) -> JsonValue {
        object(vec![
            ("draftId", string(self.draft_id.as_str())),
            ("title", string(self.title.as_str())),
            ("workflow", self.workflow.clone()),
            ("confirmation", self.confirmation.to_json()),
            ("source", self.source.to_json()),
            ("createdAtUnixMs", i64_value(self.created_at_unix_ms)),
            ("updatedAtUnixMs", i64_value(self.updated_at_unix_ms)),
        ])
    }

    /// 从 JsonValue 解码并校验。
    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        require_object(value, "workflow draft")?;
        let draft_id = req_str(value, "draftId")?.to_string();
        validate_token_field(&draft_id, MAX_DRAFT_ID_LEN)
            .map_err(|reason| format!("invalid draftId: {reason}"))?;
        let title = req_str(value, "title")?.to_string();
        validate_title(&title)?;
        let workflow = value
            .lookup("workflow")
            .cloned()
            .ok_or_else(|| "workflow draft is missing the workflow field".to_string())?;
        let confirmation_value = value
            .lookup("confirmation")
            .ok_or_else(|| "workflow draft is missing the confirmation field".to_string())?;
        let confirmation = DraftConfirmation::from_json(confirmation_value)?;
        let source_value = value
            .lookup("source")
            .ok_or_else(|| "workflow draft is missing the source field".to_string())?;
        let source = MemorySource::from_json(source_value)?;
        let created_at_unix_ms = req_i64(value, "createdAtUnixMs")?;
        let updated_at_unix_ms = req_i64(value, "updatedAtUnixMs")?;
        Ok(Self {
            draft_id,
            title,
            workflow,
            confirmation,
            source,
            created_at_unix_ms,
            updated_at_unix_ms,
        })
    }
}

/// 新建草稿的请求。
#[derive(Debug, Clone, PartialEq)]
pub struct NewDraft {
    /// 可选稳定 id；None 时自动生成 draft_<24 hex>。
    pub draft_id: Option<String>,
    /// 标题。
    pub title: String,
    /// Workflow IR 草稿。
    pub workflow: JsonValue,
    /// 来源。
    pub source: MemorySource,
}

impl NewDraft {
    /// 自动生成 draft id。
    pub fn new(title: impl Into<String>, workflow: JsonValue, source: MemorySource) -> Self {
        Self {
            draft_id: None,
            title: title.into(),
            workflow,
            source,
        }
    }

    /// 使用调用方提供的 draft id。
    pub fn with_draft_id(mut self, draft_id: impl Into<String>) -> Self {
        self.draft_id = Some(draft_id.into());
        self
    }
}

/// 记忆条目类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryKind {
    /// 用户偏好。
    Preference,
    /// 工作流草稿。
    WorkflowDraft,
}

impl MemoryKind {
    /// 稳定字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryKind::Preference => "preference",
            MemoryKind::WorkflowDraft => "workflow_draft",
        }
    }
}

/// 查询结果条目。
#[derive(Debug, Clone, PartialEq)]
pub enum MemoryItem {
    /// 偏好。
    Preference(Preference),
    /// 草稿。
    WorkflowDraft(WorkflowDraft),
}

impl MemoryItem {
    /// 条目类型。
    pub fn kind(&self) -> MemoryKind {
        match self {
            MemoryItem::Preference(_) => MemoryKind::Preference,
            MemoryItem::WorkflowDraft(_) => MemoryKind::WorkflowDraft,
        }
    }

    /// 条目 id（偏好为 key，草稿为 draftId）。
    pub fn id(&self) -> &str {
        match self {
            MemoryItem::Preference(preference) => preference.key.as_str(),
            MemoryItem::WorkflowDraft(draft) => draft.draft_id.as_str(),
        }
    }
}

/// 记忆查询条件（所有字段可空；空条件返回全部条目）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryQuery {
    /// 大小写不敏感的文本子串；匹配偏好 key/value 或草稿 title/workflow。
    pub text: Option<String>,
    /// 限定条目类型。
    pub kind: Option<MemoryKind>,
    /// 限定 source.sessionId。
    pub source_session_id: Option<String>,
    /// 限定草稿状态（设置时只返回草稿，不返回偏好）。
    pub draft_status: Option<DraftStatus>,
}

impl MemoryQuery {
    /// 空查询。
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置文本。
    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }

    /// 限定类型。
    pub fn with_kind(mut self, kind: MemoryKind) -> Self {
        self.kind = Some(kind);
        self
    }

    /// 限定来源会话。
    pub fn with_source_session(mut self, session_id: impl Into<String>) -> Self {
        self.source_session_id = Some(session_id.into());
        self
    }

    /// 限定草稿状态。
    pub fn with_draft_status(mut self, status: DraftStatus) -> Self {
        self.draft_status = Some(status);
        self
    }
}

/// 一次偏好写入的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct PreferenceWrite {
    /// 写入后的偏好（value 已 redacted）。
    pub preference: Preference,
    /// 是否新建（false = 更新已有 key）。
    pub created: bool,
    /// 是否真的有改动（相同 value/source 的重放为 false，不增 revision）。
    pub changed: bool,
    /// 本次 redaction 替换的字段路径。
    pub redacted_fields: Vec<String>,
}

/// 一次草稿写入 / 状态变更的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct DraftWrite {
    /// 写入后的草稿。
    pub draft: WorkflowDraft,
    /// 是否真的有改动（重复确认同一草稿为 false，不增 revision）。
    pub changed: bool,
    /// 本次 redaction 替换的字段路径。
    pub redacted_fields: Vec<String>,
}

/// 清除操作的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClearOutcome {
    /// 删除的偏好条数。
    pub preferences_removed: usize,
    /// 删除的草稿条数。
    pub drafts_removed: usize,
    /// 删除的确认挑战条数（含已消费的审计记录）。
    pub confirmations_removed: usize,
}

/// 记忆只读快照（导出 / 查询用）。
#[derive(Debug, Clone, PartialEq)]
pub struct MemorySnapshot {
    /// 快照 revision（每次有实际改动 +1）。
    pub revision: u64,
    /// 全部偏好（按 key 升序）。
    pub preferences: Vec<Preference>,
    /// 全部草稿（按创建时间、id 升序）。
    pub drafts: Vec<WorkflowDraft>,
}

/// 长期记忆存储句柄（root 通常是 <node-data>/memory）。
#[derive(Clone)]
pub struct MemoryStore {
    root: PathBuf,
    config: Arc<MemoryStoreConfig>,
}

impl MemoryStore {
    /// 默认配置打开（或创建）记忆根目录。
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, SessionError> {
        Self::open_with_config(root, MemoryStoreConfig::default())
    }

    /// 自定义配置打开（或创建）记忆根目录。
    pub fn open_with_config(
        root: impl Into<PathBuf>,
        config: MemoryStoreConfig,
    ) -> Result<Self, SessionError> {
        let root = root.into();
        fs::create_dir_all(&root)
            .map_err(|error| SessionError::io("create memory directory", &root, error))?;
        Ok(Self {
            root,
            config: Arc::new(config),
        })
    }

    /// 记忆根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 快照文件路径。
    pub fn snapshot_path(&self) -> PathBuf {
        self.root.join(MEMORY_FILE)
    }

    /// 锁文件路径。
    pub fn lock_path(&self) -> PathBuf {
        self.root.join(MEMORY_LOCK_FILE)
    }

    /// 读取当前只读快照（无锁；原子覆盖保证读到完整版本）。
    pub fn snapshot(&self) -> Result<MemorySnapshot, SessionError> {
        Ok(self.load_state()?.to_snapshot())
    }

    /// 当前 revision。
    pub fn revision(&self) -> Result<u64, SessionError> {
        Ok(self.load_state()?.revision)
    }

    /// 取一个偏好。
    pub fn get_preference(&self, key: &str) -> Result<Option<Preference>, SessionError> {
        Ok(self.load_state()?.preferences.get(key).cloned())
    }

    /// 列出全部偏好（按 key 升序）。
    pub fn list_preferences(&self) -> Result<Vec<Preference>, SessionError> {
        Ok(self.load_state()?.to_snapshot().preferences)
    }

    /// 写入 / 更新一个偏好。
    ///
    /// value 先经 redaction（默认策略会因 key 为敏感名而替换整个 value）；相同 value/source
    /// 重放是幂等的（changed=false，revision 不变）。
    pub fn set_preference(
        &self,
        key: impl Into<String>,
        value: JsonValue,
        source: MemorySource,
    ) -> Result<PreferenceWrite, SessionError> {
        let key = key.into();
        validate_preference_key(&key).map_err(SessionError::InvalidArgument)?;
        source.validate()?;
        let now = self.config.clock.now_unix_ms();
        let (redaction, value) = self.redact_preference_content(&key, value)?;
        let redacted_fields = redaction.fields;

        self.with_locked_state(move |state| match state.preferences.get(&key).cloned() {
            Some(existing) if existing.value == value && existing.source == source => Ok((
                PreferenceWrite {
                    preference: existing,
                    created: false,
                    changed: false,
                    redacted_fields,
                },
                false,
            )),
            Some(existing) => {
                let preference = Preference {
                    key: key.clone(),
                    value: value.clone(),
                    source: source.clone(),
                    created_at_unix_ms: existing.created_at_unix_ms,
                    updated_at_unix_ms: now,
                };
                state.preferences.insert(key.clone(), preference.clone());
                Ok((
                    PreferenceWrite {
                        preference,
                        created: false,
                        changed: true,
                        redacted_fields,
                    },
                    true,
                ))
            }
            None => {
                let preference = Preference {
                    key: key.clone(),
                    value,
                    source,
                    created_at_unix_ms: now,
                    updated_at_unix_ms: now,
                };
                state.preferences.insert(key.clone(), preference.clone());
                Ok((
                    PreferenceWrite {
                        preference,
                        created: true,
                        changed: true,
                        redacted_fields,
                    },
                    true,
                ))
            }
        })
    }

    /// 删除一个偏好；返回是否存在被删除项。
    pub fn delete_preference(&self, key: &str) -> Result<bool, SessionError> {
        self.with_locked_state(|state| {
            let removed = state.preferences.remove(key).is_some();
            Ok((removed, removed))
        })
    }

    /// 取一个草稿。
    pub fn get_draft(&self, draft_id: &str) -> Result<Option<WorkflowDraft>, SessionError> {
        Ok(self.load_state()?.drafts.get(draft_id).cloned())
    }

    /// 列出草稿（按创建时间、id 升序；可过滤状态）。
    pub fn list_drafts(
        &self,
        status: Option<DraftStatus>,
    ) -> Result<Vec<WorkflowDraft>, SessionError> {
        let drafts = self.load_state()?.to_snapshot().drafts;
        Ok(drafts
            .into_iter()
            .filter(|draft| status.map_or(true, |expected| draft.status() == expected))
            .collect())
    }

    /// 新建 Workflow 草稿（始终 pending）。
    ///
    /// 本方法只落盘草稿与来源，不代表 Workflow 已保存或权限已授予；确认必须由用户经
    /// confirm_draft 显式驱动。
    pub fn create_draft(&self, new: NewDraft) -> Result<DraftWrite, SessionError> {
        let NewDraft {
            draft_id: requested_draft_id,
            title,
            workflow,
            source,
        } = new;
        validate_title(&title).map_err(SessionError::InvalidArgument)?;
        source.validate()?;
        let draft_id = match requested_draft_id {
            Some(draft_id) => {
                validate_token_field(&draft_id, MAX_DRAFT_ID_LEN).map_err(|reason| {
                    SessionError::InvalidId {
                        kind: "draft",
                        value: draft_id.clone(),
                        reason,
                    }
                })?;
                draft_id
            }
            None => generate_draft_id(),
        };
        let now = self.config.clock.now_unix_ms();
        let (redaction, title, workflow) = self.redact_draft_content(title, workflow)?;
        let redacted_fields = redaction.fields;

        self.with_locked_state(move |state| {
            if state.drafts.contains_key(&draft_id) {
                return Err(SessionError::AlreadyExists {
                    entity: "workflow_draft",
                    id: draft_id,
                });
            }
            let draft = WorkflowDraft {
                draft_id: draft_id.clone(),
                title,
                workflow,
                confirmation: DraftConfirmation::Pending,
                source,
                created_at_unix_ms: now,
                updated_at_unix_ms: now,
            };
            state.drafts.insert(draft_id, draft.clone());
            Ok((
                DraftWrite {
                    draft,
                    changed: true,
                    redacted_fields,
                },
                true,
            ))
        })
    }

    /// 更新仍处于 pending 的草稿标题 / workflow（任一项可省略）。
    ///
    /// 已确认或已拒绝的草稿不允许再改（防止确认后内容漂移）。
    pub fn update_pending_draft(
        &self,
        draft_id: &str,
        title: Option<String>,
        workflow: Option<JsonValue>,
    ) -> Result<DraftWrite, SessionError> {
        if title.is_none() && workflow.is_none() {
            return Err(SessionError::InvalidArgument(
                "nothing to update: both title and workflow are None".to_string(),
            ));
        }
        let now = self.config.clock.now_unix_ms();
        self.with_locked_state(|state| {
            let draft = state
                .drafts
                .get_mut(draft_id)
                .ok_or_else(|| SessionError::NotFound {
                    entity: "workflow_draft",
                    id: draft_id.to_string(),
                })?;
            let status = draft.status();
            if status != DraftStatus::Pending {
                return Err(SessionError::InvalidTransition {
                    entity: format!("workflow_draft:{draft_id}"),
                    from: status.as_str(),
                    action: "update",
                });
            }
            let merged_title = title.clone().unwrap_or_else(|| draft.title.clone());
            let merged_workflow = workflow.clone().unwrap_or_else(|| draft.workflow.clone());
            validate_title(&merged_title).map_err(SessionError::InvalidArgument)?;
            let (redaction, title, workflow) =
                self.redact_draft_content(merged_title, merged_workflow)?;
            draft.title = title;
            draft.workflow = workflow;
            draft.updated_at_unix_ms = now;
            Ok((
                DraftWrite {
                    draft: draft.clone(),
                    changed: true,
                    redacted_fields: redaction.fields,
                },
                true,
            ))
        })
    }

    /// 签发一次性确认凭证（**只能由宿主调用**）。
    ///
    /// 返回值 [`ConfirmationChallenge`] 是 token 的唯一副本；落盘只保存 SHA-256 摘要，
    /// 所以即使 `memory.json` 泄漏也无法重放。凭证绑定「草稿 id + 签发时的草稿内容 +
    /// principal + scope + 过期时间」，且只能被成功消费一次。
    ///
    /// 宿主职责：只在用户确实看到草稿并点下确认时调用；随后把
    /// [`ConfirmationChallenge::credential`] 交回 [`MemoryStore::confirm_draft`]。
    /// 模型 / 调用方拿不到这条路径 —— 它们只能搬运字符串，伪造的 token 会被 `forged` 拒绝。
    pub fn begin_confirmation(
        &self,
        new: NewConfirmation,
    ) -> Result<ConfirmationChallenge, SessionError> {
        let NewConfirmation {
            draft_id,
            principal,
            scope,
            ttl_ms,
            acknowledge_review,
            display_digest,
        } = new;
        validate_actor(&principal).map_err(SessionError::InvalidArgument)?;
        validate_token_field(&draft_id, MAX_DRAFT_ID_LEN).map_err(|reason| {
            SessionError::InvalidId {
                kind: "draft",
                value: draft_id.clone(),
                reason,
            }
        })?;
        validate_confirmation_scope(&scope).map_err(SessionError::InvalidArgument)?;
        if scope != CONFIRM_DRAFT_SCOPE {
            return Err(SessionError::InvalidArgument(format!(
                "begin_confirmation 只签发 {CONFIRM_DRAFT_SCOPE} 范围的凭证，收到 {scope:?}"
            )));
        }
        let ttl_ms = ttl_ms.unwrap_or(DEFAULT_CONFIRMATION_TTL_MS);
        if ttl_ms <= 0 || ttl_ms > MAX_CONFIRMATION_TTL_MS {
            return Err(SessionError::InvalidArgument(format!(
                "confirmation ttl must be in 1..={MAX_CONFIRMATION_TTL_MS} ms"
            )));
        }
        if let Some(digest) = &display_digest {
            validate_display_digest(digest).map_err(SessionError::InvalidArgument)?;
        }

        let now = self.config.clock.now_unix_ms();
        let expires_at_unix_ms = now.saturating_add(ttl_ms);
        let confirmation_id = generate_confirmation_id();
        // token 是凭证本身：用 OS 熵源播种的 secret（不是 fresh_hex 的「时间+pid」）。
        let token = fresh_secret_hex(CONFIRMATION_TOKEN_HEX_CHARS);
        let token_sha256 = token_digest(&token);

        let challenge = self.with_locked_state(move |state| {
            let draft_digest = {
                let draft = state
                    .drafts
                    .get(&draft_id)
                    .ok_or_else(|| SessionError::NotFound {
                        entity: "workflow_draft",
                        id: draft_id.clone(),
                    })?;
                let status = draft.status();
                if status != DraftStatus::Pending {
                    return Err(SessionError::InvalidTransition {
                        entity: format!("workflow_draft:{draft_id}"),
                        from: status.as_str(),
                        action: "begin_confirmation",
                    });
                }
                draft_content_digest(draft)
            };
            // 过期且未消费的挑战先清理；已消费 / 已吊销保留作审计。
            state.confirmations.retain(|_, existing| {
                !matches!(existing.state, ConfirmationState::Issued)
                    || existing.expires_at_unix_ms >= now
            });
            state.confirmations.insert(
                confirmation_id.clone(),
                ConfirmationRecord {
                    confirmation_id: confirmation_id.clone(),
                    draft_id: draft_id.clone(),
                    principal: principal.clone(),
                    scope: scope.clone(),
                    token_sha256,
                    draft_digest,
                    acknowledge_review,
                    display_digest,
                    issued_at_unix_ms: now,
                    expires_at_unix_ms,
                    state: ConfirmationState::Issued,
                },
            );
            Ok((
                ConfirmationChallenge {
                    confirmation_id,
                    token,
                    draft_id,
                    principal,
                    scope,
                    issued_at_unix_ms: now,
                    expires_at_unix_ms,
                    acknowledge_review,
                },
                true,
            ))
        })?;
        Ok(challenge)
    }

    /// 校验一次性凭证但**不消费**（只读；供 harness `ConfirmationAuthority::verify`）。
    ///
    /// 与 [`MemoryStore::confirm_draft`] 用同一套判据（`check_credential_binding` + 草稿状态/内容摘要），
    /// 但**绝不改任何状态**：草稿仍 Pending、凭证仍 Issued。这样调用方在拿到校验结果后若决定
    /// 「不确认」（harness 的阻塞诊断 / Warning 审查项 / 绑定门禁拒绝，或用户反悔），凭证不会被烧掉。
    ///
    /// `draft_id` 是本次要确认的草稿（必须与签发记录、凭证断言三者一致）；成功返回接触发时的
    /// 凭证记录（`state == Issued`）。重放 / 吊销 / 过期 / 伪造 / 主体不符 / 草稿被改，都会返回
    /// 与 `confirm_draft` 相同的 `session.confirmation_rejected` 子码。
    ///
    /// 注意：本方法不加锁、只读一次快照，结果只是某一时刻的观测；**真正的消费必须走
    /// [`MemoryStore::confirm_draft`]**（它在 `memory.lock` 内重新校验并原子消费）。
    pub fn verify_confirmation(
        &self,
        draft_id: &str,
        credential: &ConfirmationCredential,
    ) -> Result<ConfirmationRecord, SessionError> {
        let now = self.config.clock.now_unix_ms();
        let state = self.load_state()?;
        let record = state
            .confirmations
            .get(&credential.confirmation_id)
            .cloned()
            .ok_or_else(|| {
                rejected(
                    REASON_UNKNOWN,
                    format!("未知确认凭证 {:?}", credential.confirmation_id),
                )
            })?;
        check_credential_binding(&record, credential, now)?;
        if record.draft_id != draft_id {
            return Err(rejected(
                REASON_DRAFT,
                format!(
                    "凭证绑定草稿 {:?}，本次要校验的是 {:?}",
                    record.draft_id, draft_id
                ),
            ));
        }
        let draft = state
            .drafts
            .get(&record.draft_id)
            .ok_or_else(|| SessionError::NotFound {
                entity: "workflow_draft",
                id: record.draft_id.clone(),
            })?;
        let status = draft.status();
        if status != DraftStatus::Pending {
            return Err(SessionError::InvalidTransition {
                entity: format!("workflow_draft:{}", record.draft_id),
                from: status.as_str(),
                action: "verify_confirmation",
            });
        }
        if draft_content_digest(draft) != record.draft_digest {
            return Err(rejected(
                REASON_DRAFT_CHANGED,
                "签发之后草稿内容被改动，必须重新签发凭证".to_string(),
            ));
        }
        Ok(record)
    }

    /// 用一次性凭证确认 pending 草稿（**唯一可审计的确认入口**）。
    ///
    /// 依次核对：凭证存在 → token 摘要 → 未被消费 / 吊销 → 未过期 → principal → draft →
    /// scope → 草稿内容未被改动 → 草稿仍 pending。任何一项不通过都返回
    /// `SessionError::ConfirmationRejected`（`code() == "session.confirmation_rejected"`，
    /// 子码见 [`crate::confirm`] 的 `REASON_*`），且**不消费凭证、不改草稿**。
    ///
    /// 成功时把 confirmed 事实（principal、时间、confirmationId、scope、签发/过期时间）
    /// 写入草稿记录，并把凭证标记为已消费；同一凭证再次确认返回 `replayed`。
    pub fn confirm_draft(
        &self,
        credential: &ConfirmationCredential,
        note: Option<&str>,
    ) -> Result<DraftWrite, SessionError> {
        let credential = credential.clone();
        let note = note.map(str::to_string);
        let now = self.config.clock.now_unix_ms();
        self.with_locked_state(move |state| {
            let record = state
                .confirmations
                .get(&credential.confirmation_id)
                .cloned()
                .ok_or_else(|| {
                    rejected(
                        REASON_UNKNOWN,
                        format!("未知确认凭证 {:?}", credential.confirmation_id),
                    )
                })?;
            // 凭证与签发记录逐项核对（与 verify_confirmation 共用同一判据）。
            check_credential_binding(&record, &credential, now)?;
            let current_digest =
                {
                    let draft = state.drafts.get(&record.draft_id).ok_or_else(|| {
                        SessionError::NotFound {
                            entity: "workflow_draft",
                            id: record.draft_id.clone(),
                        }
                    })?;
                    let status = draft.status();
                    if status != DraftStatus::Pending {
                        return Err(SessionError::InvalidTransition {
                            entity: format!("workflow_draft:{}", record.draft_id),
                            from: status.as_str(),
                            action: "confirm",
                        });
                    }
                    draft_content_digest(draft)
                };
            if current_digest != record.draft_digest {
                return Err(rejected(
                    REASON_DRAFT_CHANGED,
                    "签发之后草稿内容被改动，必须重新签发凭证".to_string(),
                ));
            }
            let draft = state
                .drafts
                .get_mut(&record.draft_id)
                .expect("草稿刚刚校验过，必然存在");
            draft.confirmation = DraftConfirmation::Confirmed {
                at_unix_ms: now,
                by: record.principal.clone(),
                note,
                evidence: ConfirmationEvidence::Credential {
                    confirmation_id: record.confirmation_id.clone(),
                    scope: record.scope.clone(),
                    issued_at_unix_ms: record.issued_at_unix_ms,
                    expires_at_unix_ms: record.expires_at_unix_ms,
                },
            };
            draft.updated_at_unix_ms = now;
            let written = draft.clone();
            if let Some(consumed) = state.confirmations.get_mut(&record.confirmation_id) {
                consumed.state = ConfirmationState::Consumed { at_unix_ms: now };
            }
            Ok((
                DraftWrite {
                    draft: written,
                    changed: true,
                    redacted_fields: Vec::new(),
                },
                true,
            ))
        })
    }

    /// 旧路径：调用方直接声称「用户已确认」，**不校验任何凭证**。
    ///
    /// 保留只为兼容既有调用点与历史测试；它写下的确认事实被标成
    /// [`ConfirmationEvidence::LegacyUnverified`]，审阅 / 验收时必须把它当作「不可审计」处理。
    /// 新代码一律用 [`MemoryStore::begin_confirmation`] + [`MemoryStore::confirm_draft`]。
    pub fn confirm_draft_unverified(
        &self,
        draft_id: &str,
        by: &str,
        note: Option<&str>,
    ) -> Result<DraftWrite, SessionError> {
        validate_actor(by).map_err(SessionError::InvalidArgument)?;
        let now = self.config.clock.now_unix_ms();
        let actor = by.to_string();
        let note = note.map(str::to_string);
        self.with_locked_state(|state| {
            let draft = state
                .drafts
                .get_mut(draft_id)
                .ok_or_else(|| SessionError::NotFound {
                    entity: "workflow_draft",
                    id: draft_id.to_string(),
                })?;
            match draft.status() {
                DraftStatus::Pending => {
                    draft.confirmation = DraftConfirmation::Confirmed {
                        at_unix_ms: now,
                        by: actor.clone(),
                        note: note.clone(),
                        evidence: ConfirmationEvidence::LegacyUnverified,
                    };
                    draft.updated_at_unix_ms = now;
                    Ok((
                        DraftWrite {
                            draft: draft.clone(),
                            changed: true,
                            redacted_fields: Vec::new(),
                        },
                        true,
                    ))
                }
                DraftStatus::Confirmed => Ok((
                    DraftWrite {
                        draft: draft.clone(),
                        changed: false,
                        redacted_fields: Vec::new(),
                    },
                    false,
                )),
                DraftStatus::Rejected => Err(SessionError::InvalidTransition {
                    entity: format!("workflow_draft:{draft_id}"),
                    from: "rejected",
                    action: "confirm",
                }),
            }
        })
    }

    /// 吊销一张尚未消费的凭证（用户取消 / 宿主撤销）；返回是否发生了状态变化。
    pub fn revoke_confirmation(&self, confirmation_id: &str) -> Result<bool, SessionError> {
        let confirmation_id = confirmation_id.to_string();
        let now = self.config.clock.now_unix_ms();
        self.with_locked_state(move |state| {
            let record = match state.confirmations.get_mut(&confirmation_id) {
                Some(record) => record,
                None => return Ok((false, false)),
            };
            match record.state {
                ConfirmationState::Issued => {
                    record.state = ConfirmationState::Revoked { at_unix_ms: now };
                    Ok((true, true))
                }
                _ => Ok((false, false)),
            }
        })
    }

    /// 读一张确认凭证的审计记录。
    pub fn confirmation(
        &self,
        confirmation_id: &str,
    ) -> Result<Option<ConfirmationRecord>, SessionError> {
        Ok(self
            .load_state()?
            .confirmations
            .get(confirmation_id)
            .cloned())
    }

    /// 列出确认凭证（可按草稿过滤），按签发时间、id 升序。
    pub fn list_confirmations(
        &self,
        draft_id: Option<&str>,
    ) -> Result<Vec<ConfirmationRecord>, SessionError> {
        let state = self.load_state()?;
        let mut records: Vec<ConfirmationRecord> = state
            .confirmations
            .values()
            .filter(|record| draft_id.map_or(true, |expected| record.draft_id == expected))
            .cloned()
            .collect();
        records.sort_by(|left, right| {
            left.issued_at_unix_ms
                .cmp(&right.issued_at_unix_ms)
                .then_with(|| left.confirmation_id.cmp(&right.confirmation_id))
        });
        Ok(records)
    }

    /// 拒绝 pending 草稿；重复拒绝幂等，确认后再拒绝返回 InvalidTransition。
    pub fn reject_draft(
        &self,
        draft_id: &str,
        by: &str,
        reason: Option<&str>,
    ) -> Result<DraftWrite, SessionError> {
        validate_actor(by).map_err(SessionError::InvalidArgument)?;
        let now = self.config.clock.now_unix_ms();
        let actor = by.to_string();
        let reason = reason.map(str::to_string);
        self.with_locked_state(|state| {
            let draft = state
                .drafts
                .get_mut(draft_id)
                .ok_or_else(|| SessionError::NotFound {
                    entity: "workflow_draft",
                    id: draft_id.to_string(),
                })?;
            match draft.status() {
                DraftStatus::Pending => {
                    draft.confirmation = DraftConfirmation::Rejected {
                        at_unix_ms: now,
                        by: actor.clone(),
                        reason: reason.clone(),
                    };
                    draft.updated_at_unix_ms = now;
                    Ok((
                        DraftWrite {
                            draft: draft.clone(),
                            changed: true,
                            redacted_fields: Vec::new(),
                        },
                        true,
                    ))
                }
                DraftStatus::Rejected => Ok((
                    DraftWrite {
                        draft: draft.clone(),
                        changed: false,
                        redacted_fields: Vec::new(),
                    },
                    false,
                )),
                DraftStatus::Confirmed => Err(SessionError::InvalidTransition {
                    entity: format!("workflow_draft:{draft_id}"),
                    from: "confirmed",
                    action: "reject",
                }),
            }
        })
    }

    /// 删除一个草稿；返回是否存在被删除项。
    ///
    /// 连带删除针对它的确认凭证（含已消费记录的审计副本）：草稿没了，凭证就不该还能用。
    pub fn delete_draft(&self, draft_id: &str) -> Result<bool, SessionError> {
        self.with_locked_state(|state| {
            let removed = state.drafts.remove(draft_id).is_some();
            let confirmation_ids: Vec<String> = state
                .confirmations
                .iter()
                .filter(|(_, record)| record.draft_id == draft_id)
                .map(|(confirmation_id, _)| confirmation_id.clone())
                .collect();
            for confirmation_id in &confirmation_ids {
                state.confirmations.remove(confirmation_id);
            }
            let changed = removed || !confirmation_ids.is_empty();
            Ok((removed, changed))
        })
    }

    /// 可查询：按文本 / 类型 / 来源会话 / 草稿状态过滤长期记忆。
    pub fn query_memories(&self, query: &MemoryQuery) -> Result<Vec<MemoryItem>, SessionError> {
        let MemorySnapshot {
            revision: _,
            preferences,
            drafts,
        } = self.snapshot()?;
        let needle = query
            .text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_lowercase);
        let source_session_id = query.source_session_id.as_deref();

        let include_preferences =
            query.kind != Some(MemoryKind::WorkflowDraft) && query.draft_status.is_none();
        let include_drafts = query.kind != Some(MemoryKind::Preference);

        let mut items: Vec<MemoryItem> = Vec::new();
        if include_preferences {
            for preference in preferences {
                if let Some(source_session_id) = source_session_id {
                    if preference.source.session_id.as_deref() != Some(source_session_id) {
                        continue;
                    }
                }
                if let Some(needle) = &needle {
                    if !preference_matches(&preference, needle) {
                        continue;
                    }
                }
                items.push(MemoryItem::Preference(preference));
            }
        }
        if include_drafts {
            for draft in drafts {
                if let Some(expected) = query.draft_status {
                    if draft.status() != expected {
                        continue;
                    }
                }
                if let Some(source_session_id) = source_session_id {
                    if draft.source.session_id.as_deref() != Some(source_session_id) {
                        continue;
                    }
                }
                if let Some(needle) = &needle {
                    if !draft_matches(&draft, needle) {
                        continue;
                    }
                }
                items.push(MemoryItem::WorkflowDraft(draft));
            }
        }
        Ok(items)
    }

    /// 文本查询快捷方式。
    pub fn search(&self, text: &str) -> Result<Vec<MemoryItem>, SessionError> {
        self.query_memories(&MemoryQuery::new().with_text(text))
    }

    /// 清除全部长期记忆（偏好 + 草稿）；保留 revision 单调递增。
    ///
    /// 这是逻辑删除 + 原子覆盖快照，不保证物理擦除（SSD / 文件系统快照可能保留旧块）。
    pub fn clear_all(&self) -> Result<ClearOutcome, SessionError> {
        self.with_locked_state(|state| {
            let preferences_removed = state.preferences.len();
            let drafts_removed = state.drafts.len();
            let confirmations_removed = state.confirmations.len();
            let changed =
                preferences_removed > 0 || drafts_removed > 0 || confirmations_removed > 0;
            state.preferences.clear();
            state.drafts.clear();
            state.confirmations.clear();
            Ok((
                ClearOutcome {
                    preferences_removed,
                    drafts_removed,
                    confirmations_removed,
                },
                changed,
            ))
        })
    }

    /// 清除来源会话派生的全部记忆（source.sessionId == session_id）。
    ///
    /// 典型用途：删除某会话后清理它产生的草稿 / 偏好；不会触碰其他来源的记忆。
    pub fn clear_by_session(&self, session_id: &SessionId) -> Result<ClearOutcome, SessionError> {
        let target = session_id.as_str().to_string();
        self.with_locked_state(move |state| {
            let preference_keys: Vec<String> = state
                .preferences
                .iter()
                .filter(|(_, preference)| {
                    preference.source.session_id.as_deref() == Some(target.as_str())
                })
                .map(|(key, _)| key.as_str().to_string())
                .collect();
            let draft_ids: Vec<String> = state
                .drafts
                .iter()
                .filter(|(_, draft)| draft.source.session_id.as_deref() == Some(target.as_str()))
                .map(|(draft_id, _)| draft_id.as_str().to_string())
                .collect();
            for key in &preference_keys {
                state.preferences.remove(key);
            }
            for draft_id in &draft_ids {
                state.drafts.remove(draft_id);
            }
            // 草稿被删了，针对它的确认挑战也必须一起消失（否则残留可被重放的凭证）。
            let removed_confirmations: Vec<String> = state
                .confirmations
                .iter()
                .filter(|(_, record)| {
                    draft_ids
                        .iter()
                        .any(|draft_id| draft_id == &record.draft_id)
                })
                .map(|(confirmation_id, _)| confirmation_id.clone())
                .collect();
            for confirmation_id in &removed_confirmations {
                state.confirmations.remove(confirmation_id);
            }
            let changed = !preference_keys.is_empty()
                || !draft_ids.is_empty()
                || !removed_confirmations.is_empty();
            Ok((
                ClearOutcome {
                    preferences_removed: preference_keys.len(),
                    drafts_removed: draft_ids.len(),
                    confirmations_removed: removed_confirmations.len(),
                },
                changed,
            ))
        })
    }

    fn redact_preference_content(
        &self,
        key: &str,
        value: JsonValue,
    ) -> Result<(RedactionReport, JsonValue), SessionError> {
        // 用偏好 key 本身作为顶层字段名：默认按字段名脱敏的策略会因此把敏感 key
        // （例如 openai.apiKey）的值整体替换，而不是把密钥写进长期记忆。
        let mut content = object(vec![(key, value)]);
        let report = self
            .config
            .redactor
            .redact(RedactionSurface::Memory, &mut content)
            .map_err(|detail| SessionError::RedactionRejected { detail })?;
        let value =
            content
                .lookup(key)
                .cloned()
                .ok_or_else(|| SessionError::RedactionRejected {
                    detail: "redaction hook removed the preference value".to_string(),
                })?;
        Ok((report, value))
    }

    fn redact_draft_content(
        &self,
        title: String,
        workflow: JsonValue,
    ) -> Result<(RedactionReport, String, JsonValue), SessionError> {
        let mut content = object(vec![("title", string(title)), ("workflow", workflow)]);
        let report = self
            .config
            .redactor
            .redact(RedactionSurface::Memory, &mut content)
            .map_err(|detail| SessionError::RedactionRejected { detail })?;
        let redacted_title = content
            .lookup("title")
            .and_then(|value| value.as_str())
            .map(str::to_string)
            .ok_or_else(|| SessionError::RedactionRejected {
                detail: "redaction hook removed or invalidated the title field".to_string(),
            })?;
        validate_title(&redacted_title).map_err(|reason| SessionError::RedactionRejected {
            detail: format!("redaction produced an invalid title: {reason}"),
        })?;
        let redacted_workflow =
            content
                .lookup("workflow")
                .cloned()
                .ok_or_else(|| SessionError::RedactionRejected {
                    detail: "redaction hook removed the workflow field".to_string(),
                })?;
        Ok((report, redacted_title, redacted_workflow))
    }

    fn load_state(&self) -> Result<MemoryState, SessionError> {
        let path = self.snapshot_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(MemoryState::default())
            }
            Err(error) => return Err(SessionError::io("read memory snapshot", &path, error)),
        };
        if bytes.iter().all(|byte| byte.is_ascii_whitespace()) {
            return Ok(MemoryState::default());
        }
        let text = std::str::from_utf8(&bytes).map_err(|error| {
            corrupt_detail(&path, format!("memory.json is not valid UTF-8: {error}"))
        })?;
        let value = parse_json(text).map_err(|error| {
            corrupt_detail(&path, format!("memory.json is not valid JSON: {error}"))
        })?;
        decode_memory_state(&value).map_err(|detail| corrupt_detail(&path, detail))
    }

    fn persist_state(&self, state: &MemoryState) -> Result<(), SessionError> {
        let path = self.snapshot_path();
        let text = to_json_string(&encode_memory_state(state));
        atomic_write(&path, text.as_bytes(), "write memory snapshot")
    }

    fn with_locked_state<T>(
        &self,
        update: impl FnOnce(&mut MemoryState) -> Result<(T, bool), SessionError>,
    ) -> Result<T, SessionError> {
        let lock_path = self.lock_path();
        let _guard = acquire_lock(
            self.config.lock_backend.as_ref(),
            &lock_path,
            self.config.lock_mode,
            "long_term_memory",
        )?;
        let mut state = self.load_state()?;
        let (value, changed) = update(&mut state)?;
        if changed {
            state.revision = state.revision.saturating_add(1);
            self.persist_state(&state)?;
        }
        Ok(value)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
struct MemoryState {
    revision: u64,
    preferences: BTreeMap<String, Preference>,
    drafts: BTreeMap<String, WorkflowDraft>,
    /// 已签发 / 已消费 / 已吊销的确认挑战（token 只有摘要）。
    confirmations: BTreeMap<String, ConfirmationRecord>,
}

impl MemoryState {
    fn to_snapshot(&self) -> MemorySnapshot {
        let mut drafts: Vec<WorkflowDraft> = self.drafts.values().cloned().collect();
        drafts.sort_by(|left, right| {
            left.created_at_unix_ms
                .cmp(&right.created_at_unix_ms)
                .then_with(|| left.draft_id.cmp(&right.draft_id))
        });
        MemorySnapshot {
            revision: self.revision,
            preferences: self.preferences.values().cloned().collect(),
            drafts,
        }
    }
}

fn generate_draft_id() -> String {
    format!("draft_{}", fresh_hex(24))
}

fn generate_confirmation_id() -> String {
    format!("conf_{}", fresh_hex(24))
}

/// 草稿内容摘要：签发时的内容与确认时的内容必须一致。
///
/// 覆盖草稿的全部持久化字段（标题、IR、来源、时间戳）：任何一处被 `update_pending_draft`
/// 改过都会让旧凭证失效，避免「用户批准的是 A，最后确认的是 B」。
fn draft_content_digest(draft: &WorkflowDraft) -> String {
    kitx_standard::sha256::sha256_hex(to_json_string(&draft.to_json()).as_bytes())
}

/// 凭证与签发记录逐项核对（不改状态；`verify_confirmation` 与 `confirm_draft` 共用）。
///
/// 顺序：token 形态 → token 摘要（常量时间）→ 一次性状态 → 过期 → principal → draft → scope。
/// 失败**不消费凭证、不改草稿**（消费只发生在 `confirm_draft` 的后半段）。
fn check_credential_binding(
    record: &ConfirmationRecord,
    credential: &ConfirmationCredential,
    now: i64,
) -> Result<(), SessionError> {
    if !is_hex_token(&credential.token) {
        return Err(rejected(
            REASON_FORGED,
            "凭证 token 不是合法的一次性随机串".to_string(),
        ));
    }
    if !constant_time_eq(
        token_digest(&credential.token).as_bytes(),
        record.token_sha256.as_bytes(),
    ) {
        return Err(rejected(
            REASON_FORGED,
            "凭证 token 与签发记录不匹配".to_string(),
        ));
    }
    match record.state {
        ConfirmationState::Consumed { at_unix_ms } => {
            return Err(rejected(
                REASON_REPLAYED,
                format!("凭证已在 {at_unix_ms} 被消费，重放被拒绝"),
            ))
        }
        ConfirmationState::Revoked { at_unix_ms } => {
            return Err(rejected(
                REASON_REVOKED,
                format!("凭证已在 {at_unix_ms} 被吊销"),
            ))
        }
        ConfirmationState::Issued => {}
    }
    if now > record.expires_at_unix_ms {
        return Err(rejected(
            REASON_EXPIRED,
            format!(
                "凭证已过期（expiresAtUnixMs {} < now {}）",
                record.expires_at_unix_ms, now
            ),
        ));
    }
    if credential.principal != record.principal {
        return Err(rejected(
            REASON_PRINCIPAL,
            format!(
                "凭证签发给 {:?}，本次确认人 {:?}",
                record.principal, credential.principal
            ),
        ));
    }
    if credential.draft_id != record.draft_id {
        return Err(rejected(
            REASON_DRAFT,
            format!(
                "凭证绑定草稿 {:?}，本次要确认 {:?}",
                record.draft_id, credential.draft_id
            ),
        ));
    }
    if credential.scope != record.scope || record.scope != CONFIRM_DRAFT_SCOPE {
        return Err(rejected(
            REASON_SCOPE,
            format!(
                "凭证范围 {:?} 不能用于草稿确认（期望 {CONFIRM_DRAFT_SCOPE}）",
                record.scope
            ),
        ));
    }
    Ok(())
}

fn validate_preference_key(key: &str) -> Result<(), String> {
    let chars = key.chars().count();
    if chars == 0 || chars > MAX_PREFERENCE_KEY_CHARS {
        return Err(format!(
            "preference key length must be in 1..={MAX_PREFERENCE_KEY_CHARS}"
        ));
    }
    if key.trim().is_empty() {
        return Err("preference key must not be blank".to_string());
    }
    if key.chars().any(char::is_control) {
        return Err("preference key must not contain control characters".to_string());
    }
    Ok(())
}

fn validate_actor(by: &str) -> Result<(), String> {
    let chars = by.chars().count();
    if chars == 0 || chars > MAX_ACTOR_CHARS {
        return Err(format!("actor length must be in 1..={MAX_ACTOR_CHARS}"));
    }
    if by.trim().is_empty() {
        return Err("actor must not be blank".to_string());
    }
    if by.chars().any(char::is_control) {
        return Err("actor must not contain control characters".to_string());
    }
    Ok(())
}

fn corrupt_detail(path: &Path, detail: String) -> SessionError {
    SessionError::Corrupt {
        file: path.to_path_buf(),
        line: None,
        offset: None,
        detail,
    }
}

fn preference_matches(preference: &Preference, needle: &str) -> bool {
    preference.key.to_lowercase().contains(needle)
        || to_json_string(&preference.value)
            .to_lowercase()
            .contains(needle)
}

fn draft_matches(draft: &WorkflowDraft, needle: &str) -> bool {
    draft.title.to_lowercase().contains(needle)
        || to_json_string(&draft.workflow)
            .to_lowercase()
            .contains(needle)
}

fn encode_confirmation_evidence(evidence: &ConfirmationEvidence) -> JsonValue {
    match evidence {
        ConfirmationEvidence::Credential {
            confirmation_id,
            scope,
            issued_at_unix_ms,
            expires_at_unix_ms,
        } => object(vec![
            ("kind", string(evidence.as_str())),
            ("confirmationId", string(confirmation_id.as_str())),
            ("scope", string(scope.as_str())),
            ("issuedAtUnixMs", i64_value(*issued_at_unix_ms)),
            ("expiresAtUnixMs", i64_value(*expires_at_unix_ms)),
        ]),
        ConfirmationEvidence::LegacyUnverified => object(vec![("kind", string(evidence.as_str()))]),
    }
}

fn decode_confirmation_evidence(value: &JsonValue) -> Result<ConfirmationEvidence, String> {
    require_object(value, "draft confirmation evidence")?;
    let kind = req_str(value, "kind")?;
    match kind {
        "credential" => Ok(ConfirmationEvidence::Credential {
            confirmation_id: req_str(value, "confirmationId")?.to_string(),
            scope: req_str(value, "scope")?.to_string(),
            issued_at_unix_ms: req_i64(value, "issuedAtUnixMs")?,
            expires_at_unix_ms: req_i64(value, "expiresAtUnixMs")?,
        }),
        "legacy-unverified" => Ok(ConfirmationEvidence::LegacyUnverified),
        other => Err(format!("unknown confirmation evidence kind {other:?}")),
    }
}

fn encode_confirmation_record(record: &ConfirmationRecord) -> JsonValue {
    // token 只落摘要；报文里不出现明文 token。
    let mut pairs: Vec<(&str, JsonValue)> = vec![
        ("confirmationId", string(record.confirmation_id.as_str())),
        ("draftId", string(record.draft_id.as_str())),
        ("principal", string(record.principal.as_str())),
        ("scope", string(record.scope.as_str())),
        ("tokenSha256", string(record.token_sha256.as_str())),
        ("draftDigest", string(record.draft_digest.as_str())),
        ("acknowledgeReview", bool_value(record.acknowledge_review)),
        ("issuedAtUnixMs", i64_value(record.issued_at_unix_ms)),
        ("expiresAtUnixMs", i64_value(record.expires_at_unix_ms)),
        ("state", string(record.state.as_str())),
    ];
    if let Some(digest) = &record.display_digest {
        pairs.push(("displayDigest", string(digest.as_str())));
    }
    if let Some(at_unix_ms) = record.state.at_unix_ms() {
        pairs.push(("stateAtUnixMs", i64_value(at_unix_ms)));
    }
    object(pairs)
}

fn decode_confirmation_record(value: &JsonValue) -> Result<ConfirmationRecord, String> {
    require_object(value, "confirmation record")?;
    let confirmation_id = req_str(value, "confirmationId")?.to_string();
    validate_token_field(&confirmation_id, MAX_CONFIRMATION_ID_LEN)
        .map_err(|reason| format!("invalid confirmationId: {reason}"))?;
    let draft_id = req_str(value, "draftId")?.to_string();
    validate_token_field(&draft_id, MAX_DRAFT_ID_LEN)
        .map_err(|reason| format!("invalid confirmation draftId: {reason}"))?;
    let principal = req_str(value, "principal")?.to_string();
    validate_actor(&principal)?;
    let scope = req_str(value, "scope")?.to_string();
    validate_confirmation_scope(&scope)?;
    let token_sha256 = req_str(value, "tokenSha256")?.to_string();
    let draft_digest = req_str(value, "draftDigest")?.to_string();
    let acknowledge_review = opt_bool(value, "acknowledgeReview")?.unwrap_or(false);
    let display_digest = opt_str(value, "displayDigest")?.map(str::to_string);
    let issued_at_unix_ms = req_i64(value, "issuedAtUnixMs")?;
    let expires_at_unix_ms = req_i64(value, "expiresAtUnixMs")?;
    let state_at_unix_ms = opt_i64(value, "stateAtUnixMs")?;
    let state = match (req_str(value, "state")?, state_at_unix_ms) {
        ("issued", _) => ConfirmationState::Issued,
        ("consumed", Some(at_unix_ms)) => ConfirmationState::Consumed { at_unix_ms },
        ("revoked", Some(at_unix_ms)) => ConfirmationState::Revoked { at_unix_ms },
        ("consumed" | "revoked", None) => {
            return Err("confirmation record state requires stateAtUnixMs".to_string())
        }
        (other, _) => return Err(format!("unknown confirmation record state {other:?}")),
    };
    Ok(ConfirmationRecord {
        confirmation_id,
        draft_id,
        principal,
        scope,
        token_sha256,
        draft_digest,
        acknowledge_review,
        display_digest,
        issued_at_unix_ms,
        expires_at_unix_ms,
        state,
    })
}

fn encode_memory_state(state: &MemoryState) -> JsonValue {
    let preferences: Vec<JsonValue> = state
        .preferences
        .values()
        .map(Preference::to_json)
        .collect();
    let mut drafts: Vec<&WorkflowDraft> = state.drafts.values().collect();
    drafts.sort_by(|left, right| {
        left.created_at_unix_ms
            .cmp(&right.created_at_unix_ms)
            .then_with(|| left.draft_id.cmp(&right.draft_id))
    });
    let drafts: Vec<JsonValue> = drafts.iter().map(|draft| draft.to_json()).collect();
    let confirmations: Vec<JsonValue> = state
        .confirmations
        .values()
        .map(encode_confirmation_record)
        .collect();
    object(vec![
        ("schemaVersion", u32_value(MEMORY_SCHEMA_VERSION)),
        ("revision", u64_value(state.revision)),
        ("preferences", JsonValue::Array(preferences)),
        ("drafts", JsonValue::Array(drafts)),
        ("confirmations", JsonValue::Array(confirmations)),
    ])
}

fn decode_memory_state(value: &JsonValue) -> Result<MemoryState, String> {
    require_object(value, "memory snapshot")?;
    let schema_version = req_u64(value, "schemaVersion")?;
    if schema_version != MEMORY_SCHEMA_VERSION as u64 {
        return Err(format!(
            "unsupported memory schemaVersion {schema_version} (expected {MEMORY_SCHEMA_VERSION})"
        ));
    }
    let revision = req_u64(value, "revision")?;
    let preference_values = req_array(value, "preferences")?;
    let draft_values = req_array(value, "drafts")?;
    let mut preferences: BTreeMap<String, Preference> = BTreeMap::new();
    for item in preference_values {
        let preference = Preference::from_json(item)?;
        if preferences
            .insert(preference.key.clone(), preference)
            .is_some()
        {
            return Err("duplicate preference key in memory snapshot".to_string());
        }
    }
    let mut drafts: BTreeMap<String, WorkflowDraft> = BTreeMap::new();
    for item in draft_values {
        let draft = WorkflowDraft::from_json(item)?;
        if drafts.insert(draft.draft_id.clone(), draft).is_some() {
            return Err("duplicate draftId in memory snapshot".to_string());
        }
    }
    // `confirmations` 是后加的段：旧快照没有它，按空表读入（向后兼容，但不伪造审计）。
    let mut confirmations: BTreeMap<String, ConfirmationRecord> = BTreeMap::new();
    match value.lookup("confirmations") {
        None | Some(JsonValue::Null) => {}
        Some(JsonValue::Array(items)) => {
            for item in items {
                let record = decode_confirmation_record(item)?;
                if confirmations
                    .insert(record.confirmation_id.clone(), record)
                    .is_some()
                {
                    return Err("duplicate confirmationId in memory snapshot".to_string());
                }
            }
        }
        Some(_) => return Err("field confirmations must be an array".to_string()),
    }
    Ok(MemoryState {
        revision,
        preferences,
        drafts,
        confirmations,
    })
}
