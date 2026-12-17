//! 测试 / 演示用内存 CAP：按 `kitx-account-sync/v1` 语义实现的 `AccountAuthority` 替身。
//!
//! 覆盖：游标增量（`s1.<revision>`）、分页 `hasMore`、snapshotRequired（cursor 过旧 / 历史压缩 /
//! 未知游标）、幂等回执（accepted → duplicate）、`idempotency_conflict`、吊销 actor 的
//! `actor_revoked`、v1 接受类型白名单（其余 `unsupported_type`）、`baseRevision` 乐观并发的
//! `conflict/concurrent_update`（附 `details.current`）、`sequence_replayed`。
//!
//! **不验签**：本替身只检查 signature 非空（空 → `signature_invalid`），不实现 Ed25519。
//! 真实 CAP 的验签由 m3-account-service 负责。`admin_*` 方法模拟 CAP 管理 API / 快照里的
//! 吊销、Grant 等（它们不走 v1 sync 的 accepted 类型，但会出现在快照或后续 change 里）。

use std::collections::BTreeMap;

use kitx_standard::json::JsonValue;

use crate::error::{AuthorityError, ReplicaError};
use crate::ids::AccountScope;
use crate::operation::{
    domain_for_kind, OperationEnvelope, CAP_V1_ACCEPTED_KINDS, KIND_ACCOUNT_PREFERENCE_SET,
    KIND_DEVICE_PREFERENCE_SET, KIND_DEVICE_RENAME, KIND_DEVICE_REVOKE, KIND_FAVORITE_ADD,
    KIND_GRANT_CREATE, KIND_GRANT_REVOKE,
};
use crate::payload;
use crate::state::{validate_operation_payload, AccountSnapshot};
use crate::sync::{
    snapshot_reasons, AccountAuthority, CloudChange, OperationReceipt, ReceiptStatus,
    SnapshotRequest, SnapshotRequired, SnapshotResponse, SyncRequest, SyncResponse,
    DEFAULT_SYNC_LIMIT, MAX_SYNC_LIMIT, SYNC_PROTOCOL_VERSION,
};

/// CAP 记录的冲突历史（保留「落选方」与当前值，供测试 / UI 追溯）。
#[derive(Clone, Debug, PartialEq)]
pub struct CapConflictRecord {
    pub revision: u64,
    pub operation_id: String,
    pub target_id: String,
    pub reason: String,
    pub details: JsonValue,
}

#[derive(Clone, Debug)]
struct SubmissionRecord {
    fingerprint: String,
    receipt: OperationReceipt,
}

/// 内存 CAP 测试替身。
#[derive(Clone, Debug)]
pub struct InMemoryCap {
    scope: AccountScope,
    revision: u64,
    snapshot: AccountSnapshot,
    changes: Vec<CloudChange>,
    /// revision ≤ compacted_before 的 change 已从内存日志丢弃；更旧游标要求整取快照。
    compacted_before: u64,
    submissions: BTreeMap<String, SubmissionRecord>,
    accepted_sequences: BTreeMap<String, u64>,
    conflicts: Vec<CapConflictRecord>,
    server_time_ms: i64,
}

impl InMemoryCap {
    /// 以给定快照与修订建立 CAP（该修订之前的历史视为已压缩：首次 `cursor=None` 会得到快照）。
    pub fn new(scope: AccountScope, snapshot: AccountSnapshot, revision: u64) -> Self {
        Self {
            scope,
            revision,
            snapshot,
            changes: Vec::new(),
            compacted_before: revision,
            submissions: BTreeMap::new(),
            accepted_sequences: BTreeMap::new(),
            conflicts: Vec::new(),
            server_time_ms: 0,
        }
    }

    pub fn with_server_time(mut self, server_time_ms: i64) -> Self {
        self.server_time_ms = server_time_ms;
        self
    }

    pub fn scope(&self) -> &AccountScope {
        &self.scope
    }

