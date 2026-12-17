//! 内部 JSON 构造小工具（crate 私有）。

use kitx_standard::json::{JsonValue, Number};

pub(crate) fn object(fields: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

pub(crate) fn string(value: impl Into<String>) -> JsonValue {
    JsonValue::String(value.into())
}

pub(crate) fn uint(value: u32) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}
