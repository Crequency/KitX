//! hello-kitx 实验契约（M0 C）。
//!
//! 这里的类型与错误码是**临时**的：M1 用正式类型系统、IDL 与绑定生成替换，
//! M2 用 Kernel 的能力目录、Invocation 执行与结构化错误替换。
//!
//! 实现只依赖标准库：无第三方依赖，便于在无网络环境用原生 Cargo 命令复现，
//! 也让「换成正式 IDL」这件事只发生在这一个 crate 里。
//!
//! 实验契约：`{ name: String } -> { message: String }`，能力 `kitx.example.greet@1`。

#![forbid(unsafe_code)]

pub mod control;
pub mod host;
pub mod wire;

use std::fmt;

pub use control::{ControlSignal, WorkControl};
pub use host::{Call, CapabilityDescriptor, Host, Provider, ProviderDescriptor};
pub use wire::ParseError;

/// 实验契约的能力标识（不含主版本）。
pub const GREET_CAPABILITY: &str = "kitx.example.greet";

/// 实验契约主版本。`@1` 只表示契约主版本，与构建版本无关。
pub const GREET_MAJOR: u32 = 1;

/// 仅用于取消/释放验证的可控长时样例能力，不属于 greet 契约。
pub const GREET_SLOW_CAPABILITY: &str = "kitx.example.greet.slow";

/// 仅用于错误路径的强制失败样例能力，不属于 greet 契约。
pub const GREET_FAIL_CAPABILITY: &str = "kitx.example.greet.fail";

/// 一次调用的结果载荷：`Params` 成功值或结构化错误。
pub type InvokeResult = Result<Params, InvocationError>;

/// 扁平参数值。
///
/// M0 只支持标量：嵌套对象与数组留给 M1 的正式 IDL。
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    String(String),
    Integer(i64),
    Bool(bool),
    Null,
}

impl Value {
    /// 用于错误信息里的类型名，避免把类型细节泄露成 Rust 调试输出。
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::String(_) => "string",
            Value::Integer(_) => "integer",
            Value::Bool(_) => "boolean",
            Value::Null => "null",
        }
    }
}

/// 有序的扁平参数表。
///
/// 使用 `Vec` 而不是哈希表：输出顺序稳定，便于测试与调用记录比对。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Params {
    entries: Vec<(String, Value)>,
}

impl Params {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_str(mut self, key: &str, value: impl Into<String>) -> Self {
        self.push(key, Value::String(value.into()));
        self
    }

    pub fn with_int(mut self, key: &str, value: i64) -> Self {
        self.push(key, Value::Integer(value));
        self
    }

    pub fn push(&mut self, key: &str, value: Value) {
        self.entries.push((key.to_string(), value));
    }

    pub fn entries(&self) -> &[(String, Value)] {
        &self.entries
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(name, _)| name.as_str())
    }

    /// 读取必填字符串参数；缺失或类型不符都映射为 `invalid_argument`。
    pub fn require_string(&self, key: &str) -> Result<&str, InvocationError> {
        match self.get(key) {
            None => Err(InvocationError::invalid_argument(format!(
                "missing required parameter: {key}"
            ))),
            Some(Value::String(value)) => Ok(value.as_str()),
            Some(other) => Err(InvocationError::invalid_argument(format!(
                "parameter {key} must be a string, got {}",
                other.type_name()
            ))),
        }
    }

    /// 读取可选字符串参数；缺失返回 `Ok(None)`，类型不符仍报错。
    pub fn optional_string(&self, key: &str) -> Result<Option<&str>, InvocationError> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.as_str())),
            Some(other) => Err(InvocationError::invalid_argument(format!(
                "parameter {key} must be a string, got {}",
                other.type_name()
            ))),
        }
    }

    /// 扁平 JSON 载荷（M0 临时传输表示）。
    pub fn to_wire(&self) -> String {
        let mut out = String::from("{");
        for (index, (key, value)) in self.entries.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            wire::push_quoted(&mut out, key);
            out.push(':');
            match value {
                Value::String(text) => wire::push_quoted(&mut out, text),
                Value::Integer(number) => out.push_str(&number.to_string()),
                Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
                Value::Null => out.push_str("null"),
            }
        }
        out.push('}');
        out
    }

    /// 解析扁平 JSON 载荷。
    pub fn from_wire(input: &str) -> Result<Params, ParseError> {
        wire::parse_flat_object(input)
    }
}