    pub fn head_revision(&self) -> u64 {
        self.revision
    }

    pub fn snapshot(&self) -> &AccountSnapshot {
        &self.snapshot
    }

    pub fn changes(&self) -> &[CloudChange] {
        &self.changes
    }

    pub fn conflicts(&self) -> &[CapConflictRecord] {
        &self.conflicts
    }

    /// 交出全部已知操作提交结果（用于测试断言没有重复生效）。
    pub fn submission_count(&self) -> usize {
        self.submissions.len()
    }

    pub fn compacted_before(&self) -> u64 {
        self.compacted_before
    }

    /// 压缩 revision ≤ `before` 的变更历史（模拟 CAP 保留窗口越界）。更旧游标 → snapshotRequired。
    pub fn compact_before(&mut self, before: u64) {
        let before = before.min(self.revision);
        if before > self.compacted_before {
            self.compacted_before = before;
        }
        let cut = self.compacted_before;
        self.changes.retain(|change| change.revision > cut);
    }

    /// 测试/演示辅助：直接由 CAP 管理面产生一条权威变更（不走 sync 的 v1 accepted 白名单）。
    /// 对应的 effect 由 `AccountSnapshot::apply_change` 处理，revision +1 并进入 change 流。
    pub fn admin_apply_change(
        &mut self,
        kind: &str,
        target_id: &str,
        payload: JsonValue,
    ) -> Result<u64, ReplicaError> {
        let revision = self.revision + 1;
        let change = CloudChange {
            revision,
            domain: domain_for_kind(kind).to_string(),
            kind: kind.to_string(),
            target_id: target_id.to_string(),
            actor_node_id: "cap-admin".to_string(),
            at_ms: self.server_time_ms,
            payload,
        };
        self.snapshot.apply_change(&change)?;
        self.revision = revision;
        self.changes.push(change);
        Ok(revision)
    }

    pub fn admin_revoke_device(&mut self, node_id: &str) -> Result<u64, ReplicaError> {
        self.admin_apply_change(KIND_DEVICE_REVOKE, node_id, payload::device_revoke())
    }

    pub fn admin_revoke_grant(&mut self, grant_id: &str) -> Result<u64, ReplicaError> {
        self.admin_apply_change(KIND_GRANT_REVOKE, grant_id, payload::grant_revoke())
    }

    pub fn admin_grant(
        &mut self,
        grant_id: &str,
        subject_node_id: &str,
        capability: &str,
        resource: &str,
    ) -> Result<u64, ReplicaError> {
        self.admin_apply_change(
            KIND_GRANT_CREATE,
            grant_id,
            payload::grant_create(subject_node_id, capability, resource),
        )
    }

    pub fn admin_favorite_add(&mut self, item_id: &str) -> Result<u64, ReplicaError> {
        self.admin_apply_change(KIND_FAVORITE_ADD, item_id, payload::favorite_add())
    }

    /// 直接提交一个操作（等价于通过 sync 的 pending 提交，但不需要构造请求）。
    pub fn accept_online(&mut self, operation: &OperationEnvelope) -> OperationReceipt {
        self.process_submission(operation)
    }

    fn cursor_for(&self, revision: u64) -> String {
        format!("s1.{revision}")
    }

    fn snapshot_required_response(&self, reason: &str) -> SyncResponse {
        SyncResponse {
            protocol_version: SYNC_PROTOCOL_VERSION.to_string(),
            issuer_id: self.scope.issuer_id.clone(),
            account_id: self.scope.account_id.clone(),
            revision: self.revision,
            cursor: self.cursor_for(self.revision),
            server_time_ms: self.server_time_ms,
            receipts: Vec::new(),
            changes: Vec::new(),
            has_more: false,
            snapshot_required: Some(SnapshotRequired {
                reason: reason.to_string(),
                snapshot_revision: self.revision,
                snapshot_path: format!("/v1/accounts/{}/snapshot", self.scope.account_id),
            }),
            retry_after_ms: None,
        }
    }

