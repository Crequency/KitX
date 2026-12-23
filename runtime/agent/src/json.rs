//! 本 crate 内部的 JSON 构造与摘要小工具（不引入第三方 crate）。

use kitx_standard::json::{to_json_string, JsonValue, Number};
use kitx_standard::kcj::document_digest;
use kitx_standard::sha256::sha256_hex;

pub(crate) fn number_u64(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

/// 有序对象构建器；调用顺序即序列化顺序（便于记录可读）。
pub(crate) struct Obj(Vec<(String, JsonValue)>);

impl Obj {
    pub(crate) fn new() -> Self {
        Self(Vec::new())
    }

    pub(crate) fn str(mut self, key: &str, value: impl Into<String>) -> Self {
        self.0
            .push((key.to_string(), JsonValue::String(value.into())));
        self
    }

    pub(crate) fn u64(mut self, key: &str, value: u64) -> Self {
        self.0.push((key.to_string(), number_u64(value)));
        self
    }

    pub(crate) fn bool(mut self, key: &str, value: bool) -> Self {
        self.0.push((key.to_string(), JsonValue::Bool(value)));
        self
    }

    pub(crate) fn value(mut self, key: &str, value: JsonValue) -> Self {
        self.0.push((key.to_string(), value));
        self
    }

    pub(crate) fn opt_str(mut self, key: &str, value: Option<String>) -> Self {
        if let Some(value) = value {
            self = self.str(key, value);
        }
        self
    }

    pub(crate) fn opt_value(mut self, key: &str, value: Option<JsonValue>) -> Self {
        if let Some(value) = value {
            self = self.value(key, value);
        }
        self
    }

    pub(crate) fn build(self) -> JsonValue {
        JsonValue::Object(self.0)
    }
}

pub(crate) fn strings(values: &[String]) -> JsonValue {
    JsonValue::Array(
        values
            .iter()
            .map(|v| JsonValue::String(v.clone()))
            .collect(),
    )
}

/// 对象摘要（KCJ）；非规范 JSON（如含非法浮点）时退回逐字节 SHA-256，仍返回 `sha256:` 形状。
pub(crate) fn digest(value: &JsonValue) -> String {
    match document_digest(value) {
        Ok(digest) => digest,
        Err(_) => format!("sha256:{}", sha256_hex(to_json_string(value).as_bytes())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_keep_insertion_order_and_optional_fields() {
        let value = Obj::new()
            .str("kind", "demo")
            .u64("count", 2)
            .bool("ok", true)
            .opt_str("missing", None)
            .build();
        assert_eq!(value.lookup("kind").and_then(|v| v.as_str()), Some("demo"));
        assert_eq!(value.lookup("count").and_then(|v| v.as_integer()), Some(2));
        assert!(value.lookup("missing").is_none());
    }

    #[test]
    fn digests_have_the_standard_shape() {
        let value = Obj::new().str("a", "b").build();
        assert!(digest(&value).starts_with("sha256:"));
        assert_eq!(digest(&value).len(), "sha256:".len() + 64);
    }
}