/// 结构化错误码。
///
/// 这里的取值是 M0 约定的稳定字符串；M1 的正式错误模型替换它之前，
/// CLI、测试与 CI 都按这些字符串断言。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    /// 请求参数缺失、类型不符或取值非法。
    InvalidArgument,
    /// 宿主里没有该能力（含「样例 Provider 已被移除」）。
    CapabilityUnavailable,
    /// 能力存在，但不支持请求的契约主版本。
    VersionNotSupported,
    /// 能力执行阶段失败。
    ExecutionFailed,
    /// 调用被取消。
    Cancelled,
    /// 调用超过调用方给定的截止时间。
    ///
    /// **M0 保留码：示例里没有产生方**。M2 由 Kernel 的调用截止时间产生；
    /// 客户端在自身等待超时时可用同一字符串上报，但必须标注来源，不得冒充宿主错误。
    TimedOut,
    /// 宿主自身问题（序列化、线程 panic 等）。
    Internal,
}

impl ErrorCode {
    /// 稳定字符串，出现在错误载荷与退出码映射中。
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidArgument => "invalid_argument",
            ErrorCode::CapabilityUnavailable => "capability_unavailable",
            ErrorCode::VersionNotSupported => "version_not_supported",
            ErrorCode::ExecutionFailed => "execution_failed",
            ErrorCode::Cancelled => "cancelled",
            ErrorCode::TimedOut => "timed_out",
            ErrorCode::Internal => "internal",
        }
    }

    /// 与 `as_str` 对应的进程退出码。
    ///
    /// 0 表示成功，其余值区分失败原因，便于 CI 与脚本判定而不必解析文本。
    pub fn exit_code(self) -> i32 {
        match self {
            ErrorCode::InvalidArgument => 2,
            ErrorCode::CapabilityUnavailable => 3,
            ErrorCode::VersionNotSupported => 4,
            ErrorCode::ExecutionFailed => 5,
            ErrorCode::Cancelled => 6,
            ErrorCode::TimedOut => 7,
            ErrorCode::Internal => 70,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 结构化调用错误：机器可读的 `code` 加人可读的 `message`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvocationError {
    code: ErrorCode,
    message: String,
}

impl InvocationError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgument, message)
    }

    pub fn capability_unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::CapabilityUnavailable, message)
    }

    pub fn version_not_supported(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::VersionNotSupported, message)
    }

    pub fn execution_failed(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ExecutionFailed, message)
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Cancelled, message)
    }

    pub fn timed_out(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::TimedOut, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    pub fn code(&self) -> ErrorCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn exit_code(&self) -> i32 {
        self.code.exit_code()
    }
}

/// 一次调用：调用 ID + 能力标识 + 契约主版本 + 参数。
#[derive(Clone, Debug, PartialEq)]
pub struct Invocation {
    /// 调用 ID，用来关联请求、结果与调用记录。
    pub id: String,
    pub capability: String,
    pub major: u32,
    pub params: Params,
}

impl Invocation {
    pub fn new(
        id: impl Into<String>,
        capability: impl Into<String>,
        major: u32,
        params: Params,
    ) -> Self {
        Self {
            id: id.into(),
            capability: capability.into(),
            major,
            params,
        }
    }
}

/// 调用结果：成功载荷或结构化错误，始终带调用 ID。
#[derive(Clone, Debug, PartialEq)]
pub struct InvocationResult {
    id: String,
    result: InvokeResult,
}

impl InvocationResult {
    pub fn ok(id: impl Into<String>, body: Params) -> Self {
        Self {
            id: id.into(),
            result: Ok(body),
        }
    }

    pub fn failed(id: impl Into<String>, error: InvocationError) -> Self {
        Self {
            id: id.into(),
            result: Err(error),
        }
    }

    /// 由 Provider 的执行结果直接组装（宿主内部使用）。
    pub fn from_result(id: impl Into<String>, result: InvokeResult) -> Self {
        Self {
            id: id.into(),
            result,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn outcome(&self) -> &InvokeResult {
        &self.result
    }

    pub fn is_ok(&self) -> bool {
        self.result.is_ok()
    }

    pub fn body(&self) -> Option<&Params> {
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

    /// 结构化结果载荷（扁平 JSON）：
    /// 成功 `{"id":"…","status":"ok",<响应字段…>}`，
    /// 失败 `{"id":"…","status":"error","code":"…","message":"…"}`。
    ///
    /// M1 引入正式信封后，这里的 `status`/`code` 字段会被替换为 IDL 生成的类型。
    pub fn to_wire(&self) -> String {
        let mut envelope = Params::new();
        envelope.push("id", Value::String(self.id.clone()));
        match &self.result {
            Ok(body) => {
                envelope.push("status", Value::String("ok".to_string()));
                for (key, value) in body.entries() {
                    envelope.push(key, value.clone());
                }
            }
            Err(error) => {
                envelope.push("status", Value::String("error".to_string()));
                envelope.push("code", Value::String(error.code().as_str().to_string()));
                envelope.push("message", Value::String(error.message().to_string()));
            }
        }
        envelope.to_wire()
    }
}
