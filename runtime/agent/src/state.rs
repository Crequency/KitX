//! Agent 运行状态机。只允许箭头方向的转换；终态不得改写。
//!
//! ```text
//! Idle → Planning → Acting → Observing → Planning …
//!          ├→ AwaitingApproval → Acting（批准）/ Planning（拒绝）
//!          ├→ AwaitingUserInput → Planning（回答）
//!          └→ Completed / BlockedByPolicy / BudgetExhausted / TimedOut / Cancelled
//! ```

use crate::error::{AgentError, AgentResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AgentPhase {
    Idle,
    Planning,
    Acting,
    Observing,
    AwaitingApproval,
    AwaitingUserInput,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
    BlockedByPolicy,
    BudgetExhausted,
}

impl AgentPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentPhase::Idle => "idle",
            AgentPhase::Planning => "planning",
            AgentPhase::Acting => "acting",
            AgentPhase::Observing => "observing",
            AgentPhase::AwaitingApproval => "awaiting_approval",
            AgentPhase::AwaitingUserInput => "awaiting_user_input",
            AgentPhase::Completed => "completed",
            AgentPhase::Failed => "failed",
            AgentPhase::Cancelled => "cancelled",
            AgentPhase::TimedOut => "timed_out",
            AgentPhase::BlockedByPolicy => "blocked_by_policy",
            AgentPhase::BudgetExhausted => "budget_exhausted",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            AgentPhase::Completed
                | AgentPhase::Failed
                | AgentPhase::Cancelled
                | AgentPhase::TimedOut
                | AgentPhase::BlockedByPolicy
                | AgentPhase::BudgetExhausted
        )
    }

    pub fn is_waiting(self) -> bool {
        matches!(
            self,
            AgentPhase::AwaitingApproval | AgentPhase::AwaitingUserInput
        )
    }
}

#[derive(Clone, Debug)]
pub struct AgentStateMachine {
    current: AgentPhase,
    history: Vec<AgentPhase>,
}

impl Default for AgentStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentStateMachine {
    pub fn new() -> Self {
        Self {
            current: AgentPhase::Idle,
            history: vec![AgentPhase::Idle],
        }
    }

    pub fn current(&self) -> AgentPhase {
        self.current
    }

    pub fn history(&self) -> &[AgentPhase] {
        &self.history
    }

    pub fn can_transition(from: AgentPhase, to: AgentPhase) -> bool {
        use AgentPhase::*;
        if from == to || from.is_terminal() {
            return false;
        }
        if to == Cancelled || to == TimedOut || to == Failed {
            return true;
        }
        match from {
            Idle => matches!(to, Planning),
            Planning => matches!(
                to,
                Acting
                    | AwaitingApproval
                    | AwaitingUserInput
                    | Completed
                    | BlockedByPolicy
                    | BudgetExhausted
            ),
            Acting => matches!(to, Observing | BlockedByPolicy | BudgetExhausted),
            Observing => matches!(to, Planning | BudgetExhausted),
            AwaitingApproval => matches!(to, Acting | Planning | BudgetExhausted),
            AwaitingUserInput => matches!(to, Planning | BudgetExhausted),
            Completed | Failed | Cancelled | TimedOut | BlockedByPolicy | BudgetExhausted => false,
        }
    }

    pub fn transition(&mut self, to: AgentPhase) -> AgentResult<()> {
        if !Self::can_transition(self.current, to) {
            return Err(AgentError::internal(format!(
                "非法的 Agent 状态转换 {} -> {}",
                self.current.as_str(),
                to.as_str()
            )));
        }
        self.current = to;
        self.history.push(to);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_loop_planning_acting_observing() {
        let mut machine = AgentStateMachine::new();
        machine.transition(AgentPhase::Planning).expect("start");
        machine.transition(AgentPhase::Acting).expect("act");
        assert!(machine.transition(AgentPhase::Planning).is_err());
        machine.transition(AgentPhase::Observing).expect("observe");
        machine.transition(AgentPhase::Planning).expect("replan");
        machine.transition(AgentPhase::Completed).expect("finish");
        assert!(machine.transition(AgentPhase::Planning).is_err());
        assert_eq!(
            machine.history(),
            [
                AgentPhase::Idle,
                AgentPhase::Planning,
                AgentPhase::Acting,
                AgentPhase::Observing,
                AgentPhase::Planning,
                AgentPhase::Completed,
            ]
            .as_slice()
        );
    }

    #[test]
    fn approval_can_resume_or_fall_back_to_planning() {
        assert!(AgentStateMachine::can_transition(
            AgentPhase::AwaitingApproval,
            AgentPhase::Acting
        ));
        assert!(AgentStateMachine::can_transition(
            AgentPhase::AwaitingApproval,
            AgentPhase::Planning
        ));
        assert!(!AgentStateMachine::can_transition(
            AgentPhase::AwaitingApproval,
            AgentPhase::Completed
        ));
    }

    #[test]
    fn any_live_phase_can_be_cancelled_but_terminals_cannot_change() {
        for phase in [
            AgentPhase::Idle,
            AgentPhase::Planning,
            AgentPhase::Acting,
            AgentPhase::Observing,
            AgentPhase::AwaitingApproval,
            AgentPhase::AwaitingUserInput,
        ] {
            assert!(AgentStateMachine::can_transition(
                phase,
                AgentPhase::Cancelled
            ));
        }
        for phase in [
            AgentPhase::Completed,
            AgentPhase::Failed,
            AgentPhase::Cancelled,
            AgentPhase::TimedOut,
            AgentPhase::BlockedByPolicy,
            AgentPhase::BudgetExhausted,
        ] {
            assert!(phase.is_terminal());
            assert!(!AgentStateMachine::can_transition(
                phase,
                AgentPhase::Planning
            ));
        }
    }
}
