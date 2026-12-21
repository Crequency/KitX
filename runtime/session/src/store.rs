//! SessionStore：会话持久化、单写者会话锁、时间线追加、幂等重放与损坏恢复。
//!
//! 目录布局：
//!   <root>/<session-id>/session.json       元数据（创建时间 / title / hostNodeId）
//!   <root>/<session-id>/transcript.jsonl   权威时间线（每行一条 TranscriptEntry）
//!   <root>/<session-id>/session.lock       写者锁文件（FileLockBackend 持有 OS 独占锁）
//!   <root>/<session-id>/quarantine/        显式恢复时移出的损坏前缀后缀文件
//!
//! 生命周期：create_session / open_session 返回 SessionHandle 并在其生命周期内持有独占锁；
//! Drop 句柄即释放。load_snapshot 是无锁只读视图（适合跨设备只读 / UI 预览）。
//! host_node_id 是会话的单宿主所有权锚点：turn lease 只允许由匹配的 host Node 获取/续租/追加；
//! 跨设备 host 转移需要后续独立控制面操作，不通过租约接管静默完成。

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kitx_standard::json::{parse_json, to_json_string};

use crate::clock::{Clock, SystemClock};
use crate::context::{context_window, ContextWindow, ContextWindowPolicy};
use crate::error::SessionError;
use crate::fsutil::atomic_write;
use crate::ids::{fresh_hex, SessionId};
use crate::lock::{acquire_lock, FileLockBackend, LockBackend, LockGuard, LockMode};
use crate::redact::{RedactionHook, RedactionPolicy, RedactionSurface};
use crate::transcript::{
    parse_transcript_bytes, validate_entry_id, validate_group, validate_kind, validate_title,
    ActiveTurnLease, AppendRequest, NewEntry, SessionMeta, SessionSnapshot, SessionSummary,
    TranscriptCorruption, TranscriptEntry, TranscriptParse, QUARANTINE_DIR, SESSION_LOCK_FILE,
    SESSION_META_FILE, TRANSCRIPT_FILE,
};

/// SessionStore 的可注入依赖。
#[derive(Clone)]
pub struct SessionStoreConfig {
    /// 锁后端（默认 FileLockBackend）。
    pub lock_backend: Arc<dyn LockBackend>,
    /// 并发写者策略（默认 Reject）。
    pub lock_mode: LockMode,
    /// 写入前的 redaction hook（默认 RedactionPolicy）。
    pub redactor: Arc<dyn RedactionHook>,
    /// 写时间戳的时钟（默认 SystemClock）。
    pub clock: Arc<dyn Clock>,
}

impl Default for SessionStoreConfig {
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

impl SessionStoreConfig {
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

/// 创建会话的请求。
#[derive(Debug, Clone, Default)]
pub struct CreateSessionRequest {
    /// None 时自动生成 SessionId。
    pub session_id: Option<SessionId>,
    /// 可选展示标题（宿主 UI 元数据，不经 redaction；不要放密钥）。
    pub title: Option<String>,
    /// 可选 host Node 标识（所有权锚点，仅记录）。
    pub host_node_id: Option<String>,
}

impl CreateSessionRequest {
    /// 空请求：自动 id，无标题。
    pub fn new() -> Self {
        Self::default()
    }

    /// 指定 session id（例如重放/恢复时）。
    pub fn with_session_id(mut self, session_id: SessionId) -> Self {
        self.session_id = Some(session_id);
        self
    }

    /// 设置标题。
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// 设置 host Node 标识。
    pub fn with_host_node_id(mut self, host_node_id: impl Into<String>) -> Self {
        self.host_node_id = Some(host_node_id.into());
        self
    }
}

/// 一次 append 的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct AppendOutcome {
    /// 写入（或幂等命中的既有）记录（payload 已 redacted）。
    pub entry: TranscriptEntry,
    /// true：新追加；false：同一 entryId 的幂等重放，未写盘。
    pub appended: bool,
    /// 本次 redaction 替换的字段路径。
    pub redacted_fields: Vec<String>,
}

impl AppendOutcome {
    /// 该记录的 seq。
    pub fn seq(&self) -> u64 {
        self.entry.seq
    }
}

/// 打开写者时的加载报告。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionLoadReport {
    /// 打开写者时自动丢弃并截断的尾部未完成字节数。
    pub tail_discarded_bytes: u64,
}

/// 损坏恢复策略（目前只有一种显式策略，保留扩展位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryStrategy {
    /// 以第一处坏完整行为界：把坏记录及其后全部字节原样移入 quarantine/，时间线截断到
    /// 最后一条可验证记录；无法解析的 session.json 会用时间线首个时间戳重建。
    QuarantineUnreadableSuffix,
}

/// recover_session 的结果摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    /// 处理的会话。
    pub session_id: SessionId,
    /// 保留的时间线条数。
    pub kept_entries: usize,
    /// 移入隔离文件的总字节数（时间线后缀 + 旧元数据）。
    pub quarantined_bytes: u64,
    /// 隔离文件路径（位于会话目录的 quarantine/ 下）。
    pub quarantined_paths: Vec<PathBuf>,
    /// 是否重建了 session.json（title 与 hostNodeId 丢失）。
    pub meta_rebuilt: bool,
}

