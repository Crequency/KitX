//! Account Replica 的可见账户快照与「按领域合并」规则（07 §5.3）。
//!
//! 两个入口：
//! - [`AccountSnapshot::apply_change`]：CAP 已裁决的权威变更（按 revision 升序应用）；
//! - [`AccountSnapshot::apply_optimistic`]：尚未确认的本地 / LAP pending 操作叠加到视图上。
//!
//! 领域语义：
//! - **覆盖式字段**（Device.Rename、*Preference.Set）：权威侧由 CAP 用 `baseRevision` 乐观并发裁决
//!   （先应用者赢，落选方收到 conflict/concurrent_update）；副本的乐观视图只在 `baseRevision`
//!   不早于已确认字段修订时覆盖，同 base 的多个 pending 用
//!   `(baseRevision, actorNodeId, sequence, operationId)` 的确定性全序选胜者，落选者写入
//!   `DeviceRecord::rename_conflicts`（不使用设备墙钟）；
//! - **收藏**：不同 item 互不影响；同一 item 上 `revision` 大者胜，同 revision 时删除优先于新增；
//! - **Grant**：撤销永久优先（tombstone），同 id 的 `Grant.Create` 不能复活已撤销 Grant，
//!   重新授权必须产生新 grantId；
//! - **设备吊销**：写入 `revoked_devices` 墓碑，不因后续同步或快照合并被删除。
//!   被吊销 actor 的 pending 操作由副本的 `revalidate_pending` 保守拒绝。

use std::collections::BTreeMap;

use kitx_standard::json::JsonValue;

use crate::error::ReplicaError;
use crate::operation::{
    OperationEnvelope, KIND_ACCOUNT_PREFERENCE_SET, KIND_DEVICE_CERTIFICATE_ISSUED,
    KIND_DEVICE_PREFERENCE_SET, KIND_DEVICE_REGISTERED, KIND_DEVICE_RENAME, KIND_DEVICE_REVOKE,
    KIND_FAVORITE_ADD, KIND_FAVORITE_REMOVE, KIND_GRANT_CREATE, KIND_GRANT_REVOKE,
};
use crate::payload;
use crate::sync::CloudChange;

/// 一次合并尝试的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// 状态被改变。
    Applied,
    /// 幂等重复 / 被更高修订压过，状态未变。
    NoChange,
    /// 乐观操作基于过旧的 baseRevision，不覆盖已确认状态（并记入冲突历史）。
    Stale,
    /// 目标已被撤销（Grant 或设备墓碑），此次操作不复活它。
    IgnoredRevoked,
    /// 本库不认识的 kind：不改状态（revision 仍应推进）。
    UnsupportedKind,
}

/// 改名冲突历史中的一条落选候选。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameConflict {
    pub display_name: String,
    pub revision: u64,
    pub actor_node_id: String,
    pub operation_id: Option<String>,
}

/// 设备级 / 账户级普通偏好的 LWW 记录（`revision` 为权威修订或乐观 baseRevision）。
#[derive(Clone, Debug, PartialEq)]
pub struct PreferenceRecord {
    pub key: String,
    pub value: JsonValue,
    pub revision: u64,
    pub operation_id: Option<String>,
    pub actor_node_id: String,
}

/// 收藏条目：同一条目按 `(revision, remove-wins, operationId)` 合并；不同条目独立。
#[derive(Clone, Debug, PartialEq)]
pub struct FavoriteRecord {
    pub item_id: String,
    pub present: bool,
    pub revision: u64,
    pub operation_id: Option<String>,
    pub actor_node_id: String,
}

impl FavoriteRecord {
    pub fn new(item_id: &str) -> Self {
        Self {
            item_id: item_id.to_string(),
            present: false,
            revision: 0,
            operation_id: None,
            actor_node_id: String::new(),
        }
    }

