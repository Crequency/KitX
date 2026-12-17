//! 内部 JSON 构造助手（仅本 crate 使用）。所有对外的 JSON 类型都是
//! `kitx_standard::json::JsonValue`，不另起第二套。

use kitx_standard::json::{JsonValue, Number};

pub(crate) fn number_u64(n: u64) -> JsonValue {
    JsonValue::Number(Number::new(n.to_string()))
}

/// 小型对象构造器，保持字段插入顺序，便于输出稳定。
pub(crate) struct Obj {
    pairs: Vec<(String, JsonValue)>,
}

impl Obj {
    pub(crate) fn new() -> Self {
        Self { pairs: Vec::new() }
    }

    pub(crate) fn str(mut self, key: &str, value: impl Into<String>) -> Self {
        self.pairs
            .push((key.to_string(), JsonValue::String(value.into())));
        self
    }

    pub(crate) fn opt_str(self, key: &str, value: Option<String>) -> Self {
        match value {
            Some(v) => self.str(key, v),
            None => self,
        }
    }

    pub(crate) fn u64(mut self, key: &str, value: u64) -> Self {
        self.pairs.push((key.to_string(), number_u64(value)));
        self
    }

    pub(crate) fn bool(mut self, key: &str, value: bool) -> Self {
        self.pairs.push((key.to_string(), JsonValue::Bool(value)));
        self
    }

    pub(crate) fn value(mut self, key: &str, value: JsonValue) -> Self {
        self.pairs.push((key.to_string(), value));
        self
    }

    pub(crate) fn opt_value(self, key: &str, value: Option<JsonValue>) -> Self {
        match value {
            Some(v) => self.value(key, v),
            None => self,
        }
    }

    pub(crate) fn build(self) -> JsonValue {
        JsonValue::Object(self.pairs)
    }
}

/// 向 `details` 对象追加一个键（`details` 缺省时新建对象）。
pub(crate) fn merge_details(details: Option<JsonValue>, key: &str, value: JsonValue) -> JsonValue {
    let mut pairs = match details {
        Some(JsonValue::Object(pairs)) => pairs,
        _ => Vec::new(),
    };
    pairs.push((key.to_string(), value));
    JsonValue::Object(pairs)
}

pub(crate) fn string_array(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().map(|s| JsonValue::String(s.clone())).collect())
}
