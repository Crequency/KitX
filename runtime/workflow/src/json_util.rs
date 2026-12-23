//! 内部 JSON 构造与读取助手。
//!
//! 与 runtime/kernel 的做法一致：对外的 JSON 一律是 kitx_standard::json::JsonValue，
//! 不另起第二套对象模型；对象保持插入顺序，便于稳定输出与快照比对。

use kitx_standard::json::{JsonValue, Number};

use crate::error::IrError;

pub(crate) fn num_u64(n: u64) -> JsonValue {
    JsonValue::Number(Number::new(n.to_string()))
}

pub(crate) fn num_u32(n: u32) -> JsonValue {
    num_u64(n as u64)
}

pub(crate) fn num_i64(n: i64) -> JsonValue {
    JsonValue::Number(Number::new(n.to_string()))
}

/// 小型对象构造器，保持字段插入顺序，便于输出稳定。
pub(crate) struct Obj {
    pairs: Vec<(String, JsonValue)>,
}

impl Obj {
    pub(crate) fn new() -> Self {
        Obj { pairs: Vec::new() }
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

    pub(crate) fn bool(mut self, key: &str, value: bool) -> Self {
        self.pairs.push((key.to_string(), JsonValue::Bool(value)));
        self
    }

    pub(crate) fn u64(mut self, key: &str, value: u64) -> Self {
        self.pairs.push((key.to_string(), num_u64(value)));
        self
    }

    pub(crate) fn u32(mut self, key: &str, value: u32) -> Self {
        self.pairs.push((key.to_string(), num_u32(value)));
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

pub(crate) fn string_array(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().map(|s| JsonValue::String(s.clone())).collect())
}

pub(crate) fn json_array(items: Vec<JsonValue>) -> JsonValue {
    JsonValue::Array(items)
}

/// 紧凑 JSON 文本（保持插入顺序）。
pub(crate) fn to_text(value: &JsonValue) -> String {
    let mut out = String::new();
    kitx_standard::json::write_json(value, &mut out);
    out
}

pub(crate) fn get_str(value: &JsonValue, key: &str) -> Option<String> {
    value
        .lookup(key)
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
}

pub(crate) fn get_bool(value: &JsonValue, key: &str) -> Option<bool> {
    value.lookup(key).and_then(|x| x.as_bool())
}

pub(crate) fn get_u64(value: &JsonValue, key: &str) -> Option<u64> {
    value
        .lookup(key)
        .and_then(|x| x.as_integer())
        .and_then(|n| {
            if n >= 0 && n <= u64::MAX as i128 {
                Some(n as u64)
            } else {
                None
            }
        })
}

pub(crate) fn get_str_array(value: &JsonValue, key: &str) -> Vec<String> {
    match value.lookup(key).and_then(|x| x.as_array()) {
        Some(items) => items
            .iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect(),
        None => Vec::new(),
    }
}

pub(crate) fn expect_object<'a>(
    value: &'a JsonValue,
    what: &str,
) -> Result<&'a [(String, JsonValue)], IrError> {
    match value.as_object() {
        Some(pairs) => Ok(pairs.as_slice()),
        None => Err(IrError::new(
            "ir.type_mismatch",
            format!("{} must be an object", what),
        )),
    }
}

pub(crate) fn expect_array<'a>(
    value: &'a JsonValue,
    what: &str,
) -> Result<&'a Vec<JsonValue>, IrError> {
    match value.as_array() {
        Some(items) => Ok(items),
        None => Err(IrError::new(
            "ir.type_mismatch",
            format!("{} must be an array", what),
        )),
    }
}

pub(crate) fn req_str(value: &JsonValue, key: &str, what: &str) -> Result<String, IrError> {
    get_str(value, key)
        .ok_or_else(|| crate::error::missing(format!("{} requires a string field {}", what, key)))
}

pub(crate) fn req_u64(value: &JsonValue, key: &str, what: &str) -> Result<u64, IrError> {
    get_u64(value, key).ok_or_else(|| {
        crate::error::type_mismatch(format!(
            "{} requires a non-negative integer field {}",
            what, key
        ))
    })
}

pub(crate) fn req_object<'a>(
    value: &'a JsonValue,
    key: &str,
    what: &str,
) -> Result<&'a JsonValue, IrError> {
    match value.lookup(key) {
        Some(v) if v.as_object().is_some() => Ok(v),
        Some(_) => Err(crate::error::type_mismatch(format!(
            "{}.{} must be an object",
            what, key
        ))),
        None => Err(crate::error::missing(format!(
            "{} requires field {}",
            what, key
        ))),
    }
}

pub(crate) fn req_array<'a>(
    value: &'a JsonValue,
    key: &str,
    what: &str,
) -> Result<&'a Vec<JsonValue>, IrError> {
    match value.lookup(key) {
        Some(v) if v.as_array().is_some() => expect_array(v, &format!("{}.{}", what, key)),
        Some(_) => Err(crate::error::type_mismatch(format!(
            "{}.{} must be an array",
            what, key
        ))),
        None => Err(crate::error::missing(format!(
            "{} requires field {}",
            what, key
        ))),
    }
}
