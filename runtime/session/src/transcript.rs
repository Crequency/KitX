//! 会话时间线记录模型（JSONL）与会话元数据（JSON）。
//!
//! transcript.jsonl 每行一条编码后的 TranscriptEntry（不含首尾空白），文件以 '\n' 结尾。
//! seq 从 1 开始连续递增；entryId 在会话内唯一（幂等键）。
//! 加载时对“缺换行 / 截断的尾行”宽容（交给 SessionStore 处理），对完整行的损坏 fail-closed。

use std::collections::HashSet;

use kitx_standard::json::{parse_json, to_json_string, JsonValue};

use crate::context::{context_window, ContextWindow, ContextWindowPolicy};
use crate::ids::{SessionId, MAX_ENTRY_ID_LEN};
use crate::jsonutil::{
    bool_value, i64_value, object, opt_bool, opt_str, opt_u64, req_i64, req_str, req_u64,
    require_object, string, u32_value, u64_value,
};

/// 当前会话数据格式版本。
pub const SESSION_SCHEMA_VERSION: u32 = 1;
/// 会话目录下的时间线文件名。
pub const TRANSCRIPT_FILE: &str = "transcript.jsonl";
/// 会话目录下的元数据文件名。
pub const SESSION_META_FILE: &str = "session.json";
/// 会话目录下的写者锁文件名。
pub const SESSION_LOCK_FILE: &str = "session.lock";
/// 损坏恢复时的隔离文件目录名。
pub const QUARANTINE_DIR: &str = "quarantine";
/// 一条时间线记录的 kind 最大字符数。
pub const MAX_KIND_CHARS: usize = 64;
/// 一条时间线记录的 group 最大字符数。
pub const MAX_GROUP_CHARS: usize = 128;
/// 会话 / 草稿标题最大字符数。
pub const MAX_TITLE_CHARS: usize = 512;

/// 记录 kind 的约定常量（仅约定，不强制；其他非空字符串也可作为自定义 kind）。
pub mod kinds {
    /// 用户消息。
    pub const USER: &str = "user";
    /// 助手消息。
    pub const ASSISTANT: &str = "assistant";
    /// 一次工具调用请求。
    pub const TOOL_CALL: &str = "tool_call";
    /// 一次工具调用结果。
    pub const TOOL_RESULT: &str = "tool_result";
    /// 自主性 / 权限审批事件。
    pub const APPROVAL: &str = "approval";
    /// 宿主系统注入的提示或策略说明。
    pub const SYSTEM: &str = "system";
    /// 上文摘要（裁剪时的外部摘要可用）。
    pub const SUMMARY: &str = "summary";
    /// 其他说明性记录。
    pub const NOTE: &str = "note";
}

/// 校验 kind：1..=64 个非控制字符。
pub fn validate_kind(kind: &str) -> Result<(), String> {
    let chars = kind.chars().count();
    if chars == 0 || chars > MAX_KIND_CHARS {
        return Err(format!("kind length must be in 1..={MAX_KIND_CHARS}"));
    }
    if kind.chars().any(char::is_control) {
        return Err("kind must not contain control characters".to_string());
    }
    Ok(())
}

/// 校验 entryId：1..=128 个字符、非空白、不含控制字符。
pub fn validate_entry_id(entry_id: &str) -> Result<(), String> {
    let chars = entry_id.chars().count();
    if chars == 0 || chars > MAX_ENTRY_ID_LEN {
        return Err(format!("entryId length must be in 1..={MAX_ENTRY_ID_LEN}"));
    }
    if entry_id.trim().is_empty() {
        return Err("entryId must not be blank".to_string());
    }
    if entry_id.chars().any(char::is_control) {
        return Err("entryId must not contain control characters".to_string());
    }
    Ok(())
}

/// 校验 group：1..=128 个字符，不含控制字符。
pub fn validate_group(group: &str) -> Result<(), String> {
    let chars = group.chars().count();
    if chars == 0 || chars > MAX_GROUP_CHARS {
        return Err(format!("group length must be in 1..={MAX_GROUP_CHARS}"));
    }
    if group.chars().any(char::is_control) {
        return Err("group must not contain control characters".to_string());
    }
    Ok(())
}

