//! 本地 IPC 帧的构造与解析辅助（协议 1，NDJSON 每行一个对象）。
//!
//! 帧格式见 `runtime/node/PROTOCOL.md`；调用的结果信封与错误对象分别由
//! `standard/spec/06-invocation.md` 与 `standard/spec/07-error-model.md` 定义。
//! 这里只用 `kitx_standard::json::JsonValue`，不引入第二套 JSON 类型。

use kitx_standard::json::{JsonValue, Number};

/// 本地 stdio 传输实现的协议版本（spec/10 §4）。
pub const PROTOCOL_VERSION: u64 = 1;
/// 标准版本（`standard/VERSION.json` 的 `version`）。
pub const STANDARD_VERSION: &str = "1.0.0-draft.1";
/// 单帧上限：4 MiB（不含行结束符；spec/07 `protocol.frame_too_large`）。
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// 请求 `id` 的长度上限（spec/06 §3）。
pub const MAX_REQUEST_ID_CHARS: usize = 128;

pub fn string(value: &str) -> JsonValue {
    JsonValue::String(value.to_string())
}

pub fn number(value: i64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

pub fn boolean(value: bool) -> JsonValue {
    JsonValue::Bool(value)
}

/// 构造对象（保持给定顺序）。
pub fn object(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

/// spec/07 的错误对象；`WireError` 只做「码 → layer/retryable」的查表与序列化。
#[derive(Clone, Debug, PartialEq)]
pub struct WireError {
    pub code: String,
    pub layer: String,
    pub retryable: bool,
    pub message: String,
    pub details: Option<JsonValue>,
}

impl WireError {
    pub fn new(
        code: impl Into<String>,
        layer: impl Into<String>,
        retryable: bool,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            layer: layer.into(),
            retryable,
            message: message.into(),
            details: None,
        }
    }

    /// 按 spec/07 的码表填 `layer`/`retryable`（未知码退回 protocol 层，不伪造成功）。
    pub fn from_code(code: &str, message: impl Into<String>) -> Self {
        match kitx_standard::error::lookup_code(code) {
            Some(info) => Self::new(code, info.layer, info.retryable, message),
            None => Self::new(code, "protocol", false, message),
        }
    }

    pub fn protocol(code: &str, message: impl Into<String>) -> Self {
        Self::from_code(code, message)
    }

    pub fn lifecycle(code: &str, message: impl Into<String>) -> Self {
        Self::from_code(code, message)
    }

    pub fn with_details(mut self, details: JsonValue) -> Self {
        self.details = Some(details);
        self
    }

    pub fn to_json(&self) -> JsonValue {
        let mut pairs: Vec<(&str, JsonValue)> = vec![
            ("code", string(&self.code)),
            ("layer", string(&self.layer)),
            ("retryable", boolean(self.retryable)),
            ("message", string(&self.message)),
        ];
        if let Some(details) = &self.details {
            pairs.push(("details", details.clone()));
        }
        object(pairs)
    }
}

/// `ready`：Node 启动、进入 ready 后向 stdout 写的第一帧。
pub fn ready_frame(
    node_version: &str,
    instance_id: &str,
    capability_count: usize,
    principal: Option<&JsonValue>,
    grant_count: Option<usize>,
    isolated_test_identity: bool,
) -> JsonValue {
    let mut pairs: Vec<(&str, JsonValue)> = vec![
        ("protocol", number(PROTOCOL_VERSION as i64)),
        ("event", string("ready")),
        ("standardVersion", string(STANDARD_VERSION)),
        ("nodeVersion", string(node_version)),
        ("instanceId", string(instance_id)),
        ("capabilities", number(capability_count as i64)),
    ];
    if let Some(principal) = principal {
        pairs.push(("principal", principal.clone()));
    }
    if let Some(grants) = grant_count {
        pairs.push(("grants", number(grants as i64)));
    }
    pairs.push(("isolatedTestIdentity", boolean(isolated_test_identity)));
    object(pairs)
}

/// 协议/生命周期错误帧：`{protocol:1, id?, error}`。
pub fn error_frame(request_id: Option<&str>, error: &WireError) -> JsonValue {
    let mut pairs: Vec<(&str, JsonValue)> = vec![("protocol", number(PROTOCOL_VERSION as i64))];
    if let Some(id) = request_id {
        pairs.push(("id", string(id)));
    }
    pairs.push(("error", error.to_json()));
    object(pairs)
}

/// 非 invoke 方法的成功回包：`{protocol:1, id, result}`。
pub fn control_result(request_id: &str, result: JsonValue) -> JsonValue {
    object(vec![
        ("protocol", number(PROTOCOL_VERSION as i64)),
        ("id", string(request_id)),
        ("result", result),
    ])
}

/// 把一个 JSON 值序列化为单行（不写换行）。
pub fn to_line(value: &JsonValue) -> String {
    kitx_standard::json::to_json_string(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_object_has_required_fields() {
        let error = WireError::protocol("protocol.error", "bad frame");
        let json = error.to_json();
        assert_eq!(
            json.lookup("code").and_then(JsonValue::as_str),
            Some("protocol.error")
        );
        assert_eq!(
            json.lookup("layer").and_then(JsonValue::as_str),
            Some("protocol")
        );
        assert_eq!(
            json.lookup("retryable").and_then(JsonValue::as_bool),
            Some(false)
        );
    }

    #[test]
    fn frame_helpers_include_protocol() {
        let json = control_result("q-1", object(vec![("ok", boolean(true))]));
        assert_eq!(
            json.lookup("protocol").and_then(JsonValue::as_integer),
            Some(1)
        );
        let err = error_frame(None, &WireError::protocol("protocol.error", "bad"));
        assert!(err.lookup("id").is_none());
    }
}
