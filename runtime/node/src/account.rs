//! M3 Account Resolver：Node / CLI 的最小账户解析入口。
//!
//! 提供 GetAccount / GetDevices / SubmitOperation / GetChanges（另有 sync 走
//! kitx_account::AccountAuthority，默认实现是 HttpAccountAuthority<StdHttpTransport> 对接 CAP HTTP）。
//! 底层是 kitx_account::AccountReplica；状态可经 account_snapshot_to_json 存成本地 JSON 文件。

use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_account::{
    account_snapshot_from_json, account_snapshot_to_json, cloud_change_to_json, AccountAuthority,
    AccountReplica, AccountScope, AuthorityError, OperationEnvelope, ReplicaError, SyncPosition,
    SyncReport,
};
use kitx_standard::json::{JsonValue, Number};

use crate::wire::{self, WireError};

/// 本地账户状态文件格式（Node 自用；非 CAP wire）。
pub const ACCOUNT_STATE_SCHEMA: &str = "kitx.account-state/1";

/// 最小账户解析接口：Node 上的其它组件/CLI 只通过这四个入口读写账户副本。
pub trait AccountResolver: Send + Sync {
    /// 当前账户概览：scope / revision / cursor / pendingCount / snapshot。
    fn get_account(&self) -> Result<JsonValue, WireError>;
    /// 当前设备列表（来自 confirmed snapshot）。
    fn get_devices(&self) -> Result<JsonValue, WireError>;
    /// 提交一条已签名的 OperationEnvelope（JSON 形状同 OperationEnvelope::to_json_value）。
    fn submit_operation(&self, envelope: &JsonValue) -> Result<JsonValue, WireError>;
    /// 取 revision 大于 after_revision 的 change log（默认 0 = 全部）。
    fn get_changes(&self, after_revision: Option<u64>) -> Result<JsonValue, WireError>;
}

struct ResolverInner {
    replica: AccountReplica,
    authority: Option<Box<dyn AccountAuthority + Send>>,
    persist_path: Option<String>,
}

/// 由 AccountReplica 驱动的最小 AccountResolver。
///
/// - 没有 authority 时 sync_now() 返回 lifecycle.unsupported_operation；
/// - persist_path 存在时：sync_now() / submit_operation() 成功后写回状态 JSON。
pub struct ReplicaAccountResolver {
    inner: Mutex<ResolverInner>,
}

impl ReplicaAccountResolver {
    pub fn new(replica: AccountReplica) -> Self {
        Self {
            inner: Mutex::new(ResolverInner {
                replica,
                authority: None,
                persist_path: None,
            }),
        }
    }

    /// 装配 CAP 同步能力（HttpAccountAuthority<StdHttpTransport> 或任何 AccountAuthority）。
    pub fn with_authority(mut self, authority: Box<dyn AccountAuthority + Send>) -> Self {
        if let Ok(mut inner) = self.inner.lock() {
            inner.authority = Some(authority);
        }
        self
    }

    /// 同步/提交后把状态写到此路径（None = 仅内存）。
    pub fn with_persist_path(mut self, path: impl Into<String>) -> Self {
        if let Ok(mut inner) = self.inner.lock() {
            inner.persist_path = Some(path.into());
        }
        self
    }

    /// 读取本地状态文件 → AccountReplica。
    pub fn load_replica(path: &Path) -> Result<AccountReplica, WireError> {
        let text = std::fs::read_to_string(path).map_err(|error| {
            WireError::from_code(
                "invalid_argument",
                format!("cannot read account state: {error}"),
            )
        })?;
        let value = kitx_standard::json::parse_json(&text).map_err(|error| {
            WireError::from_code(
                "invalid_argument",
                format!("account state is not valid JSON: {error}"),
            )
        })?;
        replica_from_state_json(&value)
    }

