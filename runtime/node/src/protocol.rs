//! M0 NDJSON 协议（桌面宿主用）。
//!
//! stdio 上每行一个 JSON 对象；stdout 只出现协议帧，日志与调用记录走 stderr。
//! 传输层错误（Node 未启动/管道断开/协议不合法）不属于 7 个契约错误码，
//! 这里使用 `protocol_error` / `node_not_ready` 两个独立标识。

use std::fmt;

use kitx_kernel::{parse_target, InvocationOutcome, JsonValue, PROTOCOL_VERSION};

#[derive(Debug)]
pub struct ProtocolError {
    message: String,
}

impl ProtocolError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ProtocolError {}

#[derive(Clone, Debug, PartialEq)]
pub enum CancelTarget {
    /// Node 分配的 `call-NNNN`。
    InvocationId(String),
    /// 桌面请求 id（invoke 帧的 `id`）。
    RequestId(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ProtocolMethod {
    Invoke {
        capability: String,
        major: u32,
        input: JsonValue,
    },
    Cancel {
        target: CancelTarget,
    },
    Ping,
    Shutdown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProtocolRequest {
    pub id: String,
    pub method: ProtocolMethod,
}

pub fn parse_request(line: &str) -> Result<ProtocolRequest, ProtocolError> {
    let value =
        kitx_kernel::parse_json(line).map_err(|error| ProtocolError::new(error.to_string()))?;
    let object = value
        .as_object()
        .ok_or_else(|| ProtocolError::new("协议帧必须是 JSON 对象"))?;
    let id = object
        .iter()
        .find(|(key, _)| key == "id")
        .and_then(|(_, value)| value.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| ProtocolError::new("协议帧缺少非空字符串字段 id"))?;
    let method = object
        .iter()
        .find(|(key, _)| key == "method")
        .and_then(|(_, value)| value.as_str())
        .ok_or_else(|| ProtocolError::new("协议帧缺少字符串字段 method"))?;
    let params = object
        .iter()
        .find(|(key, _)| key == "params")
        .map(|(_, value)| value);

    let method = match method {
        "invoke" => {
            let params = params
                .and_then(|value| value.as_object())
                .ok_or_else(|| ProtocolError::new("invoke 缺少对象字段 params"))?;
            let capability = params
                .iter()
                .find(|(key, _)| key == "capability")
                .and_then(|(_, value)| value.as_str())
                .ok_or_else(|| ProtocolError::new("invoke.params 缺少字符串字段 capability"))?;
            let major_field = match params.iter().find(|(key, _)| key == "major") {
                None => None,
                Some((_, JsonValue::Integer(value)))
                    if *value >= 0 && *value <= u32::MAX as i64 =>
                {
                    Some(*value as u32)
                }
                Some(_) => {
                    return Err(ProtocolError::new(
                        "invoke.params.major 必须是 u32 范围内的整数",
                    ));
                }
            };
            let (capability, major) = match major_field {
                Some(major) => {
                    if capability.contains('@') {
                        return Err(ProtocolError::new(
                            "capability 内嵌 @major 与独立 major 不能同时出现",
                        ));
                    }
                    (capability.to_string(), major)
                }
                None => parse_target(capability)
                    .map_err(|error| ProtocolError::new(error.to_string()))?,
            };
            let has_input = params.iter().any(|(key, _)| key == "input");
            let has_params = params.iter().any(|(key, _)| key == "params");
            if has_input && has_params {
                return Err(ProtocolError::new(
                    "invoke.params 的 input 与 params 只能给一个",
                ));
            }
            let input = params
                .iter()
                .find(|(key, _)| key == "input" || key == "params")
                .map(|(_, value)| value.clone())
                .unwrap_or_else(JsonValue::object);
            if input.as_object().is_none() {
                return Err(ProtocolError::new("invoke.params.input/params 必须是对象"));
            }
            ProtocolMethod::Invoke {
                capability,
                major,
                input,
            }
        }
        "cancel" => {
            let params = params
                .and_then(|value| value.as_object())
                .ok_or_else(|| ProtocolError::new("cancel 缺少对象字段 params"))?;
            let invocation_id = params
                .iter()
                .find(|(key, _)| key == "invocationId" || key == "invocation_id")
                .and_then(|(_, value)| value.as_str())
                .filter(|value| !value.is_empty());
            let request_id = params
                .iter()
                .find(|(key, _)| key == "requestId" || key == "request_id" || key == "id")
                .and_then(|(_, value)| value.as_str())
                .filter(|value| !value.is_empty());
            let target = match (invocation_id, request_id) {
                (Some(_), Some(_)) => {
                    return Err(ProtocolError::new(
                        "cancel.params 的 invocationId 与 requestId 只能给一个",
                    ));
                }
                (Some(invocation_id), None) => {
                    CancelTarget::InvocationId(invocation_id.to_string())
                }
                (None, Some(request_id)) => CancelTarget::RequestId(request_id.to_string()),
                (None, None) => {
                    return Err(ProtocolError::new(
                        "cancel.params 需要非空字符串 invocationId 或 requestId",
                    ));
                }
            };
            ProtocolMethod::Cancel { target }
        }
        "ping" => ProtocolMethod::Ping,
        "shutdown" => ProtocolMethod::Shutdown,
        other => {
            return Err(ProtocolError::new(format!("未知 method：{other}")));
        }
    };

    Ok(ProtocolRequest { id, method })
}

pub fn ready_frame(node: &crate::Node) -> JsonValue {
    JsonValue::object()
        .with("event", JsonValue::String("ready".to_string()))
        .with("protocol", JsonValue::Integer(PROTOCOL_VERSION as i64))
        .with(
            "nodeVersion",
            JsonValue::String(node.node_version().to_string()),
        )
        .with(
            "instanceId",
            JsonValue::String(node.instance_id().to_string()),
        )
        .with(
            "capabilities",
            JsonValue::Integer(node.catalogue().len() as i64),
        )
}

pub fn ok_frame(request_id: &str, result: JsonValue) -> JsonValue {
    JsonValue::object()
        .with("id", JsonValue::String(request_id.to_string()))
        .with("ok", JsonValue::Bool(true))
        .with("result", result)
}

pub fn error_frame(request_id: &str, code: &str, message: &str) -> JsonValue {
    JsonValue::object()
        .with("id", JsonValue::String(request_id.to_string()))
        .with("ok", JsonValue::Bool(false))
        .with(
            "error",
            JsonValue::object()
                .with("code", JsonValue::String(code.to_string()))
                .with("message", JsonValue::String(message.to_string()))
                .with("retryable", JsonValue::Bool(false)),
        )
}

pub fn outcome_frame(request_id: &str, outcome: &InvocationOutcome) -> JsonValue {
    let mut frame = JsonValue::object()
        .with("id", JsonValue::String(request_id.to_string()))
        .with(
            "invocationId",
            JsonValue::String(outcome.invocation_id().to_string()),
        );
    match outcome.result() {
        Ok(body) => {
            frame = frame
                .with("ok", JsonValue::Bool(true))
                .with("result", body.clone());
        }
        Err(error) => {
            frame = frame.with("ok", JsonValue::Bool(false)).with(
                "error",
                JsonValue::object()
                    .with("code", JsonValue::String(error.code().as_str().to_string()))
                    .with("message", JsonValue::String(error.message().to_string()))
                    .with("retryable", JsonValue::Bool(false)),
            );
        }
    }
    frame
}
