//! 用户目标。Agent 会话的主体是 `agent_session` Principal（06 §1：Agent Runtime 归 Node，
//! Harness 只是访问客户端）。

use kitx_kernel::{Principal, PrincipalKind};
use kitx_standard::json::JsonValue;

use crate::error::{AgentError, AgentResult};
use crate::json::Obj;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Goal {
    pub id: String,
    /// 用户原话（或 Trigger 传入的任务文本）。
    pub text: String,
    pub principal: Principal,
}

impl Goal {
    pub fn new(id: impl Into<String>, text: impl Into<String>, principal: Principal) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            principal,
        }
    }

    pub fn validate(&self) -> AgentResult<()> {
        if self.id.trim().is_empty() || self.id.chars().count() > 128 {
            return Err(AgentError::invalid_goal(
                "goal.id 必须非空且不超过 128 字符",
            ));
        }
        if self.text.trim().is_empty() {
            return Err(AgentError::invalid_goal("goal.text 不能为空"));
        }
        if self.text.chars().count() > 16_384 {
            return Err(AgentError::invalid_goal("goal.text 超过 16384 字符上限"));
        }
        if self.principal.kind != PrincipalKind::AgentSession {
            return Err(AgentError::invalid_goal(
                "goal.principal 必须是 agent_session（Agent Runtime 只代表 Agent 会话执行）",
            ));
        }
        if self.principal.id.trim().is_empty() {
            return Err(AgentError::invalid_goal("goal.principal.id 不能为空"));
        }
        Ok(())
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("id", self.id.clone())
            .str("text", self.text.clone())
            .value("principal", self.principal.to_json())
            .build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent_principal() -> Principal {
        Principal::agent_session("as-1").with_on_behalf_of(Principal::local_user("u-1"))
    }

    #[test]
    fn validates_agent_session_goals() {
        let goal = Goal::new("goal-1", "把手机最新照片处理成水彩画", agent_principal());
        goal.validate().expect("valid goal");
    }

    #[test]
    fn rejects_non_agent_principals_and_empty_text() {
        let user = Goal::new("goal-1", "x", Principal::local_user("u-1"));
        assert!(user.validate().is_err());
        let empty = Goal::new("goal-2", "   ", agent_principal());
        assert!(empty.validate().is_err());
    }
}
