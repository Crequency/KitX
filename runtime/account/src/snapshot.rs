//! `AccountSnapshot` ↔ JSON：
//! - [`snapshot_response_from_cap_json`]：CAP `GET /v1/accounts/{accountId}/snapshot` 的文档 →
//!   `SnapshotResponse`（含 `AccountSnapshot`），字段与 `KitX-Cloud/service.rs::snapshot` 对齐；
//! - [`account_snapshot_to_json`] / [`account_snapshot_from_json`]：副本本地持久化格式的往返编解码
//!   （本库自定义、非 CAP wire；保留 favorites / grants / rename_conflicts 等 CAP snapshot 没有的领域）。
//!
//! CAP snapshot 映射规则：
//! - `devices[].nodeId / displayName / displayNameRevision / preferenceRevision / preferences[]`
//!   → `DeviceRecord`；`name_actor_node_id` 留空（snapshot 不带），`name_operation_id=None`；
//! - `account.preferenceRevision / preferences[]` → `AccountSnapshot.account_preference_revision / account_preferences`；
//! - `devices[].revokedAtMs != null` 或 `revocations.entries[] kind == "device"` → `revoked_devices` 墓碑
//!   （`revision` 置 0，仅展示；以 CAP 的 `revocations.seq` 为新鲜度依据，不在本库状态里）；
//! - `certificates[]` / `auditTail[]` / 设备公钥等字段不进入 `AccountSnapshot`（由 identity / CAP 缓存维护）；
//! - `favorites` / `grants` 在 CAP v1 snapshot 中没有 → 留空。

use std::collections::BTreeMap;

use kitx_standard::json::{JsonValue, Number};

use crate::error::ReplicaError;
use crate::ids::AccountScope;
use crate::state::{
    AccountSnapshot, DeviceRecord, DeviceRevocation, FavoriteRecord, GrantRecord, GrantStatus,
    PreferenceRecord, RenameConflict,
};
use crate::sync::{SnapshotResponse, SYNC_PROTOCOL_VERSION};
use crate::wire;

fn invalid(detail: impl Into<String>) -> ReplicaError {
    ReplicaError::InvalidSnapshot {
        detail: detail.into(),
    }
}

fn opt_string_json(value: &Option<String>) -> JsonValue {
    match value {
        Some(text) => JsonValue::string(text.clone()),
        None => JsonValue::Null,
    }
}

// ================================================================ CAP snapshot JSON → SnapshotResponse

fn preference_from_cap_json(
    item: &JsonValue,
    revision: u64,
) -> Result<PreferenceRecord, ReplicaError> {
    let key = wire::required_str(item, "key")?.to_string();
    let value = item
        .lookup("value")
        .cloned()
        .ok_or_else(|| invalid("cap preference entry is missing `value`"))?;
    Ok(PreferenceRecord {
        key,
        value,
        revision,
        operation_id: None,
        actor_node_id: String::new(),
    })
}