    /// 合并排序键：revision → remove-wins → operationId。
    pub fn rank(&self) -> (u64, u8, String) {
        (
            self.revision,
            if self.present { 0 } else { 1 },
            self.operation_id.clone().unwrap_or_default(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantStatus {
    Active,
    Revoked,
}

/// Grant 的副本投影；撤销是 tombstone，`Grant.Create` 不能把 `Revoked` 改回 `Active`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantRecord {
    pub grant_id: String,
    pub subject: String,
    pub capability: String,
    pub resource: String,
    pub status: GrantStatus,
    pub created_revision: u64,
    pub revoked_revision: u64,
    pub revoked_operation_id: Option<String>,
}

impl GrantRecord {
    pub fn new(grant_id: &str) -> Self {
        Self {
            grant_id: grant_id.to_string(),
            subject: String::new(),
            capability: String::new(),
            resource: String::new(),
            status: GrantStatus::Active,
            created_revision: 0,
            revoked_revision: 0,
            revoked_operation_id: None,
        }
    }
}

/// 设备吊销墓碑。不会因同步或快照重取而消失。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceRevocation {
    pub node_id: String,
    pub revision: u64,
    pub operation_id: Option<String>,
    pub actor_node_id: String,
}

/// 设备副本记录：显示名 + 改名冲突历史 + 设备级偏好。
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceRecord {
    pub node_id: String,
    pub display_name: String,
    /// 最近一次生效的显示名修订（权威 revision 或乐观 baseRevision；0 表示尚无）。
    pub name_revision: u64,
    pub name_actor_node_id: String,
    /// 仅当来自 pending 操作时可知；来自 CAP change 时是 None（change 不带 operationId）。
    pub name_operation_id: Option<String>,
    /// 设备级偏好修订（与 CAP `Device.preferenceRevision` 对齐；任一设备偏好变更都会推进）。
    pub preference_revision: u64,
    pub rename_conflicts: Vec<RenameConflict>,
    pub preferences: BTreeMap<String, PreferenceRecord>,
}

impl DeviceRecord {
    pub fn new(node_id: &str) -> Self {
        Self {
            node_id: node_id.to_string(),
            display_name: String::new(),
            name_revision: 0,
            name_actor_node_id: String::new(),
            name_operation_id: None,
            preference_revision: 0,
            rename_conflicts: Vec::new(),
            preferences: BTreeMap::new(),
        }
    }

    fn record_conflict(&mut self, conflict: RenameConflict) {
        if !self.rename_conflicts.contains(&conflict) {
            self.rename_conflicts.push(conflict);
        }
    }
}

/// Account Replica 的可见账户快照（按可见范围裁剪）。`Default` 是空快照。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AccountSnapshot {
    pub devices: BTreeMap<String, DeviceRecord>,
    /// 账户级偏好修订（与 CAP `Account.preferenceRevision` 对齐）。
    pub account_preference_revision: u64,
    pub account_preferences: BTreeMap<String, PreferenceRecord>,
    pub favorites: BTreeMap<String, FavoriteRecord>,
    pub grants: BTreeMap<String, GrantRecord>,
    pub revoked_devices: BTreeMap<String, DeviceRevocation>,
}

impl AccountSnapshot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_device_revoked(&self, node_id: &str) -> bool {
        self.revoked_devices.contains_key(node_id)
    }

    pub fn device_display_name(&self, node_id: &str) -> Option<String> {
        self.devices
            .get(node_id)
            .map(|device| device.display_name.clone())
    }

    /// 是否存在一个未被撤销的 Grant（只查副本视图，授权判定仍由 governance 负责）。
    pub fn has_active_grant(&self, grant_id: &str) -> bool {
        self.grants
            .get(grant_id)
            .map(|grant| grant.status == GrantStatus::Active)
            .unwrap_or(false)
    }

