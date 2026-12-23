//! 目标端签发、不可由请求方自报重置的 delegation 票与累计预算（P1-04 第二轮）。
//!
//! 上一轮账本把调用方可改的 `grantId/allowedCapabilities/expiresAt/remaining_*` 当键与初值：
//! 改字段或换 session 就能重置。现在：
//! - 只有目标端受信控制面能调用 `RemoteService::issue_delegation_ticket(subject_node, scope, now)`
//!   签发**不可变**票：ticket id 由 CSPRNG 生成，绑定 subject_node；allowedCapabilities/major/
//!   resources/expiresAt 与初始 remaining 在签发时固定，记录在目标端 `DelegationLedger`。
//!   （不是远程能力；应在已授权父调用/本地管理上下文中调用。）
//! - 远程 `RemoteCall.delegation` 必须携带 `grantId = ticket_id` 且其余不可变字段与记录一致；
//!   未登记、subject 不符、或任何不可变字段被改 → `permission.scope_exceeded`，绝不按信封的
//!   声明初始化/刷新余额。
//! - 账本只以 ticket id 为键（与 session 无关）：同一票在新 session 仍从已消耗余额继续；
//!   每次 preview 通过后扣 1 次调用与 budget.max_bytes / budget.cost_units。
//! - 不使用 delegation 时完全走目标 Grant 的 governance authorize（GrantStore 用量本身跨 session
//!   累计），不接受任何自报 remaining。

use std::collections::HashMap;

use crate::envelope::RemoteBudget;
use crate::error::RemoteError;
use crate::scope::RemoteScope;

#[derive(Clone, Debug)]
struct DelegationRecord {
    subject_node: String,
    allowed_capabilities: Vec<String>,
    major: u32,
    resources: Vec<String>,
    expires_at_unix_ms: Option<u64>,
    remaining_calls: u64,
    remaining_bytes: u64,
    remaining_cost_units: u64,
}

fn normalize(mut items: Vec<String>) -> Vec<String> {
    items.sort();
    items.dedup();
    items
}

#[derive(Clone, Debug, Default)]
pub struct DelegationLedger {
    records: HashMap<String, DelegationRecord>,
}

impl DelegationLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// 目标端签发：固定 scope 不可变部分与初始余额，返回带 ticket id 的 scope 副本。
    /// `ticket_id` 必须全局唯一；`scope.grant_id` 必须为空。
    pub fn issue(
        &mut self,
        ticket_id: &str,
        subject_node: &str,
        scope: &RemoteScope,
        now_ms: i64,
    ) -> Result<RemoteScope, RemoteError> {
        scope.validate()?;
        if ticket_id.is_empty() {
            return Err(RemoteError::invalid_argument(
                "delegation ticket id must not be empty",
            ));
        }
        if scope.grant_id.is_some() {
            return Err(RemoteError::invalid_argument(
                "the scope passed to issue must not already carry a ticket id",
            ));
        }
        if self.records.contains_key(ticket_id) {
            return Err(RemoteError::invalid_argument(
                "delegation ticket id already exists",
            ));
        }
        self.prune_expired(now_ms);
        self.records.insert(
            ticket_id.to_string(),
            DelegationRecord {
                subject_node: subject_node.to_string(),
                allowed_capabilities: normalize(scope.allowed_capabilities.clone()),
                major: scope.major,
                resources: normalize(scope.resources.clone()),
                expires_at_unix_ms: scope.expires_at_unix_ms,
                remaining_calls: scope.remaining_calls,
                remaining_bytes: scope.remaining_bytes,
                remaining_cost_units: scope.remaining_cost_units,
            },
        );
        Ok(RemoteScope {
            grant_id: Some(ticket_id.to_string()),
            ..scope.clone()
        })
    }

    /// 校验票并返回**以目标端记录为准**的 effective scope（忽略信封声明的 remaining；
    /// 信封只能携带与签发记录一致的不可变字段）。
    pub fn prepare(
        &mut self,
        from_node: &str,
        declared: &RemoteScope,
        _now_ms: i64,
    ) -> Result<RemoteScope, RemoteError> {
        let Some(ticket_id) = declared.grant_id.as_deref() else {
            return Err(RemoteError::scope_exceeded(
                "delegation_unknown",
                "self-declared delegation has no target-issued ticket id (grantId)",
            ));
        };
        let Some(record) = self.records.get(ticket_id) else {
            return Err(RemoteError::scope_exceeded(
                "delegation_unknown",
                "delegation ticket id is not issued by the target node",
            ));
        };
        if record.subject_node != from_node {
            return Err(RemoteError::permission_denied(
                "delegation_subject_mismatch",
                "delegation ticket was issued to a different node",
            ));
        }
        let declared_capabilities = normalize(declared.allowed_capabilities.clone());
        let declared_resources = normalize(declared.resources.clone());
        if record.major != declared.major
            || record.allowed_capabilities != declared_capabilities
            || record.resources != declared_resources
            || record.expires_at_unix_ms != declared.expires_at_unix_ms
        {
            return Err(RemoteError::scope_exceeded(
                "delegation_scope_mismatch",
                "delegation immutable fields do not match the target-issued ticket",
            ));
        }
        Ok(RemoteScope {
            grant_id: Some(ticket_id.to_string()),
            allowed_capabilities: record.allowed_capabilities.clone(),
            major: record.major,
            resources: record.resources.clone(),
            expires_at_unix_ms: record.expires_at_unix_ms,
            remaining_calls: record.remaining_calls,
            remaining_bytes: record.remaining_bytes,
            remaining_cost_units: record.remaining_cost_units,
        })
    }

    /// preview 通过后按 ticket id 扣减（与 session 无关）。余额不足 → `permission.scope_exceeded`。
    pub fn consume(&mut self, ticket_id: &str, budget: &RemoteBudget) -> Result<(), RemoteError> {
        let Some(record) = self.records.get_mut(ticket_id) else {
            return Err(RemoteError::scope_exceeded(
                "delegation_unknown",
                "delegation ticket is not known to this node",
            ));
        };
        if record.remaining_calls == 0 {
            return Err(RemoteError::scope_exceeded(
                "delegation_calls_exhausted",
                "delegation call budget is exhausted",
            ));
        }
        record.remaining_calls -= 1;
        record.remaining_bytes = record.remaining_bytes.saturating_sub(budget.max_bytes);
        record.remaining_cost_units = record
            .remaining_cost_units
            .saturating_sub(budget.cost_units);
        Ok(())
    }

    pub fn remaining_calls(&self, ticket_id: &str) -> Option<u64> {
        self.records
            .get(ticket_id)
            .map(|record| record.remaining_calls)
    }

    pub fn remaining_bytes(&self, ticket_id: &str) -> Option<u64> {
        self.records
            .get(ticket_id)
            .map(|record| record.remaining_bytes)
    }

    pub fn remaining_cost_units(&self, ticket_id: &str) -> Option<u64> {
        self.records
            .get(ticket_id)
            .map(|record| record.remaining_cost_units)
    }

    /// 清理已到期的票（expires_at <= now）。未过期/无到期的不动。
    pub fn prune_expired(&mut self, now_ms: i64) -> usize {
        let before = self.records.len();
        self.records
            .retain(|_, record| match record.expires_at_unix_ms {
                Some(expires) => (expires as i128) > now_ms as i128,
                None => true,
            });
        before - self.records.len()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}