/// 校验标题：1..=512 个字符，不含控制字符（空标题也拒绝）。供草稿标题与会话标题共用。
pub fn validate_title(title: &str) -> Result<(), String> {
    let chars = title.chars().count();
    if chars == 0 || chars > MAX_TITLE_CHARS {
        return Err(format!("title length must be in 1..={MAX_TITLE_CHARS}"));
    }
    if title.chars().any(char::is_control) {
        return Err("title must not contain control characters".to_string());
    }
    Ok(())
}

/// 一次活动回合租约（session.json 的可选 `activeTurnLease` 字段）。
///
/// 用于跨重启 / 多前端协调：同一会话同一时刻只允许一个未过期的活动回合持有者追加记录。
/// 旧版 session.json 缺少该字段时解码为 None，保持向后兼容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTurnLease {
    /// 不透明租约 id（lease_ 前缀 + 随机材料）。
    pub lease_id: String,
    /// 回合序号；从 1 开始，过期租约被接管时递增、不重置。
    pub turn_seq: u64,
    /// 持有租约的 host Node 标识。
    pub owner_host_node_id: String,
    /// 获取时间（Unix 毫秒）。
    pub acquired_at_unix_ms: u64,
    /// 过期时间（Unix 毫秒）；now >= expires_at 即失效。
    pub expires_at_unix_ms: u64,
    /// 可选运行 id（例如 Agent runId / traceId）。
    pub run_id: Option<String>,
}

impl ActiveTurnLease {
    /// 在当前时间下是否仍然有效（严格早于过期时间）。
    pub fn is_valid_at(&self, now_unix_ms: u64) -> bool {
        now_unix_ms < self.expires_at_unix_ms
    }

    /// 编码为 JsonValue。
    pub fn to_json(&self) -> JsonValue {
        let mut pairs: Vec<(&str, JsonValue)> = vec![
            ("leaseId", string(self.lease_id.as_str())),
            ("turnSeq", u64_value(self.turn_seq)),
            (
                "ownerHostNodeId",
                string(self.owner_host_node_id.as_str()),
            ),
            ("acquiredAtUnixMs", u64_value(self.acquired_at_unix_ms)),
            ("expiresAtUnixMs", u64_value(self.expires_at_unix_ms)),
        ];
        if let Some(run_id) = &self.run_id {
            pairs.push(("runId", string(run_id.as_str())));
        }
        object(pairs)
    }

    /// 从 JsonValue 解码（严格校验必填字段）。
    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        require_object(value, "active turn lease")?;
        let lease_id = req_str(value, "leaseId")?.to_string();
        validate_lease_field("leaseId", &lease_id, 128)?;
        let turn_seq = req_u64(value, "turnSeq")?;
        if turn_seq == 0 {
            return Err("turnSeq must be >= 1".to_string());
        }
        let owner_host_node_id = req_str(value, "ownerHostNodeId")?.to_string();
        validate_lease_field("ownerHostNodeId", &owner_host_node_id, 128)?;
        let acquired_at_unix_ms = req_u64(value, "acquiredAtUnixMs")?;
        let expires_at_unix_ms = req_u64(value, "expiresAtUnixMs")?;
        if expires_at_unix_ms < acquired_at_unix_ms {
            return Err("expiresAtUnixMs must be >= acquiredAtUnixMs".to_string());
        }
        let run_id = match opt_str(value, "runId")? {
            Some(run_id) => {
                validate_lease_field("runId", run_id, 256)?;
                Some(run_id.to_string())
            }
            None => None,
        };
        Ok(Self {
            lease_id,
            turn_seq,
            owner_host_node_id,
            acquired_at_unix_ms,
            expires_at_unix_ms,
            run_id,
        })
    }
}

