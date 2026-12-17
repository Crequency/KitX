//! 调用请求、结果与对外信封。

use crate::error::InvocationError;
use crate::json::JsonValue;

#[derive(Clone, Debug, PartialEq)]
pub struct InvocationRequest {
    pub id: String,
    pub capability: String,
    pub major: u32,
    pub input: JsonValue,
}

impl InvocationRequest {
    pub fn new(
        id: impl Into<String>,
        capability: impl Into<String>,
        major: u32,
        input: JsonValue,
    ) -> Self {
        Self {
            id: id.into(),
            capability: capability.into(),
            major,
            input,
        }
    }

    pub fn target(&self) -> String {
        format_target(&self.capability, self.major)
    }
}

/// 解析 `capability@major`。省略 `@major` 时按 M0 约定默认为 1。
pub fn parse_target(target: &str) -> Result<(String, u32), InvocationError> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(InvocationError::invalid_argument("能力标识为空"));
    }
    let (capability, major_text) = match trimmed.rsplit_once('@') {
        Some((capability, major)) => (capability, Some(major)),
        None => (trimmed, None),
    };
    if capability.is_empty() {
        return Err(InvocationError::invalid_argument(format!(
            "能力标识缺少名称：{trimmed}"
        )));
    }
    let major = match major_text {
        None => 1,
        Some(text) => match text.parse::<u32>() {
            Ok(major) => major,
            Err(_) => {
                return Err(InvocationError::invalid_argument(format!(
                    "能力主版本不是非负整数：@{text}"
                )));
            }
        },
    };
    Ok((capability.to_string(), major))
}

pub fn format_target(capability: &str, major: u32) -> String {
    format!("{capability}@{major}")
}

#[derive(Clone, Debug, PartialEq)]
pub struct InvocationOutcome {
    invocation_id: String,
    capability: String,
    major: u32,
    result: Result<JsonValue, InvocationError>,
}

impl InvocationOutcome {
    pub fn ok(
        invocation_id: impl Into<String>,
        capability: impl Into<String>,
        major: u32,
        body: JsonValue,
    ) -> Self {
        Self {
            invocation_id: invocation_id.into(),
            capability: capability.into(),
            major,
            result: Ok(body),
        }
    }

    pub fn failed(
        invocation_id: impl Into<String>,
        capability: impl Into<String>,
        major: u32,
        error: InvocationError,
    ) -> Self {
        Self {
            invocation_id: invocation_id.into(),
            capability: capability.into(),
            major,
            result: Err(error),
        }
    }

    pub fn invocation_id(&self) -> &str {
        &self.invocation_id
    }

    pub fn capability(&self) -> &str {
        &self.capability
    }

    pub fn major(&self) -> u32 {
        self.major
    }

    pub fn target(&self) -> String {
        format_target(&self.capability, self.major)
    }

    pub fn result(&self) -> Result<&JsonValue, &InvocationError> {
        self.result.as_ref()
    }

    pub fn is_ok(&self) -> bool {
        self.result.is_ok()
    }

    pub fn body(&self) -> Option<&JsonValue> {
        self.result.as_ref().ok()
    }

    pub fn error(&self) -> Option<&InvocationError> {
        self.result.as_ref().err()
    }

    pub fn exit_code(&self) -> i32 {
        match &self.result {
            Ok(_) => 0,
            Err(error) => error.exit_code(),
        }
    }

    /// M0 `--json` 信封：与 hello-kitx 的约定保持一致。
    ///
    /// 成功：`{"id":"call-0001","status":"ok",<响应对象字段...>}`；
    /// 失败：`{"id":"call-0001","status":"error","code":"...","message":"..."}`。
    pub fn to_json(&self) -> JsonValue {
        let mut envelope =
            JsonValue::object().with("id", JsonValue::String(self.invocation_id.clone()));
        match &self.result {
            Ok(body) => {
                envelope = envelope.with("status", JsonValue::String("ok".to_string()));
                match body {
                    JsonValue::Object(entries) => {
                        if let JsonValue::Object(slots) = &mut envelope {
                            slots.extend(entries.iter().cloned());
                        }
                    }
                    other => {
                        envelope = envelope.with("result", other.clone());
                    }
                }
            }
            Err(error) => {
                envelope = envelope
                    .with("status", JsonValue::String("error".to_string()))
                    .with("code", JsonValue::String(error.code().as_str().to_string()))
                    .with("message", JsonValue::String(error.message().to_string()));
            }
        }
        envelope
    }
}