/// 会话存储句柄（会话目录的根）。
#[derive(Clone)]
pub struct SessionStore {
    root: PathBuf,
    config: Arc<SessionStoreConfig>,
}

impl SessionStore {
    /// 以默认配置打开（或创建）会话根目录；root 通常是 <node-data>/sessions。
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, SessionError> {
        Self::open_with_config(root, SessionStoreConfig::default())
    }

    /// 以自定义配置打开（或创建）会话根目录。
    pub fn open_with_config(
        root: impl Into<PathBuf>,
        config: SessionStoreConfig,
    ) -> Result<Self, SessionError> {
        let root = root.into();
        fs::create_dir_all(&root)
            .map_err(|error| SessionError::io("create session store directory", &root, error))?;
        Ok(Self {
            root,
            config: Arc::new(config),
        })
    }

    /// 会话根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 某个会话的目录路径（不检查是否存在）。
    pub fn session_dir(&self, id: &SessionId) -> PathBuf {
        self.root.join(id.as_str())
    }

    /// 会话目录是否存在。
    pub fn session_exists(&self, id: &SessionId) -> bool {
        self.session_dir(id).is_dir()
    }

    /// 新建会话并返回持有独占写者锁的句柄。
    ///
    /// 若同 id 目录已存在（包括上次创建中途崩溃留下的目录）返回 AlreadyExists；
    /// 不会自动覆盖已有会话。
    pub fn create_session(
        &self,
        request: CreateSessionRequest,
    ) -> Result<SessionHandle, SessionError> {
        let CreateSessionRequest {
            session_id,
            title,
            host_node_id,
        } = request;
        if let Some(title) = &title {
            validate_title(title).map_err(SessionError::InvalidArgument)?;
        }
        if let Some(host) = &host_node_id {
            if host.trim().is_empty() || host.chars().count() > 128 {
                return Err(SessionError::InvalidArgument(
                    "hostNodeId must be a non-blank string of at most 128 chars".to_string(),
                ));
            }
        }
        let id = session_id.unwrap_or_else(SessionId::generate);
        fs::create_dir_all(&self.root).map_err(|error| {
            SessionError::io("create session store directory", &self.root, error)
        })?;
        let dir = self.session_dir(&id);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(SessionError::AlreadyExists {
                    entity: "session",
                    id: id.to_string(),
                })
            }
            Err(error) => return Err(SessionError::io("create session directory", &dir, error)),
        }

        let created = self.initialize_new_session(&id, &dir, title, host_node_id);
        if created.is_err() {
            // 只清理本次 create_dir 成功创建的目录。
            let _ = fs::remove_dir_all(&dir);
        }
        created
    }

    fn initialize_new_session(
        &self,
        id: &SessionId,
        dir: &Path,
        title: Option<String>,
        host_node_id: Option<String>,
    ) -> Result<SessionHandle, SessionError> {
        let lock_path = dir.join(SESSION_LOCK_FILE);
        let guard = acquire_lock(
            self.config.lock_backend.as_ref(),
            &lock_path,
            self.config.lock_mode,
            id.as_str(),
        )?;
        let now = self.config.clock.now_unix_ms();
        let meta = SessionMeta::new(id.clone(), title, host_node_id, now);
        write_meta_atomic(dir, &meta)?;
        let transcript_path = dir.join(TRANSCRIPT_FILE);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&transcript_path)
            .map_err(|error| SessionError::io("create transcript", &transcript_path, error))?;
        file.sync_all()
            .map_err(|error| SessionError::io("sync empty transcript", &transcript_path, error))?;

        Ok(SessionHandle {
            store: self.clone(),
            id: id.clone(),
            meta,
            entries: Vec::new(),
            index: HashMap::new(),
            transcript: file,
            lock_guard: guard,
            load_report: SessionLoadReport::default(),
            valid_bytes: 0,
        })
    }

    /// 打开已有会话并获取独占写者锁（按配置的 lock_mode：拒绝 or 排队）。
    ///
    /// 末尾未完成字节会被自动截断（记录在 SessionLoadReport::tail_discarded_bytes）。
    /// 完整行损坏返回 Corrupt；需要显式 recover_session。
    pub fn open_session(&self, id: &SessionId) -> Result<SessionHandle, SessionError> {
        let dir = self.session_dir(id);
        if !dir.is_dir() {
            return Err(SessionError::NotFound {
                entity: "session",
                id: id.to_string(),
            });
        }
        let lock_path = dir.join(SESSION_LOCK_FILE);
        let guard = acquire_lock(
            self.config.lock_backend.as_ref(),
            &lock_path,
            self.config.lock_mode,
            id.as_str(),
        )?;

        let meta = load_meta_file(&dir, id)?;
        let transcript_path = dir.join(TRANSCRIPT_FILE);
        let bytes = read_transcript_file_bytes(&transcript_path)?;
        let parsed = parse_transcript_bytes(&bytes);
        if let Some(issue) = parsed.corruption.as_ref() {
            return Err(corruption_error(&transcript_path, issue));
        }
        if parsed.tail_discarded_bytes > 0 {
            truncate_transcript(&transcript_path, parsed.valid_bytes)?;
        }
        let TranscriptParse {
            entries,
            valid_bytes,
            tail_discarded_bytes,
            corruption: _,
        } = parsed;

        let mut transcript = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&transcript_path)
            .map_err(|error| {
                SessionError::io("open transcript for writing", &transcript_path, error)
            })?;
        transcript
            .seek(SeekFrom::Start(valid_bytes))
            .map_err(|error| SessionError::io("seek transcript", &transcript_path, error))?;
        let mut index: HashMap<String, u64> = HashMap::new();
        for entry in &entries {
            index.insert(entry.entry_id.clone(), entry.seq);
        }

        Ok(SessionHandle {
            store: self.clone(),
            id: id.clone(),
            meta,
            entries,
            index,
            transcript,
            lock_guard: guard,
            load_report: SessionLoadReport {
                tail_discarded_bytes,
            },
            valid_bytes,
        })
    }

    /// 无锁只读加载（不改磁盘，不获取写者锁）。
    ///
    /// 尾部未完成字节被忽略并计入 SessionSnapshot::tail_discarded_bytes；
    /// 完整行损坏返回 session.corrupt（不自动修复）。
    pub fn load_snapshot(&self, id: &SessionId) -> Result<SessionSnapshot, SessionError> {
        let dir = self.session_dir(id);
        if !dir.is_dir() {
            return Err(SessionError::NotFound {
                entity: "session",
                id: id.to_string(),
            });
        }
        let meta = load_meta_file(&dir, id)?;
        let transcript_path = dir.join(TRANSCRIPT_FILE);
        let bytes = read_transcript_file_bytes(&transcript_path)?;
        let parsed = parse_transcript_bytes(&bytes);
        if let Some(issue) = parsed.corruption.as_ref() {
            return Err(corruption_error(&transcript_path, issue));
        }
        Ok(SessionSnapshot {
            meta,
            entries: parsed.entries,
            tail_discarded_bytes: parsed.tail_discarded_bytes,
        })
    }

    /// 列出可读会话摘要（按最近更新时间倒序，其次按 id）。
    ///
    /// 损坏 / 不可读的目录会被跳过（仅供发现；要发现损坏请对具体 id 调 load_snapshot）。
    pub fn list_sessions(&self) -> Result<Vec<SessionSummary>, SessionError> {
        let read_dir = fs::read_dir(&self.root)
            .map_err(|error| SessionError::io("list session directory", &self.root, error))?;
        let mut summaries: Vec<SessionSummary> = Vec::new();
        for dir_entry in read_dir {
            let Ok(dir_entry) = dir_entry else { continue };
            let path = dir_entry.path();
            if !path.is_dir() {
                continue;
            }
            let file_name = dir_entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let Ok(id) = SessionId::parse(name) else {
                continue;
            };
            let Ok(snapshot) = self.load_snapshot(&id) else {
                continue;
            };
            let last_entry_at = snapshot.entries.last().map(|entry| entry.at_unix_ms);
            let updated_at_unix_ms = last_entry_at
                .map(|at| at.max(snapshot.meta.created_at_unix_ms))
                .unwrap_or(snapshot.meta.created_at_unix_ms);
            summaries.push(SessionSummary {
                id,
                title: snapshot.meta.title.clone(),
                host_node_id: snapshot.meta.host_node_id.clone(),
                created_at_unix_ms: snapshot.meta.created_at_unix_ms,
                updated_at_unix_ms,
                entry_count: snapshot.entries.len(),
            });
        }
        summaries.sort_by(|left, right| {
            right
                .updated_at_unix_ms
                .cmp(&left.updated_at_unix_ms)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(summaries)
    }

    /// 显式损坏恢复：获取写者锁后把不可读后缀隔离到 quarantine/，再截断时间线。
    ///
    /// 只在调用方明确接受“丢弃坏记录及之后全部记录”时使用；普通打开是 fail-closed 的。
    /// 元数据不可解析时按时间线首条时间戳重建（title 与 hostNodeId 清空）。
    pub fn recover_session(
        &self,
        id: &SessionId,
        strategy: RecoveryStrategy,
    ) -> Result<RecoveryReport, SessionError> {
        match strategy {
            RecoveryStrategy::QuarantineUnreadableSuffix => {}
        }
        let dir = self.session_dir(id);
        if !dir.is_dir() {
            return Err(SessionError::NotFound {
                entity: "session",
                id: id.to_string(),
            });
        }
        let lock_path = dir.join(SESSION_LOCK_FILE);
        let _guard = acquire_lock(
            self.config.lock_backend.as_ref(),
            &lock_path,
            self.config.lock_mode,
            id.as_str(),
        )?;
        self.recover_session_locked(id, &dir)
    }

    fn recover_session_locked(
        &self,
        id: &SessionId,
        dir: &Path,
    ) -> Result<RecoveryReport, SessionError> {
        let now = self.config.clock.now_unix_ms();
        let transcript_path = dir.join(TRANSCRIPT_FILE);
        let bytes = match fs::read(&transcript_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(SessionError::io(
                    "read transcript for recovery",
                    &transcript_path,
                    error,
                ))
            }
        };
        let parsed = parse_transcript_bytes(&bytes);
        let mut quarantined_paths: Vec<PathBuf> = Vec::new();
        let mut quarantined_bytes: u64 = 0;

        let valid_bytes = parsed.valid_bytes;
        let suffix_start = valid_bytes as usize;
        if suffix_start < bytes.len() {
            let suffix = &bytes[suffix_start..];
            let quarantine_path = quarantine_bytes(
                dir,
                &format!("transcript-{now}-{}.corrupt", fresh_hex(8)),
                suffix,
            )?;
            quarantined_bytes = quarantined_bytes.saturating_add(suffix.len() as u64);
            quarantined_paths.push(quarantine_path);
            truncate_transcript(&transcript_path, valid_bytes)?;
        }
        if !transcript_path.exists() {
            let empty = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&transcript_path)
                .map_err(|error| {
                    SessionError::io("create empty transcript", &transcript_path, error)
                })?;
            let _ = empty.sync_all();
        }

        let meta_path = dir.join(SESSION_META_FILE);
        let meta_needs_rebuild = match load_meta_file(dir, id) {
            Ok(_) => false,
            Err(SessionError::Corrupt { .. }) => true,
            Err(other) => return Err(other),
        };
        let mut meta_rebuilt = false;
        if meta_needs_rebuild {
            if let Ok(raw) = fs::read(&meta_path) {
                if !raw.is_empty() {
                    let quarantine_path = quarantine_bytes(
                        dir,
                        &format!("session-{now}-{}.corrupt", fresh_hex(8)),
                        &raw,
                    )?;
                    quarantined_bytes = quarantined_bytes.saturating_add(raw.len() as u64);
                    quarantined_paths.push(quarantine_path);
                }
            }
            let created_at = parsed
                .entries
                .first()
                .map(|entry| entry.at_unix_ms)
                .unwrap_or(now);
            let rebuilt = SessionMeta::new(id.clone(), None, None, created_at);
            write_meta_atomic(dir, &rebuilt)?;
            meta_rebuilt = true;
        }

        Ok(RecoveryReport {
            session_id: id.clone(),
            kept_entries: parsed.entries.len(),
            quarantined_bytes,
            quarantined_paths,
            meta_rebuilt,
        })
    }
}

