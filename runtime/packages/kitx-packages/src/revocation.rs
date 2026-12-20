//! KXP 包吊销（Wave10 / M4 非 AI）：显式 operator 本地吊销快照。
//!
//! 重要边界（不撒谎）：
//! - 只有调用方**显式传入**的 `RevocationList` 才产生 `revoked` / `not-revoked` 报告；
//!   未传入 → `not-checked`（映射到 BaselineFacts 时是 `NoRevocationSource`/`Unknown`，不是 `NotRevoked`）。
//! - `not-revoked` 的精确含义是：**未命中该 operator 快照的任何条目**（按 keyId / packageDigest / manifestDigest）。
//!   它不是全球权威吊销注册表，也不保证未来不会吊销；source 字符串带 listId + listDigest + issuedAt，可审计。
//! - 不使用阶段 waiver 冒充 NotRevoked；没有 `waived` 状态。
//! - 快照是 operator 本地配置（与 trusted keys 同级的信任边界），本身不签名、不联网刷新；可能过期。
//! - `RevocationList` 只产生事实报告；安装阶段不因 revoked 硬拒（由 BaselineFacts 的 Revoked→Fail 判定）。

use std::fs;
use std::path::Path;

use kitx_standard::json::{self, JsonValue};

use crate::digest::document_digest;
use crate::error::PackageError;
use crate::jsonutil::{object, string};
use crate::signature::SignatureReport;

/// operator 本地吊销快照的 JSON schema。
pub const KXP_REVOCATION_LIST_SCHEMA: &str = "kitx.revocation-list/1";

pub const REVOCATION_STATUS_REVOKED: &str = "revoked";
pub const REVOCATION_STATUS_NOT_REVOKED: &str = "not-revoked";
pub const REVOCATION_STATUS_NOT_CHECKED: &str = "not-checked";

const MAX_ENTRIES: usize = 10000;

fn invalid(message: impl Into<String>) -> PackageError {
    PackageError::invalid("revocation_list_invalid", message)
}

fn is_sha256_digest(text: &str) -> bool {
    let Some(hex) = text.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationEntry {
    /// "keyId" | "packageDigest" | "manifestDigest"。
    pub kind: String,
    pub value: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationMatch {
    pub kind: String,
    pub value: String,
    pub reason: Option<String>,
}

impl RevocationMatch {
    pub fn to_json_value(&self) -> JsonValue {
        let mut fields: Vec<(&str, JsonValue)> = vec![
            ("kind", string(self.kind.clone())),
            ("value", string(self.value.clone())),
        ];
        if let Some(reason) = &self.reason {
            fields.push(("reason", string(reason.clone())));
        }
        object(fields)
    }
}

/// 对某个包（或 provider）的吊销事实报告。status: `revoked` | `not-revoked` | `not-checked`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationReport {
    pub status: String,
    /// 仅 not-revoked / revoked 时存在：
    /// `operator-revocation-list:v1 listId=<id> listDigest=<sha256:...> issuedAt=<...> entries=<N>`。
    pub source: Option<String>,
    pub list_id: Option<String>,
    pub list_digest: Option<String>,
    pub issued_at: Option<String>,
    pub matches: Vec<RevocationMatch>,
    /// revoked 时：命中的条目摘要。
    pub detail: Option<String>,
    /// not-checked 时：`no_revocation_list`。
    pub reason: Option<String>,
}

impl RevocationReport {
    /// 未提供 operator 吊销快照：不是 NotRevoked；消费方必须映射为 Unknown/NoRevocationSource。
    pub fn not_checked() -> Self {
        RevocationReport {
            status: REVOCATION_STATUS_NOT_CHECKED.to_string(),
            source: None,
            list_id: None,
            list_digest: None,
            issued_at: None,
            matches: Vec::new(),
            detail: None,
            reason: Some("no_revocation_list".to_string()),
        }
    }

    pub fn is_revoked(&self) -> bool {
        self.status == REVOCATION_STATUS_REVOKED
    }

    pub fn is_not_revoked(&self) -> bool {
        self.status == REVOCATION_STATUS_NOT_REVOKED
    }

    pub fn to_json_value(&self) -> JsonValue {
        let mut fields: Vec<(&str, JsonValue)> = vec![
            ("status", string(self.status.clone())),
            (
                "matches",
                JsonValue::Array(
                    self.matches
                        .iter()
                        .map(|item| item.to_json_value())
                        .collect(),
                ),
            ),
        ];
        if let Some(source) = &self.source {
            fields.push(("source", string(source.clone())));
        }
        if let Some(list_id) = &self.list_id {
            fields.push(("listId", string(list_id.clone())));
        }
        if let Some(list_digest) = &self.list_digest {
            fields.push(("listDigest", string(list_digest.clone())));
        }
        if let Some(issued_at) = &self.issued_at {
            fields.push(("issuedAt", string(issued_at.clone())));
        }
        if let Some(detail) = &self.detail {
            fields.push(("detail", string(detail.clone())));
        }
        if let Some(reason) = &self.reason {
            fields.push(("reason", string(reason.clone())));
        }
        object(fields)
    }
}

/// 显式 operator 吊销快照。不可变值对象；`digest` = document_digest(列表文档)（KCJ，稳定）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationList {
    pub list_id: String,
    pub issued_at: Option<String>,
    pub notes: Option<String>,
    /// `sha256:<64hex>`；列表文档的 KCJ document digest。
    pub digest: String,
    pub entries: Vec<RevocationEntry>,
}