    /// 保存状态文件（写临时文件后 rename，避免半写）。
    pub fn save_replica(path: &Path, replica: &AccountReplica) -> Result<(), WireError> {
        let value = state_json(replica);
        let text = kitx_standard::json::to_json_string(&value);
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, text.as_bytes()).map_err(|error| {
            WireError::from_code(
                "invalid_argument",
                format!("cannot write account state: {error}"),
            )
        })?;
        std::fs::rename(&tmp, path).map_err(|error| {
            WireError::from_code(
                "invalid_argument",
                format!("cannot replace account state: {error}"),
            )
        })
    }

    /// 走 AccountAuthority 做一轮同步（含 snapshot 重取/补交 pending），并持久化。
    pub fn sync_now(&self, now_ms: i64) -> Result<JsonValue, WireError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| WireError::from_code("internal", "account resolver lock poisoned"))?;
        let report = {
            let ResolverInner {
                replica, authority, ..
            } = &mut *guard;
            let Some(authority) = authority.as_mut() else {
                return Err(WireError::lifecycle(
                    "lifecycle.unsupported_operation",
                    "no account authority is configured for this resolver",
                ));
            };
            replica
                .sync_with(authority.as_mut(), now_ms)
                .map_err(authority_error_to_wire)?
        };
        let report_json = sync_report_to_json(&report);
        let path = guard.persist_path.clone();
        if let Some(path) = path {
            let replica = &guard.replica;
            ReplicaAccountResolver::save_replica(Path::new(&path), replica)?;
        }
        Ok(report_json)
    }

    /// WP5：离线发起一条**本机**操作（如 `Device.Rename`）——分配 operationId/sequence
    /// （`<nodeId>:<sequence>`，sequence = local_sequence + 1），调用 `sign` 得到 Ed25519 签名，
    /// 进入 pending 并**立即持久化**（不依赖 CAP 可达；CAP 恢复后 `sync` 会补交）。
    ///
    /// 注意：`sign` 是 `FnOnce(&OperationEnvelope) -> String`（同 AccountReplica::submit_local）；
    /// 签名失败无处返回错误，调用方应在闭包内确保成功（CLI 的 payload 只有 `name`，可规范化）。
    pub fn submit_local_operation<F>(
        &self,
        kind: &str,
        target: &str,
        payload: JsonValue,
        sign: F,
    ) -> Result<JsonValue, WireError>
    where
        F: FnOnce(&OperationEnvelope) -> String,
    {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| WireError::from_code("internal", "account resolver lock poisoned"))?;
        let now_ms = now_unix_ms();
        let envelope = guard
            .replica
            .submit_local(kind, target, payload, now_ms, sign)
            .map_err(replica_error_to_wire)?;
        let pending = guard.replica.pending_count();
        let path = guard.persist_path.clone();
        if let Some(path) = path {
            ReplicaAccountResolver::save_replica(Path::new(&path), &guard.replica)?;
        }
        Ok(wire::object(vec![
            ("operationId", wire::string(&envelope.operation_id)),
            (
                "sequence",
                JsonValue::Number(Number::new(envelope.sequence.to_string())),
            ),
            ("type", wire::string(&envelope.kind)),
            ("target", wire::string(&envelope.target)),
            ("outcome", wire::string("added")),
            ("pendingCount", wire::number(pending as i64)),
        ]))
    }

    /// WP5：pending outbox 只读视图（`kitx account pending`）。
    pub fn pending_operations_json(&self) -> Result<JsonValue, WireError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| WireError::from_code("internal", "account resolver lock poisoned"))?;
        let pending: Vec<JsonValue> = guard
            .replica
            .pending_operations()
            .iter()
            .map(|envelope| {
                wire::object(vec![
                    ("operationId", wire::string(&envelope.operation_id)),
                    (
                        "sequence",
                        JsonValue::Number(Number::new(envelope.sequence.to_string())),
                    ),
                    ("type", wire::string(&envelope.kind)),
                    ("target", wire::string(&envelope.target)),
                    ("payload", envelope.payload.clone()),
                    (
                        "baseRevision",
                        JsonValue::Number(Number::new(envelope.base_revision.to_string())),
                    ),
                ])
            })
            .collect();
        Ok(wire::object(vec![
            ("nodeId", wire::string(guard.replica.node_id())),
            (
                "revision",
                JsonValue::Number(Number::new(guard.replica.position().revision.to_string())),
            ),
            ("pendingCount", wire::number(pending.len() as i64)),
            ("pending", JsonValue::Array(pending)),
        ]))
    }
}

