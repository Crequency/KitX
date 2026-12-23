//! 统一 Trace 契约（`kitx.trace/v1`）：脱敏后的 [`TraceEnvelope`] + 唯一 [`TraceEnvelopeSink`] 出口。
//!
//! 三套 Trace（gateway 的 `ModelCallRecord`、agent 的 `TraceEvent`、harness 的 `Span`）记录
//! 形状不同；落盘 / 跨设备导出前统一投影成这里的信封，并且**先脱敏、再写 sink**。
//!
//! - 默认策略 [`TraceRedactionPolicy`] 同时做字段名匹配（token/password/路径/个人信息类键）与
//!   值模式匹配（绝对路径、URL、邮箱、手机号、身份证号、Bearer/`sk-`/`key=` 标记）；
//! - 脱敏失败返回 [`RedactionFailure`]，调用方不得把原 payload 交给 sink（fail-closed）；
//! - 信封保留审计最小事实：kind / traceId / atMs / 已脱敏的 metadata payload / 被脱敏字段路径；
//!   agent 侧还会在脱敏前补 `inputDigest`/`outputDigest`（见 `kitx-agent-runtime`）。

use std::fmt;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use kitx_standard::json::{parse_json, to_json_string, JsonValue, Number};

use crate::trace::{ModelCallRecord, TraceSink};

/// 统一 Trace 契约标识（不是 wire 标准；只描述本地 Trace 信封形状）。
pub const TRACE_SCHEMA_ID: &str = "kitx.trace/v1";
/// 信封 schema 版本；新增字段保持向后兼容，语义变化才递增。
pub const TRACE_SCHEMA_VERSION: u32 = 1;
/// 默认替换文本（与 session 的 redaction 默认值一致）。
pub const REDACTED: &str = "[REDACTED]";
/// 默认脱敏策略标识。
pub const DEFAULT_REDACTION_POLICY_ID: &str = "kitx.trace.redact.default-v1";

/// 默认按字段名脱敏的片段（已归一化为小写字母数字）。
pub const DEFAULT_SENSITIVE_FRAGMENTS: &[&str] = &[
    // 凭据 / 密钥
    "password",
    "passwd",
    "passcode",
    "passphrase",
    "secret",
    "token",
    "authorization",
    "cookie",
    "credential",
    "apikey",
    "accesskey",
    "secretkey",
    "privatekey",
    "bearer",
    "sessionkey",
    "otp",
    // 个人信息
    "email",
    "phone",
    "mobile",
    "address",
    "idcard",
    "identitycard",
    "idnumber",
    "passport",
    "ssn",
    "birthday",
    "birthdate",
    "realname",
    "fullname",
    "legalname",
    "displayname",
    "username",
    "nickname",
    // 路径
    "path",
    "filepath",
    "filename",
    "directory",
    "folder",
];

/// 一次脱敏的摘要：策略标识 + 被替换字段的 JSON pointer 路径（不含原值）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RedactionReport {
    pub policy: String,
    pub fields: Vec<String>,
}

impl RedactionReport {
    pub fn new(policy: impl Into<String>, fields: Vec<String>) -> Self {
        Self {
            policy: policy.into(),
            fields,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    pub fn len(&self) -> usize {
        self.fields.len()
    }

    pub fn to_json(&self) -> JsonValue {
        JsonValue::Object(vec![
            ("policy".to_string(), JsonValue::String(self.policy.clone())),
            (
                "fields".to_string(),
                JsonValue::Array(
                    self.fields
                        .iter()
                        .map(|field| JsonValue::String(field.clone()))
                        .collect(),
                ),
            ),
        ])
    }
}

/// 脱敏失败：调用方必须丢弃该条记录（fail-closed），不得落原 payload。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedactionFailure {
    pub code: &'static str,
    pub message: String,
}

impl RedactionFailure {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for RedactionFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for RedactionFailure {}

/// 可注入的 Trace 脱敏器。实现必须线程安全；`Err` 表示 fail-closed（整条记录不得写出）。
pub trait TraceRedactor: Send + Sync {
    /// 稳定策略标识，写入信封的 `redaction.policy`。
    fn policy_id(&self) -> &'static str;

