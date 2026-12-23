//! 操作 payload 的构造与读取辅助（payload 统一为 JSON 对象，不含浮点字面量）。

use kitx_standard::json::JsonValue;

use crate::error::ReplicaError;

pub fn object(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

pub fn string(value: impl Into<String>) -> JsonValue {
    JsonValue::string(value)
}

/// Device.Rename：target = 被改名设备的 NodeId。
pub fn device_rename(name: impl Into<String>) -> JsonValue {
    object(vec![("name", string(name))])
}

/// Device.Preference.Set：target = 设备 NodeId；key + 任意 JSON value。
pub fn device_preference_set(key: impl Into<String>, value: JsonValue) -> JsonValue {
    object(vec![("key", string(key)), ("value", value)])
}

/// Account.Preference.Set：key + 任意 JSON value（target 可为 account）。
pub fn account_preference_set(key: impl Into<String>, value: JsonValue) -> JsonValue {
    object(vec![("key", string(key)), ("value", value)])
}

/// Device.Registered（非操作变更）的 payload：设备登记时的初始显示名。
pub fn device_registered(display_name: impl Into<String>) -> JsonValue {
    object(vec![("displayName", string(display_name))])
}

/// Favorite.Add：target = 收藏条目 id。
pub fn favorite_add() -> JsonValue {
    object(vec![])
}

/// Favorite.Remove：target = 收藏条目 id。
pub fn favorite_remove() -> JsonValue {
    object(vec![])
}

/// Grant.Create：target = grantId；payload 描述主体、能力与资源范围。
pub fn grant_create(
    subject_node_id: impl Into<String>,
    capability: impl Into<String>,
    resource: impl Into<String>,
) -> JsonValue {
    object(vec![
        ("subject", string(subject_node_id)),
        ("capability", string(capability)),
        ("resource", string(resource)),
    ])
}

/// Grant.Revoke：target = grantId。
pub fn grant_revoke() -> JsonValue {
    object(vec![])
}

/// Device.Revoke：target = NodeId。
pub fn device_revoke() -> JsonValue {
    object(vec![])
}

pub fn required_str(payload: &JsonValue, field: &str) -> Result<String, ReplicaError> {
    payload
        .lookup(field)
        .and_then(JsonValue::as_str)
        .map(str::to_string)
        .ok_or_else(|| ReplicaError::InvalidPayload {
            detail: format!("payload field `{field}` must be a string"),
        })
}

pub fn optional_str(payload: &JsonValue, field: &str) -> Option<String> {
    payload
        .lookup(field)
        .and_then(JsonValue::as_str)
        .map(str::to_string)
}
