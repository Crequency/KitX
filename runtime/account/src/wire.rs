//! `kitx-account-sync/v1` 的 JSON 编解码（wire ↔ Rust 结构）。
//!
//! 与 `KitX-Cloud/docs/03-sync-contract.md`、`schemas/sync-v1.schema.json`、
//! `crates/kitx-account-core/src/sync.rs` 一致：camelCase；`sequence` / `baseRevision` / `revision` /
//! `knownRevision` / `snapshotRevision` 是十进制字符串；`limit` / `serverTimeMs` / `atMs` /
//! `retryAfterMs` 是 JSON number；`details` 是对象（空为 `{}`），本库用 `Option<JsonValue>`（null ↔ None）。
//!
//! 操作信封的 JSON 在 `operation.rs`（`OperationEnvelope::to_json_value/from_json_value`）。
//! 本模块只做纯数据转换：不发起网络（见 `http`）、不校验业务授权、不修改 cursor。

use kitx_standard::json::{JsonValue, Number};

use crate::error::ReplicaError;
use crate::operation::{parse_u64_string, OperationEnvelope};
use crate::sync::{
    CloudChange, OperationReceipt, ReceiptStatus, SnapshotRequired, SyncRequest, SyncResponse,
    DEFAULT_SYNC_LIMIT, MAX_SYNC_LIMIT, SYNC_PROTOCOL_VERSION,
};

fn invalid(detail: impl Into<String>) -> ReplicaError {
    ReplicaError::InvalidEnvelope {
        detail: detail.into(),
    }
}

fn number(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn signed_number(value: i64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

pub(crate) fn required_str<'a>(value: &'a JsonValue, name: &str) -> Result<&'a str, ReplicaError> {
    value
        .lookup(name)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| invalid(format!("wire field `{name}` must be a string")))
}

pub(crate) fn optional_str<'a>(
    value: &'a JsonValue,
    name: &str,
) -> Result<Option<&'a str>, ReplicaError> {
    match value.lookup(name) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(invalid(format!(
            "wire field `{name}` must be a string or null"
        ))),
    }
}

pub(crate) fn required_u64_string(value: &JsonValue, name: &str) -> Result<u64, ReplicaError> {
    parse_u64_string(name, required_str(value, name)?)
}

pub(crate) fn optional_u64_string(
    value: &JsonValue,
    name: &str,
) -> Result<Option<u64>, ReplicaError> {
    match optional_str(value, name)? {
        None => Ok(None),
        Some(raw) => Ok(Some(parse_u64_string(name, raw)?)),
    }
}

pub(crate) fn required_i64(value: &JsonValue, name: &str) -> Result<i64, ReplicaError> {
    match value.lookup(name) {
        Some(JsonValue::Number(number)) => number
            .as_i64()
            .ok_or_else(|| invalid(format!("wire field `{name}` must be an integer"))),
        _ => Err(invalid(format!("wire field `{name}` must be an integer"))),
    }
}

pub(crate) fn required_bool(value: &JsonValue, name: &str) -> Result<bool, ReplicaError> {
    value
        .lookup(name)
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| invalid(format!("wire field `{name}` must be a boolean")))
}

pub(crate) fn required_array<'a>(
    value: &'a JsonValue,
    name: &str,
) -> Result<&'a Vec<JsonValue>, ReplicaError> {
    value
        .lookup(name)
        .and_then(JsonValue::as_array)
        .ok_or_else(|| invalid(format!("wire field `{name}` must be an array")))
}

/// `optional_array`: 缺失 / null → 空；存在但不是数组 → 错误。
pub(crate) fn optional_array<'a>(
    value: &'a JsonValue,
    name: &str,
) -> Result<&'a [JsonValue], ReplicaError> {
    match value.lookup(name) {
        None | Some(JsonValue::Null) => Ok(&[]),
        Some(JsonValue::Array(items)) => Ok(items.as_slice()),
        Some(_) => Err(invalid(format!("wire field `{name}` must be an array"))),
    }
}

fn optional_string_field(value: &JsonValue, name: &str) -> Option<String> {
    value
        .lookup(name)
        .and_then(JsonValue::as_str)
        .map(str::to_string)
}

// ---------------------------------------------------------------- SyncRequest