    /// 原地脱敏；失败时 payload 可能已被部分修改，调用方必须丢弃它。
    fn redact(&self, payload: &mut JsonValue) -> Result<RedactionReport, RedactionFailure>;
}

/// 默认脱敏策略：字段名（敏感片段）+ 值模式（路径 / 邮箱 / 手机号 / 身份证号 / 密钥标记）。
#[derive(Clone, Debug)]
pub struct TraceRedactionPolicy {
    fragments: Vec<String>,
    replacement: String,
    max_depth: usize,
    max_nodes: usize,
}

impl Default for TraceRedactionPolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl TraceRedactionPolicy {
    pub fn new() -> Self {
        Self {
            fragments: DEFAULT_SENSITIVE_FRAGMENTS
                .iter()
                .map(|fragment| (*fragment).to_string())
                .collect(),
            replacement: REDACTED.to_string(),
            max_depth: 64,
            max_nodes: 100_000,
        }
    }

    /// 追加一个敏感字段名片段（归一化后；空片段忽略）。
    pub fn with_fragment(mut self, fragment: impl AsRef<str>) -> Self {
        let normalized = normalize_key(fragment.as_ref());
        if !normalized.is_empty() && !self.fragments.contains(&normalized) {
            self.fragments.push(normalized);
        }
        self
    }

    pub fn with_replacement(mut self, replacement: impl Into<String>) -> Self {
        self.replacement = replacement.into();
        self
    }

    pub fn with_limits(mut self, max_depth: usize, max_nodes: usize) -> Self {
        self.max_depth = max_depth.max(1);
        self.max_nodes = max_nodes.max(1);
        self
    }

    pub fn replacement(&self) -> &str {
        &self.replacement
    }

    /// 字段名是否会被本策略视为敏感。
    pub fn is_sensitive_key(&self, key: &str) -> bool {
        let normalized = normalize_key(key);
        if normalized.is_empty() {
            return false;
        }
        self.fragments.iter().any(|fragment| {
            // `token` 只在开头/结尾命中：refreshToken/access_token 脱敏，promptTokens 不脱敏。
            if fragment == "token" {
                normalized.starts_with("token") || normalized.ends_with("token")
            } else {
                normalized.contains(fragment.as_str())
            }
        })
    }

