//! LAP（Local Account Provider）的最小缓存角色：接收同账户设备的未确认操作、落盘（内存）、
//! 向副本分发，并在联网后通过 CAP 同步。
//!
//! **LAP 的接收回执只代表已缓存，不能替代云端确认**：`LapReceipt.cached = true` 不代表 Accepted；
//! 设备在得到 CAP 回执前必须继续保留原始操作。
//!
//! 交接（07 §3.2）：新 LAP 从可用副本恢复进度并收集尚未确认的操作——见 `LapCache::recover_from`。
//! 本库只提供内存实现；真正的日志持久化 / 加密 / 鉴权属于后续存储与 session 适配层。

use crate::error::{AuthorityError, ReplicaError};
use crate::ids::AccountScope;
use crate::operation::OperationEnvelope;
use crate::replica::{AccountReplica, IngestOutcome, SyncReport};
use crate::state::AccountSnapshot;
use crate::sync::{AccountAuthority, SyncPosition};

/// 接收回执：只证明 LAP 已缓存（或已持有同内容副本），不是云端确认。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LapReceipt {
    pub operation_id: String,
    /// LAP 已把该操作记入待同步账本。
    pub cached: bool,
    /// 之前已经缓存过同 operationId 同内容的操作。
    pub duplicate: bool,
}

/// LAP 的本地缓存角色（内存）。内部复用 `AccountReplica` 的账本与同步机。
#[derive(Clone, Debug)]
pub struct LapCache {
    scope: AccountScope,
    holder: String,
    term: u64,
    replica: AccountReplica,
}

impl LapCache {
    pub fn new(scope: AccountScope, holder: impl Into<String>, term: u64) -> Self {
        let holder = holder.into();
        let replica = AccountReplica::new(scope.clone(), holder.clone());
        Self {
            scope,
            holder,
            term,
            replica,
        }
    }

    /// 从已持久化的 `AccountReplica` 构造 LAP 缓存（holder 仍是 LAP 协调者标识；replica 自己的
    /// `node_id()` 保留为设备 NodeId，可与 holder 不同）。scope 必须与 replica 的 scope 一致。
    pub fn from_replica(
        scope: AccountScope,
        holder: impl Into<String>,
        term: u64,
        replica: AccountReplica,
    ) -> Result<Self, ReplicaError> {
        if !replica.scope().same_as(&scope) {
            return Err(ReplicaError::ScopeMismatch {
                expected: scope.key(),
                found: replica.scope().key(),
            });
        }
        Ok(Self {
            scope,
            holder: holder.into(),
            term,
            replica,
        })
    }

    /// 持久化恢复 / 新任期选举后更新 LAP 任期。任期只用于协调者选择，不是安全 fencing token。
    pub fn set_term(&mut self, term: u64) {
        self.term = term;
    }

    pub fn scope(&self) -> &AccountScope {
        &self.scope
    }
    pub fn holder(&self) -> &str {
        &self.holder
    }

    /// 产生该 LAP 的选举任期（仅用于协调者选择；不延长证书、Grant 或数据访问期限）。
    pub fn term(&self) -> u64 {
        self.term
    }

    pub fn replica(&self) -> &AccountReplica {
        &self.replica
    }

    pub fn replica_mut(&mut self) -> &mut AccountReplica {
        &mut self.replica
    }

    pub fn confirmed_snapshot(&self) -> &AccountSnapshot {
        self.replica.confirmed_snapshot()
    }

    pub fn projected_snapshot(&self) -> AccountSnapshot {
        self.replica.projected_snapshot()
    }

    pub fn position(&self) -> &SyncPosition {
        self.replica.position()
    }

    pub fn pending_operations(&self) -> Vec<OperationEnvelope> {
        self.replica.pending_operations()
    }

    /// 当前未确认操作数量（不构造完整 envelope 列表的便利方法）。
    pub fn pending_count(&self) -> usize {
        self.replica.pending_operations().len()
    }

    /// 接收设备提交的未确认操作。只缓存，不回云端确认；同 ID 异内容返回 `OperationIdReuse`。
    pub fn receive(
        &mut self,
        operation: &OperationEnvelope,
        now_ms: i64,
    ) -> Result<LapReceipt, ReplicaError> {
        let outcome = self.replica.ingest_pending(operation, now_ms)?;
        Ok(LapReceipt {
            operation_id: operation.operation_id.clone(),
            cached: true,
            duplicate: outcome == IngestOutcome::Duplicate,
        })
    }

    /// 联网后与 CAP 双向同步（补交 pending + 拉增量），语义同 `AccountReplica::sync_with`。
    pub fn sync_with<A: AccountAuthority + ?Sized>(
        &mut self,
        authority: &mut A,
        now_ms: i64,
    ) -> Result<SyncReport, AuthorityError> {
        self.replica.sync_with(authority, now_ms)
    }

    /// 接替者恢复：从可用副本里选 confirmed 修订最新的快照，并收集所有副本的 pending 操作
    /// （按 operationId 去重；同 ID 异内容报 `OperationIdReuse`）。
    ///
    /// 新 LAP 的同步位置从最新副本的快照修订开始（cursor 仍指向该修订对应的 CAP 游标，
    /// 该游标随副本保存；若已过旧，CAP 会回 snapshotRequired 再整取）。
    pub fn recover_from(
        scope: &AccountScope,
        holder: &str,
        term: u64,
        replicas: &[&AccountReplica],
        now_ms: i64,
    ) -> Result<Self, ReplicaError> {
        if replicas.is_empty() {
            return Err(ReplicaError::NoRecoverySource);
        }
        for replica in replicas {
            if !replica.scope().same_as(scope) {
                return Err(ReplicaError::ScopeMismatch {
                    expected: scope.key(),
                    found: replica.scope().key(),
                });
            }
        }
        let mut best: Option<&AccountReplica> = None;
        for replica in replicas {
            let is_better = match best {
                None => true,
                Some(current) => replica.position().revision > current.position().revision,
            };
            if is_better {
                best = Some(replica);
            }
        }
        let best = best.ok_or(ReplicaError::NoRecoverySource)?;
        let mut replica = AccountReplica::from_snapshot(
            scope.clone(),
            holder,
            best.confirmed_snapshot().clone(),
            best.position().clone(),
        );
        for source in replicas {
            for operation in source.pending_operations() {
                // 相同 operationId 同内容 → Duplicate；异内容 → OperationIdReuse。
                replica.ingest_pending(&operation, now_ms)?;
            }
        }
        // 若接替者自己此前在本副本发起过操作，避免 sequence 回绕产生同 ID。
        replica.reconcile_local_sequence();
        Ok(Self {
            scope: scope.clone(),
            holder: holder.to_string(),
            term,
            replica,
        })
    }
}