pub fn sync_request_to_json(request: &SyncRequest) -> JsonValue {
    JsonValue::Object(vec![
        (
            "protocolVersion".to_string(),
            JsonValue::string(request.protocol_version.clone()),
        ),
        (
            "issuerId".to_string(),
            JsonValue::string(request.issuer_id.clone()),
        ),
        (
            "accountId".to_string(),
            JsonValue::string(request.account_id.clone()),
        ),
        (
            "actorNodeId".to_string(),
            JsonValue::string(request.actor_node_id.clone()),
        ),
        (
            "cursor".to_string(),
            match &request.cursor {
                Some(cursor) => JsonValue::string(cursor.clone()),
                None => JsonValue::Null,
            },
        ),
        (
            "knownRevision".to_string(),
            JsonValue::string(request.known_revision.to_string()),
        ),
        ("limit".to_string(), number(request.limit as u64)),
        (
            "pending".to_string(),
            JsonValue::Array(
                request
                    .pending
                    .iter()
                    .map(OperationEnvelope::to_json_value)
                    .collect(),
            ),
        ),
    ])
}

/// 解析 SyncRequest wire JSON。`protocolVersion` 缺省为 v1；`knownRevision` 缺省为 0；
/// `limit` 缺省 200（若出现必须 1..=500）。
pub fn sync_request_from_json(value: &JsonValue) -> Result<SyncRequest, ReplicaError> {
    if !value.is_object() {
        return Err(invalid("sync request must be a JSON object"));
    }
    let protocol_version = optional_str(value, "protocolVersion")?
        .unwrap_or(SYNC_PROTOCOL_VERSION)
        .to_string();
    let mut pending = Vec::new();
    for item in optional_array(value, "pending")? {
        pending.push(OperationEnvelope::from_json_value(item)?);
    }
    let limit = match value.lookup("limit") {
        None | Some(JsonValue::Null) => DEFAULT_SYNC_LIMIT,
        Some(JsonValue::Number(raw)) => {
            let parsed = raw
                .as_i64()
                .ok_or_else(|| invalid("wire field `limit` must be an integer"))?;
            if parsed < 1 || parsed > MAX_SYNC_LIMIT as i64 {
                return Err(invalid("wire field `limit` must be in 1..=500"));
            }
            parsed as u32
        }
        Some(_) => return Err(invalid("wire field `limit` must be an integer")),
    };
    Ok(SyncRequest {
        protocol_version,
        issuer_id: required_str(value, "issuerId")?.to_string(),
        account_id: required_str(value, "accountId")?.to_string(),
        actor_node_id: required_str(value, "actorNodeId")?.to_string(),
        cursor: optional_str(value, "cursor")?.map(str::to_string),
        known_revision: optional_u64_string(value, "knownRevision")?.unwrap_or(0),
        limit,
        pending,
    })
}

// ---------------------------------------------------------------- SyncResponse

pub fn sync_response_to_json(response: &SyncResponse) -> JsonValue {
    let mut pairs: Vec<(String, JsonValue)> = vec![
        (
            "protocolVersion".to_string(),
            JsonValue::string(response.protocol_version.clone()),
        ),
        (
            "issuerId".to_string(),
            JsonValue::string(response.issuer_id.clone()),
        ),
        (
            "accountId".to_string(),
            JsonValue::string(response.account_id.clone()),
        ),
        (
            "revision".to_string(),
            JsonValue::string(response.revision.to_string()),
        ),
        (
            "cursor".to_string(),
            JsonValue::string(response.cursor.clone()),
        ),
        (
            "serverTimeMs".to_string(),
            signed_number(response.server_time_ms),
        ),
        (
            "receipts".to_string(),
            JsonValue::Array(
                response
                    .receipts
                    .iter()
                    .map(operation_receipt_to_json)
                    .collect(),
            ),
        ),
        (
            "changes".to_string(),
            JsonValue::Array(response.changes.iter().map(cloud_change_to_json).collect()),
        ),
        ("hasMore".to_string(), JsonValue::Bool(response.has_more)),
        (
            "snapshotRequired".to_string(),
            match &response.snapshot_required {
                Some(required) => snapshot_required_to_json(required),
                None => JsonValue::Null,
            },
        ),
    ];
    if let Some(retry_after_ms) = response.retry_after_ms {
        pairs.push(("retryAfterMs".to_string(), number(retry_after_ms)));
    }
    JsonValue::Object(pairs)
}

