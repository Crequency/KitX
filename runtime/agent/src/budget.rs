//! 一次 Agent 运行的预算与期限（06 §4 的「预算」、08 §3 的 budget 收窄）。
//!
//! 这里只做计数与判定；真正的 Invocation budget 由 Kernel 按每次能力调用执行。
//! 任何一项耗尽都给出明确终态（`BudgetExhausted` / `TimedOut`），不静默截断。

use kitx_standard::json::JsonValue;

use crate::json::Obj;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitKind {
    Steps,
    ToolCalls,
    ModelCalls,
    WallClock,
    CostUnits,
}

impl LimitKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LimitKind::Steps => "steps",
            LimitKind::ToolCalls => "tool_calls",
            LimitKind::ModelCalls => "model_calls",
            LimitKind::WallClock => "wall_clock",
            LimitKind::CostUnits => "cost_units",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunLimits {
    pub max_steps: u32,
    pub max_tool_calls: u32,
    pub max_model_calls: u32,
    pub max_wall_ms: u64,
    /// `None` 表示不限制 Agent 侧费用（模型网关仍可限额）。
    pub max_cost_units: Option<u64>,
}

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            max_steps: 16,
            max_tool_calls: 8,
            max_model_calls: 24,
            max_wall_ms: 180_000,
            max_cost_units: None,
        }
    }
}

impl RunLimits {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .u64("maxSteps", self.max_steps as u64)
            .u64("maxToolCalls", self.max_tool_calls as u64)
            .u64("maxModelCalls", self.max_model_calls as u64)
            .u64("maxWallMs", self.max_wall_ms)
            .opt_value(
                "maxCostUnits",
                self.max_cost_units
                    .map(|v| JsonValue::Number(kitx_standard::json::Number::new(v.to_string()))),
            )
            .build()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BudgetSnapshot {
    pub limits: RunLimits,
    pub steps_used: u32,
    pub tool_calls_used: u32,
    pub model_calls_used: u32,
    pub cost_units_used: u64,
    pub elapsed_ms: u64,
}

impl BudgetSnapshot {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .value("limits", self.limits.to_json())
            .u64("stepsUsed", self.steps_used as u64)
            .u64("toolCallsUsed", self.tool_calls_used as u64)
            .u64("modelCallsUsed", self.model_calls_used as u64)
            .u64("costUnitsUsed", self.cost_units_used)
            .u64("elapsedMs", self.elapsed_ms)
            .build()
    }
}

#[derive(Clone, Debug)]
pub struct RunBudget {
    limits: RunLimits,
    started_at_ms: u64,
    steps: u32,
    tool_calls: u32,
    model_calls: u32,
    cost_units: u64,
}

impl RunBudget {
    pub fn new(limits: RunLimits, started_at_ms: u64) -> Self {
        Self {
            limits,
            started_at_ms,
            steps: 0,
            tool_calls: 0,
            model_calls: 0,
            cost_units: 0,
        }
    }

    pub fn limits(&self) -> RunLimits {
        self.limits
    }

    pub fn steps(&self) -> u32 {
        self.steps
    }

    pub fn tool_calls(&self) -> u32 {
        self.tool_calls
    }

    pub fn model_calls(&self) -> u32 {
        self.model_calls
    }

    pub fn cost_units(&self) -> u64 {
        self.cost_units
    }

    pub fn elapsed_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.started_at_ms)
    }

    fn check_wall_clock(&self, now_ms: u64) -> Result<(), LimitKind> {
        if self.elapsed_ms(now_ms) > self.limits.max_wall_ms {
            return Err(LimitKind::WallClock);
        }
        Ok(())
    }

    /// 尝试开始一步（一次模型决策）；返回 `Ok` 表示已记账。
    pub fn try_step(&mut self, now_ms: u64) -> Result<(), LimitKind> {
        self.check_wall_clock(now_ms)?;
        if self.steps >= self.limits.max_steps {
            return Err(LimitKind::Steps);
        }
        self.steps += 1;
        Ok(())
    }

    pub fn try_model_call(&mut self, now_ms: u64) -> Result<(), LimitKind> {
        self.check_wall_clock(now_ms)?;
        if self.model_calls >= self.limits.max_model_calls {
            return Err(LimitKind::ModelCalls);
        }
        self.model_calls += 1;
        Ok(())
    }

    pub fn try_tool_call(&mut self, now_ms: u64) -> Result<(), LimitKind> {
        self.check_wall_clock(now_ms)?;
        if self.tool_calls >= self.limits.max_tool_calls {
            return Err(LimitKind::ToolCalls);
        }
        self.tool_calls += 1;
        Ok(())
    }

    pub fn add_cost(&mut self, units: u64) -> Result<(), LimitKind> {
        if let Some(max) = self.limits.max_cost_units {
            if self.cost_units.saturating_add(units) > max {
                return Err(LimitKind::CostUnits);
            }
        }
        self.cost_units = self.cost_units.saturating_add(units);
        Ok(())
    }

    pub fn snapshot(&self, now_ms: u64) -> BudgetSnapshot {
        BudgetSnapshot {
            limits: self.limits,
            steps_used: self.steps,
            tool_calls_used: self.tool_calls,
            model_calls_used: self.model_calls,
            cost_units_used: self.cost_units,
            elapsed_ms: self.elapsed_ms(now_ms),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget_with(limits: RunLimits) -> RunBudget {
        RunBudget::new(limits, 1_000)
    }

    #[test]
    fn counters_stop_at_the_limit() {
        let limits = RunLimits {
            max_steps: 2,
            max_tool_calls: 1,
            max_model_calls: 1,
            max_wall_ms: 10_000,
            max_cost_units: Some(5),
        };
        let mut budget = budget_with(limits);
        assert_eq!(budget.try_step(1_000), Ok(()));
        assert_eq!(budget.try_step(1_000), Ok(()));
        assert_eq!(budget.try_step(1_000), Err(LimitKind::Steps));
        assert_eq!(budget.try_tool_call(1_000), Ok(()));
        assert_eq!(budget.try_tool_call(1_000), Err(LimitKind::ToolCalls));
        assert_eq!(budget.try_model_call(1_000), Ok(()));
        assert_eq!(budget.try_model_call(1_000), Err(LimitKind::ModelCalls));
        assert_eq!(budget.add_cost(3), Ok(()));
        assert_eq!(budget.add_cost(2), Ok(()));
        assert_eq!(budget.add_cost(1), Err(LimitKind::CostUnits));
        assert_eq!(budget.cost_units(), 5);
    }

    #[test]
    fn wall_clock_is_checked_before_counters() {
        let limits = RunLimits {
            max_wall_ms: 500,
            ..RunLimits::default()
        };
        let mut budget = budget_with(limits);
        assert_eq!(budget.try_step(1_100), Ok(()));
        assert_eq!(budget.try_step(1_501), Err(LimitKind::WallClock));
        assert_eq!(budget.try_model_call(9_999), Err(LimitKind::WallClock));
    }

    #[test]
    fn snapshots_report_usage_and_elapsed_time() {
        let mut budget = budget_with(RunLimits::default());
        budget.try_step(1_000).expect("first step");
        let snapshot = budget.snapshot(1_250);
        assert_eq!(snapshot.steps_used, 1);
        assert_eq!(snapshot.elapsed_ms, 250);
        assert!(snapshot.to_json().lookup("limits").is_some());
    }
}
