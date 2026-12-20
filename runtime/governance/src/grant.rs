//! Grant（spec/09 §2）、约束（§4）与内存 GrantStore（§6 撤销、§7 审计所需状态）。
//!
//! 时间在治理层统一用 Unix epoch 毫秒（i64，UTC）；wire 的 RFC3339 字符串由适配层换算。

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use crate::error::{GovernanceError, LimitValue};
use crate::pattern::{validate_capability_pattern, validate_resource_pattern, ResourcePattern};
use crate::principal::Principal;

/// 本地时间窗（HH:MM），时区缺省为宿主本地时区。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeWindow {
    pub from: String,
    pub to: String,
    pub time_zone: Option<String>,
}

impl TimeWindow {
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            time_zone: None,
        }
    }

    pub fn with_time_zone(mut self, time_zone: impl Into<String>) -> Self {
        self.time_zone = Some(time_zone.into());
        self
    }

    pub fn validate(&self) -> Result<(), GovernanceError> {
        for (name, value) in [("timeWindow.from", &self.from), ("timeWindow.to", &self.to)] {
            if !valid_hh_mm(value) {
                return Err(GovernanceError::invalid_argument(
                    "timeWindow bound must have the form HH:MM",
                )
                .with_reason("constraint_violation")
                .with_parameter(name));
            }
        }
        if let Some(zone) = &self.time_zone {
            if zone.trim().is_empty() || zone.chars().count() > 64 {
                return Err(GovernanceError::invalid_argument(
                    "timeWindow.timeZone must be a non-empty IANA name",
                )
                .with_reason("constraint_violation")
                .with_parameter("timeWindow.timeZone"));
            }
        }
        Ok(())
    }
}

fn valid_hh_mm(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return false;
    }
    let digit = |b: u8| b.is_ascii_digit();
    if !(digit(bytes[0]) && digit(bytes[1]) && digit(bytes[3]) && digit(bytes[4])) {
        return false;
    }
    let hh = (bytes[0] - b'0') * 10 + (bytes[1] - b'0');
    let mm = (bytes[3] - b'0') * 10 + (bytes[4] - b'0');
    hh <= 23 && mm <= 59
}

/// spec/09 §4。缺省即无额外限制；数值字段为 None 表示无限。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Constraints {
    /// 绝对过期时刻（epoch ms）。
    pub expires_at: Option<i64>,
    pub max_calls: Option<u64>,
    pub max_concurrency: Option<u32>,
    pub max_bytes: Option<u64>,
    /// 计费上限；缺省 0（不计费能力不受影响）。
    pub cost_units: u64,
    pub time_window: Option<TimeWindow>,
    pub require_approval: bool,
}

impl Constraints {
    pub fn validate(&self) -> Result<(), GovernanceError> {
        if let Some(window) = &self.time_window {
            window.validate()?;
        }
        if let Some(0) = self.max_concurrency {
            return Err(GovernanceError::invalid_argument(
                "constraints.maxConcurrency must be at least 1",
            )
            .with_reason("out_of_range")
            .with_parameter("constraints.maxConcurrency"));
        }
        Ok(())
    }
}

/// spec/09 §2 Grant。delegable 默认 false；delegationChain 缺省为空。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub grant_id: String,
    pub issuer: Principal,
    pub subject: Principal,
    pub capabilities: Vec<String>,
    pub resources: Vec<ResourcePattern>,
    pub constraints: Option<Constraints>,
    pub delegable: bool,
    pub delegation_chain: Vec<String>,
    pub revoked_at: Option<i64>,
}

impl Grant {
    /// 构造一个 delegable=false、无约束的 Grant；仍需 validate()（insert 时自动做）。
    pub fn new(
        grant_id: impl Into<String>,
        issuer: Principal,
        subject: Principal,
        capabilities: Vec<String>,
        resources: Vec<ResourcePattern>,
    ) -> Self {
        Self {
            grant_id: grant_id.into(),
            issuer,
            subject,
            capabilities,
            resources,
            constraints: None,
            delegable: false,
            delegation_chain: Vec::new(),
            revoked_at: None,
        }
    }