/// 持有独占写者锁的会话句柄。所有写操作经 &mut self 串行；Drop 释放锁。
pub struct SessionHandle {
    store: SessionStore,
    id: SessionId,
    meta: SessionMeta,
    entries: Vec<TranscriptEntry>,
    index: HashMap<String, u64>,
    transcript: File,
    lock_guard: Box<dyn LockGuard>,
    load_report: SessionLoadReport,
    valid_bytes: u64,
}

impl SessionHandle {
    /// 会话 id。
    pub fn id(&self) -> &SessionId {
        &self.id
    }

    /// 当前会话元数据（title 可通过 set_title 修改）。
    pub fn meta(&self) -> &SessionMeta {
        &self.meta
    }

    /// 当前标题。
    pub fn title(&self) -> Option<&str> {
        self.meta.title.as_deref()
    }

    /// 全部已接受的时间线记录（seq 升序）。
    pub fn entries(&self) -> &[TranscriptEntry] {
        &self.entries
    }

    /// 记录条数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否还没有任何记录。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// revision = 已接受记录条数（append 成功 +1，幂等重放不增）。
    pub fn revision(&self) -> u64 {
        self.entries.len() as u64
    }

    /// 最新 seq。
    pub fn latest_seq(&self) -> Option<u64> {
        self.entries.last().map(|entry| entry.seq)
    }