/// 解析 CAP snapshot JSON（`{protocolVersion,issuerId,accountId,revision,cursor,takenAtMs,account,devices,
/// certificates,revocations,auditTail}`）并映射成副本的 `SnapshotResponse`。
///
/// 只消费副本可见的账户领域状态；scope 必须是调用方钉住的 `(issuerId, accountId)`。
pub fn snapshot_response_from_cap_json(
    value: &JsonValue,
    expected_scope: &AccountScope,
) -> Result<SnapshotResponse, ReplicaError> {
    if !value.is_object() {
        return Err(invalid("CAP snapshot must be a JSON object"));
    }
    let protocol = value
        .lookup("protocolVersion")
        .and_then(JsonValue::as_str)
        .unwrap_or(SYNC_PROTOCOL_VERSION);
    if protocol != SYNC_PROTOCOL_VERSION {
        return Err(invalid(format!(
            "unsupported snapshot protocolVersion: {protocol}"
        )));
    }
    let issuer_id = wire::required_str(value, "issuerId")?.to_string();
    let account_id = wire::required_str(value, "accountId")?.to_string();
    if !expected_scope.matches(&issuer_id, &account_id) {
        return Err(ReplicaError::ScopeMismatch {
            expected: expected_scope.key(),
            found: format!("{issuer_id}/{account_id}"),
        });
    }
    let revision = wire::required_u64_string(value, "revision")?;
    let cursor = wire::required_str(value, "cursor")?.to_string();
    let taken_at_ms = match value.lookup("takenAtMs") {
        None | Some(JsonValue::Null) => 0,
        Some(_) => wire::required_i64(value, "takenAtMs")?,
    };

    let mut snapshot = AccountSnapshot::new();

    if let Some(account) = value.lookup("account") {
        if account.is_object() {
            if let Some(field) = wire::optional_str(account, "accountId")? {
                if field != account_id {
                    return Err(invalid(
                        "snapshot account.accountId does not match accountId",
                    ));
                }
            }
            let preference_revision =
                wire::optional_u64_string(account, "preferenceRevision")?.unwrap_or(0);
            snapshot.account_preference_revision = preference_revision;
            for item in wire::optional_array(account, "preferences")? {
                let record = preference_from_cap_json(item, preference_revision)?;
                snapshot
                    .account_preferences
                    .insert(record.key.clone(), record);
            }
        }
    }

    for item in wire::required_array(value, "devices")? {
        let node_id = wire::required_str(item, "nodeId")?.to_string();
        if let Some(device_account) = wire::optional_str(item, "accountId")? {
            if device_account != account_id {
                return Err(invalid("snapshot device belongs to another account"));
            }
        }
        let display_name = wire::optional_str(item, "displayName")?
            .unwrap_or("")
            .to_string();
        let name_revision = wire::optional_u64_string(item, "displayNameRevision")?.unwrap_or(0);
        let preference_revision =
            wire::optional_u64_string(item, "preferenceRevision")?.unwrap_or(0);
        let mut preferences = BTreeMap::new();
        for pref in wire::optional_array(item, "preferences")? {
            let record = preference_from_cap_json(pref, preference_revision)?;
            preferences.insert(record.key.clone(), record);
        }
        let revoked_by = wire::optional_str(item, "revokedBy")?
            .unwrap_or("")
            .to_string();
        let is_revoked = matches!(item.lookup("revokedAtMs"), Some(JsonValue::Number(_)));
        snapshot.devices.insert(
            node_id.clone(),
            DeviceRecord {
                node_id: node_id.clone(),
                display_name,
                name_revision,
                name_actor_node_id: String::new(),
                name_operation_id: None,
                preference_revision,
                rename_conflicts: Vec::new(),
                preferences,
            },
        );
        if is_revoked {
            snapshot
                .revoked_devices
                .entry(node_id.clone())
                .or_insert_with(|| DeviceRevocation {
                    node_id,
                    revision: 0,
                    operation_id: None,
                    actor_node_id: revoked_by,
                });
        }
    }

    if let Some(revocations) = value.lookup("revocations") {
        if revocations.is_object() {
            for entry in wire::optional_array(revocations, "entries")? {
                let kind = wire::optional_str(entry, "kind")?.unwrap_or("");
                if kind != "device" {
                    continue;
                }
                let subject = wire::required_str(entry, "subjectId")?.to_string();
                let revoked_by = wire::optional_str(entry, "revokedBy")?
                    .unwrap_or("")
                    .to_string();
                snapshot
                    .revoked_devices
                    .entry(subject.clone())
                    .or_insert_with(|| DeviceRevocation {
                        node_id: subject,
                        revision: 0,
                        operation_id: None,
                        actor_node_id: revoked_by,
                    });
            }
        }
    }

    Ok(SnapshotResponse {
        issuer_id,
        account_id,
        revision,
        cursor,
        taken_at_ms,
        snapshot,
    })
}

// ================================================================ 副本本地快照 JSON（自定义持久化格式）

fn preference_to_json(record: &PreferenceRecord) -> JsonValue {
    JsonValue::Object(vec![
        ("key".to_string(), JsonValue::string(record.key.clone())),
        ("value".to_string(), record.value.clone()),
        (
            "revision".to_string(),
            JsonValue::string(record.revision.to_string()),
        ),
        (
            "operation_id".to_string(),
            opt_string_json(&record.operation_id),
        ),
        (
            "actor_node_id".to_string(),
            JsonValue::string(record.actor_node_id.clone()),
        ),
    ])
}

fn preference_from_local_json(value: &JsonValue) -> Result<PreferenceRecord, ReplicaError> {
    Ok(PreferenceRecord {
        key: wire::required_str(value, "key")?.to_string(),
        value: value.lookup("value").cloned().unwrap_or(JsonValue::Null),
        revision: wire::optional_u64_string(value, "revision")?.unwrap_or(0),
        operation_id: wire::optional_str(value, "operation_id")?.map(str::to_string),
        actor_node_id: wire::optional_str(value, "actor_node_id")?
            .unwrap_or("")
            .to_string(),
    })
}