fn validate_lease_field(name: &str, value: &str, max_chars: usize) -> Result<(), String> {
    if value.trim().is_empty() || value.chars().count() > max_chars {
        return Err(format!(
            "{name} must be a non-blank string of at most {max_chars} chars"
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{name} must not contain control characters"));
    }
    Ok(())
}

/// 会话元数据（session.json 的内容）。
///
/// 时间线与 entry 元数据（revision = entries.len()）是权威状态；本文件只保存创建时的信息与
/// 可变的 UI title / activeTurnLease。任何 append 都不必回写 session.json，避免“追加成功但元数据没写”的裂口。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMeta {
    /// 格式版本，目前固定 1。
    pub schema_version: u32,
    /// 会话 id（必须与目录名一致）。
    pub id: SessionId,
    /// 展示标题（可选，宿主 UI 元数据；不经过 redaction）。
    pub title: Option<String>,
    /// 创建时记录的 host Node 标识（所有权锚点；校验由 Agent Runtime / Node 负责）。
    pub host_node_id: Option<String>,
    /// 创建时间（Unix 毫秒）。
    pub created_at_unix_ms: i64,
    /// 可选的活动回合租约（旧文件缺省为 None）。
    pub active_turn_lease: Option<ActiveTurnLease>,
    /// 已分配过的最大回合序号（旧文件缺省 0）；用于清理过期租约后仍单调递增 turn_seq。
    pub last_turn_seq: u64,
}

impl SessionMeta {
    /// 构造一条新的元数据。
    pub(crate) fn new(
        id: SessionId,
        title: Option<String>,
        host_node_id: Option<String>,
        created_at_unix_ms: i64,
    ) -> Self {
        Self {
            schema_version: SESSION_SCHEMA_VERSION,
            id,
            title,
            host_node_id,
            created_at_unix_ms,
            active_turn_lease: None,
            last_turn_seq: 0,
        }
    }

    /// 编码为 JsonValue。
    pub fn to_json(&self) -> JsonValue {
        let mut pairs: Vec<(&str, JsonValue)> = vec![
            ("schemaVersion", u32_value(self.schema_version)),
            ("id", string(self.id.as_str())),
            ("title", opt_str_json(self.title.as_deref())),
            ("hostNodeId", opt_str_json(self.host_node_id.as_deref())),
            ("createdAtUnixMs", i64_value(self.created_at_unix_ms)),
        ];
        if let Some(lease) = &self.active_turn_lease {
            pairs.push(("activeTurnLease", lease.to_json()));
        }
        if self.last_turn_seq > 0 {
            pairs.push(("lastTurnSeq", u64_value(self.last_turn_seq)));
        }
        object(pairs)
    }

    /// 从 JsonValue 解码（严格校验版本与必填字段）。
    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        require_object(value, "session metadata")?;
        let schema_version = req_u64(value, "schemaVersion")?;
        if schema_version != SESSION_SCHEMA_VERSION as u64 {
            return Err(format!(
                "unsupported session schemaVersion {schema_version} (expected {SESSION_SCHEMA_VERSION})"
            ));
        }
        let id_text = req_str(value, "id")?;
        let id = SessionId::parse(id_text).map_err(|error| error.to_string())?;
        let title = opt_str(value, "title")?.map(str::to_string);
        if let Some(title) = &title {
            validate_title(title)?;
        }
        let host_node_id = opt_str(value, "hostNodeId")?.map(str::to_string);
        if let Some(host) = &host_node_id {
            if host.trim().is_empty() || host.chars().count() > 128 {
                return Err(
                    "hostNodeId must be a non-blank string of at most 128 chars".to_string()
                );
            }
        }
        let created_at_unix_ms = req_i64(value, "createdAtUnixMs")?;
        let active_turn_lease = match value.lookup("activeTurnLease") {
            None | Some(JsonValue::Null) => None,
            Some(lease_value) => Some(ActiveTurnLease::from_json(lease_value)?),
        };
        let last_turn_seq = opt_u64(value, "lastTurnSeq")?.unwrap_or(0);
        Ok(Self {
            schema_version: SESSION_SCHEMA_VERSION,
            id,
            title,
            host_node_id,
            created_at_unix_ms,
            active_turn_lease,
            last_turn_seq,
        })
    }
}

fn opt_str_json(value: Option<&str>) -> JsonValue {
    match value {
        Some(text) => JsonValue::String(text.to_string()),
        None => JsonValue::Null,
    }
}

