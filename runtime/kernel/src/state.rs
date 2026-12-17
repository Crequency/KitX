//! Invocation 状态机（spec/06 §2）：只允许箭头方向的转换，不允许跳态。

use crate::error::KernelError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InvocationStatus {
    Created,
    Resolving,
    Authorizing,
    WaitingForApproval,
    Scheduled,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
    Unknown,
}

impl InvocationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            InvocationStatus::Created => "created",
            InvocationStatus::Resolving => "resolving",
            InvocationStatus::Authorizing => "authorizing",
            InvocationStatus::WaitingForApproval => "waiting_for_approval",
            InvocationStatus::Scheduled => "scheduled",
            InvocationStatus::Running => "running",
            InvocationStatus::Succeeded => "succeeded",
            InvocationStatus::Failed => "failed",
            InvocationStatus::Cancelled => "cancelled",
            InvocationStatus::TimedOut => "timed_out",
            InvocationStatus::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "created" => InvocationStatus::Created,
            "resolving" => InvocationStatus::Resolving,
            "authorizing" => InvocationStatus::Authorizing,
            "waiting_for_approval" => InvocationStatus::WaitingForApproval,
            "scheduled" => InvocationStatus::Scheduled,
            "running" => InvocationStatus::Running,
            "succeeded" => InvocationStatus::Succeeded,
            "failed" => InvocationStatus::Failed,
            "cancelled" => InvocationStatus::Cancelled,
            "timed_out" => InvocationStatus::TimedOut,
            "unknown" => InvocationStatus::Unknown,
            _ => return None,
        })
    }

    /// 五个终态：succeeded / failed / cancelled / timed_out / unknown。
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            InvocationStatus::Succeeded
                | InvocationStatus::Failed
                | InvocationStatus::Cancelled
                | InvocationStatus::TimedOut
                | InvocationStatus::Unknown
        )
    }

    /// 权威终态：一旦确定不得改写。
    pub fn is_authoritative_terminal(self) -> bool {
        matches!(
            self,
            InvocationStatus::Succeeded | InvocationStatus::Failed | InvocationStatus::Cancelled
        )
    }

    /// 非权威终态：可被对账改写为权威结果。
    pub fn is_reconcilable_terminal(self) -> bool {
        matches!(self, InvocationStatus::TimedOut | InvocationStatus::Unknown)
    }
}

/// 一次调用的状态序列。纯数据结构，Kernel 用它记录/校验推进。
#[derive(Clone, Debug)]
pub struct InvocationStateMachine {
    current: InvocationStatus,
    history: Vec<InvocationStatus>,
}

impl Default for InvocationStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl InvocationStateMachine {
    pub fn new() -> Self {
        Self {
            current: InvocationStatus::Created,
            history: vec![InvocationStatus::Created],
        }
    }

    pub fn current(&self) -> InvocationStatus {
        self.current
    }
    pub fn history(&self) -> &[InvocationStatus] {
        &self.history
    }

    /// 是否允许 from→to。规则见 spec/06 §2。
    pub fn can_transition(from: InvocationStatus, to: InvocationStatus) -> bool {
        use InvocationStatus::*;
        if from == to {
            return false;
        }
        // 权威终态不得改写。
        if from.is_authoritative_terminal() {
            return false;
        }
        match from {
            Created => matches!(to, Resolving | Failed | Cancelled | TimedOut),
            Resolving => matches!(to, Authorizing | Failed | Cancelled | TimedOut),
            Authorizing => matches!(
                to,
                WaitingForApproval | Scheduled | Failed | Cancelled | TimedOut
            ),
            WaitingForApproval => matches!(to, Scheduled | Failed | Cancelled | TimedOut),
            Scheduled => matches!(to, Running | Failed | Cancelled | TimedOut | Unknown),
            Running => matches!(to, Succeeded | Failed | Cancelled | TimedOut | Unknown),
            // 非权威终态可被对账改写。
            TimedOut => matches!(to, Succeeded | Failed | Cancelled | Unknown),
            Unknown => matches!(to, Succeeded | Failed | Cancelled | TimedOut),
            Succeeded | Failed | Cancelled => false,
        }
    }

    /// 按规则推进；非法转换返回 `internal`（调用方有 bug）。
    pub fn transition(&mut self, to: InvocationStatus) -> Result<(), KernelError> {
        if !Self::can_transition(self.current, to) {
            return Err(KernelError::internal(format!(
                "illegal invocation transition {} -> {}",
                self.current.as_str(),
                to.as_str()
            )));
        }
        self.current = to;
        self.history.push(to);
        Ok(())
    }

    /// 对账入口：把 timed_out / unknown 改写为权威终态。
    pub fn reconcile(&mut self, authoritative: InvocationStatus) -> Result<(), KernelError> {
        if !self.current.is_reconcilable_terminal() || !authoritative.is_authoritative_terminal() {
            return Err(KernelError::internal("reconciliation is only allowed from timed_out/unknown to an authoritative terminal"));
        }
        self.transition(authoritative)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_arrow_direction_only() {
        let mut machine = InvocationStateMachine::new();
        assert!(machine.transition(InvocationStatus::Resolving).is_ok());
        assert!(
            machine.transition(InvocationStatus::Scheduled).is_err(),
            "resolving -> scheduled skips authorizing"
        );
        assert!(machine.transition(InvocationStatus::Authorizing).is_ok());
        assert!(machine.transition(InvocationStatus::Scheduled).is_ok());
        assert!(machine.transition(InvocationStatus::Running).is_ok());
        assert!(machine.transition(InvocationStatus::Succeeded).is_ok());
        assert!(machine.transition(InvocationStatus::Failed).is_err());
        assert_eq!(machine.current(), InvocationStatus::Succeeded);
    }

    #[test]
    fn terminal_reconciliation_rules() {
        use InvocationStatus::*;
        assert!(InvocationStateMachine::can_transition(Running, TimedOut));
        assert!(InvocationStateMachine::can_transition(TimedOut, Succeeded));
        assert!(InvocationStateMachine::can_transition(Unknown, Failed));
        assert!(!InvocationStateMachine::can_transition(Succeeded, Failed));
        assert!(!InvocationStateMachine::can_transition(Failed, TimedOut));
        assert!(!InvocationStateMachine::can_transition(
            Cancelled, Succeeded
        ));
        assert!(!InvocationStateMachine::can_transition(TimedOut, TimedOut));
        for from in [
            Created,
            Resolving,
            Authorizing,
            WaitingForApproval,
            Scheduled,
            Running,
            TimedOut,
            Unknown,
        ] {
            assert!(
                InvocationStateMachine::can_transition(from, Failed),
                "{} -> failed must be allowed",
                from.as_str()
            );
        }
    }
}