    /// 应用一条 CAP 已裁决的权威变更（调用方保证按 revision 严格升序并已按 revision 去重）。
    pub fn apply_change(&mut self, change: &CloudChange) -> Result<ApplyOutcome, ReplicaError> {
        match change.kind.as_str() {
            KIND_DEVICE_RENAME => {
                let name = payload::required_str(&change.payload, "name")?;
                let device = self
                    .devices
                    .entry(change.target_id.clone())
                    .or_insert_with(|| DeviceRecord::new(&change.target_id));
                if change.revision <= device.name_revision {
                    return Ok(ApplyOutcome::NoChange);
                }
                device.display_name = name;
                device.name_revision = change.revision;
                device.name_actor_node_id = change.actor_node_id.clone();
                device.name_operation_id = None;
                Ok(ApplyOutcome::Applied)
            }
            KIND_DEVICE_PREFERENCE_SET => {
                let key = preference_key(&change.payload, &change.target_id);
                let value = change
                    .payload
                    .lookup("value")
                    .cloned()
                    .unwrap_or(JsonValue::Null);
                let device = self
                    .devices
                    .entry(change.target_id.clone())
                    .or_insert_with(|| DeviceRecord::new(&change.target_id));
                if change.revision <= device.preference_revision {
                    return Ok(ApplyOutcome::NoChange);
                }
                device.preferences.insert(
                    key.clone(),
                    PreferenceRecord {
                        key,
                        value,
                        revision: change.revision,
                        operation_id: None,
                        actor_node_id: change.actor_node_id.clone(),
                    },
                );
                device.preference_revision = change.revision;
                Ok(ApplyOutcome::Applied)
            }
            KIND_ACCOUNT_PREFERENCE_SET => {
                let key = preference_key(&change.payload, &change.target_id);
                let value = change
                    .payload
                    .lookup("value")
                    .cloned()
                    .unwrap_or(JsonValue::Null);
                if change.revision <= self.account_preference_revision {
                    return Ok(ApplyOutcome::NoChange);
                }
                self.account_preferences.insert(
                    key.clone(),
                    PreferenceRecord {
                        key,
                        value,
                        revision: change.revision,
                        operation_id: None,
                        actor_node_id: change.actor_node_id.clone(),
                    },
                );
                self.account_preference_revision = change.revision;
                Ok(ApplyOutcome::Applied)
            }
            KIND_FAVORITE_ADD | KIND_FAVORITE_REMOVE => {
                let present = change.kind == KIND_FAVORITE_ADD;
                let record = self
                    .favorites
                    .entry(change.target_id.clone())
                    .or_insert_with(|| FavoriteRecord::new(&change.target_id));
                if change.revision <= record.revision {
                    return Ok(ApplyOutcome::NoChange);
                }
                record.present = present;
                record.revision = change.revision;
                record.operation_id = None;
                record.actor_node_id = change.actor_node_id.clone();
                Ok(ApplyOutcome::Applied)
            }
            KIND_GRANT_CREATE => {
                let subject = payload::required_str(&change.payload, "subject")?;
                let capability = payload::required_str(&change.payload, "capability")?;
                let resource = payload::required_str(&change.payload, "resource")?;
                let grant = self
                    .grants
                    .entry(change.target_id.clone())
                    .or_insert_with(|| GrantRecord::new(&change.target_id));
                // 撤销优先：已撤销的 Grant 不因迟到的 Create 或重复的 Create 复活。
                if grant.status == GrantStatus::Revoked {
                    return Ok(ApplyOutcome::IgnoredRevoked);
                }
                if grant.created_revision == change.revision {
                    return Ok(ApplyOutcome::NoChange);
                }
                grant.subject = subject;
                grant.capability = capability;
                grant.resource = resource;
                grant.status = GrantStatus::Active;
                grant.created_revision = change.revision;
                Ok(ApplyOutcome::Applied)
            }
            KIND_GRANT_REVOKE => {
                let grant = self
                    .grants
                    .entry(change.target_id.clone())
                    .or_insert_with(|| GrantRecord::new(&change.target_id));
                if grant.status == GrantStatus::Revoked {
                    return Ok(ApplyOutcome::NoChange);
                }
                grant.status = GrantStatus::Revoked;
                grant.revoked_revision = change.revision;
                grant.revoked_operation_id = None;
                Ok(ApplyOutcome::Applied)
            }
            KIND_DEVICE_REVOKE => {
                if self.revoked_devices.contains_key(&change.target_id) {
                    return Ok(ApplyOutcome::NoChange);
                }
                self.revoked_devices.insert(
                    change.target_id.clone(),
                    DeviceRevocation {
                        node_id: change.target_id.clone(),
                        revision: change.revision,
                        operation_id: None,
                        actor_node_id: change.actor_node_id.clone(),
                    },
                );
                Ok(ApplyOutcome::Applied)
            }
            // CAP 管理面 / 快照产生的非操作变更：新设备入账（显示名初值）。
            // CAP 语义（2026-12-18 修正）：`displayNameRevision` 保持 0 = 登记时的初始值，
            // 只有 `Device.Rename` 才推进 `name_revision`；这样首次改名用 baseRevision=0 即可通过。
            // 已有更新改名（name_revision > 0）的设备不被迟到的 Registered 覆盖。
            KIND_DEVICE_REGISTERED => {
                let display_name =
                    payload::optional_str(&change.payload, "displayName").unwrap_or_default();
                let device = self
                    .devices
                    .entry(change.target_id.clone())
                    .or_insert_with(|| DeviceRecord::new(&change.target_id));
                if device.name_revision == 0 {
                    device.display_name = display_name;
                    device.name_actor_node_id = change.actor_node_id.clone();
                    device.name_operation_id = None;
                }
                Ok(ApplyOutcome::Applied)
            }
            // 证书签发事件不影响 AccountSnapshot 的可见账户状态；revision 由副本水位推进。
            KIND_DEVICE_CERTIFICATE_ISSUED => Ok(ApplyOutcome::NoChange),
            _ => Ok(ApplyOutcome::UnsupportedKind),
        }
    }

