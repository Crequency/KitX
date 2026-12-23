//! SessionStore ↔ Agent 持久化适配器（切入点 B：transcript 持久化 + Active-Turn Lease）。
//!
//! 边界：
//! - 本模块是加法扩展：Node 既有 `AgentRunHost` 内存默认路径不变，客户端可渐进 opt-in；
//! - 所有写入必须经 `SessionHandle::append_with_lease`：租约 id 匹配 + 未过期 + revision 匹配；
//! - 所有写入（包括直接 `AgentSessionRecorder::append` 的自定义 note/goal/reason/审批摘要/
//!   工具结果）统一走内部脱敏管道：键名遮密 + 自由文本值级模式遮密 + 工具原始载荷白名单投影,
//!   再由 SessionStore 默认 RedactionPolicy 二次校验（fail-closed，绝不落盘未脱敏敏感字段）；
//! - `AgentSessionRecorder` 在 `finish()` 与 `Drop` 时显式释放租约，避免僵尸租约；
//! - 上下文读取只走 `SessionStore::load_snapshot`（无锁只读），复用 `context_window`。

use kitx_agent_runtime::{TraceEvent, TraceEventKind, TraceLog};
use kitx_agent_session::{
    context_window, kinds, ActiveTurnLease, AppendRequest, ContextWindow, ContextWindowPolicy,
    CreateSessionRequest, NewEntry, RedactionPolicy, SessionError, SessionHandle, SessionId,
    SessionStore, TranscriptEntry as SessionTranscriptEntry, REDACTED,
};
use kitx_model_gateway::observability::{TraceRedactionPolicy, TraceRedactor};
use kitx_standard::json::JsonValue;

/// 适配器写入的会话事件 schema 标识（附加在 payload 上，便于后续续聊/恢复识别）。
pub const SESSION_EVENT_SCHEMA: &str = "kitx.agent.session.event/v1";

/// 单条字符串值脱敏后的最大字符数（防止大载荷落盘）。
const MAX_SANITIZED_STRING_CHARS: usize = 512;
/// 数组最多保留的元素数。
const MAX_SANITIZED_ARRAY_ITEMS: usize = 32;
/// 对象最多保留的键值对数。
const MAX_SANITIZED_OBJECT_PAIRS: usize = 128;
/// 递归最大深度。
const MAX_SANITIZED_DEPTH: usize = 32;
/// 单条 payload 最多访问的节点数（超出部分折叠为 `[REDACTED]`）。
const MAX_SANITIZED_NODES: usize = 4096;
/// 工具输入/输出原始载荷默认允许保留的白名单安全元字段。
const SAFE_TOOL_PAYLOAD_FIELDS: [&str; 4] = ["capability", "succeeded", "code", "summary"];

/// 将 Agent `TraceEventKind` 映射为 `kitx_agent_session::kinds::*`。
pub fn agent_event_kind_to_session_kind(event: &TraceEvent) -> &'static str {
    match &event.kind {
        TraceEventKind::GoalAccepted { .. } => kinds::USER,
        TraceEventKind::ModelTurn { .. } => kinds::ASSISTANT,
        TraceEventKind::ToolCallStarted { .. } => kinds::TOOL_CALL,
        TraceEventKind::ToolCallFinished { .. } => kinds::TOOL_RESULT,
        TraceEventKind::ApprovalRequested { .. } | TraceEventKind::ApprovalResolved { .. } => {
            kinds::APPROVAL
        }
        TraceEventKind::RunFinished { .. } => kinds::ASSISTANT,
        _ => kinds::SYSTEM,
    }
}