/// 时间线中的一条记录（transcript.jsonl 的一行）。
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptEntry {
    /// 会话内单调递增序号，从 1 开始，连续无空洞。
    pub seq: u64,
    /// 调用方提供的幂等键（会话内唯一）。
    pub entry_id: String,
    /// 记录类型（见 kinds 常量；也允许自定义）。
    pub kind: String,
    /// 写入时间（Unix 毫秒）。
    pub at_unix_ms: i64,
    /// 结构化内容；由 kind 的语义决定 schema。
    pub payload: JsonValue,
    /// 可选原子分组：连续且相同 group 的相邻记录在上下文裁剪时同进同出。
    pub group: Option<String>,
    /// 是否固定在上下文窗口中（即使超出预算也保留；整组随 pinned 提升）。
    pub pinned: bool,
    /// 调用方给出的 token 估算；None 时用 estimate_tokens(payload) 的粗略估算。
    pub token_estimate: Option<u32>,
}

impl TranscriptEntry {
    /// 编码为 JsonValue（可选字段缺省不写出）。
    pub fn to_json(&self) -> JsonValue {
        let mut pairs: Vec<(&str, JsonValue)> = Vec::new();
        pairs.push(("seq", u64_value(self.seq)));
        pairs.push(("entryId", string(self.entry_id.as_str())));
        pairs.push(("kind", string(self.kind.as_str())));
        pairs.push(("atUnixMs", i64_value(self.at_unix_ms)));
        pairs.push(("payload", self.payload.clone()));
        if let Some(group) = &self.group {
            pairs.push(("group", string(group.as_str())));
        }
        if self.pinned {
            pairs.push(("pinned", bool_value(true)));
        }
        if let Some(estimate) = self.token_estimate {
            pairs.push(("tokenEstimate", u32_value(estimate)));
        }
        object(pairs)
    }

    /// 从 JsonValue 解码并校验字段。
    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        require_object(value, "transcript entry")?;
        let seq = req_u64(value, "seq")?;
        if seq == 0 {
            return Err("seq must start at 1".to_string());
        }
        let entry_id = req_str(value, "entryId")?.to_string();
        validate_entry_id(&entry_id)?;
        let kind = req_str(value, "kind")?.to_string();
        validate_kind(&kind)?;
        let at_unix_ms = req_i64(value, "atUnixMs")?;
        let payload = value
            .lookup("payload")
            .cloned()
            .ok_or_else(|| "missing field payload".to_string())?;
        let group = match opt_str(value, "group")? {
            Some(group) => {
                validate_group(group)?;
                Some(group.to_string())
            }
            None => None,
        };
        let pinned = opt_bool(value, "pinned")?.unwrap_or(false);
        let token_estimate = match opt_u64(value, "tokenEstimate")? {
            Some(raw) => Some(
                u32::try_from(raw)
                    .map_err(|_| "field tokenEstimate is out of range for u32".to_string())?,
            ),
            None => None,
        };
        Ok(Self {
            seq,
            entry_id,
            kind,
            at_unix_ms,
            payload,
            group,
            pinned,
            token_estimate,
        })
    }

    /// 编码为一行 JSON 文本（带结尾换行）。
    pub fn encode_line(&self) -> String {
        let mut line = to_json_string(&self.to_json());
        line.push('\n');
        line
    }

    /// 解码一行 JSON 文本（不含换行）。
    pub fn decode_line(line: &str) -> Result<Self, String> {
        let value = parse_json(line).map_err(|error| format!("invalid JSON: {error}"))?;
        let entry = TranscriptEntry::from_json(&value)?;
        if entry.seq == 0 {
            return Err("seq must start at 1".to_string());
        }
        Ok(entry)
    }
}

/// 追加一条时间线记录的请求（redaction 之前）。
#[derive(Debug, Clone, PartialEq)]
pub struct AppendRequest {
    /// 幂等键；None 时自动生成 e_<24 hex>。
    pub entry_id: Option<String>,
    /// 记录类型。
    pub kind: String,
    /// 结构化内容；经过 redaction 后落盘。
    pub payload: JsonValue,
    /// 原子裁剪分组。
    pub group: Option<String>,
    /// 固定在上下文窗口。
    pub pinned: bool,
    /// 调用方给出的 token 估算（None = 使用 payload 的粗略估算）。
    pub token_estimate: Option<u32>,
}

/// 追加一条时间线记录的新条目（与 [`AppendRequest`] 同义，供租约校验的追加接口使用）。
pub type NewEntry = AppendRequest;