    /// 把一个尚未确认的操作乐观叠加到视图上。`confirmed` 是本视图所基于的已确认快照，
    /// 用于判断该操作是否已基于过旧的修订（此时只记冲突，不覆盖新值）。
    pub fn apply_optimistic(
        &mut self,
        op: &OperationEnvelope,
        confirmed: &AccountSnapshot,
    ) -> Result<ApplyOutcome, ReplicaError> {
        match op.kind.as_str() {
            KIND_DEVICE_RENAME => {
                let name = payload::required_str(&op.payload, "name")?;
                let confirmed_revision = confirmed
                    .devices
                    .get(&op.target)
                    .map(|device| device.name_revision)
                    .unwrap_or(0);
                let device = self
                    .devices
                    .entry(op.target.clone())
                    .or_insert_with(|| DeviceRecord::new(&op.target));
                if op.base_revision < confirmed_revision {
                    device.record_conflict(RenameConflict {
                        display_name: name,
                        revision: op.base_revision,
                        actor_node_id: op.actor_node_id.clone(),
                        operation_id: Some(op.operation_id.clone()),
                    });
                    return Ok(ApplyOutcome::Stale);
                }
                if device.name_operation_id.as_deref() == Some(op.operation_id.as_str()) {
                    return Ok(ApplyOutcome::NoChange);
                }
                // 同一个 baseRevision 上的并发候选：保存当前候选为冲突，再让排序靠后的候选覆盖。
                if device.name_operation_id.is_some() && device.name_revision == op.base_revision {
                    let previous = RenameConflict {
                        display_name: device.display_name.clone(),
                        revision: device.name_revision,
                        actor_node_id: device.name_actor_node_id.clone(),
                        operation_id: device.name_operation_id.clone(),
                    };
                    device.record_conflict(previous);
                }
                device.display_name = name;
                device.name_revision = op.base_revision;
                device.name_actor_node_id = op.actor_node_id.clone();
                device.name_operation_id = Some(op.operation_id.clone());
                Ok(ApplyOutcome::Applied)
            }
            KIND_DEVICE_PREFERENCE_SET => {
                let key = preference_key(&op.payload, &op.target);
                let value = op
                    .payload
                    .lookup("value")
                    .cloned()
                    .unwrap_or(JsonValue::Null);
                let confirmed_revision = confirmed
                    .devices
                    .get(&op.target)
                    .map(|device| device.preference_revision)
                    .unwrap_or(0);
                if op.base_revision < confirmed_revision {
                    return Ok(ApplyOutcome::Stale);
                }
                let device = self
                    .devices
                    .entry(op.target.clone())
                    .or_insert_with(|| DeviceRecord::new(&op.target));
                if device
                    .preferences
                    .get(&key)
                    .and_then(|record| record.operation_id.clone())
                    .as_deref()
                    == Some(op.operation_id.as_str())
                {
                    return Ok(ApplyOutcome::NoChange);
                }
                device.preferences.insert(
                    key.clone(),
                    PreferenceRecord {
                        key,
                        value,
                        revision: op.base_revision,
                        operation_id: Some(op.operation_id.clone()),
                        actor_node_id: op.actor_node_id.clone(),
                    },
                );
                device.preference_revision = op.base_revision;
                Ok(ApplyOutcome::Applied)
            }
            KIND_ACCOUNT_PREFERENCE_SET => {
                let key = preference_key(&op.payload, &op.target);
                let value = op
                    .payload
                    .lookup("value")
                    .cloned()
                    .unwrap_or(JsonValue::Null);
                let confirmed_revision = confirmed.account_preference_revision;
                if op.base_revision < confirmed_revision {
                    return Ok(ApplyOutcome::Stale);
                }
                if self
                    .account_preferences
                    .get(&key)
                    .and_then(|record| record.operation_id.clone())
                    .as_deref()
                    == Some(op.operation_id.as_str())
                {
                    return Ok(ApplyOutcome::NoChange);
                }
                self.account_preferences.insert(
                    key.clone(),
                    PreferenceRecord {
                        key,
                        value,
                        revision: op.base_revision,
                        operation_id: Some(op.operation_id.clone()),
                        actor_node_id: op.actor_node_id.clone(),
                    },
                );
                self.account_preference_revision = op.base_revision;
                Ok(ApplyOutcome::Applied)
            }
            KIND_FAVORITE_ADD | KIND_FAVORITE_REMOVE => {
                let adding = op.kind == KIND_FAVORITE_ADD;
                let confirmed_revision = confirmed
                    .favorites
                    .get(&op.target)
                    .map(|record| record.revision)
                    .unwrap_or(0);
                if op.base_revision < confirmed_revision {
                    return Ok(ApplyOutcome::Stale);
                }
                let candidate_rank = (
                    op.base_revision,
                    if adding { 0u8 } else { 1u8 },
                    op.operation_id.clone(),
                );
                if let Some(existing) = self.favorites.get(&op.target) {
                    if candidate_rank <= existing.rank() {
                        return Ok(ApplyOutcome::NoChange);
                    }
                }
                self.favorites.insert(
                    op.target.clone(),
                    FavoriteRecord {
                        item_id: op.target.clone(),
                        present: adding,
                        revision: op.base_revision,
                        operation_id: Some(op.operation_id.clone()),
                        actor_node_id: op.actor_node_id.clone(),
                    },
                );
                Ok(ApplyOutcome::Applied)
            }
            KIND_GRANT_REVOKE => {
                if let Some(existing) = self.grants.get(&op.target) {
                    if existing.status == GrantStatus::Revoked {
                        return Ok(ApplyOutcome::NoChange);
                    }
                }
                let grant = self
                    .grants
                    .entry(op.target.clone())
                    .or_insert_with(|| GrantRecord::new(&op.target));
                grant.status = GrantStatus::Revoked;
                grant.revoked_revision = op.base_revision;
                grant.revoked_operation_id = Some(op.operation_id.clone());
                Ok(ApplyOutcome::Applied)
            }
            KIND_DEVICE_REVOKE => {
                if self.revoked_devices.contains_key(&op.target) {
                    return Ok(ApplyOutcome::NoChange);
                }
                self.revoked_devices.insert(
                    op.target.clone(),
                    DeviceRevocation {
                        node_id: op.target.clone(),
                        revision: op.base_revision,
                        operation_id: Some(op.operation_id.clone()),
                        actor_node_id: op.actor_node_id.clone(),
                    },
                );
                Ok(ApplyOutcome::Applied)
            }
            // Grant.Create 是 AuthorityOnly，不允许以 pending 形式出现。
            _ => Ok(ApplyOutcome::UnsupportedKind),
        }
    }
}