    /// 打开 / 创建写者时的加载报告。
    pub fn load_report(&self) -> &SessionLoadReport {
        &self.load_report
    }

    /// 持有的锁文件路径（诊断 / 审计）。
    pub fn lock_path(&self) -> &Path {
        self.lock_guard.path()
    }

    /// 所属的会话存储（用于无锁只读快照等）。
    pub fn store(&self) -> &SessionStore {
        &self.store
    }

    /// 按 seq 取记录（seq 从 1 开始连续）。
    pub fn entry_by_seq(&self, seq: u64) -> Option<&TranscriptEntry> {
        if seq == 0 {
            return None;
        }
        let index = (seq - 1) as usize;
        self.entries.get(index).filter(|entry| entry.seq == seq)
    }

    /// 按 entryId 取记录。
    pub fn entry_by_id(&self, entry_id: &str) -> Option<&TranscriptEntry> {
        let seq = *self.index.get(entry_id)?;
        self.entry_by_seq(seq)
    }

    /// 构造只读快照（含时间线拷贝）。
    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            meta: self.meta.clone(),
            entries: self.entries.clone(),
            tail_discarded_bytes: self.load_report.tail_discarded_bytes,
        }
    }

    /// 按上下文窗口策略裁剪当前时间线。
    pub fn context_window(&self, policy: &ContextWindowPolicy) -> ContextWindow {
        context_window(&self.entries, policy)
    }

    /// 普通追加一条时间线记录（受活动租约约束）。
    ///
    /// 当会话存在未过期 `activeTurnLease` 时 fail-closed 返回 `TurnLeaseConflict`，
    /// 调用方必须改用 [`SessionHandle::append_with_lease`]。
    pub fn append(&mut self, request: AppendRequest) -> Result<AppendOutcome, SessionError> {
        self.reject_if_active_lease_blocks_plain_append()?;
        self.append_entry_inner(request)
    }

    /// 统一内部写入口：校验、redaction、幂等与落盘。调用方负责租约/CAS 校验。
    ///
    /// 1. 校验 kind / group / entryId；
    /// 2. 调用 redaction hook 处理 payload（Err -> RedactionRejected，不落盘）；
    /// 3. 若 entryId 已存在：内容相同则幂等返回 appended=false；不同则 IdempotencyConflict；
    /// 4. 追加写入一行 JSON + sync_data，然后更新内存状态。
    fn append_entry_inner(
        &mut self,
        request: AppendRequest,
    ) -> Result<AppendOutcome, SessionError> {
        let AppendRequest {
            entry_id,
            kind,
            mut payload,
            group,
            pinned,
            token_estimate,
        } = request;

        validate_kind(&kind).map_err(SessionError::InvalidArgument)?;
        if let Some(group) = &group {
            validate_group(group).map_err(SessionError::InvalidArgument)?;
        }
        let entry_id = match entry_id {
            Some(entry_id) => {
                validate_entry_id(&entry_id).map_err(SessionError::InvalidArgument)?;
                entry_id
            }
            None => self.generate_entry_id(),
        };

        let redaction = self
            .store
            .config
            .redactor
            .redact(RedactionSurface::Transcript, &mut payload)
            .map_err(|detail| SessionError::RedactionRejected { detail })?;

        if let Some(existing_seq) = self.index.get(&entry_id).copied() {
            let existing =
                self.entry_by_seq(existing_seq)
                    .cloned()
                    .ok_or_else(|| SessionError::Corrupt {
                        file: self.transcript_path(),
                        line: None,
                        offset: None,
                        detail: format!("in-memory index points at missing seq {existing_seq}"),
                    })?;
            let same = existing.kind == kind
                && existing.payload == payload
                && existing.group == group
                && existing.pinned == pinned
                && existing.token_estimate == token_estimate;
            if !same {
                return Err(SessionError::IdempotencyConflict { entry_id });
            }
            return Ok(AppendOutcome {
                entry: existing,
                appended: false,
                redacted_fields: redaction.fields,
            });
        }

        let seq = self.entries.len() as u64 + 1;
        let entry = TranscriptEntry {
            seq,
            entry_id: entry_id.clone(),
            kind,
            at_unix_ms: self.store.config.clock.now_unix_ms(),
            payload,
            group,
            pinned,
            token_estimate,
        };
        let line = entry.encode_line();
        self.write_entry_line(&line)?;
        self.index.insert(entry_id, seq);
        self.entries.push(entry.clone());

        Ok(AppendOutcome {
            entry,
            appended: true,
            redacted_fields: redaction.fields,
        })
    }

    /// 乐观并发版本：要求无未过期活动租约且 revision == expected_revision。
    ///
    /// 注意：若调用方同时依赖 entryId 幂等重放，应使用 append（相同 entryId 重放会返回
    /// appended=false）；append_checked 在重试时可能因 revision 已前进而报 RevisionConflict。
    pub fn append_checked(
        &mut self,
        expected_revision: u64,
        request: AppendRequest,
    ) -> Result<AppendOutcome, SessionError> {
        self.reject_if_active_lease_blocks_plain_append()?;
        let actual = self.revision();
        if actual != expected_revision {
            return Err(SessionError::RevisionConflict {
                expected: expected_revision,
                actual,
            });
        }
        self.append_entry_inner(request)
    }

    fn reject_if_active_lease_blocks_plain_append(&self) -> Result<(), SessionError> {
        let now = clock_now_unix_ms(self.store.config.clock.as_ref());
        if let Some(lease) = &self.meta.active_turn_lease {
            if lease.is_valid_at(now) {
                return Err(SessionError::TurnLeaseConflict {
                    detail: format!(
                        "active lease {} (owner {}, turnSeq {}) is still valid until {} (now {}); use append_with_lease",
                        lease.lease_id,
                        lease.owner_host_node_id,
                        lease.turn_seq,
                        lease.expires_at_unix_ms,
                        now
                    ),
                });
            }
        }
        Ok(())
    }

    /// 修改展示标题并原子重写 session.json（不改变 revision，不写时间线）。
    pub fn set_title(&mut self, title: Option<String>) -> Result<(), SessionError> {
        if let Some(title) = &title {
            validate_title(title).map_err(SessionError::InvalidArgument)?;
        }
        let mut updated = self.meta.clone();
        updated.title = title;
        let dir = self.store.session_dir(&self.id);
        write_meta_atomic(&dir, &updated)?;
        self.meta = updated;
        Ok(())
    }

    /// 当前活动回合租约（可能已过期；用 `is_valid_at(now)` 判断）。
    pub fn active_turn_lease(&self) -> Option<&ActiveTurnLease> {
        self.meta.active_turn_lease.as_ref()
    }

    /// 获取活动回合租约（必须在已持单写者锁的 SessionHandle 上执行）。
    ///
    /// - `owner_host_node_id` 必须与会话元数据 `hostNodeId` 严格一致（单宿主所有权，
    ///   不允许借过期租约静默跨 host 接管）；
    /// - `ttl_ms == 0` 或时间戳溢出 `i64::MAX` 时 fail-closed 拒绝；
    /// - `expected_revision` 与当前 revision 不一致时返回 session.revision_conflict；
    /// - 存在未过期租约时 fail-closed 返回 session.turn_lease_conflict；
    /// - 前一个租约已过期时允许同一 host 接管，并以 checked_add 递增 turn_seq；
    /// - 租约通过原子替换写入 session.json 的 activeTurnLease 字段。
    pub fn acquire_turn_lease(
        &mut self,
        owner_host_node_id: &str,
        run_id: Option<&str>,
        ttl_ms: u64,
        expected_revision: Option<u64>,
    ) -> Result<ActiveTurnLease, SessionError> {
        validate_lease_owner_host(owner_host_node_id)?;
        if let Some(run_id) = run_id {
            validate_lease_run_id(run_id)?;
        }
        if ttl_ms == 0 {
            return Err(SessionError::InvalidArgument(
                "ttl_ms must be greater than 0".to_string(),
            ));
        }
        match self.meta.host_node_id.as_deref() {
            Some(host) if host == owner_host_node_id => {}
            Some(host) => {
                return Err(SessionError::TurnLeaseConflict {
                    detail: format!(
                        "owner host node {owner_host_node_id:?} does not match session host node {host:?}; cross-host takeover is forbidden"
                    ),
                })
            }
            None => {
                return Err(SessionError::TurnLeaseConflict {
                    detail: format!(
                        "session has no hostNodeId; cannot acquire turn lease for owner {owner_host_node_id:?}"
                    ),
                })
            }
        }
        if let Some(expected) = expected_revision {
            let actual = self.revision();
            if actual != expected {
                return Err(SessionError::RevisionConflict { expected, actual });
            }
        }
        let now = clock_now_unix_ms(self.store.config.clock.as_ref());
        let expires_at_unix_ms = checked_lease_expiry(now, ttl_ms)?;
        let next_turn_seq = match &self.meta.active_turn_lease {
            Some(existing) if existing.is_valid_at(now) => {
                return Err(SessionError::TurnLeaseConflict {
                    detail: format!(
                        "active lease {} (owner {}, turnSeq {}) is still valid until {} (now {})",
                        existing.lease_id,
                        existing.owner_host_node_id,
                        existing.turn_seq,
                        existing.expires_at_unix_ms,
                        now
                    ),
                });
            }
            Some(existing) => existing.turn_seq.max(self.meta.last_turn_seq),
            None => self.meta.last_turn_seq,
        };
        let next_turn_seq = next_turn_seq.checked_add(1).ok_or_else(|| {
            SessionError::TurnLeaseConflict {
                detail: "turnSeq overflow: cannot allocate a new turn sequence".to_string(),
            }
        })?;
        let lease = ActiveTurnLease {
            lease_id: format!("lease_{}", fresh_hex(24)),
            turn_seq: next_turn_seq,
            owner_host_node_id: owner_host_node_id.to_string(),
            acquired_at_unix_ms: now,
            expires_at_unix_ms,
            run_id: run_id.map(str::to_string),
        };
        self.set_turn_state(Some(lease.clone()), Some(next_turn_seq))?;
        Ok(lease)
    }

    /// 续租：仅当 lease_id 匹配且租约尚未过期时刷新 expires_at；否则 fail-closed。
    ///
    /// 额外拒绝零 TTL、时间戳溢出与时钟回拨（`now < acquiredAt` 或新过期时间早于
    /// `acquiredAt`），避免写出无法反序列化的非法租约。
    pub fn renew_turn_lease(
        &mut self,
        lease_id: &str,
        ttl_ms: u64,
    ) -> Result<ActiveTurnLease, SessionError> {
        if ttl_ms == 0 {
            return Err(SessionError::InvalidArgument(
                "ttl_ms must be greater than 0".to_string(),
            ));
        }
        let now = clock_now_unix_ms(self.store.config.clock.as_ref());
        let current = match &self.meta.active_turn_lease {
            Some(lease) => lease.clone(),
            None => {
                return Err(SessionError::TurnLeaseConflict {
                    detail: "no active turn lease to renew".to_string(),
                })
            }
        };
        if current.lease_id != lease_id {
            return Err(SessionError::TurnLeaseConflict {
                detail: format!(
                    "leaseId mismatch: active lease is {}",
                    current.lease_id
                ),
            });
        }
        if now < current.acquired_at_unix_ms {
            return Err(SessionError::TurnLeaseConflict {
                detail: format!(
                    "clock moved backwards: now {now} is before lease {lease_id} acquiredAt {}",
                    current.acquired_at_unix_ms
                ),
            });
        }
        if !current.is_valid_at(now) {
            return Err(SessionError::TurnLeaseConflict {
                detail: format!(
                    "lease {lease_id} expired at {} (now {now})",
                    current.expires_at_unix_ms
                ),
            });
        }
        let new_expires_at_unix_ms = checked_lease_expiry(now, ttl_ms)?;
        if new_expires_at_unix_ms < current.acquired_at_unix_ms {
            return Err(SessionError::TurnLeaseConflict {
                detail: format!(
                    "clock moved backwards: renewed expiresAt {new_expires_at_unix_ms} is before lease {lease_id} acquiredAt {}",
                    current.acquired_at_unix_ms
                ),
            });
        }
        let mut renewed = current;
        renewed.expires_at_unix_ms = new_expires_at_unix_ms;
        self.set_active_turn_lease(Some(renewed.clone()))?;
        Ok(renewed)
    }

    /// 释放租约：仅当 lease_id 匹配时清除；不匹配 / 无租约均拒绝（防误删他人租约）。
    pub fn release_turn_lease(&mut self, lease_id: &str) -> Result<(), SessionError> {
        let current = match &self.meta.active_turn_lease {
            Some(lease) => lease.clone(),
            None => {
                return Err(SessionError::TurnLeaseConflict {
                    detail: "no active turn lease to release".to_string(),
                })
            }
        };
        if current.lease_id != lease_id {
            return Err(SessionError::TurnLeaseConflict {
                detail: format!(
                    "leaseId mismatch: active lease is {}",
                    current.lease_id
                ),
            });
        }
        self.set_active_turn_lease(None)
    }

    /// 重启恢复：清理已过期租约并返回被清理的租约；无租约或未过期返回 None。
    pub fn recover_expired_lease(&mut self) -> Result<Option<ActiveTurnLease>, SessionError> {
        let now = clock_now_unix_ms(self.store.config.clock.as_ref());
        let expired = match &self.meta.active_turn_lease {
            Some(lease) if !lease.is_valid_at(now) => lease.clone(),
            _ => return Ok(None),
        };
        self.set_active_turn_lease(None)?;
        Ok(Some(expired))
    }

    /// 带租约校验的追加：必须同时满足 lease_id 匹配且未过期、expected_revision == revision。
    /// 任一不满足 fail-closed 拒绝，且不写入 transcript.jsonl。
    pub fn append_with_lease(
        &mut self,
        lease_id: &str,
        expected_revision: u64,
        entry: NewEntry,
    ) -> Result<TranscriptEntry, SessionError> {
        let now = clock_now_unix_ms(self.store.config.clock.as_ref());
        let current = match &self.meta.active_turn_lease {
            Some(lease) => lease.clone(),
            None => {
                return Err(SessionError::TurnLeaseConflict {
                    detail: "no active turn lease; acquire before appending".to_string(),
                })
            }
        };
        if current.lease_id != lease_id {
            return Err(SessionError::TurnLeaseConflict {
                detail: format!(
                    "leaseId mismatch: active lease is {}",
                    current.lease_id
                ),
            });
        }
        if !current.is_valid_at(now) {
            return Err(SessionError::TurnLeaseConflict {
                detail: format!(
                    "lease {lease_id} expired at {} (now {now})",
                    current.expires_at_unix_ms
                ),
            });
        }
        let actual = self.revision();
        if actual != expected_revision {
            return Err(SessionError::RevisionConflict {
                expected: expected_revision,
                actual,
            });
        }
        let outcome = self.append_entry_inner(entry)?;
        Ok(outcome.entry)
    }

    fn set_active_turn_lease(
        &mut self,
        lease: Option<ActiveTurnLease>,
    ) -> Result<(), SessionError> {
        self.set_turn_state(lease, None)
    }

    fn set_turn_state(
        &mut self,
        lease: Option<ActiveTurnLease>,
        last_turn_seq: Option<u64>,
    ) -> Result<(), SessionError> {
        let mut updated = self.meta.clone();
        updated.active_turn_lease = lease;
        if let Some(seq) = last_turn_seq {
            updated.last_turn_seq = seq;
        }
        let dir = self.store.session_dir(&self.id);
        write_meta_atomic(&dir, &updated)?;
        self.meta = updated;
        Ok(())
    }

    fn transcript_path(&self) -> PathBuf {
        self.store.session_dir(&self.id).join(TRANSCRIPT_FILE)
    }

    fn generate_entry_id(&self) -> String {
        loop {
            let candidate = format!("e_{}", fresh_hex(24));
            if !self.index.contains_key(&candidate) {
                return candidate;
            }
        }
    }

    fn write_entry_line(&mut self, line: &str) -> Result<(), SessionError> {
        let prior_len = self.valid_bytes;
        let path = self.transcript_path();
        if let Err(error) = self.transcript.seek(SeekFrom::Start(prior_len)) {
            return Err(SessionError::io("seek transcript", &path, error));
        }
        if let Err(error) = self.transcript.write_all(line.as_bytes()) {
            self.rollback_transcript_len(prior_len);
            return Err(SessionError::io("append transcript entry", &path, error));
        }
        if let Err(error) = self.transcript.sync_data() {
            self.rollback_transcript_len(prior_len);
            return Err(SessionError::io("sync transcript entry", &path, error));
        }
        self.valid_bytes = prior_len + line.len() as u64;
        Ok(())
    }

    fn rollback_transcript_len(&mut self, prior_len: u64) {
        // 尽力而为：失败时不覆盖原始错误；最坏情况留下可被 open_session 自动截断的尾行。
        let _ = self.transcript.set_len(prior_len);
        let _ = self.transcript.sync_data();
        let _ = self.transcript.seek(SeekFrom::Start(prior_len));
    }
}