/// 把单条 Agent Trace 事件映射为脱敏后的 `NewEntry`。
///
/// 统一内部脱敏管道：
/// 1. 工具输入/输出原始载荷只保留白名单安全元字段（capability/succeeded/code/summary）；
/// 2. 递归键名遮密 + 自由文本值级模式遮密（Bearer/sk-/password/token/secret/api key）与长度封顶；
/// 3. 再套用 `TraceRedactionPolicy`（字段名 + PII/路径值模式），失败时 fail-closed 返回
///    `SessionError::RedactionRejected`。
///
/// 返回的 entry 还会在 `append_with_lease` 内再次经过 SessionStore 的 RedactionHook。
pub fn trace_event_to_new_entry(
    event: &TraceEvent,
    run_id: Option<&str>,
) -> Result<NewEntry, SessionError> {
    let kind = agent_event_kind_to_session_kind(event);
    let mut payload = event.to_json();
    if let JsonValue::Object(pairs) = &mut payload {
        pairs.push((
            "sessionEventSchema".to_string(),
            JsonValue::String(SESSION_EVENT_SCHEMA.to_string()),
        ));
        if let Some(run_id) = run_id {
            pairs.push(("runId".to_string(), JsonValue::String(run_id.to_string())));
        }
    }
    sanitize_payload_for_kind(kind, &mut payload)?;
    Ok(AppendRequest::new(kind, payload))
}

/// 统一内部脱敏管道（同时供 `trace_event_to_new_entry` 与 `AgentSessionRecorder::append` 使用）。
fn sanitize_payload_for_kind(kind: &str, payload: &mut JsonValue) -> Result<(), SessionError> {
    // 1) 工具输入/输出原始大载荷默认不落盘，只保留白名单安全元字段。
    project_tool_payloads(kind, payload);
    // 2) 递归键名遮密 + 自由文本值级模式遮密 + 长度/深度/节点封顶。
    let mut budget = MAX_SANITIZED_NODES;
    let key_policy = RedactionPolicy::new();
    sanitize_json_value(payload, 0, &mut budget, &key_policy);
    // 3) 复用统一 Trace 脱敏策略覆盖 PII/路径等额外值模式；失败 fail-closed。
    let trace_policy = TraceRedactionPolicy::default();
    trace_policy
        .redact(payload)
        .map_err(|failure| SessionError::RedactionRejected {
            detail: failure.to_string(),
        })?;
    Ok(())
}

fn sanitize_entry(entry: &mut NewEntry) -> Result<(), SessionError> {
    sanitize_payload_for_kind(&entry.kind, &mut entry.payload)
}

fn project_tool_payloads(kind: &str, payload: &mut JsonValue) {
    let payload_kind = payload
        .lookup("kind")
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    let JsonValue::Object(pairs) = payload else {
        return;
    };
    match kind {
        kinds::TOOL_CALL => project_object_field(pairs, "input"),
        kinds::TOOL_RESULT => project_object_field(pairs, "output"),
        kinds::APPROVAL => project_approval_request_input(pairs),
        _ => {}
    }
    match payload_kind.as_deref() {
        Some("tool_call_started") => project_object_field(pairs, "input"),
        Some("tool_call_finished") | Some("run_finished") => project_object_field(pairs, "output"),
        Some("approval_requested") => project_approval_request_input(pairs),
        _ => {}
    }
}

fn project_object_field(pairs: &mut [(String, JsonValue)], field: &str) {
    for (key, value) in pairs.iter_mut() {
        if key == field {
            *value = summarize_tool_payload(value);
        }
    }
}

fn project_approval_request_input(pairs: &mut [(String, JsonValue)]) {
    for (key, value) in pairs.iter_mut() {
        if key != "request" {
            continue;
        }
        let JsonValue::Object(request_pairs) = value else {
            continue;
        };
        for (request_key, request_value) in request_pairs.iter_mut() {
            if request_key != "action" {
                continue;
            }
            let JsonValue::Object(action_pairs) = request_value else {
                continue;
            };
            project_object_field(action_pairs, "input");
        }
    }
}

/// 将工具原始输入/输出载荷投影为白名单安全元字段；非白名单字段一律省略。
fn summarize_tool_payload(raw: &JsonValue) -> JsonValue {
    match raw {
        JsonValue::Object(pairs) => {
            let mut kept: Vec<(String, JsonValue)> = Vec::new();
            for (key, value) in pairs {
                if SAFE_TOOL_PAYLOAD_FIELDS.contains(&key.as_str()) {
                    kept.push((key.clone(), value.clone()));
                }
            }
            JsonValue::Object(kept)
        }
        JsonValue::Array(items) => JsonValue::Array(
            items
                .iter()
                .take(MAX_SANITIZED_ARRAY_ITEMS)
                .map(summarize_tool_payload)
                .collect(),
        ),
        JsonValue::String(text) => JsonValue::String(sanitize_text_value(text)),
        _ => raw.clone(),
    }
}

