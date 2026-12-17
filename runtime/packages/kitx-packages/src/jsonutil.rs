//! 构造 kitx_standard::json::JsonValue 的小工具（sdk 只提供值类型，没有 builder）。

use kitx_standard::json::{JsonValue, Number};

pub fn object(fields: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

pub fn string(value: impl Into<String>) -> JsonValue {
    JsonValue::String(value.into())
}

pub fn integer(value: i64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

pub fn bool_value(value: bool) -> JsonValue {
    JsonValue::Bool(value)
}

pub fn string_array(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}