// ------------------------------------------------------------------ helpers

fn clock_now_unix_ms(clock: &dyn Clock) -> u64 {
    let now = clock.now_unix_ms();
    if now < 0 {
        0
    } else {
        now as u64
    }
}

/// 计算租约过期时间：拒绝零 TTL、u64 溢出与超过 `i64::MAX` 的时钟上限。
fn checked_lease_expiry(now_unix_ms: u64, ttl_ms: u64) -> Result<u64, SessionError> {
    if ttl_ms == 0 {
        return Err(SessionError::InvalidArgument(
            "ttl_ms must be greater than 0".to_string(),
        ));
    }
    let expires_at = now_unix_ms
        .checked_add(ttl_ms)
        .ok_or_else(|| SessionError::InvalidArgument(format!(
            "ttl_ms {ttl_ms} overflows timestamp at now {now_unix_ms}"
        )))?;
    if expires_at > i64::MAX as u64 {
        return Err(SessionError::InvalidArgument(format!(
            "lease expiry {expires_at} exceeds i64::MAX"
        )));
    }
    Ok(expires_at)
}

fn validate_lease_owner_host(owner: &str) -> Result<(), SessionError> {
    if owner.trim().is_empty() || owner.chars().count() > 128 {
        return Err(SessionError::InvalidArgument(
            "owner_host_node_id must be a non-blank string of at most 128 chars".to_string(),
        ));
    }
    if owner.chars().any(char::is_control) {
        return Err(SessionError::InvalidArgument(
            "owner_host_node_id must not contain control characters".to_string(),
        ));
    }
    Ok(())
}