/// 副本本地持久化格式（非 CAP wire）：保留 `AccountSnapshot` 的全部字段。
pub fn account_snapshot_to_json(snapshot: &AccountSnapshot) -> JsonValue {
    let devices: Vec<JsonValue> = snapshot
        .devices
        .values()
        .map(|device| {
            let conflicts: Vec<JsonValue> = device
                .rename_conflicts
                .iter()
                .map(|conflict| {
                    JsonValue::Object(vec![
                        (
                            "display_name".to_string(),
                            JsonValue::string(conflict.display_name.clone()),
                        ),
                        (
                            "revision".to_string(),
                            JsonValue::string(conflict.revision.to_string()),
                        ),
                        (
                            "actor_node_id".to_string(),
                            JsonValue::string(conflict.actor_node_id.clone()),
                        ),
                        (
                            "operation_id".to_string(),
                            opt_string_json(&conflict.operation_id),
                        ),
                    ])
                })
                .collect();
            let preferences: Vec<JsonValue> = device
                .preferences
                .values()
                .map(preference_to_json)
                .collect();
            JsonValue::Object(vec![
                (
                    "node_id".to_string(),
                    JsonValue::string(device.node_id.clone()),
                ),
                (
                    "display_name".to_string(),
                    JsonValue::string(device.display_name.clone()),
                ),
                (
                    "name_revision".to_string(),
                    JsonValue::string(device.name_revision.to_string()),
                ),
                (
                    "name_actor_node_id".to_string(),
                    JsonValue::string(device.name_actor_node_id.clone()),
                ),
                (
                    "name_operation_id".to_string(),
                    opt_string_json(&device.name_operation_id),
                ),
                (
                    "preference_revision".to_string(),
                    JsonValue::string(device.preference_revision.to_string()),
                ),
                ("rename_conflicts".to_string(), JsonValue::Array(conflicts)),
                ("preferences".to_string(), JsonValue::Array(preferences)),
            ])
        })
        .collect();
    let account_preferences: Vec<JsonValue> = snapshot
        .account_preferences
        .values()
        .map(preference_to_json)
        .collect();
    let favorites: Vec<JsonValue> = snapshot
        .favorites
        .values()
        .map(|favorite| {
            JsonValue::Object(vec![
                (
                    "item_id".to_string(),
                    JsonValue::string(favorite.item_id.clone()),
                ),
                ("present".to_string(), JsonValue::Bool(favorite.present)),
                (
                    "revision".to_string(),
                    JsonValue::string(favorite.revision.to_string()),
                ),
                (
                    "operation_id".to_string(),
                    opt_string_json(&favorite.operation_id),
                ),
                (
                    "actor_node_id".to_string(),
                    JsonValue::string(favorite.actor_node_id.clone()),
                ),
            ])
        })
        .collect();
    let grants: Vec<JsonValue> = snapshot
        .grants
        .values()
        .map(|grant| {
            JsonValue::Object(vec![
                (
                    "grant_id".to_string(),
                    JsonValue::string(grant.grant_id.clone()),
                ),
                (
                    "subject".to_string(),
                    JsonValue::string(grant.subject.clone()),
                ),
                (
                    "capability".to_string(),
                    JsonValue::string(grant.capability.clone()),
                ),
                (
                    "resource".to_string(),
                    JsonValue::string(grant.resource.clone()),
                ),
                (
                    "status".to_string(),
                    JsonValue::string(match grant.status {
                        GrantStatus::Active => "active",
                        GrantStatus::Revoked => "revoked",
                    }),
                ),
                (
                    "created_revision".to_string(),
                    JsonValue::string(grant.created_revision.to_string()),
                ),
                (
                    "revoked_revision".to_string(),
                    JsonValue::string(grant.revoked_revision.to_string()),
                ),
                (
                    "revoked_operation_id".to_string(),
                    opt_string_json(&grant.revoked_operation_id),
                ),
            ])
        })
        .collect();
    let revoked_devices: Vec<JsonValue> = snapshot
        .revoked_devices
        .values()
        .map(|revocation| {
            JsonValue::Object(vec![
                (
                    "node_id".to_string(),
                    JsonValue::string(revocation.node_id.clone()),
                ),
                (
                    "revision".to_string(),
                    JsonValue::string(revocation.revision.to_string()),
                ),
                (
                    "operation_id".to_string(),
                    opt_string_json(&revocation.operation_id),
                ),
                (
                    "actor_node_id".to_string(),
                    JsonValue::string(revocation.actor_node_id.clone()),
                ),
            ])
        })
        .collect();
    JsonValue::Object(vec![
        ("version".to_string(), JsonValue::Number(Number::new("1"))),
        ("devices".to_string(), JsonValue::Array(devices)),
        (
            "account_preference_revision".to_string(),
            JsonValue::string(snapshot.account_preference_revision.to_string()),
        ),
        (
            "account_preferences".to_string(),
            JsonValue::Array(account_preferences),
        ),
        ("favorites".to_string(), JsonValue::Array(favorites)),
        ("grants".to_string(), JsonValue::Array(grants)),
        (
            "revoked_devices".to_string(),
            JsonValue::Array(revoked_devices),
        ),
    ])
}

