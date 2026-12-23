//! 把 M2 Node 的 `InvocationResult` wire JSON 归一成 ABI v1 完成载荷。
//!
//! - `status == "succeeded"` → `ok=1` + 仅 `output`（能力响应对象本身）；
//! - 其它终态（failed/cancelled/timed_out/unknown）→ `ok=0` + `{code,message}`（取 `error.code/error.message`）。
//!
//! 契约层错误码直接透传 Node 的 M1 `error.code`（M0 七码是 11 个契约层 wire 码的子集）；
//! 不把 `layer`/`retryable`/`details` 放进 FFI payload（Dart 侧只看到 code/message）。

use kitx_standard::json::{to_json_string, JsonValue};

/// 一次完成回调要交给 C ABI 的内容。payload 是 UTF-8 JSON 字节。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub ok: i32,
    pub payload: Vec<u8>,
}

/// `ok=1`：能力响应对象（**只有** response 字段）。
pub fn success(output: &JsonValue) -> Completion {
    Completion {
        ok: 1,
        payload: to_json_string(output).into_bytes(),
    }
}

/// `ok=0`：`{code,message}`。
pub fn failure(code: &str, message: &str) -> Completion {
    let object = JsonValue::Object(vec![
        ("code".to_string(), JsonValue::String(code.to_string())),
        (
            "message".to_string(),
            JsonValue::String(message.to_string()),
        ),
    ]);
    Completion {
        ok: 0,
        payload: to_json_string(&object).into_bytes(),
    }
}

/// 把 Node 的结果帧（`InvocationResult::to_wire_json()`）变成完成载荷。
pub fn completion_from_result_frame(frame: &JsonValue) -> Completion {
    let status = frame
        .lookup("status")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    if status == "succeeded" {
        match frame.lookup("output") {
            Some(output) if output.as_object().is_some() => return success(output),
            _ => {
                return failure("internal", "invocation result is missing the object output");
            }
        }
    }
    if let Some(error) = frame.lookup("error") {
        let code = error
            .lookup("code")
            .and_then(JsonValue::as_str)
            .unwrap_or("internal");
        let message = error
            .lookup("message")
            .and_then(JsonValue::as_str)
            .unwrap_or("invocation failed without a message");
        return failure(code, message);
    }
    failure("internal", "invocation result is missing the error object")
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_standard::json::parse_json;

    #[test]
    fn succeeded_output_is_copied_verbatim_without_envelope_fields() {
        let frame = parse_json(r#"{"protocol":1,"id":"1","status":"succeeded","output":{"message":"Hello, Dynesshely!"},"binding":{}}"#).expect("valid json");
        let completion = completion_from_result_frame(&frame);
        assert_eq!(completion.ok, 1);
        assert_eq!(
            std::str::from_utf8(&completion.payload).expect("utf8"),
            r#"{"message":"Hello, Dynesshely!"}"#
        );
    }

    #[test]
    fn failed_error_is_normalised_to_code_and_message_only() {
        let frame = parse_json(r#"{"status":"failed","error":{"code":"invalid_argument","layer":"contract","retryable":false,"message":"missing required parameter: name","details":{"x":1}}}"#).expect("valid json");
        let completion = completion_from_result_frame(&frame);
        assert_eq!(completion.ok, 0);
        let text = std::str::from_utf8(&completion.payload).expect("utf8");
        assert_eq!(
            text,
            r#"{"code":"invalid_argument","message":"missing required parameter: name"}"#
        );
    }

    #[test]
    fn cancelled_and_timed_out_keep_their_contract_code() {
        for code in ["cancelled", "timed_out", "permission.denied"] {
            let frame = JsonValue::Object(vec![
                (
                    "status".to_string(),
                    JsonValue::String("failed".to_string()),
                ),
                (
                    "error".to_string(),
                    JsonValue::Object(vec![
                        ("code".to_string(), JsonValue::String(code.to_string())),
                        ("message".to_string(), JsonValue::String("x".to_string())),
                    ]),
                ),
            ]);
            let completion = completion_from_result_frame(&frame);
            assert_eq!(completion.ok, 0);
            assert!(std::str::from_utf8(&completion.payload)
                .expect("utf8")
                .contains(code));
        }
    }

    #[test]
    fn malformed_success_is_internal_not_a_fake_success() {
        let frame = parse_json(r#"{"status":"succeeded"}"#).expect("valid json");
        let completion = completion_from_result_frame(&frame);
        assert_eq!(completion.ok, 0);
        assert!(std::str::from_utf8(&completion.payload)
            .expect("utf8")
            .contains("internal"));
    }
}