fn sanitize_json_value(
    value: &mut JsonValue,
    depth: usize,
    budget: &mut usize,
    key_policy: &RedactionPolicy,
) {
    if depth > MAX_SANITIZED_DEPTH || *budget == 0 {
        *value = JsonValue::String(REDACTED.to_string());
        return;
    }
    *budget -= 1;
    match value {
        JsonValue::String(text) => {
            *text = sanitize_text_value(text);
        }
        JsonValue::Array(items) => {
            if items.len() > MAX_SANITIZED_ARRAY_ITEMS {
                items.truncate(MAX_SANITIZED_ARRAY_ITEMS);
            }
            for child in items.iter_mut() {
                sanitize_json_value(child, depth + 1, budget, key_policy);
            }
        }
        JsonValue::Object(pairs) => {
            if pairs.len() > MAX_SANITIZED_OBJECT_PAIRS {
                pairs.truncate(MAX_SANITIZED_OBJECT_PAIRS);
            }
            for (key, child) in pairs.iter_mut() {
                if key_policy.is_sensitive_key(key) {
                    *child = JsonValue::String(REDACTED.to_string());
                } else {
                    sanitize_json_value(child, depth + 1, budget, key_policy);
                }
            }
        }
        _ => {}
    }
}

fn sanitize_text_value(text: &str) -> String {
    truncate_chars(&redact_free_text(text), MAX_SANITIZED_STRING_CHARS)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}...[truncated]")
    } else {
        taken
    }
}

/// 自由文本值级模式遮密（大小写不敏感）：
/// `Bearer <token>`、`sk-[A-Za-z0-9_-]+`、`password|token|secret\s*[:=]\s*\S+`、
/// `api[_-]?key\s*[:=]\s*\S+` 命中片段统一替换为 `[REDACTED]`。
pub(crate) fn redact_free_text(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < text.len() {
        if let Some(end) = match_secret_pattern(&lower, lower_bytes, index) {
            output.push_str(REDACTED);
            index = end;
        } else {
            let Some(character) = text[index..].chars().next() else {
                break;
            };
            output.push(character);
            index += character.len_utf8();
        }
    }
    output
}

fn match_secret_pattern(lower: &str, bytes: &[u8], index: usize) -> Option<usize> {
    let len = bytes.len();
    // Bearer <token>：要求词边界，后接至少一个空白与 token。
    if lower[index..].starts_with("bearer")
        && (index == 0 || !bytes[index - 1].is_ascii_alphanumeric())
    {
        let mut cursor = index + "bearer".len();
        let whitespace_start = cursor;
        while cursor < len && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor > whitespace_start && cursor < len {
            while cursor < len && !bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            return Some(cursor);
        }
    }
    // sk-[A-Za-z0-9_-]+（包含 sk-proj-...）。
    if lower[index..].starts_with("sk-") {
        let mut cursor = index + 3;
        let start = cursor;
        while cursor < len
            && (bytes[cursor].is_ascii_alphanumeric()
                || bytes[cursor] == b'_'
                || bytes[cursor] == b'-')
        {
            cursor += 1;
        }
        if cursor > start {
            return Some(cursor);
        }
    }
    // password / token / secret \s*[:=]\s*\S+
    for keyword in ["password", "secret", "token"] {
        if lower[index..].starts_with(keyword) {
            if let Some(end) = match_value_assignment(bytes, index + keyword.len()) {
                return Some(end);
            }
        }
    }
    // api[_-]?key \s*[:=]\s*\S+
    if lower[index..].starts_with("api") {
        let mut cursor = index + 3;
        if cursor < len && (bytes[cursor] == b'-' || bytes[cursor] == b'_') {
            cursor += 1;
        }
        if lower[cursor..].starts_with("key") {
            if let Some(end) = match_value_assignment(bytes, cursor + 3) {
                return Some(end);
            }
        }
    }
    None
}

fn match_value_assignment(bytes: &[u8], mut cursor: usize) -> Option<usize> {
    let len = bytes.len();
    while cursor < len && bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }
    if cursor >= len || (bytes[cursor] != b':' && bytes[cursor] != b'=') {
        return None;
    }
    cursor += 1;
    while cursor < len && bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }
    let value_start = cursor;
    while cursor < len && !bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }
    if cursor > value_start {
        Some(cursor)
    } else {
        None
    }
}