pub fn sync_response_from_json(value: &JsonValue) -> Result<SyncResponse, ReplicaError> {
    if !value.is_object() {
        return Err(invalid("sync response must be a JSON object"));
    }
    let protocol_version = required_str(value, "protocolVersion")?.to_string();
    let mut receipts = Vec::new();
    for item in optional_array(value, "receipts")? {
        receipts.push(operation_receipt_from_json(item)?);
    }
    let mut changes = Vec::new();
    for item in optional_array(value, "changes")? {
        changes.push(cloud_change_from_json(item)?);
    }
    let snapshot_required = match value.lookup("snapshotRequired") {
        None | Some(JsonValue::Null) => None,
        Some(item) => Some(snapshot_required_from_json(item)?),
    };
    let retry_after_ms = match value.lookup("retryAfterMs") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::Number(raw)) => raw
            .as_i64()
            .filter(|milliseconds| *milliseconds >= 0)
            .map(|milliseconds| milliseconds as u64),
        Some(_) => return Err(invalid("wire field `retryAfterMs` must be an integer")),
    };
    Ok(SyncResponse {
        protocol_version,
        issuer_id: required_str(value, "issuerId")?.to_string(),
        account_id: required_str(value, "accountId")?.to_string(),
        revision: required_u64_string(value, "revision")?,
        cursor: required_str(value, "cursor")?.to_string(),
        server_time_ms: required_i64(value, "serverTimeMs")?,
        receipts,
        changes,
        has_more: required_bool(value, "hasMore")?,
        snapshot_required,
        retry_after_ms,
    })
}

// ---------------------------------------------------------------- 组成类型

pub fn cloud_change_to_json(change: &CloudChange) -> JsonValue {
    JsonValue::Object(vec![
        (
            "revision".to_string(),
            JsonValue::string(change.revision.to_string()),
        ),
        (
            "domain".to_string(),
            JsonValue::string(change.domain.clone()),
        ),
        ("kind".to_string(), JsonValue::string(change.kind.clone())),
        (
            "targetId".to_string(),
            JsonValue::string(change.target_id.clone()),
        ),
        (
            "actorNodeId".to_string(),
            JsonValue::string(change.actor_node_id.clone()),
        ),
        ("atMs".to_string(), signed_number(change.at_ms)),
        ("payload".to_string(), change.payload.clone()),
    ])
}

pub fn cloud_change_from_json(value: &JsonValue) -> Result<CloudChange, ReplicaError> {
    Ok(CloudChange {
        revision: required_u64_string(value, "revision")?,
        domain: required_str(value, "domain")?.to_string(),
        kind: required_str(value, "kind")?.to_string(),
        target_id: required_str(value, "targetId")?.to_string(),
        actor_node_id: required_str(value, "actorNodeId")?.to_string(),
        at_ms: required_i64(value, "atMs")?,
        payload: value
            .lookup("payload")
            .cloned()
            .ok_or_else(|| invalid("wire field `payload` is missing"))?,
    })
}

pub fn operation_receipt_to_json(receipt: &OperationReceipt) -> JsonValue {
    JsonValue::Object(vec![
        (
            "operationId".to_string(),
            JsonValue::string(receipt.operation_id.clone()),
        ),
        (
            "status".to_string(),
            JsonValue::string(receipt.status.as_str()),
        ),
        (
            "revision".to_string(),
            match receipt.revision {
                Some(revision) => JsonValue::string(revision.to_string()),
                None => JsonValue::Null,
            },
        ),
        (
            "reason".to_string(),
            match &receipt.reason {
                Some(reason) => JsonValue::string(reason.clone()),
                None => JsonValue::Null,
            },
        ),
        (
            "details".to_string(),
            receipt
                .details
                .clone()
                .unwrap_or_else(|| JsonValue::Object(Vec::new())),
        ),
    ])
}

pub fn operation_receipt_from_json(value: &JsonValue) -> Result<OperationReceipt, ReplicaError> {
    let status_text = required_str(value, "status")?;
    let status = ReceiptStatus::parse(status_text)
        .ok_or_else(|| invalid(format!("unknown receipt status `{status_text}`")))?;
    Ok(OperationReceipt {
        operation_id: required_str(value, "operationId")?.to_string(),
        status,
        revision: optional_u64_string(value, "revision")?,
        reason: optional_string_field(value, "reason"),
        // CAP 把「无 details」写成 `{}`；与 None 归一化（Some(空对象) 也视作无内容）。
        details: match value.lookup("details") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::Object(pairs)) if pairs.is_empty() => None,
            Some(other) => Some(other.clone()),
        },
    })
}

pub fn snapshot_required_to_json(required: &SnapshotRequired) -> JsonValue {
    JsonValue::Object(vec![
        (
            "reason".to_string(),
            JsonValue::string(required.reason.clone()),
        ),
        (
            "snapshotRevision".to_string(),
            JsonValue::string(required.snapshot_revision.to_string()),
        ),
        (
            "snapshotPath".to_string(),
            JsonValue::string(required.snapshot_path.clone()),
        ),
    ])
}

pub fn snapshot_required_from_json(value: &JsonValue) -> Result<SnapshotRequired, ReplicaError> {
    Ok(SnapshotRequired {
        reason: required_str(value, "reason")?.to_string(),
        snapshot_revision: required_u64_string(value, "snapshotRevision")?,
        snapshot_path: required_str(value, "snapshotPath")?.to_string(),
    })
}
