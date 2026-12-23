//! Agent Runtime 的错误模型。
//!
//! Agent 自己的错误（策略阻断、审批、预算、决策非法）与 Kernel 的 31 码分开表达，但都能
//! 映射回 `kitx_kernel::ErrorCode`，这样 Node 可以用同一套错误信封返回给调用方。

use std::fmt;

use kitx_kernel::{ErrorCode, KernelError};
use kitx_standard::json::JsonValue;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AgentErrorCode {
    /// 目标为空、目标主体不是 Agent 会话等。
    InvalidGoal,
    /// 模型给出的结构化决定不合法（major 缺失、字段为空、越权请求 Grant 等）。
    InvalidDecision,
    /// 模型网关调用失败（网络、限流、无可用模型）。
    ModelFailed,
    /// 能力索引调用失败（不是「没找到」，没找到是 CapabilityGap）。
    IndexFailed,
    /// 宿主执行安装/授权时失败。
    HostActionFailed,
    /// 当前没有待审批动作，或审批编号不匹配。
    UnknownApproval,
    /// 当前没有待回答的问题，或问题编号不匹配。
    UnknownQuestion,
    /// 自主性策略 Forbidden 或系统底线不满足。
    BlockedByPolicy,
    /// 用户拒绝了审批。
    ApprovalDenied,
    /// 预算（步数/工具调用/模型调用/费用）耗尽。
    BudgetExhausted,
    /// 运行墙钟超时。
    TimedOut,
    /// 收到取消请求。
    Cancelled,
    /// 运行时内部不变量被破坏（调用顺序错误、缺字段）。
    Internal,
}

impl AgentErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentErrorCode::InvalidGoal => "invalid_goal",
            AgentErrorCode::InvalidDecision => "invalid_decision",
            AgentErrorCode::ModelFailed => "model_failed",
            AgentErrorCode::IndexFailed => "index_failed",
            AgentErrorCode::HostActionFailed => "host_action_failed",
            AgentErrorCode::UnknownApproval => "unknown_approval",
            AgentErrorCode::UnknownQuestion => "unknown_question",
            AgentErrorCode::BlockedByPolicy => "blocked_by_autonomy_policy",
            AgentErrorCode::ApprovalDenied => "approval_denied",
            AgentErrorCode::BudgetExhausted => "budget_exhausted",
            AgentErrorCode::TimedOut => "timed_out",
            AgentErrorCode::Cancelled => "cancelled",
            AgentErrorCode::Internal => "internal",
        }
    }

    /// 映射到 Kernel 的统一错误码；`details.reason` 保留 Agent 自己的细分码。
    pub fn kernel_code(self) -> ErrorCode {
        match self {
            AgentErrorCode::InvalidGoal | AgentErrorCode::InvalidDecision => {
                ErrorCode::INVALID_ARGUMENT
            }
            AgentErrorCode::BlockedByPolicy => ErrorCode::PERMISSION_DENIED,
            AgentErrorCode::ApprovalDenied => ErrorCode::PERMISSION_APPROVAL_DENIED,
            AgentErrorCode::BudgetExhausted => ErrorCode::BUDGET_EXCEEDED,
            AgentErrorCode::TimedOut => ErrorCode::TIMED_OUT,
            AgentErrorCode::Cancelled => ErrorCode::CANCELLED,
            AgentErrorCode::Internal => ErrorCode::INTERNAL,
            AgentErrorCode::ModelFailed
            | AgentErrorCode::IndexFailed
            | AgentErrorCode::HostActionFailed
            | AgentErrorCode::UnknownApproval
            | AgentErrorCode::UnknownQuestion => ErrorCode::EXECUTION_FAILED,
        }
    }
}

impl fmt::Display for AgentErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentError {
    pub code: AgentErrorCode,
    pub message: String,
}

impl AgentError {
    pub fn new(code: AgentErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid_goal(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::InvalidGoal, message)
    }

    pub fn invalid_decision(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::InvalidDecision, message)
    }

    pub fn model_failed(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::ModelFailed, message)
    }

    pub fn index_failed(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::IndexFailed, message)
    }

    pub fn host_action_failed(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::HostActionFailed, message)
    }

    pub fn no_pending_approval(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::UnknownApproval, message)
    }

    pub fn unknown_approval(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::UnknownApproval, message)
    }

    pub fn no_pending_question(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::UnknownQuestion, message)
    }

    pub fn unknown_question(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::UnknownQuestion, message)
    }

    pub fn blocked_by_policy(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::BlockedByPolicy, message)
    }

    pub fn approval_denied(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::ApprovalDenied, message)
    }

    pub fn budget_exhausted(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::BudgetExhausted, message)
    }

    pub fn timed_out(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::TimedOut, message)
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::Cancelled, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(AgentErrorCode::Internal, message)
    }

    /// 转成 Kernel 错误：统一码 + `details.reason`（Agent 细分码）+ `details.agentCode`。
    pub fn to_kernel_error(&self) -> KernelError {
        KernelError::new(self.code.kernel_code(), self.message.clone())
            .with_reason(self.code.as_str())
            .with_detail("agentCode", JsonValue::string(self.code.as_str()))
    }

    pub fn to_json(&self) -> JsonValue {
        crate::json::Obj::new()
            .str("code", self.code.as_str())
            .str("message", self.message.clone())
            .build()
    }
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AgentError {}

pub type AgentResult<T> = Result<T, AgentError>;

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_standard::error_object::validate_error_object;

    #[test]
    fn agent_codes_map_onto_kernel_codes() {
        assert_eq!(
            AgentErrorCode::BlockedByPolicy.kernel_code(),
            ErrorCode::PERMISSION_DENIED
        );
        assert_eq!(
            AgentErrorCode::BudgetExhausted.kernel_code(),
            ErrorCode::BUDGET_EXCEEDED
        );
        assert_eq!(
            AgentErrorCode::ApprovalDenied.kernel_code(),
            ErrorCode::PERMISSION_APPROVAL_DENIED
        );
        assert_eq!(
            AgentErrorCode::ModelFailed.kernel_code(),
            ErrorCode::EXECUTION_FAILED
        );
    }

    #[test]
    fn converted_error_is_a_valid_error_object() {
        let error = AgentError::invalid_decision("模型未返回能力主版本");
        let object = error.to_kernel_error().to_error_object();
        let json = object.to_json();
        validate_error_object(&json).expect("error object must validate");
        assert_eq!(object.code, ErrorCode::INVALID_ARGUMENT);
        assert_eq!(
            json.lookup("details")
                .and_then(|d| d.lookup("agentCode"))
                .and_then(|v| v.as_str()),
            Some("invalid_decision")
        );
    }
}
