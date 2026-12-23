//! Account Replica：已确认快照 + 同步位置 + 未确认操作（outbox）+ 去重/状态账本。
//!
//! 状态视图 = `confirmed`（已并入 CAP 变更的快照）；
//! `projected_snapshot()` = `confirmed` + 按确定性顺序叠加的全部 pending 操作（乐观、可回退）。
//! 重复同步不重复生效：
//! - 权威变更按 revision 去重（`change.revision <= position.revision` 直接忽略）；
//! - 操作按 operationId + 内容指纹去重，同 ID 异内容返回 `OperationIdReuse`；
//! - pending 收到 `accepted` / `duplicate` 回执后转 `Confirmed`，不再重发；
//! - 被 `rejected` / `conflict` 的操作从 pending 视图移除并保留原因（`SyncNotice`）。

use std::collections::BTreeMap;

use kitx_standard::json::JsonValue;

use crate::error::{AuthorityError, ReplicaError};
use crate::ids::AccountScope;
use crate::operation::{offline_class, OfflineClass, OperationEnvelope};
use crate::state::{validate_operation_payload, AccountSnapshot, ApplyOutcome};
use crate::sync::{
    AccountAuthority, CloudChange, OperationReceipt, ReceiptStatus, SnapshotRequest, SyncPosition,
    SyncRequest, SyncResponse, DEFAULT_SYNC_LIMIT, SYNC_PROTOCOL_VERSION,
};

/// 内存中保留的已应用 change 上限（超出时丢弃最旧的一条；正确性不依赖 change_log）。
pub const DEFAULT_CHANGE_LOG_LIMIT: usize = 4096;
/// 最多保留的拒绝 / 冲突通知条数。
pub const MAX_NOTICES: usize = 256;
/// 一页同步 / 一轮同步的最大页数保护。
pub const MAX_SYNC_PAGES: u32 = 10_000;

/// 操作在本副本账本中的状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OperationStatus {
    /// 尚未确认：在 outbox 中，投影时乐观叠加；LAP 的接收回执不能把它变成 Confirmed。
    Pending,
    /// CAP 已接受（`accepted` / `duplicate`）并给出权威修订。
    Confirmed { revision: u64 },
    /// CAP 拒绝（如 unauthorized / actor_revoked / unsupported_type / revision_mismatch），
    /// 或本地重验判定为 `actor_revoked`；不再重发，原因保留在 `SyncNotice`。
    Rejected { reason: String },
    /// CAP 判为冲突（concurrent_update 等）：不覆盖权威状态，原因与当前值保留在 `SyncNotice`。
    Conflict {
        reason: String,
        authority_revision: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationSource {
    /// 本副本发起。
    Local,
    /// 来自同账户其它副本（通常经 LAP 分发）。
    Peer,
}

/// 账本里的一条操作记录。
#[derive(Clone, Debug, PartialEq)]
pub struct OperationRecord {
    pub envelope: OperationEnvelope,
    /// `signing_payload()` 的 SHA-256（不含 signature）。
    pub fingerprint: String,
    pub status: OperationStatus,
    /// 本副本内的记录顺序（单调递增，仅用于展示 / 排序，不参与合并裁决）。
    pub log_seq: u64,
    pub source: OperationSource,
    pub recorded_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeOutcome {
    Rejected,
    Conflict,
}

/// 可见的拒绝 / 冲突原因（`notices()` 可查询；不随 pending 清除而消失）。
#[derive(Clone, Debug, PartialEq)]
pub struct SyncNotice {
    pub operation_id: String,
    pub outcome: NoticeOutcome,
    pub reason: String,
    /// conflict 时 CAP 的 `details`（例如 `{"current": ...}`）。
    pub details: Option<JsonValue>,
    pub recorded_at_ms: i64,
}

/// 一次 `sync_with` 的统计结果。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SyncReport {
    pub round_trips: u32,
    /// 本轮是否因 snapshotRequired 整取了快照。
    pub resynced: bool,
    pub snapshot_reason: Option<String>,
    pub snapshots_fetched: u32,
    /// 收到的 change 条数（含因 revision 已应用而跳过的重复）。
    pub changes_received: u32,
    pub changes_applied: u32,
    pub changes_noop: u32,
    /// 回执与 pending 的统计。
    pub receipts: u32,
    pub accepted: u32,
    pub duplicate: u32,
    pub rejected: u32,
    pub conflict: u32,
    /// 因确认快照里的吊销墓碑而在本地重验时拒绝的 pending 数。
    pub revalidated_rejections: u32,
    pub pushed_operations: u32,
    pub pending_before: u32,
    pub pending_after: u32,
    pub revision_before: u64,
    pub revision_after: u64,
    /// CAP 当前报告的 head revision（可能高于已并入的 `revision_after`，例如 hasMore 未拉完）。
    pub authority_head_revision: u64,
    pub cursor_before: Option<String>,
    pub cursor_after: Option<String>,
    pub last_server_time_ms: Option<i64>,
    pub last_retry_after_ms: Option<u64>,
}

/// 本地提交结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IngestOutcome {
    Added,
    Duplicate,
}