    pub fn with_constraints(mut self, constraints: Constraints) -> Self {
        self.constraints = Some(constraints);
        self
    }

    pub fn with_delegable(mut self, delegable: bool) -> Self {
        self.delegable = delegable;
        self
    }

    pub fn with_delegation_chain(mut self, chain: Vec<String>) -> Self {
        self.delegation_chain = chain;
        self
    }

    pub fn with_revoked_at(mut self, revoked_at: Option<i64>) -> Self {
        self.revoked_at = revoked_at;
        self
    }

    pub fn validate(&self) -> Result<(), GovernanceError> {
        let rest = self.grant_id.strip_prefix("grant-").ok_or_else(|| {
            GovernanceError::invalid_argument("grantId must start with grant-")
                .with_reason("constraint_violation")
                .with_parameter("grantId")
        })?;
        if rest.is_empty()
            || rest.len() > 64
            || !rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
        {
            return Err(GovernanceError::invalid_argument(
                "grantId must match grant-[A-Za-z0-9._-]{1,64}",
            )
            .with_reason("constraint_violation")
            .with_parameter("grantId"));
        }
        self.issuer.validate()?;
        self.subject.validate()?;
        if self.capabilities.is_empty() {
            return Err(
                GovernanceError::invalid_argument("grant.capabilities must not be empty")
                    .with_reason("constraint_violation")
                    .with_parameter("capabilities"),
            );
        }
        for pattern in &self.capabilities {
            validate_capability_pattern(pattern)?;
        }
        for resource in &self.resources {
            validate_resource_pattern(resource.kind, &resource.pattern)?;
        }
        if let Some(constraints) = &self.constraints {
            constraints.validate()?;
        }
        for hop in &self.delegation_chain {
            if hop.is_empty() || hop.chars().count() > 128 {
                return Err(GovernanceError::invalid_argument(
                    "delegationChain entries must be non-empty grantIds",
                )
                .with_reason("constraint_violation")
                .with_parameter("delegationChain"));
            }
        }
        Ok(())
    }
}

/// 某个 Grant 的用量快照（用于审计/排障；不含输入原文）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageSnapshot {
    pub calls_used: u64,
    pub bytes_used: u64,
    pub cost_units_used: u64,
    pub active_calls: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ActiveReservation {
    pub(crate) reserved_at_ms: i64,
    pub(crate) bytes: u64,
    pub(crate) cost_units: u64,
}

pub(crate) struct GrantRecord {
    pub(crate) grant: Grant,
    pub(crate) calls_used: u64,
    pub(crate) bytes_used: u64,
    pub(crate) cost_units_used: u64,
    pub(crate) active: BTreeMap<u64, ActiveReservation>,
}

#[derive(Default)]
pub(crate) struct StoreInner {
    pub(crate) records: BTreeMap<String, GrantRecord>,
}

/// GrantStore::revoke_with_outcome 的原子结果：区分「不存在 / 原本已撤销 / 本次首次撤销」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevokeOutcome {
    NotFound,
    AlreadyRevoked,
    /// 本次调用把 revoked_at 从 None 改成 Some(now_ms)（唯一赢家）。
    NewlyRevoked,
}

impl RevokeOutcome {
    /// 与 GrantStore::revoke 旧 bool 语义一致：grant 是否存在（已撤销也算存在）。
    pub fn revoked(self) -> bool {
        !matches!(self, RevokeOutcome::NotFound)
    }

    /// 本次调用是否真的完成了 None → Some 的状态转换；并发下至多一个调用为 true。
    pub fn newly_revoked(self) -> bool {
        matches!(self, RevokeOutcome::NewlyRevoked)
    }
}

/// 进程内 Grant 存储：唯一 grantId、撤销墓碑、每 Grant 用量计数。
/// 线程安全；clone 得到共享同一状态的 Arc 包装请用 Arc<GrantStore>。
#[derive(Default)]
pub struct GrantStore {
    inner: RwLock<StoreInner>,
}