impl RevocationList {
    /// 解析 `kitx.revocation-list/1` 文档：
    /// `{ "schema": "kitx.revocation-list/1", "listId": "...", "issuedAt": "...", "notes": "...",
    ///    "entries": [ { "kind": "keyId", "keyId": "...", "reason": "..." },
    ///                 { "kind": "packageDigest", "packageDigest": "sha256:..." },
    ///                 { "kind": "manifestDigest", "manifestDigest": "sha256:..." } ] }`。
    pub fn from_json_value(doc: &JsonValue) -> Result<Self, PackageError> {
        if doc.as_object().is_none() {
            return Err(invalid("revocation list document must be a JSON object"));
        }
        let schema = doc
            .lookup("schema")
            .and_then(|item| item.as_str())
            .ok_or_else(|| invalid("revocation list schema is missing"))?;
        if schema != KXP_REVOCATION_LIST_SCHEMA {
            return Err(invalid(
                "revocation list schema is not kitx.revocation-list/1",
            ));
        }
        let list_id = doc
            .lookup("listId")
            .and_then(|item| item.as_str())
            .ok_or_else(|| invalid("revocation list listId is missing"))?;
        let list_id_len = list_id.chars().count();
        if list_id_len < 1 || list_id_len > 128 {
            return Err(invalid("revocation list listId length must be in 1..=128"));
        }
        let issued_at = match doc.lookup("issuedAt") {
            None => None,
            Some(JsonValue::String(text)) => {
                if text.chars().count() > 128 {
                    return Err(invalid("revocation list issuedAt is too long"));
                }
                Some(text.clone())
            }
            Some(_) => return Err(invalid("revocation list issuedAt must be a string")),
        };
        let notes = match doc.lookup("notes") {
            None => None,
            Some(JsonValue::String(text)) => {
                if text.chars().count() > 4000 {
                    return Err(invalid("revocation list notes is too long"));
                }
                Some(text.clone())
            }
            Some(_) => return Err(invalid("revocation list notes must be a string")),
        };
        let entries_value = doc
            .lookup("entries")
            .and_then(|item| item.as_array())
            .ok_or_else(|| invalid("revocation list entries is missing"))?;
        if entries_value.len() > MAX_ENTRIES {
            return Err(invalid("revocation list has too many entries"));
        }
        let mut entries: Vec<RevocationEntry> = Vec::new();
        for item in entries_value {
            if item.as_object().is_none() {
                return Err(invalid("revocation list entry must be an object"));
            }
            let kind = item
                .lookup("kind")
                .and_then(|value| value.as_str())
                .ok_or_else(|| invalid("revocation list entry kind is missing"))?;
            let field = match kind {
                "keyId" => "keyId",
                "packageDigest" => "packageDigest",
                "manifestDigest" => "manifestDigest",
                _ => return Err(invalid("revocation list entry kind is invalid")),
            };
            let value = item
                .lookup(field)
                .and_then(|entry| entry.as_str())
                .ok_or_else(|| invalid("revocation list entry value is missing"))?;
            if field == "keyId" {
                let value_len = value.chars().count();
                if value_len < 1 || value_len > 128 {
                    return Err(invalid("revocation list entry keyId length is invalid"));
                }
            } else if !is_sha256_digest(value) {
                return Err(invalid(
                    "revocation list entry digest must be sha256:<64 lowercase hex>",
                ));
            }
            let reason = match item.lookup("reason") {
                None => None,
                Some(JsonValue::String(text)) => {
                    if text.chars().count() > 500 {
                        return Err(invalid("revocation list entry reason is too long"));
                    }
                    Some(text.clone())
                }
                Some(_) => return Err(invalid("revocation list entry reason must be a string")),
            };
            entries.push(RevocationEntry {
                kind: kind.to_string(),
                value: value.to_string(),
                reason,
            });
        }
        let digest =
            document_digest(doc).map_err(|_| invalid("revocation list cannot be canonicalized"))?;
        Ok(RevocationList {
            list_id: list_id.to_string(),
            issued_at,
            notes,
            digest,
            entries,
        })
    }