    fn visit(
        &self,
        value: &mut JsonValue,
        path: &str,
        depth: usize,
        budget: &mut usize,
        report: &mut RedactionReport,
    ) -> Result<(), RedactionFailure> {
        if depth > self.max_depth {
            return Err(RedactionFailure::new(
                "redaction_depth_exceeded",
                "trace payload exceeds the redaction depth limit",
            ));
        }
        if *budget == 0 {
            return Err(RedactionFailure::new(
                "redaction_node_limit_exceeded",
                "trace payload exceeds the redaction node limit",
            ));
        }
        *budget -= 1;
        match value {
            JsonValue::Object(pairs) => {
                for (key, child) in pairs.iter_mut() {
                    let child_path = format!("{}/{}", path, key);
                    if self.is_sensitive_key(key) {
                        *child = JsonValue::String(self.replacement.clone());
                        report.fields.push(child_path);
                    } else if let JsonValue::String(text) = child {
                        if let Some(rule) = sensitive_value_rule(text.as_str()) {
                            *text = format!("{}:{}", self.replacement, rule);
                            report.fields.push(child_path);
                        }
                    } else {
                        self.visit(child, &child_path, depth + 1, budget, report)?;
                    }
                }
            }
            JsonValue::Array(items) => {
                for (index, child) in items.iter_mut().enumerate() {
                    let child_path = format!("{}/{}", path, index);
                    if let JsonValue::String(text) = child {
                        if let Some(rule) = sensitive_value_rule(text.as_str()) {
                            *text = format!("{}:{}", self.replacement, rule);
                            report.fields.push(child_path);
                        }
                    } else {
                        self.visit(child, &child_path, depth + 1, budget, report)?;
                    }
                }
            }
            JsonValue::String(text) => {
                if let Some(rule) = sensitive_value_rule(text.as_str()) {
                    *text = format!("{}:{}", self.replacement, rule);
                    report.fields.push(path.to_string());
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl TraceRedactor for TraceRedactionPolicy {
    fn policy_id(&self) -> &'static str {
        DEFAULT_REDACTION_POLICY_ID
    }

    fn redact(&self, payload: &mut JsonValue) -> Result<RedactionReport, RedactionFailure> {
        let mut report = RedactionReport::new(self.policy_id(), Vec::new());
        let mut budget = self.max_nodes;
        self.visit(payload, "", 0, &mut budget, &mut report)?;
        Ok(report)
    }
}

/// 统一 Trace 信封：脱敏后的 payload + 脱敏报告。
#[derive(Clone, Debug, PartialEq)]
pub struct TraceEnvelope {
    pub schema_version: u32,
    pub trace_id: Option<String>,
    pub kind: String,
    pub at_ms: u64,
    pub payload: JsonValue,
    pub redaction: RedactionReport,
}

impl TraceEnvelope {
    /// 先脱敏再封装；`Err` 时调用方不得外发 payload（fail-closed）。
    pub fn from_payload(
        trace_id: Option<String>,
        kind: impl Into<String>,
        at_ms: u64,
        mut payload: JsonValue,
        redactor: &dyn TraceRedactor,
    ) -> Result<Self, RedactionFailure> {
        let mut report = redactor.redact(&mut payload)?;
        report.policy = redactor.policy_id().to_string();
        Ok(Self {
            schema_version: TRACE_SCHEMA_VERSION,
            trace_id,
            kind: kind.into(),
            at_ms,
            payload,
            redaction: report,
        })
    }

    pub fn to_json(&self) -> JsonValue {
        let mut fields: Vec<(String, JsonValue)> = vec![
            (
                "schema".to_string(),
                JsonValue::String(TRACE_SCHEMA_ID.to_string()),
            ),
            (
                "schemaVersion".to_string(),
                JsonValue::Number(Number::new(self.schema_version.to_string())),
            ),
        ];
        if let Some(trace_id) = &self.trace_id {
            fields.push(("traceId".to_string(), JsonValue::String(trace_id.clone())));
        }
        fields.push(("kind".to_string(), JsonValue::String(self.kind.clone())));
        fields.push((
            "atMs".to_string(),
            JsonValue::Number(Number::new(self.at_ms.to_string())),
        ));
        fields.push(("payload".to_string(), self.payload.clone()));
        fields.push(("redaction".to_string(), self.redaction.to_json()));
        JsonValue::Object(fields)
    }

    pub fn to_json_string(&self) -> String {
        to_json_string(&self.to_json())
    }
}

/// 统一 sink 的错误（消息不包含原 payload 或路径）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceSinkError {
    pub code: String,
    pub message: String,
}

impl TraceSinkError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for TraceSinkError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for TraceSinkError {}

/// 唯一 Trace 出口：只接受已经脱敏的 [`TraceEnvelope`]。
pub trait TraceEnvelopeSink: Send + Sync {
    fn write(&self, envelope: &TraceEnvelope) -> Result<(), TraceSinkError>;
}

impl<T: TraceEnvelopeSink + ?Sized> TraceEnvelopeSink for Arc<T> {
    fn write(&self, envelope: &TraceEnvelope) -> Result<(), TraceSinkError> {
        (**self).write(envelope)
    }
}

/// 内存信封 sink（测试 / 夹具；无界增长）。
#[derive(Debug, Default)]
pub struct InMemoryTraceEnvelopeSink {
    envelopes: Mutex<Vec<TraceEnvelope>>,
}

impl InMemoryTraceEnvelopeSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn envelopes(&self) -> Vec<TraceEnvelope> {
        self.envelopes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn len(&self) -> usize {
        self.envelopes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn last(&self) -> Option<TraceEnvelope> {
        self.envelopes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last()
            .cloned()
    }

    pub fn clear(&self) {
        self.envelopes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

impl TraceEnvelopeSink for InMemoryTraceEnvelopeSink {
    fn write(&self, envelope: &TraceEnvelope) -> Result<(), TraceSinkError> {
        self.envelopes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(envelope.clone());
        Ok(())
    }
}

/// JSONL 落盘 sink：每行一个已脱敏信封；同一 sink 的写入由互斥锁串行化。
#[derive(Debug)]
pub struct JsonlTraceEnvelopeSink {
    path: PathBuf,
    lock: Mutex<()>,
}

impl JsonlTraceEnvelopeSink {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &std::path::Path {
        self.path.as_path()
    }

    /// 批量追加：先全部序列化为行（已脱敏信封），再一次性打开文件、写入并 flush；返回写入条数。
    /// 空切片不发起任何 IO（不会创建文件）。
    pub fn write_all(&self, envelopes: &[TraceEnvelope]) -> Result<usize, TraceSinkError> {
        if envelopes.is_empty() {
            return Ok(0);
        }
        let mut block = String::new();
        for envelope in envelopes {
            block.push_str(&envelope.to_json_string());
            block.push('\n');
        }
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(trace_sink_open_error)?;
        file.write_all(block.as_bytes())
            .and_then(|_| file.flush())
            .map_err(trace_sink_write_error)?;
        Ok(envelopes.len())
    }
}

fn trace_sink_open_error(error: std::io::Error) -> TraceSinkError {
    TraceSinkError::new(
        "trace_sink_open_failed",
        format!("cannot open trace file: {:?}", error.kind()),
    )
}

fn trace_sink_write_error(error: std::io::Error) -> TraceSinkError {
    TraceSinkError::new(
        "trace_sink_write_failed",
        format!("cannot write trace envelope: {:?}", error.kind()),
    )
}

impl TraceEnvelopeSink for JsonlTraceEnvelopeSink {
    fn write(&self, envelope: &TraceEnvelope) -> Result<(), TraceSinkError> {
        self.write_all(std::slice::from_ref(envelope)).map(|_| ())
    }
}

/// 共享 JSONL 出口的便捷入口：把一批**已脱敏**信封追加到 `path`（每条一行）。
/// 等价于 `JsonlTraceEnvelopeSink::new(path).write_all(envelopes)`；空切片不创建文件。
pub fn append_trace_envelopes_jsonl(
    path: impl Into<PathBuf>,
    envelopes: &[TraceEnvelope],
) -> Result<usize, TraceSinkError> {
    JsonlTraceEnvelopeSink::new(path).write_all(envelopes)
}

/// 把 gateway 的 [`ModelCallRecord`] 投影成统一信封（默认策略脱敏）。
pub fn model_call_envelope(record: &ModelCallRecord) -> Result<TraceEnvelope, RedactionFailure> {
    model_call_envelope_with(record, &TraceRedactionPolicy::default())
}

pub fn model_call_envelope_with(
    record: &ModelCallRecord,
    redactor: &dyn TraceRedactor,
) -> Result<TraceEnvelope, RedactionFailure> {
    let payload = parse_json(&record.to_json_string()).map_err(|_| {
        RedactionFailure::new(
            "invalid_model_trace_payload",
            "model call trace JSON could not be parsed",
        )
    })?;
    TraceEnvelope::from_payload(
        record.trace_id.clone(),
        "model_call",
        record.started_at_ms,
        payload,
        redactor,
    )
}

/// gateway 现有 `TraceSink` 的脱敏适配器：先脱敏成统一信封再写 `outlet`；失败即丢弃并计数。
pub struct SanitizedModelTraceSink<O: TraceEnvelopeSink> {
    outlet: O,
    redactor: Arc<dyn TraceRedactor>,
    dropped: AtomicU64,
    last_error: Mutex<Option<String>>,
}

impl<O: TraceEnvelopeSink> SanitizedModelTraceSink<O> {
    pub fn new(outlet: O) -> Self {
        Self::with_redactor(outlet, Arc::new(TraceRedactionPolicy::default()))
    }

    pub fn with_redactor(outlet: O, redactor: Arc<dyn TraceRedactor>) -> Self {
        Self {
            outlet,
            redactor,
            dropped: AtomicU64::new(0),
            last_error: Mutex::new(None),
        }
    }

    pub fn outlet(&self) -> &O {
        &self.outlet
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::SeqCst)
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 可失败出口：脱敏或写入失败时返回 Err，由调用方决定如何处理（默认 `record` 丢弃）。
    pub fn try_record(&self, record: &ModelCallRecord) -> Result<(), TraceSinkError> {
        let envelope =
            model_call_envelope_with(record, self.redactor.as_ref()).map_err(|failure| {
                TraceSinkError::new(
                    "trace_redaction_failed",
                    format!("{}: {}", failure.code, failure.message),
                )
            })?;
        let result = self.outlet.write(&envelope);
        if let Err(error) = &result {
            *self
                .last_error
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some(format!("{}: {}", error.code, error.message));
        }
        result
    }
}

impl<O: TraceEnvelopeSink> TraceSink for SanitizedModelTraceSink<O> {
    fn record(&self, record: &ModelCallRecord) {
        if let Err(error) = self.try_record(record) {
            self.dropped.fetch_add(1, Ordering::SeqCst);
            *self
                .last_error
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some(format!("{}: {}", error.code, error.message));
        }
    }
}

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .map(|character| character.to_ascii_lowercase())
        .collect()
}

fn sensitive_value_rule(text: &str) -> Option<&'static str> {
    if looks_like_path(text) {
        Some("path")
    } else if contains_email(text) {
        Some("email")
    } else if contains_phone(text) {
        Some("phone")
    } else if contains_id_number(text) {
        Some("id-number")
    } else if contains_secret_marker(text) {
        Some("secret")
    } else {
        None
    }
}

/// 绝对路径 / URL / 资源 URI / 家目录路径。命中即整值替换，避免只遮住前缀而漏出后半段。
fn looks_like_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index + 2 < bytes.len() {
        if bytes[index].is_ascii_alphabetic()
            && bytes[index + 1] == b':'
            && (bytes[index + 2] == b'\\' || bytes[index + 2] == b'/')
        {
            let preceded_by_alphanumeric = index > 0 && bytes[index - 1].is_ascii_alphanumeric();
            if !preceded_by_alphanumeric {
                return true;
            }
        }
        index += 1;
    }
    if text.contains("://") {
        return true;
    }
    if text.starts_with("~/") || text.contains(" ~/") {
        return true;
    }
    for root in [
        "/home/",
        "/Users/",
        "/root/",
        "/etc/",
        "/var/",
        "/tmp/",
        "/opt/",
        "/mnt/",
        "/private/",
        "/Volumes/",
    ] {
        if text.contains(root) {
            return true;
        }
    }
    if text.starts_with("\\\\") && bytes.len() > 2 {
        return true;
    }
    if text.starts_with('/') && bytes.len() > 1 && text[1..].contains('/') {
        return true;
    }
    false
}

fn contains_email(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    for (index, character) in chars.iter().enumerate() {
        if *character != '@' || index == 0 || index + 1 >= chars.len() {
            continue;
        }
        if !chars[index - 1].is_ascii_alphanumeric() {
            continue;
        }
        if !chars[index + 1].is_ascii_alphanumeric() {
            continue;
        }
        if chars[index + 1..].contains(&'.') {
            return true;
        }
    }
    false
}

fn contains_phone(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if !chars[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let start = index;
        while index < chars.len() && chars[index].is_ascii_digit() {
            index += 1;
        }
        let digits: String = chars[start..index].iter().collect();
        let bytes = digits.as_bytes();
        if bytes.len() == 11 && bytes[0] == b'1' && (b'3'..=b'9').contains(&bytes[1]) {
            return true;
        }
        if bytes.len() == 13 && digits.starts_with("86") {
            let national = &bytes[2..];
            if national[0] == b'1' && (b'3'..=b'9').contains(&national[1]) {
                return true;
            }
        }
    }
    false
}

fn contains_id_number(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if !chars[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let start = index;
        while index < chars.len() && chars[index].is_ascii_digit() {
            index += 1;
        }
        let digits = index - start;
        let has_trailing_x = index < chars.len() && (chars[index] == 'X' || chars[index] == 'x');
        if digits == 18 || (digits == 17 && has_trailing_x) {
            return true;
        }
        if has_trailing_x {
            index += 1;
        }
    }
    false
}

fn contains_secret_marker(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    for marker in [
        "token=",
        "password=",
        "passwd=",
        "secret=",
        "api_key=",
        "apikey=",
        "access_token=",
        "authorization:",
    ] {
        if lowered.contains(marker) {
            return true;
        }
    }
    if lowered.contains("bearer ") {
        return true;
    }
    if let Some(position) = lowered.find("sk-") {
        let tail = &lowered[position + 3..];
        let run = tail
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric())
            .count();
        if run >= 8 {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_payload() -> JsonValue {
        parse_json(
            r#"{"input":{"password":"hunter2","refreshToken":"rt-secret","promptTokens":12,"path":"C:\\Users\\demo\\photo.jpg","style":"watercolor"},"output":{"summary":"done","email":"demo@example.com","phone":"13800138000"},"capability":"kitx.image.styleTransfer@1"}"#,
        )
        .expect("valid fixture")
    }

    #[test]
    fn default_policy_redacts_sensitive_fields_and_values() {
        let mut payload = sample_payload();
        let policy = TraceRedactionPolicy::default();
        let report = policy.redact(&mut payload).expect("default policy");
        let text = to_json_string(&payload);
        for leaked in [
            "hunter2",
            "rt-secret",
            "demo@example.com",
            "13800138000",
            "C:\\\\Users",
        ] {
            assert!(!text.contains(leaked), "leaked {leaked}: {text}");
        }
        assert!(
            !text.contains("demo"),
            "path/email must be fully masked: {text}"
        );
        assert!(text.contains("watercolor"));
        assert!(text.contains("kitx.image.styleTransfer@1"));
        assert_eq!(
            payload
                .lookup("input")
                .and_then(|v| v.lookup("password"))
                .and_then(|v| v.as_str()),
            Some(REDACTED)
        );
        assert_eq!(
            payload
                .lookup("input")
                .and_then(|v| v.lookup("promptTokens"))
                .and_then(|v| v.as_integer()),
            Some(12)
        );
        assert!(report.fields.contains(&"/input/password".to_string()));
        assert!(report.fields.contains(&"/input/refreshToken".to_string()));
        assert!(report.fields.contains(&"/input/path".to_string()));
        assert!(report.fields.contains(&"/output/email".to_string()));
        assert!(report.fields.contains(&"/output/phone".to_string()));
        assert!(!report
            .fields
            .iter()
            .any(|field| field.contains("promptTokens")));
    }

    #[test]
    fn value_patterns_cover_nested_strings_inside_reasons() {
        let mut payload = parse_json(
            r#"{"reason":"读取 /home/alice/secret.png 失败","nested":[{"note":"联系 demo@example.com"},{"count":3}],"uri":"kitx-fs://phone/photos/latest.jpg"}"#,
        )
        .expect("valid fixture");
        let report = TraceRedactionPolicy::default()
            .redact(&mut payload)
            .expect("default policy");
        let text = to_json_string(&payload);
        assert!(!text.contains("alice"), "{text}");
        assert!(!text.contains("demo@example.com"), "{text}");
        assert!(report.fields.contains(&"/reason".to_string()));
        assert!(report.fields.contains(&"/nested/0/note".to_string()));
        assert!(report.fields.contains(&"/uri".to_string()));
        assert!(!text.contains("kitx-fs://"), "{text}");
        assert!(text.contains("count"));
    }

    #[test]
    fn redaction_failure_is_returned_not_swallowed() {
        struct FailingRedactor;
        impl TraceRedactor for FailingRedactor {
            fn policy_id(&self) -> &'static str {
                "test.failing"
            }
            fn redact(
                &self,
                _payload: &mut JsonValue,
            ) -> Result<RedactionReport, RedactionFailure> {
                Err(RedactionFailure::new(
                    "test_failure",
                    "redactor unavailable",
                ))
            }
        }
        let mut payload = sample_payload();
        let result = FailingRedactor.redact(&mut payload);
        assert!(result.is_err());
        let envelope = TraceEnvelope::from_payload(
            Some("tr-1".to_string()),
            "tool_call",
            10,
            sample_payload(),
            &FailingRedactor,
        );
        assert_eq!(envelope.expect_err("must fail").code, "test_failure");
    }

    #[test]
    fn limits_trigger_fail_closed_errors() {
        let policy = TraceRedactionPolicy::default().with_limits(2, 100);
        let mut payload = parse_json(r#"{"a":{"b":{"c":1}}}"#).expect("valid fixture");
        let failure = policy.redact(&mut payload).expect_err("depth limit");
        assert_eq!(failure.code, "redaction_depth_exceeded");
        let policy = TraceRedactionPolicy::default().with_limits(64, 2);
        let mut payload = parse_json(r#"{"a":1,"b":2,"c":3}"#).expect("valid fixture");
        let failure = policy.redact(&mut payload).expect_err("node limit");
        assert_eq!(failure.code, "redaction_node_limit_exceeded");
    }

    #[test]
    fn envelope_json_is_stable_and_round_trips() {
        let mut payload = sample_payload();
        let report = TraceRedactionPolicy::default()
            .redact(&mut payload)
            .expect("default policy");
        let envelope = TraceEnvelope {
            schema_version: TRACE_SCHEMA_VERSION,
            trace_id: Some("tr-1".to_string()),
            kind: "tool_call".to_string(),
            at_ms: 123,
            payload,
            redaction: report,
        };
        let json = envelope.to_json();
        assert_eq!(
            json.lookup("schema").and_then(|v| v.as_str()),
            Some(TRACE_SCHEMA_ID)
        );
        assert_eq!(
            json.lookup("schemaVersion").and_then(|v| v.as_integer()),
            Some(1)
        );
        assert_eq!(
            json.lookup("traceId").and_then(|v| v.as_str()),
            Some("tr-1")
        );
        assert!(json
            .lookup("redaction")
            .and_then(|v| v.lookup("fields"))
            .is_some());
        let parsed = parse_json(&envelope.to_json_string()).expect("round-trip");
        assert_eq!(parsed, json);
    }
}