impl AppendRequest {
    /// 新建追加请求（entryId 自动生成）。
    pub fn new(kind: impl Into<String>, payload: JsonValue) -> Self {
        Self {
            entry_id: None,
            kind: kind.into(),
            payload,
            group: None,
            pinned: false,
            token_estimate: None,
        }
    }

    /// 设置调用方幂等键。
    pub fn with_entry_id(mut self, entry_id: impl Into<String>) -> Self {
        self.entry_id = Some(entry_id.into());
        self
    }

    /// 设置原子分组。
    pub fn with_group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    /// 设置是否 pinned。
    pub fn with_pinned(mut self, pinned: bool) -> Self {
        self.pinned = pinned;
        self
    }

    /// 设置调用方 token 估算。
    pub fn with_token_estimate(mut self, token_estimate: u32) -> Self {
        self.token_estimate = Some(token_estimate);
        self
    }
}

/// 时间线快照（只读加载结果，无写者锁）。
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSnapshot {
    /// 会话元数据。
    pub meta: SessionMeta,
    /// 全部有效时间线记录（按 seq 升序）。
    pub entries: Vec<TranscriptEntry>,
    /// 末尾未完成（缺换行）而被忽略的字节数；正常写者写出的文件为 0。
    pub tail_discarded_bytes: u64,
}

impl SessionSnapshot {
    /// revision 语义上等于已接受的记录条数（每个 append 最多 +1；meta 修改不改变它）。
    pub fn revision(&self) -> u64 {
        self.entries.len() as u64
    }

    /// 最新 seq。
    pub fn latest_seq(&self) -> Option<u64> {
        self.entries.last().map(|entry| entry.seq)
    }

    /// 按上下文窗口策略裁剪。
    pub fn context_window(&self, policy: &ContextWindowPolicy) -> ContextWindow {
        context_window(&self.entries, policy)
    }
}

/// 会话目录摘要（list_sessions 的结果；仅供发现，不替代 load 校验）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    /// 会话 id。
    pub id: SessionId,
    /// 标题。
    pub title: Option<String>,
    /// host Node 标识。
    pub host_node_id: Option<String>,
    /// 创建时间（Unix 毫秒）。
    pub created_at_unix_ms: i64,
    /// 最近一条记录时间与创建时间的较大者。
    pub updated_at_unix_ms: i64,
    /// 记录条数。
    pub entry_count: usize,
}

/// 一条完整行的损坏位置与原因（第一处）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TranscriptCorruption {
    /// 1 基行号（含之前的有效行）。
    pub line: usize,
    /// 该行起点的字节偏移。
    pub offset: u64,
    /// 原因说明。
    pub detail: String,
}

/// transcript.jsonl 的字节级解析结果。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TranscriptParse {
    /// 可验证前缀里的全部记录。
    pub entries: Vec<TranscriptEntry>,
    /// 有效前缀字节数（最后一条有效记录的换行之后）。
    pub valid_bytes: u64,
    /// 无 corruption 时，末尾缺换行的未完成字节数。
    pub tail_discarded_bytes: u64,
    /// 第一处完整行损坏（存在时 entries 只到它之前）。
    pub corruption: Option<TranscriptCorruption>,
}