impl GrantStore {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(StoreInner {
                records: BTreeMap::new(),
            }),
        }
    }

    pub fn shared() -> Arc<Self> {
        Arc::new(Self::new())
    }

    pub fn insert(&self, grant: Grant) -> Result<(), GovernanceError> {
        grant.validate()?;
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.records.contains_key(&grant.grant_id) {
            return Err(GovernanceError::invalid_argument(
                "a grant with this grantId already exists",
            )
            .with_reason("constraint_violation")
            .with_parameter("grantId")
            .with_grant_id(grant.grant_id.clone()));
        }
        let grant_id = grant.grant_id.clone();
        inner.records.insert(
            grant_id,
            GrantRecord {
                grant,
                calls_used: 0,
                bytes_used: 0,
                cost_units_used: 0,
                active: BTreeMap::new(),
            },
        );
        Ok(())
    }

    pub fn get(&self, grant_id: &str) -> Option<Grant> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .records
            .get(grant_id)
            .map(|record| record.grant.clone())
    }

    pub fn list(&self) -> Vec<Grant> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .records
            .values()
            .map(|record| record.grant.clone())
            .collect()
    }

    pub fn len(&self) -> usize {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 撤销是立即语义且不复活；旧记录与墓碑永久保留。返回 grant 是否存在（保留原签名/语义）。
    pub fn revoke(&self, grant_id: &str, now_ms: i64) -> bool {
        self.revoke_with_outcome(grant_id, now_ms).revoked()
    }

    /// 原子撤销并返回 outcome：在同一把写锁内判断 revoked_at 是否 None，只有把
    /// None → Some(now_ms) 的那一个调用得到 NewlyRevoked。用于唯一写审计，避免并发双写。
    pub fn revoke_with_outcome(&self, grant_id: &str, now_ms: i64) -> RevokeOutcome {
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match inner.records.get_mut(grant_id) {
            Some(record) => {
                if record.grant.revoked_at.is_none() {
                    record.grant.revoked_at = Some(now_ms);
                    RevokeOutcome::NewlyRevoked
                } else {
                    RevokeOutcome::AlreadyRevoked
                }
            }
            None => RevokeOutcome::NotFound,
        }
    }

    /// 撤销某 subject 名下所有尚未撤销的 Grant；返回撤销数量。重新授权必须用新 grantId。
    pub fn revoke_subject(&self, subject: &Principal, now_ms: i64) -> usize {
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut count = 0usize;
        for record in inner.records.values_mut() {
            if record.grant.revoked_at.is_none() && record.grant.subject.subject_eq(subject) {
                record.grant.revoked_at = Some(now_ms);
                count += 1;
            }
        }
        count
    }

    pub fn is_revoked(&self, grant_id: &str) -> bool {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .records
            .get(grant_id)
            .map(|record| record.grant.revoked_at.is_some())
            .unwrap_or(false)
    }

    pub fn usage(&self, grant_id: &str) -> Option<UsageSnapshot> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.records.get(grant_id).map(|record| UsageSnapshot {
            calls_used: record.calls_used,
            bytes_used: record.bytes_used,
            cost_units_used: record.cost_units_used,
            active_calls: record.active.len(),
        })
    }

    /// 返回 grant 是否因 delegationChain 中某一跳失效（不存在或已撤销）。
    pub(crate) fn broken_chain_hop(&self, grant: &Grant) -> Option<(String, bool)> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for hop in &grant.delegation_chain {
            match inner.records.get(hop) {
                Some(record) if record.grant.revoked_at.is_none() => {}
                Some(_) => return Some((hop.clone(), true)),
                None => return Some((hop.clone(), false)),
            }
        }
        None
    }

    pub(crate) fn with_write<R>(&self, action: impl FnOnce(&mut StoreInner) -> R) -> R {
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        action(&mut inner)
    }
}

/// 生成 limit=expiresAt 的 quota_exceeded 拒绝（过期在 §5 第 2/5 步的落点）。
pub(crate) fn expired_denial(grant: &Grant, now_ms: i64) -> GovernanceError {
    let expires_at = grant
        .constraints
        .as_ref()
        .and_then(|constraints| constraints.expires_at)
        .unwrap_or(now_ms);
    GovernanceError::permission_denied("grant has expired")
        .with_reason("quota_exceeded")
        .with_limit("expiresAt", LimitValue::Text(expires_at.to_string()))
        .with_grant_id(grant.grant_id.clone())
}