impl AccountResolver for ReplicaAccountResolver {
    fn get_account(&self) -> Result<JsonValue, WireError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| WireError::from_code("internal", "account resolver lock poisoned"))?;
        let replica = &guard.replica;
        let scope = replica.scope();
        let position = replica.position();
        Ok(wire::object(vec![
            (
                "scope",
                wire::object(vec![
                    ("issuerId", wire::string(&scope.issuer_id)),
                    ("accountId", wire::string(&scope.account_id)),
                ]),
            ),
            ("nodeId", wire::string(replica.node_id())),
            (
                "revision",
                JsonValue::Number(Number::new(position.revision.to_string())),
            ),
            (
                "cursor",
                match &position.cursor {
                    Some(cursor) => wire::string(cursor),
                    None => JsonValue::Null,
                },
            ),
            ("pendingCount", wire::number(replica.pending_count() as i64)),
            (
                "snapshot",
                account_snapshot_to_json(replica.confirmed_snapshot()),
            ),
        ]))
    }

    fn get_devices(&self) -> Result<JsonValue, WireError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| WireError::from_code("internal", "account resolver lock poisoned"))?;
        let snapshot = account_snapshot_to_json(guard.replica.confirmed_snapshot());
        let devices = snapshot
            .lookup("devices")
            .cloned()
            .unwrap_or(JsonValue::Array(Vec::new()));
        Ok(wire::object(vec![("devices", devices)]))
    }

    fn submit_operation(&self, envelope: &JsonValue) -> Result<JsonValue, WireError> {
        let parsed = OperationEnvelope::from_json_value(envelope).map_err(replica_error_to_wire)?;
        let operation_id = parsed.operation_id.clone();
        let outcome = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| WireError::from_code("internal", "account resolver lock poisoned"))?;
            let now_ms = now_unix_ms();
            let outcome = guard
                .replica
                .ingest_pending(&parsed, now_ms)
                .map_err(replica_error_to_wire)?;
            let pending = guard.replica.pending_count();
            let path = guard.persist_path.clone();
            if let Some(path) = path {
                ReplicaAccountResolver::save_replica(Path::new(&path), &guard.replica)?;
            }
            (outcome, pending)
        };
        let outcome_text = match outcome.0 {
            kitx_account::IngestOutcome::Added => "added",
            kitx_account::IngestOutcome::Duplicate => "duplicate",
        };
        Ok(wire::object(vec![
            ("operationId", wire::string(&operation_id)),
            ("outcome", wire::string(outcome_text)),
            ("pendingCount", wire::number(outcome.1 as i64)),
        ]))
    }

    fn get_changes(&self, after_revision: Option<u64>) -> Result<JsonValue, WireError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| WireError::from_code("internal", "account resolver lock poisoned"))?;
        let after = after_revision.unwrap_or(0);
        let changes: Vec<JsonValue> = guard
            .replica
            .change_log()
            .iter()
            .filter(|change| change.revision > after)
            .map(cloud_change_to_json)
            .collect();
        Ok(wire::object(vec![
            (
                "revision",
                JsonValue::Number(Number::new(guard.replica.position().revision.to_string())),
            ),
            ("changes", JsonValue::Array(changes)),
        ]))
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn authority_error_to_wire(error: AuthorityError) -> WireError {
    let layer = if error.code.starts_with("permission.") {
        "permission"
    } else if error.code.starts_with("resource.") {
        "resource"
    } else if error.code.starts_with("transport.") {
        "transport"
    } else if error.code.starts_with("protocol.") {
        "protocol"
    } else {
        "lifecycle"
    };
    WireError::new(error.code, layer, error.retryable, error.message)
}

fn replica_error_to_wire(error: ReplicaError) -> WireError {
    WireError::from_code("invalid_argument", error.to_string())
}

/// AccountReplica → 本地状态 JSON。
///
/// R3P1-02：除 confirmed snapshot/position 外，还持久化 pending 操作（重载时用
/// ingest_pending 恢复）与 records 账本元数据（operationId/fingerprint/status/logSeq/
/// source/recordedAtMs/envelope），确保离线改名在重启后 pendingCount 不归零。
/// notices 与已确认状态的完整恢复仍受 AccountReplica 公共 API 限制（见记录）。
pub fn state_json(replica: &AccountReplica) -> JsonValue {
    let scope = replica.scope();
    let position = replica.position();
    let pending: Vec<JsonValue> = replica
        .pending_operations()
        .iter()
        .map(|envelope| envelope.to_json_value())
        .collect();
    let records: Vec<JsonValue> = replica
        .records()
        .map(|record| {
            wire::object(vec![
                ("operationId", wire::string(&record.envelope.operation_id)),
                ("fingerprint", wire::string(&record.fingerprint)),
                ("status", operation_status_json(&record.status)),
                ("logSeq", wire::number(record.log_seq as i64)),
                (
                    "source",
                    wire::string(match record.source {
                        kitx_account::OperationSource::Local => "local",
                        kitx_account::OperationSource::Peer => "peer",
                    }),
                ),
                ("recordedAtMs", wire::number(record.recorded_at_ms as i64)),
                ("envelope", record.envelope.to_json_value()),
            ])
        })
        .collect();
    wire::object(vec![
        ("schema", wire::string(ACCOUNT_STATE_SCHEMA)),
        (
            "scope",
            wire::object(vec![
                ("issuerId", wire::string(&scope.issuer_id)),
                ("accountId", wire::string(&scope.account_id)),
            ]),
        ),
        ("nodeId", wire::string(replica.node_id())),
        (
            "revision",
            JsonValue::Number(Number::new(position.revision.to_string())),
        ),
        (
            "cursor",
            match &position.cursor {
                Some(cursor) => wire::string(cursor),
                None => JsonValue::Null,
            },
        ),
        (
            "snapshot",
            account_snapshot_to_json(replica.confirmed_snapshot()),
        ),
        (
            "localSequence",
            wire::number(replica.local_sequence() as i64),
        ),
        ("nextLogSeq", wire::number(replica.next_log_seq() as i64)),
        ("pending", JsonValue::Array(pending)),
        ("records", JsonValue::Array(records)),
    ])
}