fn validate_lease_run_id(run_id: &str) -> Result<(), SessionError> {
    if run_id.trim().is_empty() || run_id.chars().count() > 256 {
        return Err(SessionError::InvalidArgument(
            "run_id must be a non-blank string of at most 256 chars".to_string(),
        ));
    }
    if run_id.chars().any(char::is_control) {
        return Err(SessionError::InvalidArgument(
            "run_id must not contain control characters".to_string(),
        ));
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

fn corruption_error(path: &Path, issue: &TranscriptCorruption) -> SessionError {
    SessionError::Corrupt {
        file: path.to_path_buf(),
        line: Some(issue.line),
        offset: Some(issue.offset),
        detail: issue.detail.clone(),
    }
}

fn load_meta_file(dir: &Path, id: &SessionId) -> Result<SessionMeta, SessionError> {
    let path = dir.join(SESSION_META_FILE);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(corrupt_detail(&path, "session.json is missing".to_string()))
        }
        Err(error) => return Err(SessionError::io("read session metadata", &path, error)),
    };
    let text = std::str::from_utf8(&bytes).map_err(|error| {
        corrupt_detail(&path, format!("session.json is not valid UTF-8: {error}"))
    })?;
    let value = parse_json(text).map_err(|error| {
        corrupt_detail(&path, format!("session.json is not valid JSON: {error}"))
    })?;
    let meta = SessionMeta::from_json(&value).map_err(|detail| corrupt_detail(&path, detail))?;
    if &meta.id != id {
        return Err(corrupt_detail(
            &path,
            format!(
                "session id mismatch: directory is {id}, metadata is {}",
                meta.id
            ),
        ));
    }
    Ok(meta)
}