    fn process_submission(&mut self, operation: &OperationEnvelope) -> OperationReceipt {
        let op_id = operation.operation_id.clone();
        let rejected = |reason: &str, details: Option<JsonValue>| OperationReceipt {
            operation_id: op_id.clone(),
            status: ReceiptStatus::Rejected,
            revision: None,
            reason: Some(reason.to_string()),
            details,
        };
        if !self
            .scope
            .matches(&operation.issuer_id, &operation.account_id)
        {
            return rejected("unauthorized", None);
        }
        if operation.validate_structure(&self.scope).is_err() {
            return rejected("payload_invalid", None);
        }
        if operation.signature.is_empty() {
            return rejected("signature_invalid", None);
        }
        let fingerprint = match operation.fingerprint_hex() {
            Ok(value) => value,
            Err(_) => return rejected("payload_invalid", None),
        };
        if let Some(existing) = self.submissions.get(&op_id) {
            if existing.fingerprint != fingerprint {
                return rejected("idempotency_conflict", None);
            }
            if existing.receipt.status == ReceiptStatus::Accepted {
                return OperationReceipt {
                    operation_id: op_id.clone(),
                    status: ReceiptStatus::Duplicate,
                    revision: existing.receipt.revision,
                    reason: None,
                    details: None,
                };
            }
            return existing.receipt.clone();
        }
        if !CAP_V1_ACCEPTED_KINDS
            .iter()
            .any(|kind| *kind == operation.kind.as_str())
        {
            let receipt = rejected("unsupported_type", None);
            self.remember_submission(&op_id, &fingerprint, &receipt);
            return receipt;
        }
        if let Err(error) = validate_operation_payload(operation) {
            let receipt = rejected(
                "payload_invalid",
                Some(JsonValue::string(error.to_string())),
            );
            self.remember_submission(&op_id, &fingerprint, &receipt);
            return receipt;
        }
        if !self.snapshot.devices.contains_key(&operation.actor_node_id) {
            let receipt = rejected("actor_revoked", None);
            self.remember_submission(&op_id, &fingerprint, &receipt);
            return receipt;
        }
        if self.snapshot.is_device_revoked(&operation.actor_node_id) {
            let receipt = rejected("actor_revoked", None);
            self.remember_submission(&op_id, &fingerprint, &receipt);
            return receipt;
        }
        // 与 CAP 的 v1 校验对齐：目标设备必须存在且未吊销；账户偏好的 target 必须是 accountId。
        // 先只读地得出拒绝原因（结束对 self.snapshot 的借用），再写回执。
        let target_rejection: Option<&'static str> = match operation.kind.as_str() {
            KIND_DEVICE_RENAME | KIND_DEVICE_PREFERENCE_SET => {
                match self.snapshot.devices.get(&operation.target) {
                    None => Some("payload_invalid"),
                    Some(device) if self.snapshot.is_device_revoked(&device.node_id) => {
                        Some("actor_revoked")
                    }
                    Some(_) => None,
                }
            }
            KIND_ACCOUNT_PREFERENCE_SET => {
                if operation.target != self.scope.account_id {
                    Some("payload_invalid")
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(reason) = target_rejection {
            let receipt = rejected(reason, None);
            self.remember_submission(&op_id, &fingerprint, &receipt);
            return receipt;
        }
        let last_sequence = self
            .accepted_sequences
            .get(&operation.actor_node_id)
            .copied()
            .unwrap_or(0);
        if operation.sequence <= last_sequence {
            let receipt = rejected("sequence_replayed", None);
            self.remember_submission(&op_id, &fingerprint, &receipt);
            return receipt;
        }
        if operation.base_revision > self.revision {
            let receipt = OperationReceipt {
                operation_id: op_id.clone(),
                status: ReceiptStatus::Conflict,
                revision: None,
                reason: Some("revision_mismatch".to_string()),
                details: Some(payload::object(vec![
                    (
                        "currentRevision",
                        JsonValue::string(self.revision.to_string()),
                    ),
                    (
                        "baseRevision",
                        JsonValue::string(operation.base_revision.to_string()),
                    ),
                ])),
            };
            self.remember_submission(&op_id, &fingerprint, &receipt);
            return receipt;
        }

        if let Some(details) = self.concurrent_conflict(operation) {
            let receipt = OperationReceipt {
                operation_id: op_id.clone(),
                status: ReceiptStatus::Conflict,
                revision: None,
                reason: Some("concurrent_update".to_string()),
                details: Some(details.clone()),
            };
            self.conflicts.push(CapConflictRecord {
                revision: self.revision,
                operation_id: op_id.clone(),
                target_id: operation.target.clone(),
                reason: "concurrent_update".to_string(),
                details,
            });
            self.remember_submission(&op_id, &fingerprint, &receipt);
            return receipt;
        }

        // accept: 先构造 change，应用成功才推进 revision。
        let revision = self.revision + 1;
        let change = CloudChange {
            revision,
            domain: domain_for_kind(&operation.kind).to_string(),
            kind: operation.kind.clone(),
            target_id: operation.target.clone(),
            actor_node_id: operation.actor_node_id.clone(),
            at_ms: self.server_time_ms,
            payload: operation.payload.clone(),
        };
        if self.snapshot.apply_change(&change).is_err() {
            let receipt = rejected("payload_invalid", None);
            self.remember_submission(&op_id, &fingerprint, &receipt);
            return receipt;
        }
        self.revision = revision;
        self.changes.push(change);
        self.accepted_sequences
            .insert(operation.actor_node_id.clone(), operation.sequence);
        let receipt = OperationReceipt {
            operation_id: op_id.clone(),
            status: ReceiptStatus::Accepted,
            revision: Some(revision),
            reason: None,
            details: None,
        };
        self.remember_submission(&op_id, &fingerprint, &receipt);
        receipt
    }

    fn remember_submission(
        &mut self,
        operation_id: &str,
        fingerprint: &str,
        receipt: &OperationReceipt,
    ) {
        self.submissions.insert(
            operation_id.to_string(),
            SubmissionRecord {
                fingerprint: fingerprint.to_string(),
                receipt: receipt.clone(),
            },
        );
    }

    /// `baseRevision` 乐观并发：该字段自 baseRevision 之后已被别的 change 修改 → 冲突。
    /// 返回 conflict 的 `details`：`current`（仅改名给 `{name}`）、`baseRevision`、`currentRevision`，
    /// 与 CAP `sync.rs` 的 conflict details 对齐。
    fn concurrent_conflict(&self, operation: &OperationEnvelope) -> Option<JsonValue> {
        let base = JsonValue::string(operation.base_revision.to_string());
        match operation.kind.as_str() {
            KIND_DEVICE_RENAME => {
                let current = self.snapshot.devices.get(&operation.target);
                let field_revision = current.map(|device| device.name_revision).unwrap_or(0);
                if operation.base_revision < field_revision {
                    let name = current
                        .map(|device| device.display_name.clone())
                        .unwrap_or_default();
                    return Some(payload::object(vec![
                        (
                            "current",
                            payload::object(vec![("name", JsonValue::string(name))]),
                        ),
                        ("baseRevision", base),
                        (
                            "currentRevision",
                            JsonValue::string(field_revision.to_string()),
                        ),
                    ]));
                }
                None
            }
            KIND_DEVICE_PREFERENCE_SET => {
                let field_revision = self
                    .snapshot
                    .devices
                    .get(&operation.target)
                    .map(|device| device.preference_revision)
                    .unwrap_or(0);
                if operation.base_revision < field_revision {
                    return Some(payload::object(vec![
                        ("baseRevision", base),
                        (
                            "currentRevision",
                            JsonValue::string(field_revision.to_string()),
                        ),
                    ]));
                }
                None
            }
            KIND_ACCOUNT_PREFERENCE_SET => {
                let field_revision = self.snapshot.account_preference_revision;
                if operation.base_revision < field_revision {
                    return Some(payload::object(vec![
                        ("baseRevision", base),
                        (
                            "currentRevision",
                            JsonValue::string(field_revision.to_string()),
                        ),
                    ]));
                }
                None
            }
            _ => None,
        }
    }
}

impl AccountAuthority for InMemoryCap {
    fn sync(&mut self, request: SyncRequest) -> Result<SyncResponse, AuthorityError> {
        if request.protocol_version != SYNC_PROTOCOL_VERSION {
            return Err(AuthorityError::new(
                "protocol_mismatch",
                format!(
                    "unsupported sync protocolVersion: {}",
                    request.protocol_version
                ),
            ));
        }
        if !self.scope.matches(&request.issuer_id, &request.account_id) {
            return Err(AuthorityError::new(
                "scope_mismatch",
                "request scope does not match CAP scope",
            ));
        }
        let after = match request.cursor.as_deref() {
            None => 0,
            Some(cursor) => match cursor
                .strip_prefix("s1.")
                .and_then(|value| value.parse::<u64>().ok())
            {
                Some(revision) => revision,
                None => {
                    return Ok(self.snapshot_required_response(snapshot_reasons::UNKNOWN_CURSOR))
                }
            },
        };
        if after > self.revision {
            return Ok(self.snapshot_required_response(snapshot_reasons::UNKNOWN_CURSOR));
        }
        if after < self.compacted_before {
            let reason = if request.cursor.is_none() {
                snapshot_reasons::CURSOR_TOO_OLD
            } else {
                snapshot_reasons::HISTORY_COMPACTED
            };
            return Ok(self.snapshot_required_response(reason));
        }

        let mut receipts = Vec::new();
        for operation in &request.pending {
            receipts.push(self.process_submission(operation));
        }

        let limit: usize = if request.limit == 0 {
            DEFAULT_SYNC_LIMIT as usize
        } else {
            request.limit.min(MAX_SYNC_LIMIT) as usize
        };
        let out: Vec<CloudChange> = self
            .changes
            .iter()
            .filter(|change| change.revision > after)
            .take(limit)
            .cloned()
            .collect();
        let last_revision = out.last().map(|change| change.revision).unwrap_or(after);
        let has_more = self
            .changes
            .iter()
            .any(|change| change.revision > last_revision);
        let cursor_revision = if has_more {
            last_revision
        } else {
            self.revision
        };
        Ok(SyncResponse {
            protocol_version: SYNC_PROTOCOL_VERSION.to_string(),
            issuer_id: self.scope.issuer_id.clone(),
            account_id: self.scope.account_id.clone(),
            revision: self.revision,
            cursor: self.cursor_for(cursor_revision),
            server_time_ms: self.server_time_ms,
            receipts,
            changes: out,
            has_more,
            snapshot_required: None,
            retry_after_ms: None,
        })
    }

    fn fetch_snapshot(
        &mut self,
        request: SnapshotRequest,
    ) -> Result<SnapshotResponse, AuthorityError> {
        if !self.scope.matches(&request.issuer_id, &request.account_id) {
            return Err(AuthorityError::new(
                "scope_mismatch",
                "snapshot request scope does not match CAP scope",
            ));
        }
        Ok(SnapshotResponse {
            issuer_id: self.scope.issuer_id.clone(),
            account_id: self.scope.account_id.clone(),
            revision: self.revision,
            cursor: self.cursor_for(self.revision),
            taken_at_ms: self.server_time_ms,
            snapshot: self.snapshot.clone(),
        })
    }
}
