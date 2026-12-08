use harness_core::{HarnessError, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CostEstimate {
    KnownMicrodollars { amount: u64 },
    Unknown { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetLimits {
    pub max_turns: u32,
    pub max_wall_time_secs: u64,
    pub max_tool_calls: u32,
    pub max_output_bytes: usize,
    pub max_concurrent_workers: usize,
    pub max_repair_rounds: u32,
    pub max_tokens: Option<u64>,
    pub max_cost_microdollars: Option<u64>,
}

impl Default for BudgetLimits {
    fn default() -> Self {
        Self {
            max_turns: 20,
            max_wall_time_secs: 600,
            max_tool_calls: 60,
            max_output_bytes: 512 * 1024,
            max_concurrent_workers: 2,
            max_repair_rounds: 2,
            max_tokens: None,
            max_cost_microdollars: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetSnapshot {
    pub turns_used: u32,
    pub tool_calls_used: u32,
    pub output_bytes_used: usize,
    pub tokens_used: Option<u64>,
    pub cost: CostEstimate,
    pub exhausted_reason: Option<String>,
}

/// Enforces per-run/per-role execution limits and conservative fallback when pricing is unknown.
#[derive(Debug, Clone)]
pub struct BudgetTracker {
    limits: BudgetLimits,
    turns_used: u32,
    tool_calls_used: u32,
    output_bytes_used: usize,
    tokens_used: Option<u64>,
    cost: CostEstimate,
    exhausted_reason: Option<String>,
}

impl BudgetTracker {
    pub fn new(limits: BudgetLimits) -> Self {
        Self {
            limits,
            turns_used: 0,
            tool_calls_used: 0,
            output_bytes_used: 0,
            tokens_used: None,
            cost: CostEstimate::Unknown {
                reason: "provider usage/pricing not yet reported".into(),
            },
            exhausted_reason: None,
        }
    }

    pub fn limits(&self) -> &BudgetLimits {
        &self.limits
    }

    pub fn record_turn(&mut self) -> Result<()> {
        if let Some(reason) = &self.exhausted_reason {
            return Err(HarnessError::PolicyDenied(format!(
                "BUDGET_EXHAUSTED: {reason}"
            )));
        }
        self.turns_used = self.turns_used.saturating_add(1);
        if self.turns_used > self.limits.max_turns {
            let reason = format!(
                "turn limit exceeded ({} > {})",
                self.turns_used, self.limits.max_turns
            );
            self.exhausted_reason = Some(reason.clone());
            return Err(HarnessError::PolicyDenied(format!(
                "BUDGET_EXHAUSTED: {reason}"
            )));
        }
        Ok(())
    }

    pub fn record_tool_call(&mut self, output_bytes: usize) -> Result<()> {
        if let Some(reason) = &self.exhausted_reason {
            return Err(HarnessError::PolicyDenied(format!(
                "BUDGET_EXHAUSTED: {reason}"
            )));
        }
        self.tool_calls_used = self.tool_calls_used.saturating_add(1);
        if self.tool_calls_used > self.limits.max_tool_calls {
            let reason = format!(
                "tool call limit exceeded ({} > {})",
                self.tool_calls_used, self.limits.max_tool_calls
            );
            self.exhausted_reason = Some(reason.clone());
            return Err(HarnessError::PolicyDenied(format!(
                "BUDGET_EXHAUSTED: {reason}"
            )));
        }
        self.output_bytes_used = self.output_bytes_used.saturating_add(output_bytes);
        if self.output_bytes_used > self.limits.max_output_bytes {
            let reason = format!(
                "output byte limit exceeded ({} > {})",
                self.output_bytes_used, self.limits.max_output_bytes
            );
            self.exhausted_reason = Some(reason.clone());
            return Err(HarnessError::PolicyDenied(format!(
                "BUDGET_EXHAUSTED: {reason}"
            )));
        }
        Ok(())
    }

    pub fn check_wall_time(&mut self, elapsed_secs: u64) -> Result<()> {
        if elapsed_secs > self.limits.max_wall_time_secs {
            let reason = format!(
                "wall time limit exceeded ({elapsed_secs}s > {}s)",
                self.limits.max_wall_time_secs
            );
            self.exhausted_reason = Some(reason.clone());
            return Err(HarnessError::PolicyDenied(format!(
                "BUDGET_EXHAUSTED: {reason}"
            )));
        }
        Ok(())
    }

    pub fn record_provider_usage(
        &mut self,
        tokens: Option<u64>,
        cost_microdollars: Option<u64>,
    ) -> Result<()> {
        if let Some(tok) = tokens {
            let total = self.tokens_used.unwrap_or(0).saturating_add(tok);
            self.tokens_used = Some(total);
            if let Some(cap) = self.limits.max_tokens
                && total > cap
            {
                let reason = format!("token budget exceeded ({total} > {cap})");
                self.exhausted_reason = Some(reason.clone());
                return Err(HarnessError::PolicyDenied(format!(
                    "BUDGET_EXHAUSTED: {reason}"
                )));
            }
        }
        match cost_microdollars {
            Some(c) => {
                let updated = match &self.cost {
                    CostEstimate::KnownMicrodollars { amount } => amount.saturating_add(c),
                    CostEstimate::Unknown { .. } => c,
                };
                self.cost = CostEstimate::KnownMicrodollars { amount: updated };
                if let Some(cap) = self.limits.max_cost_microdollars
                    && updated > cap
                {
                    let reason = format!("cost budget exceeded ({updated}u$ > {cap}u$)");
                    self.exhausted_reason = Some(reason.clone());
                    return Err(HarnessError::PolicyDenied(format!(
                        "BUDGET_EXHAUSTED: {reason}"
                    )));
                }
            }
            None => {
                // Preserve unknown cost honestly; conservative turn/wall-time bounds still apply.
                if matches!(self.cost, CostEstimate::Unknown { .. }) {
                    self.cost = CostEstimate::Unknown {
                        reason: "provider pricing unavailable; conservative turn/time caps active"
                            .into(),
                    };
                }
            }
        }
        Ok(())
    }

    pub fn snapshot(&self) -> BudgetSnapshot {
        BudgetSnapshot {
            turns_used: self.turns_used,
            tool_calls_used: self.tool_calls_used,
            output_bytes_used: self.output_bytes_used,
            tokens_used: self.tokens_used,
            cost: self.cost.clone(),
            exhausted_reason: self.exhausted_reason.clone(),
        }
    }
}