/// 持有 SessionHandle + 当前 ActiveTurnLease + expected_revision 的持久化记录器。
///
/// 每次写入走统一脱敏管道 + `append_with_lease` 并自动推进 `expected_revision`；
/// `finish()` 或 `Drop` 时显式释放租约，避免进程异常退出留下僵尸租约。
pub struct AgentSessionRecorder {
    session: SessionHandle,
    lease: Option<ActiveTurnLease>,
    expected_revision: u64,
    run_id: Option<String>,
}

impl AgentSessionRecorder {
    /// 打开已有会话并获取活动回合租约。
    ///
    /// `expected_revision` 为 Some 时要求当前 revision 匹配，否则 `session.revision_conflict`。
    pub fn open(
        store: &SessionStore,
        session_id: &SessionId,
        owner_host_node_id: &str,
        run_id: Option<&str>,
        ttl_ms: u64,
        expected_revision: Option<u64>,
    ) -> Result<Self, SessionError> {
        let mut session = store.open_session(session_id)?;
        let lease =
            session.acquire_turn_lease(owner_host_node_id, run_id, ttl_ms, expected_revision)?;
        let expected_revision = session.revision();
        Ok(Self {
            session,
            lease: Some(lease),
            expected_revision,
            run_id: run_id.map(str::to_string),
        })
    }

    /// 新建会话并立刻获取活动回合租约（revision 0）。
    pub fn create(
        store: &SessionStore,
        request: CreateSessionRequest,
        owner_host_node_id: &str,
        run_id: Option<&str>,
        ttl_ms: u64,
    ) -> Result<Self, SessionError> {
        let mut session = store.create_session(request)?;
        let lease = session.acquire_turn_lease(owner_host_node_id, run_id, ttl_ms, Some(0))?;
        let expected_revision = session.revision();
        Ok(Self {
            session,
            lease: Some(lease),
            expected_revision,
            run_id: run_id.map(str::to_string),
        })
    }

    /// 底层会话句柄（只读）。
    pub fn session(&self) -> &SessionHandle {
        &self.session
    }

    /// 会话 id。
    pub fn session_id(&self) -> &SessionId {
        self.session.id()
    }

    /// 当前租约；`finish()` 后为 None。
    pub fn lease(&self) -> Option<&ActiveTurnLease> {
        self.lease.as_ref()
    }

    /// 下一条追加期望的 revision。
    pub fn expected_revision(&self) -> u64 {
        self.expected_revision
    }

    /// 记录一条 `NewEntry`：先经统一内部脱敏管道，再经 `append_with_lease` 写入并推进 revision。
    pub fn append(&mut self, mut entry: NewEntry) -> Result<SessionTranscriptEntry, SessionError> {
        sanitize_entry(&mut entry)?;
        let lease_id = self
            .lease
            .as_ref()
            .map(|lease| lease.lease_id.clone())
            .ok_or_else(|| SessionError::TurnLeaseConflict {
                detail: "recorder lease was already released".to_string(),
            })?;
        let written = self
            .session
            .append_with_lease(&lease_id, self.expected_revision, entry)?;
        self.expected_revision = self.session.revision();
        Ok(written)
    }

    /// 映射并记录一条 Agent Trace 事件。
    pub fn record_event(
        &mut self,
        event: &TraceEvent,
    ) -> Result<SessionTranscriptEntry, SessionError> {
        let entry = trace_event_to_new_entry(event, self.run_id.as_deref())?;
        self.append(entry)
    }

    /// 显式释放当前租约（幂等）。失败时保留租约以便调用方或 Drop 重试。
    pub fn finish(&mut self) -> Result<(), SessionError> {
        if let Some(lease) = self.lease.as_ref() {
            let lease_id = lease.lease_id.clone();
            self.session.release_turn_lease(&lease_id)?;
            self.lease = None;
        }
        Ok(())
    }
}

