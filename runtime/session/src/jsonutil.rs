//! 手写 JSON 编解码的小工具（复用 kitx-standard 的 JsonValue）。
//!
//! 解码失败都返回 String 细节，由上层包装为 SessionError::Corrupt 或 InvalidArgument。

use kitx_standard::json::{JsonValue, Number};

pub(crate) fn object(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

pub(crate) fn string(value: impl Into<String>) -> JsonValue {
    JsonValue::String(value.into())
}

pub(crate) fn opt_string(value: Option<&str>) -> JsonValue {
    match value {
        Some(text) => JsonValue::String(text.to_string()),
        None => JsonValue::Null,
    }
}

pub(crate) fn u64_value(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

pub(crate) fn u32_value(value: u32) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

pub(crate) fn i64_value(value: i64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

pub(crate) fn bool_value(value: bool) -> JsonValue {
    JsonValue::Bool(value)
}

/// 必填字符串字段。
pub(crate) fn req_str<'a>(value: &'a JsonValue, key: &str) -> Result<&'a str, String> {
    let field = value
        .lookup(key)
        .ok_or_else(|| format!("missing field {key}"))?;
    field
        .as_str()
        .ok_or_else(|| format!("field {key} must be a string"))
}

/// 可选字符串字段：缺失 / null 视为 None；其他类型报错。
pub(crate) fn opt_str<'a>(value: &'a JsonValue, key: &str) -> Result<Option<&'a str>, String> {
    match value.lookup(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(field) => field
            .as_str()
            .map(Some)
            .ok_or_else(|| format!("field {key} must be a string when present")),
    }
}

/// 必填整数（i64）字段。
pub(crate) fn req_i64(value: &JsonValue, key: &str) -> Result<i64, String> {
    let field = value
        .lookup(key)
        .ok_or_else(|| format!("missing field {key}"))?;
    field
        .as_number()
        .and_then(|number| number.as_i64())
        .ok_or_else(|| format!("field {key} must be a signed 64-bit integer"))
}

/// 可选有符号整数字段（i64）；字段缺失 / null 返回 None。
pub(crate) fn opt_i64(value: &JsonValue, key: &str) -> Result<Option<i64>, String> {
    match value.lookup(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(field) => field
            .as_number()
            .and_then(|number| number.as_i64())
            .map(Some)
            .ok_or_else(|| format!("field {key} must be a signed 64-bit integer when present")),
    }
}

/// 必填非负整数字段（u64）。
pub(crate) fn req_u64(value: &JsonValue, key: &str) -> Result<u64, String> {
    let field = value
        .lookup(key)
        .ok_or_else(|| format!("missing field {key}"))?;
    let integer = field
        .as_integer()
        .ok_or_else(|| format!("field {key} must be an integer"))?;
    u64::try_from(integer).map_err(|_| format!("field {key} is out of range for u64"))
}

/// 可选非负整数字段。
pub(crate) fn opt_u64(value: &JsonValue, key: &str) -> Result<Option<u64>, String> {
    match value.lookup(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(field) => {
            let integer = field
                .as_integer()
                .ok_or_else(|| format!("field {key} must be an integer when present"))?;
            let parsed = u64::try_from(integer)
                .map_err(|_| format!("field {key} is out of range for u64"))?;
            Ok(Some(parsed))
        }
    }
}

/// 可选布尔字段；字段缺失 / null 返回 None。
pub(crate) fn opt_bool(value: &JsonValue, key: &str) -> Result<Option<bool>, String> {
    match value.lookup(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(field) => field
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("field {key} must be a boolean when present")),
    }
}

/// 必填数组字段。
pub(crate) fn req_array<'a>(value: &'a JsonValue, key: &str) -> Result<&'a Vec<JsonValue>, String> {
    value
        .lookup(key)
        .ok_or_else(|| format!("missing field {key}"))?
        .as_array()
        .ok_or_else(|| format!("field {key} must be an array"))
}

/// 判断 JSON 对象是否为 object。
pub(crate) fn require_object(value: &JsonValue, what: &str) -> Result<(), String> {
    if value.is_object() {
        Ok(())
    } else {
        Err(format!("{what} must be a JSON object"))
    }
}
