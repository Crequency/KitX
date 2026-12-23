//! 单次模型调用的 usage 与预算。
//!
//! Gateway 不做 tokenizer 与单价推算：usage 由 ModelBackend 的实际配额/report 提供
//! （本地模型可为 0 成本）；Gateway 在拿到响应后复核是否越过 Budget。
//! 跨调用、跨用户的累计额度/计费在账户服务层（本 crate 不持久化）。

use crate::error::{ErrorCode, GatewayError};

/// 一次模型调用的实际用量（由 backend 报告）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// 微型货币单位（1 micro = 1e-6 货币单位），本地模型可为 0。
    pub cost_micros: u64,
}

impl Usage {
    pub fn new(prompt_tokens: u64, completion_tokens: u64, cost_micros: u64) -> Self {
        Self {
            prompt_tokens,
            completion_tokens,
            cost_micros,
        }
    }

    pub fn total_tokens(&self) -> u64 {
        self.prompt_tokens.saturating_add(self.completion_tokens)
    }
}

/// 单次调用预算（ModelRequest.budget；None 表示不限制）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Budget {
    pub max_output_tokens: Option<u64>,
    /// prompt + completion 合计上限。
    pub max_total_tokens: Option<u64>,
    pub max_cost_micros: Option<u64>,
}

impl Budget {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_output_tokens(mut self, value: u64) -> Self {
        self.max_output_tokens = Some(value);
        self
    }

    pub fn with_max_total_tokens(mut self, value: u64) -> Self {
        self.max_total_tokens = Some(value);
        self
    }

    pub fn with_max_cost_micros(mut self, value: u64) -> Self {
        self.max_cost_micros = Some(value);
        self
    }

    pub fn is_empty(&self) -> bool {
        self.max_output_tokens.is_none()
            && self.max_total_tokens.is_none()
            && self.max_cost_micros.is_none()
    }

    /// 用实际 usage 复核预算；顺序：总 token → 输出 token → 成本。
    pub fn check_usage(&self, usage: &Usage) -> Result<(), GatewayError> {
        if let Some(limit) = self.max_total_tokens {
            let actual = usage.total_tokens();
            if actual > limit {
                return Err(GatewayError::new(
                    ErrorCode::BudgetExceeded,
                    format!(
                        "model usage exceeded max_total_tokens: actual {} > limit {}",
                        actual, limit
                    ),
                )
                .with_reason("max_total_tokens")
                .with_limit("maxTotalTokens", limit)
                .with_actual(actual));
            }
        }
        if let Some(limit) = self.max_output_tokens {
            let actual = usage.completion_tokens;
            if actual > limit {
                return Err(GatewayError::new(
                    ErrorCode::BudgetExceeded,
                    format!(
                        "model usage exceeded max_output_tokens: actual {} > limit {}",
                        actual, limit
                    ),
                )
                .with_reason("max_output_tokens")
                .with_limit("maxOutputTokens", limit)
                .with_actual(actual));
            }
        }
        if let Some(limit) = self.max_cost_micros {
            let actual = usage.cost_micros;
            if actual > limit {
                return Err(GatewayError::new(
                    ErrorCode::BudgetExceeded,
                    format!(
                        "model usage exceeded max_cost_micros: actual {} > limit {}",
                        actual, limit
                    ),
                )
                .with_reason("max_cost_micros")
                .with_limit("maxCostMicros", limit)
                .with_actual(actual));
            }
        }
        Ok(())
    }
}