fn write_meta_atomic(dir: &Path, meta: &SessionMeta) -> Result<(), SessionError> {
    let path = dir.join(SESSION_META_FILE);
    let text = to_json_string(&meta.to_json());
    atomic_write(&path, text.as_bytes(), "write session metadata")
}

fn read_transcript_file_bytes(path: &Path) -> Result<Vec<u8>, SessionError> {
    match fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(corrupt_detail(
            path,
            "transcript.jsonl is missing".to_string(),
        )),
        Err(error) => Err(SessionError::io("read transcript", path, error)),
    }
}

fn truncate_transcript(path: &Path, valid_bytes: u64) -> Result<(), SessionError> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|error| SessionError::io("open transcript for truncation", path, error))?;
    file.set_len(valid_bytes)
        .map_err(|error| SessionError::io("truncate transcript", path, error))?;
    file.sync_all()
        .map_err(|error| SessionError::io("sync truncated transcript", path, error))?;
    Ok(())
}

fn quarantine_bytes(dir: &Path, file_name: &str, bytes: &[u8]) -> Result<PathBuf, SessionError> {
    let quarantine_dir = dir.join(QUARANTINE_DIR);
    fs::create_dir_all(&quarantine_dir)
        .map_err(|error| SessionError::io("create quarantine directory", &quarantine_dir, error))?;
    let path = quarantine_dir.join(file_name);
    atomic_write(&path, bytes, "write quarantine file")?;
    Ok(path)
}