impl std::fmt::Debug for AgentSessionRecorder {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgentSessionRecorder")
            .field("session_id", &self.session.id().to_string())
            .field(
                "lease_id",
                &self.lease.as_ref().map(|lease| lease.lease_id.as_str()),
            )
            .field("expected_revision", &self.expected_revision)
            .finish()
    }
}

impl Drop for AgentSessionRecorder {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.as_ref() {
            // 尽力而为：显式 finish() 失败后才走到这里；即使失败，锁随句柄关闭释放。
            let lease_id = lease.lease_id.clone();
            let _ = self.session.release_turn_lease(&lease_id);
        }
    }
}

/// 只读加载会话历史并按上下文窗口裁剪（供 Agent 续聊 / 恢复使用）。
///
/// - `max_entries == 0` 表示不按条数截断；否则从最近条目取至少 `max_entries` 条，
///   若边界落在同一 `group` 内则向前扩展，绝不拆散同一 group；
/// - `max_tokens` 经 `ContextWindowPolicy::new` 传给 `context_window`（含 pinned / group 规则）。
pub fn load_session_context_window(
    store: &SessionStore,
    session_id: &str,
    max_entries: usize,
    max_tokens: usize,
) -> Result<ContextWindow, SessionError> {
    let id = SessionId::parse(session_id)?;
    let snapshot = store.load_snapshot(&id)?;
    let entries = trimmed_entries(&snapshot.entries, max_entries);
    let max_tokens_u32 = u32::try_from(max_tokens).unwrap_or(u32::MAX);
    let policy = ContextWindowPolicy::new(max_tokens_u32);
    Ok(context_window(entries, &policy))
}

fn trimmed_entries(
    entries: &[SessionTranscriptEntry],
    max_entries: usize,
) -> &[SessionTranscriptEntry] {
    if max_entries == 0 || entries.len() <= max_entries {
        return entries;
    }
    let mut start = entries.len() - max_entries;
    while start > 0 {
        let Some(group) = entries[start].group.as_deref() else {
            break;
        };
        if entries[start - 1].group.as_deref() == Some(group) {
            start -= 1;
        } else {
            break;
        }
    }
    &entries[start..]
}

/// `record_agent_run_to_session` 的结果摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRunSessionReport {
    /// 持久化到的会话 id。
    pub session_id: SessionId,
    /// 使用的租约 id。
    pub lease_id: String,
    /// 本轮 turn_seq。
    pub turn_seq: u64,
    /// 写入的事件条数。
    pub entries_recorded: usize,
    /// 写入后的会话 revision。
    pub revision: u64,
}

/// 组合辅助：把一次 Agent 运行的 TraceLog 逐事件脱敏落盘到已有会话，并在结束/异常时释放租约。
pub fn record_agent_run_to_session(
    store: &SessionStore,
    session_id: &SessionId,
    owner_host_node_id: &str,
    run_id: Option<&str>,
    trace: &TraceLog,
    ttl_ms: u64,
) -> Result<AgentRunSessionReport, SessionError> {
    let mut recorder =
        AgentSessionRecorder::open(store, session_id, owner_host_node_id, run_id, ttl_ms, None)?;
    let lease = recorder.lease().cloned();
    let lease_id = lease
        .as_ref()
        .map(|value| value.lease_id.clone())
        .unwrap_or_default();
    let turn_seq = lease.as_ref().map(|value| value.turn_seq).unwrap_or(0);
    let mut entries_recorded = 0usize;
    let mut first_error: Option<SessionError> = None;
    for event in trace.events() {
        match recorder.record_event(event) {
            Ok(_) => entries_recorded = entries_recorded.saturating_add(1),
            Err(error) => {
                first_error = Some(error);
                break;
            }
        }
    }
    let finish_result = recorder.finish();
    match (first_error, finish_result) {
        (Some(primary), Err(cleanup)) => Err(SessionError::Compound {
            primary: Box::new(primary),
            secondary: Box::new(cleanup),
        }),
        (Some(primary), Ok(())) => Err(primary),
        (None, Err(cleanup)) => Err(cleanup),
        (None, Ok(())) => {
            let revision = store.load_snapshot(session_id)?.revision();
            Ok(AgentRunSessionReport {
                session_id: session_id.clone(),
                lease_id,
                turn_seq,
                entries_recorded,
                revision,
            })
        }
    }
}