    pub fn from_json_str(text: &str) -> Result<Self, PackageError> {
        let doc = json::parse_json(text)
            .map_err(|_| invalid("revocation list document is not valid JSON"))?;
        Self::from_json_value(&doc)
    }

    pub fn from_file(path: &Path) -> Result<Self, PackageError> {
        let text = fs::read_to_string(path)?;
        Self::from_json_str(&text)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 可审计 source 字符串（用于 RevocationReport.source → BaselineFacts::NotRevoked.source）。
    pub fn source_description(&self) -> String {
        format!(
            "operator-revocation-list:v1 listId={} listDigest={} issuedAt={} entries={}",
            self.list_id,
            self.digest,
            self.issued_at.as_deref().unwrap_or("unspecified"),
            self.entries.len()
        )
    }

    /// 评估一个包是否命中该快照。`key_ids` 应包含签名报告里的全部声明 keyId。
    /// 返回 `not-revoked` 只表示“未命中该 operator 快照”，不是全球未吊销声明。
    pub fn evaluate(
        &self,
        package_digest: &str,
        key_ids: &[String],
        manifest_digest: Option<&str>,
    ) -> RevocationReport {
        let mut matches: Vec<RevocationMatch> = Vec::new();
        for entry in &self.entries {
            let matched = match entry.kind.as_str() {
                "keyId" => key_ids.iter().any(|key_id| key_id == &entry.value),
                "packageDigest" => entry.value == package_digest,
                "manifestDigest" => manifest_digest == Some(entry.value.as_str()),
                _ => false,
            };
            if matched {
                matches.push(RevocationMatch {
                    kind: entry.kind.clone(),
                    value: entry.value.clone(),
                    reason: entry.reason.clone(),
                });
            }
        }
        let source = Some(self.source_description());
        if matches.is_empty() {
            return RevocationReport {
                status: REVOCATION_STATUS_NOT_REVOKED.to_string(),
                source,
                list_id: Some(self.list_id.clone()),
                list_digest: Some(self.digest.clone()),
                issued_at: self.issued_at.clone(),
                matches,
                detail: None,
                reason: None,
            };
        }
        let first = &matches[0];
        let detail = match &first.reason {
            Some(reason) => format!("matched {} {}: {}", first.kind, first.value, reason),
            None => format!("matched {} {}", first.kind, first.value),
        };
        RevocationReport {
            status: REVOCATION_STATUS_REVOKED.to_string(),
            source,
            list_id: Some(self.list_id.clone()),
            list_digest: Some(self.digest.clone()),
            issued_at: self.issued_at.clone(),
            matches,
            detail: Some(detail),
            reason: None,
        }
    }
}

/// 从 SignatureReport 的 evidence（以及 keyId）收集全部声明 keyId，用于吊销检查。
pub fn signature_key_ids(report: &SignatureReport) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for evidence in &report.evidence {
        if !ids.iter().any(|existing| existing == &evidence.key_id) {
            ids.push(evidence.key_id.clone());
        }
    }
    if let Some(key_id) = &report.key_id {
        if !ids.iter().any(|existing| existing == key_id) {
            ids.push(key_id.clone());
        }
    }
    ids
}