/// 校验操作类型与 payload 的最小结构（不验证签名，不做授权判定）。
pub fn validate_operation_payload(operation: &OperationEnvelope) -> Result<(), ReplicaError> {
    match operation.kind.as_str() {
        KIND_DEVICE_RENAME => {
            payload::required_str(&operation.payload, "name")?;
        }
        KIND_DEVICE_PREFERENCE_SET | KIND_ACCOUNT_PREFERENCE_SET => {
            // key 可从 payload.key 取得，缺省回退到 target（见 preference_key）。
            let _ = preference_key(&operation.payload, &operation.target);
        }
        KIND_FAVORITE_ADD | KIND_FAVORITE_REMOVE | KIND_GRANT_REVOKE | KIND_DEVICE_REVOKE => {}
        KIND_GRANT_CREATE => {
            payload::required_str(&operation.payload, "subject")?;
            payload::required_str(&operation.payload, "capability")?;
            payload::required_str(&operation.payload, "resource")?;
        }
        other => {
            return Err(ReplicaError::UnknownOperationKind {
                kind: other.to_string(),
            });
        }
    }
    Ok(())
}

fn preference_key(payload: &JsonValue, target: &str) -> String {
    payload::optional_str(payload, "key").unwrap_or_else(|| target.to_string())
}