/// 从本地持久化格式恢复 `AccountSnapshot`（与 [`account_snapshot_to_json`] 互为逆）。
pub fn account_snapshot_from_json(value: &JsonValue) -> Result<AccountSnapshot, ReplicaError> {
    if !value.is_object() {
        return Err(invalid("local snapshot must be a JSON object"));
    }
    let mut snapshot = AccountSnapshot::new();
    snapshot.account_preference_revision =
        wire::optional_u64_string(value, "account_preference_revision")?.unwrap_or(0);
    for item in wire::optional_array(value, "account_preferences")? {
        let record = preference_from_local_json(item)?;
        snapshot
            .account_preferences
            .insert(record.key.clone(), record);
    }
    for item in wire::optional_array(value, "devices")? {
        let node_id = wire::required_str(item, "node_id")?.to_string();
        let mut preferences = BTreeMap::new();
        for pref in wire::optional_array(item, "preferences")? {
            let record = preference_from_local_json(pref)?;
            preferences.insert(record.key.clone(), record);
        }
        let mut conflicts = Vec::new();
        for conflict in wire::optional_array(item, "rename_conflicts")? {
            conflicts.push(RenameConflict {
                display_name: wire::optional_str(conflict, "display_name")?
                    .unwrap_or("")
                    .to_string(),
                revision: wire::optional_u64_string(conflict, "revision")?.unwrap_or(0),
                actor_node_id: wire::optional_str(conflict, "actor_node_id")?
                    .unwrap_or("")
                    .to_string(),
                operation_id: wire::optional_str(conflict, "operation_id")?.map(str::to_string),
            });
        }
        snapshot.devices.insert(
            node_id.clone(),
            DeviceRecord {
                node_id,
                display_name: wire::optional_str(item, "display_name")?
                    .unwrap_or("")
                    .to_string(),
                name_revision: wire::optional_u64_string(item, "name_revision")?.unwrap_or(0),
                name_actor_node_id: wire::optional_str(item, "name_actor_node_id")?
                    .unwrap_or("")
                    .to_string(),
                name_operation_id: wire::optional_str(item, "name_operation_id")?
                    .map(str::to_string),
                preference_revision: wire::optional_u64_string(item, "preference_revision")?
                    .unwrap_or(0),
                rename_conflicts: conflicts,
                preferences,
            },
        );
    }
    for item in wire::optional_array(value, "favorites")? {
        let item_id = wire::required_str(item, "item_id")?.to_string();
        snapshot.favorites.insert(
            item_id.clone(),
            FavoriteRecord {
                item_id,
                present: wire::required_bool(item, "present")?,
                revision: wire::optional_u64_string(item, "revision")?.unwrap_or(0),
                operation_id: wire::optional_str(item, "operation_id")?.map(str::to_string),
                actor_node_id: wire::optional_str(item, "actor_node_id")?
                    .unwrap_or("")
                    .to_string(),
            },
        );
    }
    for item in wire::optional_array(value, "grants")? {
        let grant_id = wire::required_str(item, "grant_id")?.to_string();
        let status = match wire::optional_str(item, "status")?.unwrap_or("active") {
            "active" => GrantStatus::Active,
            "revoked" => GrantStatus::Revoked,
            other => return Err(invalid(format!("unknown grant status `{other}`"))),
        };
        snapshot.grants.insert(
            grant_id.clone(),
            GrantRecord {
                grant_id,
                subject: wire::optional_str(item, "subject")?
                    .unwrap_or("")
                    .to_string(),
                capability: wire::optional_str(item, "capability")?
                    .unwrap_or("")
                    .to_string(),
                resource: wire::optional_str(item, "resource")?
                    .unwrap_or("")
                    .to_string(),
                status,
                created_revision: wire::optional_u64_string(item, "created_revision")?.unwrap_or(0),
                revoked_revision: wire::optional_u64_string(item, "revoked_revision")?.unwrap_or(0),
                revoked_operation_id: wire::optional_str(item, "revoked_operation_id")?
                    .map(str::to_string),
            },
        );
    }
    for item in wire::optional_array(value, "revoked_devices")? {
        let node_id = wire::required_str(item, "node_id")?.to_string();
        snapshot.revoked_devices.insert(
            node_id.clone(),
            DeviceRevocation {
                node_id,
                revision: wire::optional_u64_string(item, "revision")?.unwrap_or(0),
                operation_id: wire::optional_str(item, "operation_id")?.map(str::to_string),
                actor_node_id: wire::optional_str(item, "actor_node_id")?
                    .unwrap_or("")
                    .to_string(),
            },
        );
    }
    Ok(snapshot)
}