fn operation_status_json(status: &kitx_account::OperationStatus) -> JsonValue {
    match status {
        kitx_account::OperationStatus::Pending => {
            wire::object(vec![("state", wire::string("pending"))])
        }
        kitx_account::OperationStatus::Confirmed { revision } => wire::object(vec![
            ("state", wire::string("confirmed")),
            ("revision", wire::string(&revision.to_string())),
        ]),
        kitx_account::OperationStatus::Rejected { reason } => wire::object(vec![
            ("state", wire::string("rejected")),
            ("reason", wire::string(reason)),
        ]),
        kitx_account::OperationStatus::Conflict {
            reason,
            authority_revision,
        } => wire::object(vec![
            ("state", wire::string("conflict")),
            ("reason", wire::string(reason)),
            (
                "authorityRevision",
                wire::string(&authority_revision.to_string()),
            ),
        ]),
    }
}

/// 本地状态 JSON → AccountReplica。
pub fn replica_from_state_json(value: &JsonValue) -> Result<AccountReplica, WireError> {
    let scope_json = value
        .lookup("scope")
        .ok_or_else(|| WireError::from_code("invalid_argument", "account state missing scope"))?;
    let issuer_id = scope_json
        .lookup("issuerId")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            WireError::from_code("invalid_argument", "account state missing scope.issuerId")
        })?;
    let account_id = scope_json
        .lookup("accountId")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            WireError::from_code("invalid_argument", "account state missing scope.accountId")
        })?;
    let node_id = value
        .lookup("nodeId")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| WireError::from_code("invalid_argument", "account state missing nodeId"))?;
    let revision = value
        .lookup("revision")
        .and_then(JsonValue::as_integer)
        .unwrap_or(0) as u64;
    let cursor = value
        .lookup("cursor")
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    let snapshot_value = value.lookup("snapshot").ok_or_else(|| {
        WireError::from_code("invalid_argument", "account state missing snapshot")
    })?;
    let snapshot = account_snapshot_from_json(snapshot_value).map_err(replica_error_to_wire)?;
    let scope = AccountScope::new(issuer_id, account_id);
    let mut replica =
        AccountReplica::from_snapshot(scope, node_id, snapshot, SyncPosition { revision, cursor });
    // R3P1-02：恢复 pending（离线改名等）——先查 pending 数组；旧格式退回 records 里的 pending 状态。
    let now_ms = now_unix_ms();
    if let Some(pending) = value.lookup("pending").and_then(JsonValue::as_array) {
        for item in pending {
            let envelope =
                OperationEnvelope::from_json_value(item).map_err(replica_error_to_wire)?;
            replica
                .ingest_pending(&envelope, now_ms)
                .map_err(replica_error_to_wire)?;
        }
    } else if let Some(records) = value.lookup("records").and_then(JsonValue::as_array) {
        for record in records {
            let is_pending = record
                .lookup("status")
                .and_then(|status| status.lookup("state"))
                .and_then(JsonValue::as_str)
                == Some("pending");
            if !is_pending {
                continue;
            }
            if let Some(envelope_value) = record.lookup("envelope") {
                let envelope = OperationEnvelope::from_json_value(envelope_value)
                    .map_err(replica_error_to_wire)?;
                replica
                    .ingest_pending(&envelope, now_ms)
                    .map_err(replica_error_to_wire)?;
            }
        }
    }
    replica.reconcile_local_sequence();
    // WP5：恢复本机 sequence / log_seq 水位（只增不减）。否则 pending 清空后重启，
    // local_sequence 归零 → 下一次 submit_local 会复用已被确认操作使用过的 operationId
    // （"<nodeId>:1"）→ CAP 报 idempotency_conflict / operation_id_reuse。
    let mut local_sequence = value
        .lookup("localSequence")
        .and_then(JsonValue::as_integer)
        .unwrap_or(0)
        .max(0) as u64;
    let mut next_log_seq = value
        .lookup("nextLogSeq")
        .and_then(JsonValue::as_integer)
        .unwrap_or(0)
        .max(0) as u64;
    // 向后兼容：旧状态文件没有这两个字段时，从 records（含已确认记录）取本机 actor 的最大值兜底。
    if let Some(records) = value.lookup("records").and_then(JsonValue::as_array) {
        for record in records {
            if let Some(log_seq) = record.lookup("logSeq").and_then(JsonValue::as_integer) {
                next_log_seq = next_log_seq.max(log_seq.max(0) as u64);
            }
            if let Some(sequence) = record
                .lookup("envelope")
                .filter(|envelope| {
                    envelope.lookup("actorNodeId").and_then(JsonValue::as_str) == Some(node_id)
                })
                .and_then(|envelope| envelope.lookup("sequence"))
                .and_then(JsonValue::as_str)
                .and_then(|text| text.parse::<u64>().ok())
            {
                local_sequence = local_sequence.max(sequence);
            }
        }
    }
    replica.restore_counters(local_sequence, next_log_seq);
    Ok(replica)
}