/// 解析 transcript.jsonl 字节。
///
/// 遍历到第一处坏完整行为止；其后的字节不解析。
/// 最后一段没有 '\n' 的字节视为未完成尾行（不算 corruption），计入 tail_discarded_bytes。
/// 空行（长度为 0 或只有 '\r'）算 corruption。
pub(crate) fn parse_transcript_bytes(bytes: &[u8]) -> TranscriptParse {
    let mut entries: Vec<TranscriptEntry> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut pos: usize = 0;
    let mut line_number: usize = 0;
    let mut valid_bytes: u64 = 0;
    let mut corruption: Option<TranscriptCorruption> = None;

    while pos < bytes.len() {
        line_number += 1;
        let Some(relative_newline) = bytes[pos..].iter().position(|byte| *byte == b'\n') else {
            break;
        };
        let line_end = pos + relative_newline;
        let next_line_start = line_end + 1;
        let line_bytes = &bytes[pos..line_end];
        let expected_seq = entries.len() as u64 + 1;

        let parsed: Result<TranscriptEntry, String> = match std::str::from_utf8(line_bytes) {
            Err(error) => Err(format!("line is not valid UTF-8: {error}")),
            Ok(text) => parse_json(text)
                .map_err(|error| format!("invalid JSON: {error}"))
                .and_then(|value| TranscriptEntry::from_json(&value))
                .and_then(|entry| {
                    if entry.seq != expected_seq {
                        Err(format!(
                            "seq discontinuity: expected {expected_seq}, found {}",
                            entry.seq
                        ))
                    } else if !seen_ids.insert(entry.entry_id.clone()) {
                        Err(format!("duplicate entryId {:?}", entry.entry_id))
                    } else {
                        Ok(entry)
                    }
                }),
        };

        match parsed {
            Ok(entry) => {
                entries.push(entry);
                valid_bytes = next_line_start as u64;
                pos = next_line_start;
            }
            Err(detail) => {
                corruption = Some(TranscriptCorruption {
                    line: line_number,
                    offset: pos as u64,
                    detail,
                });
                break;
            }
        }
    }

    let tail_discarded_bytes = if corruption.is_some() {
        0
    } else {
        (bytes.len() as u64).saturating_sub(valid_bytes)
    };

    TranscriptParse {
        entries,
        valid_bytes,
        tail_discarded_bytes,
        corruption,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(seq: u64, id: &str) -> TranscriptEntry {
        TranscriptEntry {
            seq,
            entry_id: id.to_string(),
            kind: kinds::USER.to_string(),
            at_unix_ms: 1_700_000_000_000 + seq as i64,
            payload: object(vec![("text", string("水彩画"))]),
            group: Some("turn-1".to_string()),
            pinned: false,
            token_estimate: Some(12),
        }
    }

    #[test]
    fn entry_json_roundtrip() {
        let entry = sample_entry(1, "e_1");
        let line = entry.encode_line();
        assert!(line.ends_with('\n'));
        let decoded = TranscriptEntry::decode_line(line.trim_end_matches('\n')).expect("decode");
        assert_eq!(decoded, entry);
        let json = entry.to_json();
        assert_eq!(json.lookup("pinned"), None);
        assert_eq!(
            json.lookup("tokenEstimate").and_then(|v| v.as_integer()),
            Some(12)
        );
    }

    #[test]
    fn parse_accepts_two_lines_and_reports_partial_tail() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(sample_entry(1, "e_1").encode_line().as_bytes());
        bytes.extend_from_slice(sample_entry(2, "e_2").encode_line().as_bytes());
        let good_len = bytes.len() as u64;
        let partial_tail = b"{\"seq\":3,\"entry";
        bytes.extend_from_slice(partial_tail);
        let parsed = parse_transcript_bytes(&bytes);
        assert!(parsed.corruption.is_none());
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.valid_bytes, good_len);
        assert_eq!(parsed.tail_discarded_bytes, partial_tail.len() as u64);
    }

    #[test]
    fn parse_reports_seq_gap_as_corruption() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(sample_entry(1, "e_1").encode_line().as_bytes());
        bytes.extend_from_slice(sample_entry(3, "e_3").encode_line().as_bytes());
        let parsed = parse_transcript_bytes(&bytes);
        assert_eq!(parsed.entries.len(), 1);
        let corrupt = parsed.corruption.expect("should notice seq gap");
        assert_eq!(corrupt.line, 2);
        assert!(corrupt.detail.contains("seq discontinuity"));
    }

    #[test]
    fn parse_reports_duplicate_entry_id_as_corruption() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(sample_entry(1, "dup").encode_line().as_bytes());
        bytes.extend_from_slice(sample_entry(2, "dup").encode_line().as_bytes());
        let parsed = parse_transcript_bytes(&bytes);
        assert!(parsed.corruption.is_some());
        assert!(parsed.entries.len() == 1);
    }

    #[test]
    fn meta_roundtrip() {
        let meta = SessionMeta {
            schema_version: SESSION_SCHEMA_VERSION,
            id: SessionId::parse("sess_demo").expect("id"),
            title: Some("水彩画".to_string()),
            host_node_id: Some("node-demo".to_string()),
            created_at_unix_ms: 42,
            active_turn_lease: None,
            last_turn_seq: 0,
        };
        let encoded = meta.to_json();
        let decoded = SessionMeta::from_json(&encoded).expect("decode");
        assert_eq!(decoded, meta);
    }
}