/// Account Replica：一个 Node 保存的、获准读取的账户副本。
#[derive(Clone, Debug)]
pub struct AccountReplica {
    scope: AccountScope,
    node_id: String,
    confirmed: AccountSnapshot,
    position: SyncPosition,
    records: BTreeMap<String, OperationRecord>,
    local_sequence: u64,
    next_log_seq: u64,
    change_log: Vec<CloudChange>,
    change_log_limit: usize,
    notices: Vec<SyncNotice>,
}

impl AccountReplica {
    /// 空快照、未同步的副本（随后 `sync_with` 会先整取快照）。
    pub fn new(scope: AccountScope, node_id: impl Into<String>) -> Self {
        Self::from_snapshot(
            scope,
            node_id,
            AccountSnapshot::new(),
            SyncPosition::default(),
        )
    }

    /// 从已保存的快照与同步位置恢复副本（pending 不在这里恢复：它们属于未确认账本，
    /// 需要用 `submit_local` / `ingest_pending` 重新装入或由持久化适配器恢复）。
    pub fn from_snapshot(
        scope: AccountScope,
        node_id: impl Into<String>,
        confirmed: AccountSnapshot,
        position: SyncPosition,
    ) -> Self {
        Self {
            scope,
            node_id: node_id.into(),
            confirmed,
            position,
            records: BTreeMap::new(),
            local_sequence: 0,
            next_log_seq: 0,
            change_log: Vec::new(),
            change_log_limit: DEFAULT_CHANGE_LOG_LIMIT,
            notices: Vec::new(),
        }
    }