/// SyncReport → JSON（CLI account sync --json 的形状）。
pub fn sync_report_to_json(report: &SyncReport) -> JsonValue {
    let mut pairs: Vec<(&str, JsonValue)> = vec![
        ("roundTrips", wire::number(report.round_trips as i64)),
        ("resynced", wire::boolean(report.resynced)),
        (
            "changesReceived",
            wire::number(report.changes_received as i64),
        ),
        (
            "changesApplied",
            wire::number(report.changes_applied as i64),
        ),
        ("changesNoop", wire::number(report.changes_noop as i64)),
        ("receipts", wire::number(report.receipts as i64)),
        ("accepted", wire::number(report.accepted as i64)),
        ("duplicate", wire::number(report.duplicate as i64)),
        ("rejected", wire::number(report.rejected as i64)),
        ("conflict", wire::number(report.conflict as i64)),
        ("pendingBefore", wire::number(report.pending_before as i64)),
        ("pendingAfter", wire::number(report.pending_after as i64)),
        (
            "revisionBefore",
            JsonValue::Number(Number::new(report.revision_before.to_string())),
        ),
        (
            "revisionAfter",
            JsonValue::Number(Number::new(report.revision_after.to_string())),
        ),
        (
            "authorityHeadRevision",
            JsonValue::Number(Number::new(report.authority_head_revision.to_string())),
        ),
    ];
    if let Some(reason) = &report.snapshot_reason {
        pairs.push(("snapshotReason", wire::string(&reason)));
    }
    if let Some(cursor) = &report.cursor_after {
        pairs.push(("cursorAfter", wire::string(cursor)));
    }
    wire::object(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> AccountScope {
        AccountScope::new("issuer.kitx.test", "acct-test")
    }

    fn sample_envelope() -> OperationEnvelope {
        let mut seed = AccountReplica::new(scope(), "node-a");
        seed.submit_local(
            "Device.Rename",
            "node-target",
            wire::object(vec![("name", wire::string("Renamed Node"))]),
            1_000,
            |_| "sig-test".to_string(),
        )
        .expect("submit_local")
    }

    fn temp_state_path(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("kitx-account-test-{tag}-{nanos}.json"))
    }

    #[test]
    fn pending_operation_survives_save_and_reload() {
        let envelope = sample_envelope();
        let path = temp_state_path("pending");
        let resolver = ReplicaAccountResolver::new(AccountReplica::new(scope(), "node-a"))
            .with_persist_path(path.to_string_lossy().to_string());
        let outcome = resolver
            .submit_operation(&envelope.to_json_value())
            .expect("submit operation");
        assert_eq!(
            outcome.lookup("outcome").and_then(JsonValue::as_str),
            Some("added")
        );
        assert_eq!(
            outcome
                .lookup("pendingCount")
                .and_then(JsonValue::as_integer),
            Some(1)
        );

        let loaded = ReplicaAccountResolver::load_replica(&path).expect("reload replica");
        assert_eq!(loaded.pending_count(), 1);
        assert_eq!(
            loaded.pending_operations()[0].operation_id,
            envelope.operation_id
        );
        let state = state_json(&loaded);
        assert_eq!(
            state
                .lookup("pending")
                .and_then(JsonValue::as_array)
                .map(|items| items.len()),
            Some(1)
        );
        assert!(
            state
                .lookup("records")
                .and_then(JsonValue::as_array)
                .map(|items| items.len())
                .unwrap_or(0)
                >= 1
        );
        let account = ReplicaAccountResolver::new(loaded)
            .get_account()
            .expect("get_account");
        assert_eq!(
            account
                .lookup("pendingCount")
                .and_then(JsonValue::as_integer),
            Some(1)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reload_without_pending_keeps_state_and_scope() {
        let path = temp_state_path("empty");
        let replica = AccountReplica::new(scope(), "node-a");
        ReplicaAccountResolver::save_replica(&path, &replica).expect("save");
        let loaded = ReplicaAccountResolver::load_replica(&path).expect("reload replica");
        assert_eq!(loaded.pending_count(), 0);
        assert_eq!(loaded.scope().issuer_id.as_str(), "issuer.kitx.test");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn duplicate_submit_after_reload_is_still_duplicate() {
        let envelope = sample_envelope();
        let path = temp_state_path("duplicate");
        let resolver = ReplicaAccountResolver::new(AccountReplica::new(scope(), "node-a"))
            .with_persist_path(path.to_string_lossy().to_string());
        resolver
            .submit_operation(&envelope.to_json_value())
            .expect("first submit");
        let loaded = ReplicaAccountResolver::load_replica(&path).expect("reload replica");
        let resolver = ReplicaAccountResolver::new(loaded)
            .with_persist_path(path.to_string_lossy().to_string());
        let again = resolver
            .submit_operation(&envelope.to_json_value())
            .expect("duplicate submit");
        assert_eq!(
            again.lookup("outcome").and_then(JsonValue::as_str),
            Some("duplicate")
        );
        assert_eq!(
            again.lookup("pendingCount").and_then(JsonValue::as_integer),
            Some(1)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn local_sequence_survives_reload_without_pending() {
        let path = temp_state_path("sequence");
        let resolver = ReplicaAccountResolver::new(AccountReplica::new(scope(), "node-a"))
            .with_persist_path(path.to_string_lossy().to_string());
        let first = resolver
            .submit_local_operation(
                "Device.Rename",
                "node-a",
                wire::object(vec![("name", wire::string("First Name"))]),
                |envelope| format!("sig-{}", envelope.sequence),
            )
            .expect("first local operation");
        assert_eq!(
            first.lookup("operationId").and_then(JsonValue::as_str),
            Some("node-a:1")
        );
        assert_eq!(
            first.lookup("pendingCount").and_then(JsonValue::as_integer),
            Some(1)
        );

        // 模拟「该操作已被 CAP 接受、pending 清空」后的状态文件：localSequence 仍在。
        let mut value =
            kitx_standard::json::parse_json(&std::fs::read_to_string(&path).unwrap()).unwrap();
        if let JsonValue::Object(pairs) = &mut value {
            for (key, item) in pairs.iter_mut() {
                if key == "pending" {
                    *item = JsonValue::Array(Vec::new());
                }
            }
        }
        std::fs::write(&path, kitx_standard::json::to_json_string(&value)).unwrap();

        let loaded = ReplicaAccountResolver::load_replica(&path).expect("reload replica");
        assert_eq!(loaded.pending_count(), 0);
        assert_eq!(loaded.local_sequence(), 1);
        let resolver = ReplicaAccountResolver::new(loaded)
            .with_persist_path(path.to_string_lossy().to_string());
        let second = resolver
            .submit_local_operation(
                "Device.Rename",
                "node-a",
                wire::object(vec![("name", wire::string("Second Name"))]),
                |envelope| format!("sig-{}", envelope.sequence),
            )
            .expect("second local operation");
        assert_eq!(
            second.lookup("operationId").and_then(JsonValue::as_str),
            Some("node-a:2")
        );
        let pending = resolver.pending_operations_json().expect("pending view");
        assert_eq!(
            pending
                .lookup("pendingCount")
                .and_then(JsonValue::as_integer),
            Some(1)
        );
        let _ = std::fs::remove_file(&path);
    }
}
