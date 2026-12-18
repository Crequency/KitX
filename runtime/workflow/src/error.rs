//! Workflow IR / 执行引擎的统一错误载体。
//!
//! 与 Kernel 的 ErrorObject 不对齐：IR 编解码与图校验发生在调用之前，属于
//! 「写错了」而不是「调用失败」。调用失败仍由 InvokeError / RunError 表达。

use std::fmt;

use kitx_standard::json::JsonValue;

use crate::json_util::Obj;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrError {
    /// 机器可比的原因码，例如 ir.missing / ir.type_mismatch / type.invalid。
    pub code: String,
    /// 面向作者（人或 AI）的说明。
    pub message: String,
    /// 出错位置，例如 nodes[2].bindings[0]。
    pub path: Option<String>,
}

impl IrError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        IrError {
            code: code.into(),
            message: message.into(),
            path: None,
        }
    }

    pub fn at(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("code", self.code.clone())
            .str("message", self.message.clone())
            .opt_str("path", self.path.clone())
            .build()
    }
}

impl fmt::Display for IrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "{}: {} (at {})", self.code, self.message, path),
            None => write!(f, "{}: {}", self.code, self.message),
        }
    }
}

impl std::error::Error for IrError {}

pub(crate) fn missing(what: impl Into<String>) -> IrError {
    IrError::new("ir.missing", what)
}

pub(crate) fn type_mismatch(what: impl Into<String>) -> IrError {
    IrError::new("ir.type_mismatch", what)
}