    pub fn scope(&self) -> &AccountScope {
        &self.scope
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    pub fn position(&self) -> &SyncPosition {
        &self.position
    }

    /// 已确认快照（不含 pending 的乐观叠加）。
    pub fn confirmed_snapshot(&self) -> &AccountSnapshot {
        &self.confirmed
    }

    /// 乐观视图：`confirmed` + 按 `(baseRevision, actorNodeId, sequence, operationId)` 排序叠加的 pending。
    pub fn projected_snapshot(&self) -> AccountSnapshot {
        let mut view = self.confirmed.clone();
        for operation in self.pending_operations() {
            // 乐观投影是 best-effort；不合法 payload 的 pending 不会进入账本（submit / ingest 已校验）。
            let _ = view.apply_optimistic(&operation, &self.confirmed);
        }
        view
    }

    pub fn change_log(&self) -> &[CloudChange] {
        &self.change_log
    }

    pub fn notices(&self) -> &[SyncNotice] {
        &self.notices
    }

    pub fn record(&self, operation_id: &str) -> Option<&OperationRecord> {
        self.records.get(operation_id)
    }

    pub fn records(&self) -> impl Iterator<Item = &OperationRecord> {
        self.records.values()
    }

    /// 本机 actor 下一个 `submit_local` 将使用的 sequence（= 已分配的最大 sequence）。
    /// 持久化适配器可把它写入状态文件，重载时用 [`AccountReplica::restore_counters`] 恢复。
    pub fn local_sequence(&self) -> u64 {
        self.local_sequence
    }

    /// 下一个本地记录将使用的 `log_seq`。
    pub fn next_log_seq(&self) -> u64 {
        self.next_log_seq
    }

    /// 持久化恢复：把 `local_sequence` / `next_log_seq` 提升到至少给定值（只增不减）。
    /// 这防止重载后 `submit_local` 再次分配已被确认操作使用过的 operationId。
    pub fn restore_counters(&mut self, local_sequence: u64, next_log_seq: u64) {
        if local_sequence > self.local_sequence {
            self.local_sequence = local_sequence;
        }
        if next_log_seq > self.next_log_seq {
            self.next_log_seq = next_log_seq;
        }
    }

    /// 把 `local_sequence` 提升到本副本已见过的本机 actor 操作的最大 sequence。
    /// 在从快照 / 交接恢复后调用，避免本机新操作的 operationId 与既有操作回绕冲突。
    pub fn reconcile_local_sequence(&mut self) {
        let max_sequence = self
            .records
            .values()
            .filter(|record| record.envelope.actor_node_id == self.node_id)
            .map(|record| record.envelope.sequence)
            .max()
            .unwrap_or(0);
        if max_sequence > self.local_sequence {
            self.local_sequence = max_sequence;
        }
    }

    pub fn pending_count(&self) -> usize {
        self.records
            .values()
            .filter(|record| record.status == OperationStatus::Pending)
            .count()
    }

    /// 所有未确认操作，按确定性顺序 `(baseRevision, actorNodeId, sequence, operationId)` 排序。
    pub fn pending_operations(&self) -> Vec<OperationEnvelope> {
        let mut pending: Vec<&OperationRecord> = self
            .records
            .values()
            .filter(|record| record.status == OperationStatus::Pending)
            .collect();
        pending.sort_by(|left, right| {
            pending_order_key(&left.envelope).cmp(&pending_order_key(&right.envelope))
        });
        pending
            .into_iter()
            .map(|record| record.envelope.clone())
            .collect()
    }

    /// 本地发起一个可离线生效的操作：分配 operationId / sequence，签名为调用方给定的 `sign` 回调。
    ///
    /// 需要权威确认的 kind（`OfflineClass::AuthorityOnly`，如 Grant.Create）返回 `RequiresAuthority`，
    /// 不会进入 pending，也不会被当成已授权的事实。
    pub fn submit_local<F>(
        &mut self,
        kind: &str,
        target: &str,
        payload: JsonValue,
        now_ms: i64,
        sign: F,
    ) -> Result<OperationEnvelope, ReplicaError>
    where
        F: FnOnce(&OperationEnvelope) -> String,
    {
        let class = offline_class(kind).ok_or_else(|| ReplicaError::UnknownOperationKind {
            kind: kind.to_string(),
        })?;
        if class == OfflineClass::AuthorityOnly {
            return Err(ReplicaError::RequiresAuthority {
                kind: kind.to_string(),
            });
        }
        let sequence = self.local_sequence.saturating_add(1);
        let operation_id = format!("{}:{}", self.node_id, sequence);
        let draft = OperationEnvelope::new(
            &self.scope,
            operation_id,
            self.node_id.clone(),
            sequence,
            kind,
            target,
            payload,
            self.position.revision,
            "",
        );
        draft.validate_structure(&self.scope)?;
        validate_operation_payload(&draft)?;
        let mut envelope = draft;
        let signature = sign(&envelope);
        envelope.signature = signature;
        let fingerprint = envelope.fingerprint_hex()?;
        self.local_sequence = sequence;
        self.next_log_seq = self.next_log_seq.saturating_add(1);
        let log_seq = self.next_log_seq;
        self.records.insert(
            envelope.operation_id.clone(),
            OperationRecord {
                envelope: envelope.clone(),
                fingerprint,
                status: OperationStatus::Pending,
                log_seq,
                source: OperationSource::Local,
                recorded_at_ms: now_ms,
            },
        );
        Ok(envelope)
    }

    /// 接收来自 LAP / 其它副本的未确认操作（仍为 Pending；不因收到而成为已确认）。
    /// 相同 operationId 且内容相同 → `Duplicate`；内容不同 → `OperationIdReuse`。
    pub fn ingest_pending(
        &mut self,
        operation: &OperationEnvelope,
        now_ms: i64,
    ) -> Result<IngestOutcome, ReplicaError> {
        self.ensure_scope(operation)?;
        operation.validate_structure(&self.scope)?;
        let fingerprint = operation.fingerprint_hex()?;
        if let Some(existing) = self.records.get(&operation.operation_id) {
            if existing.fingerprint != fingerprint {
                return Err(ReplicaError::OperationIdReuse {
                    operation_id: operation.operation_id.clone(),
                });
            }
            return Ok(IngestOutcome::Duplicate);
        }
        let class =
            offline_class(&operation.kind).ok_or_else(|| ReplicaError::UnknownOperationKind {
                kind: operation.kind.clone(),
            })?;
        if class == OfflineClass::AuthorityOnly {
            return Err(ReplicaError::RequiresAuthority {
                kind: operation.kind.clone(),
            });
        }
        validate_operation_payload(operation)?;
        self.next_log_seq = self.next_log_seq.saturating_add(1);
        let log_seq = self.next_log_seq;
        self.records.insert(
            operation.operation_id.clone(),
            OperationRecord {
                envelope: operation.clone(),
                fingerprint,
                status: OperationStatus::Pending,
                log_seq,
                source: OperationSource::Peer,
                recorded_at_ms: now_ms,
            },
        );
        Ok(IngestOutcome::Added)
    }

    /// 应用一条权威变更：`revision` 必须严格大于已并入修订，否则视为重复返回 `NoChange`。
    /// 成功后推进 `position.revision` 并追加到 `change_log`（达到上限时丢最旧一条）。
    pub fn ingest_cloud_change(
        &mut self,
        change: CloudChange,
    ) -> Result<ApplyOutcome, ReplicaError> {
        if change.revision <= self.position.revision {
            return Ok(ApplyOutcome::NoChange);
        }
        let outcome = self.confirmed.apply_change(&change)?;
        self.position.revision = change.revision;
        self.change_log.push(change);
        if self.change_log_limit > 0 && self.change_log.len() > self.change_log_limit {
            let overflow = self.change_log.len() - self.change_log_limit;
            self.change_log.drain(0..overflow);
        }
        Ok(outcome)
    }

    /// CAP 快照整体替换 `confirmed`（保留 pending 与去重账本）；调用方随后应 `revalidate_pending`。
    pub fn install_snapshot(
        &mut self,
        snapshot: AccountSnapshot,
        revision: u64,
        cursor: Option<String>,
    ) {
        self.confirmed = snapshot;
        self.position.revision = revision;
        self.position.cursor = cursor;
        self.change_log.clear();
    }

    /// 用已确认快照里的吊销墓碑重新校验 pending：被吊销 actor 的 pending 保守拒绝。
    /// 返回本次拒绝的条数。`rejected` 原因码为 `actor_revoked`（07 §5.3）。
    pub fn revalidate_pending(&mut self, now_ms: i64) -> u32 {
        let revoked: Vec<String> = self
            .records
            .values()
            .filter(|record| record.status == OperationStatus::Pending)
            .filter(|record| {
                self.confirmed
                    .is_device_revoked(&record.envelope.actor_node_id)
            })
            .map(|record| record.envelope.operation_id.clone())
            .collect();
        let mut rejected = 0u32;
        for operation_id in revoked {
            if let Some(record) = self.records.get_mut(&operation_id) {
                record.status = OperationStatus::Rejected {
                    reason: "actor_revoked".to_string(),
                };
            }
            self.push_notice(SyncNotice {
                operation_id,
                outcome: NoticeOutcome::Rejected,
                reason: "actor_revoked".to_string(),
                details: None,
                recorded_at_ms: now_ms,
            });
            rejected += 1;
        }
        rejected
    }

    /// 同步一轮：先拉增量（先看到吊销 / 策略更新）→ 重验 pending → 补交 pending → 再拉到 head。
    ///
    /// 幂等：重复调用且云端无新变更时，不产生任何状态变化（`changes_applied=0`、
    /// `accepted=0`、`revision_after == revision_before`、`pending_after == 0`）。
    pub fn sync_with<A: AccountAuthority + ?Sized>(
        &mut self,
        authority: &mut A,
        now_ms: i64,
    ) -> Result<SyncReport, AuthorityError> {
        let mut report = SyncReport {
            pending_before: self.pending_count() as u32,
            revision_before: self.position.revision,
            cursor_before: self.position.cursor.clone(),
            authority_head_revision: self.position.revision,
            ..SyncReport::default()
        };

        // Phase 1：只拉（pending 为空）——优先处理撤销与策略更新。
        self.pull_to_head(authority, &mut report, now_ms)?;
        report.revalidated_rejections += self.revalidate_pending(now_ms);

        // Phase 2：补交仍在 pending 的操作（一次请求带全部 pending）。
        let pending = self.pending_operations();
        if !pending.is_empty() {
            report.pushed_operations = pending.len() as u32;
            let request = SyncRequest::new(
                self.scope.issuer_id.clone(),
                self.scope.account_id.clone(),
                self.node_id.clone(),
                self.position.cursor.clone(),
                self.position.revision,
            )
            .with_pending(pending);
            let response = authority.sync(request)?;
            report.round_trips += 1;
            let more = self.absorb_response(response, authority, &mut report, now_ms)?;
            if more {
                self.pull_to_head(authority, &mut report, now_ms)?;
            }
            report.revalidated_rejections += self.revalidate_pending(now_ms);
        }

        // Phase 3：把游标追到当前 head，接收其它设备在本次同步期间产生的新变更。
        self.pull_to_head(authority, &mut report, now_ms)?;
        report.revalidated_rejections += self.revalidate_pending(now_ms);

        report.pending_after = self.pending_count() as u32;
        report.revision_after = self.position.revision;
        report.cursor_after = self.position.cursor.clone();
        Ok(report)
    }

    fn ensure_scope(&self, operation: &OperationEnvelope) -> Result<(), ReplicaError> {
        if !self
            .scope
            .matches(&operation.issuer_id, &operation.account_id)
        {
            return Err(ReplicaError::ScopeMismatch {
                expected: self.scope.key(),
                found: operation.scope().key(),
            });
        }
        Ok(())
    }

    fn push_notice(&mut self, notice: SyncNotice) {
        self.notices.push(notice);
        if self.notices.len() > MAX_NOTICES {
            let overflow = self.notices.len() - MAX_NOTICES;
            self.notices.drain(0..overflow);
        }
    }

    fn pull_to_head<A: AccountAuthority + ?Sized>(
        &mut self,
        authority: &mut A,
        report: &mut SyncReport,
        now_ms: i64,
    ) -> Result<(), AuthorityError> {
        let mut pages = 0u32;
        loop {
            let request = SyncRequest::new(
                self.scope.issuer_id.clone(),
                self.scope.account_id.clone(),
                self.node_id.clone(),
                self.position.cursor.clone(),
                self.position.revision,
            )
            .with_limit(DEFAULT_SYNC_LIMIT);
            let response = authority.sync(request)?;
            report.round_trips += 1;
            let more = self.absorb_response(response, authority, report, now_ms)?;
            pages += 1;
            if !more {
                break;
            }
            if pages > MAX_SYNC_PAGES {
                return Err(AuthorityError::new(
                    "sync_loop_limit",
                    "sync response kept hasMore=true beyond the page guard",
                ));
            }
        }
        Ok(())
    }

    /// 吸收一次同步响应，返回“是否应继续用当前 cursor 拉”。
    fn absorb_response<A: AccountAuthority + ?Sized>(
        &mut self,
        response: SyncResponse,
        authority: &mut A,
        report: &mut SyncReport,
        now_ms: i64,
    ) -> Result<bool, AuthorityError> {
        if response.protocol_version != SYNC_PROTOCOL_VERSION {
            return Err(AuthorityError::new(
                "protocol_mismatch",
                format!(
                    "unexpected sync protocolVersion: {}",
                    response.protocol_version
                ),
            ));
        }
        if !self
            .scope
            .matches(&response.issuer_id, &response.account_id)
        {
            return Err(AuthorityError::new(
                "scope_mismatch",
                format!(
                    "response scope {}/{} does not match replica scope {}",
                    response.issuer_id,
                    response.account_id,
                    self.scope.key()
                ),
            ));
        }
        report.authority_head_revision = report.authority_head_revision.max(response.revision);
        report.last_server_time_ms = Some(response.server_time_ms);
        report.last_retry_after_ms = response.retry_after_ms;

        if let Some(required) = response.snapshot_required.clone() {
            report.snapshot_reason = Some(required.reason.clone());
            let snapshot = authority.fetch_snapshot(SnapshotRequest {
                issuer_id: self.scope.issuer_id.clone(),
                account_id: self.scope.account_id.clone(),
                actor_node_id: self.node_id.clone(),
                revision: Some(required.snapshot_revision),
            })?;
            if snapshot.revision < required.snapshot_revision {
                return Err(AuthorityError::new(
                    "invalid_response",
                    "snapshot revision is older than snapshotRequired.snapshotRevision",
                ));
            }
            if !self
                .scope
                .matches(&snapshot.issuer_id, &snapshot.account_id)
            {
                return Err(AuthorityError::new(
                    "scope_mismatch",
                    "snapshot scope does not match replica scope",
                ));
            }
            self.install_snapshot(snapshot.snapshot, snapshot.revision, Some(snapshot.cursor));
            report.resynced = true;
            report.snapshots_fetched += 1;
            report.revalidated_rejections += self.revalidate_pending(now_ms);
            report.revision_after = self.position.revision;
            report.cursor_after = self.position.cursor.clone();
            // 快照之后可能还有增量：用快照 cursor 继续拉。
            return Ok(true);
        }

        for receipt in &response.receipts {
            self.apply_receipt(receipt, now_ms, report)?;
        }
        for change in &response.changes {
            report.changes_received += 1;
            let outcome = self
                .ingest_cloud_change(change.clone())
                .map_err(|error| AuthorityError::new("invalid_response", error.to_string()))?;
            match outcome {
                ApplyOutcome::Applied => report.changes_applied += 1,
                _ => report.changes_noop += 1,
            }
        }
        if !response.has_more {
            self.position.cursor = Some(response.cursor.clone());
            if response.revision > self.position.revision {
                // hasMore=false 表示该 cursor 之后（含重发的）全部变更已返回并应用；
                // 若仍有差异（例如重复项已应用）把位置对齐到服务端 head。
                self.position.revision = response.revision;
            }
        } else {
            self.position.cursor = Some(response.cursor.clone());
        }
        report.revision_after = self.position.revision;
        report.cursor_after = self.position.cursor.clone();
        Ok(response.has_more)
    }

    fn apply_receipt(
        &mut self,
        receipt: &OperationReceipt,
        now_ms: i64,
        report: &mut SyncReport,
    ) -> Result<(), AuthorityError> {
        report.receipts += 1;
        let position_revision = self.position.revision;
        let authority_revision = receipt.revision.unwrap_or(position_revision);
        let mut notice: Option<SyncNotice> = None;
        {
            let Some(record) = self.records.get_mut(&receipt.operation_id) else {
                return Err(AuthorityError::new(
                    "invalid_response",
                    format!(
                        "receipt references unknown operationId {}",
                        receipt.operation_id
                    ),
                ));
            };
            match receipt.status {
                ReceiptStatus::Accepted => {
                    let revision = receipt.revision.ok_or_else(|| {
                        AuthorityError::new(
                            "invalid_response",
                            "accepted receipt requires revision",
                        )
                    })?;
                    record.status = OperationStatus::Confirmed { revision };
                    report.accepted += 1;
                }
                ReceiptStatus::Duplicate => {
                    record.status = OperationStatus::Confirmed {
                        revision: authority_revision,
                    };
                    report.duplicate += 1;
                }
                ReceiptStatus::Rejected => {
                    let reason = receipt
                        .reason
                        .clone()
                        .unwrap_or_else(|| "rejected".to_string());
                    record.status = OperationStatus::Rejected {
                        reason: reason.clone(),
                    };
                    report.rejected += 1;
                    notice = Some(SyncNotice {
                        operation_id: receipt.operation_id.clone(),
                        outcome: NoticeOutcome::Rejected,
                        reason,
                        details: receipt.details.clone(),
                        recorded_at_ms: now_ms,
                    });
                }
                ReceiptStatus::Conflict => {
                    let reason = receipt
                        .reason
                        .clone()
                        .unwrap_or_else(|| "conflict".to_string());
                    // CAP v1 的 conflict 回执 revision 为 null；权威修订从 details.currentRevision 取。
                    let details_revision = receipt
                        .details
                        .as_ref()
                        .and_then(|details| details.lookup("currentRevision"))
                        .and_then(JsonValue::as_str)
                        .and_then(|text| text.parse::<u64>().ok());
                    let conflict_revision = receipt
                        .revision
                        .or(details_revision)
                        .unwrap_or(position_revision);
                    record.status = OperationStatus::Conflict {
                        reason: reason.clone(),
                        authority_revision: conflict_revision,
                    };
                    report.conflict += 1;
                    notice = Some(SyncNotice {
                        operation_id: receipt.operation_id.clone(),
                        outcome: NoticeOutcome::Conflict,
                        reason,
                        details: receipt.details.clone(),
                        recorded_at_ms: now_ms,
                    });
                }
            }
        }
        if let Some(notice) = notice {
            self.push_notice(notice);
        }
        Ok(())
    }
}

/// pending 乐观叠加与补交的确定性全序：baseRevision → actorNodeId → sequence → operationId。
/// 不使用设备墙钟（createdAt 不在 envelope 里）。
pub fn pending_order_key(operation: &OperationEnvelope) -> (u64, String, u64, String) {
    (
        operation.base_revision,
        operation.actor_node_id.clone(),
        operation.sequence,
        operation.operation_id.clone(),
    )
}
