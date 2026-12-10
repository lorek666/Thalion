//! Local token estimation and the three context-budget thresholds.
//!
//! The estimator is local and deterministic: it uses the `cl100k_base`
//! vocabulary embedded in `tiktoken-rs`, never the network. Counts are
//! estimates for non-OpenAI tokenizers; they are still useful for keeping a
//! request inside a model's context window.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::provider::{ChatRequest, ModelCapabilities, ToolSpec, Usage};
use crate::session::{Message, Role};

/// The most output tokens a request reserves, even when the model allows more.
pub const OUTPUT_RESERVE_CAP: u64 = 8_000;

/// Start background pre-compaction when the hard limit is this close.
pub const PRE_COMPACT_DISTANCE: u64 = 60_000;

const PERCENT: u64 = 100;
const COMPACT_PERCENT: u64 = 80;
const HARD_PERCENT: u64 = 95;

/// The estimated token counts of one request, split by where they come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenEstimate {
    pub system: u64,
    pub tools: u64,
    pub history: u64,
    pub current_turn: u64,
    pub output_reserve: u64,
    pub total: u64,
}

impl TokenEstimate {
    /// Input tokens, excluding the output reserve.
    pub fn input(&self) -> u64 {
        self.system
            .saturating_add(self.tools)
            .saturating_add(self.history)
            .saturating_add(self.current_turn)
    }
}

/// The three context lines of one model, in tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextThresholds {
    pub context_window: u32,
    /// Soft threshold: automatic compression starts above this count.
    pub compact_at: u64,
    /// Background pre-compaction starts at or above this count.
    pub pre_compact_at: u64,
    /// The hard limit: a request above this count must be blocked.
    pub hard_limit: u64,
}

impl ContextThresholds {
    /// Derive the three lines from a resolved capability record.
    pub fn from_capabilities(capabilities: &ModelCapabilities) -> Self {
        let window = u64::from(capabilities.context_window);
        let eighty_percent = window.saturating_mul(COMPACT_PERCENT) / PERCENT;
        let compact_at = capabilities
            .price_step
            .map_or(eighty_percent, |step| eighty_percent.min(u64::from(step)));
        let hard_limit = window.saturating_mul(HARD_PERCENT) / PERCENT;
        let pre_compact_at = hard_limit.saturating_sub(PRE_COMPACT_DISTANCE);
        Self {
            context_window: capabilities.context_window,
            compact_at,
            pre_compact_at,
            hard_limit,
        }
    }

    /// Classify a total estimate against the three lines.
    ///
    /// `Blocked` wins over `Compact`, which wins over `PreCompact`: the
    /// strongest action is reported when several lines are crossed.
    pub fn state_at(&self, total: u64) -> BudgetState {
        if total > self.hard_limit {
            BudgetState::Blocked
        } else if total > self.compact_at {
            BudgetState::Compact
        } else if total >= self.pre_compact_at {
            BudgetState::PreCompact
        } else {
            BudgetState::Normal
        }
    }
}

/// The strongest action the current estimate calls for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetState {
    Normal,
    /// Within [`PRE_COMPACT_DISTANCE`] of the hard limit.
    PreCompact,
    /// Above the soft threshold.
    Compact,
    /// Above the hard limit.
    Blocked,
}

/// One request's estimate, thresholds and derived answer budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBudget {
    pub estimate: TokenEstimate,
    pub thresholds: ContextThresholds,
    /// D28: `min(model_max_output, context_window - estimated_input)`.
    pub answer_budget: u64,
    pub state: BudgetState,
}

impl ContextBudget {
    /// Combine a finished estimate with a resolved capability record.
    pub fn new(estimate: TokenEstimate, capabilities: &ModelCapabilities) -> Self {
        let thresholds = ContextThresholds::from_capabilities(capabilities);
        let state = thresholds.state_at(estimate.total);
        let answer_budget = u64::from(capabilities.context_window)
            .saturating_sub(estimate.input())
            .min(u64::from(capabilities.max_output));
        Self {
            estimate,
            thresholds,
            answer_budget,
            state,
        }
    }

    /// Estimate `request` and derive its thresholds.
    pub fn evaluate(request: &ChatRequest, capabilities: &ModelCapabilities) -> Self {
        Self::new(TokenEstimator::new().estimate(request), capabilities)
    }

    /// Whether automatic compression is due.
    pub fn compact_due(&self) -> bool {
        self.estimate.total > self.thresholds.compact_at
    }

    /// Whether background pre-compaction is due.
    pub fn pre_compact_due(&self) -> bool {
        self.estimate.total >= self.thresholds.pre_compact_at
    }

    /// Whether the request is over the hard limit.
    pub fn blocked(&self) -> bool {
        self.estimate.total > self.thresholds.hard_limit
    }
}

/// A local estimate next to the provider-reported usage, if any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageComparison {
    pub estimated: TokenEstimate,
    /// `None` means the provider reported no usage at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual: Option<Usage>,
}

impl UsageComparison {
    /// Pair an estimate with the provider's actual usage.
    pub fn new(estimated: TokenEstimate, actual: Option<Usage>) -> Self {
        Self { estimated, actual }
    }

    /// Estimated input minus actual input, or `None` when the provider did not
    /// report an input count.
    pub fn input_delta(&self) -> Option<i64> {
        self.actual
            .as_ref()?
            .input
            .map(|actual| difference(self.estimated.input(), actual))
    }

    /// Estimated total minus actual total, or `None` when the provider did not
    /// report a total.
    pub fn total_delta(&self) -> Option<i64> {
        self.actual
            .as_ref()?
            .total
            .map(|actual| difference(self.estimated.total, actual))
    }
}

fn difference(estimated: u64, actual: u64) -> i64 {
    let delta = i128::from(estimated) - i128::from(actual);
    delta.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// Counts tokens with the embedded `cl100k_base` vocabulary.
///
/// The estimator owns no mutable state and performs no I/O.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokenEstimator;

impl TokenEstimator {
    /// Create an estimator backed by the embedded vocabulary.
    pub fn new() -> Self {
        Self
    }

    /// Count the tokens in `text`.
    pub fn count_text(&self, text: &str) -> u64 {
        u64::try_from(
            tiktoken_rs::cl100k_base_singleton()
                .encode_ordinary(text)
                .len(),
        )
        .unwrap_or(u64::MAX)
    }

    /// Count the tokens in a compact JSON encoding of `value`.
    pub fn count_json(&self, value: &Value) -> u64 {
        serde_json::to_string(value).map_or(0, |json| self.count_text(&json))
    }

    /// Count one message as compact JSON, including tool calls and results.
    pub fn count_message(&self, message: &Message) -> u64 {
        serde_json::to_string(message).map_or(0, |json| self.count_text(&json))
    }

    /// Count one tool definition, including its schema.
    pub fn tool_spec_tokens(&self, tool: &ToolSpec) -> u64 {
        self.count_text(&tool.name)
            .saturating_add(self.count_text(&tool.description))
            .saturating_add(self.tool_schema_tokens(tool))
    }

    /// Count only a tool's JSON schema, for the 4k `tool_search` decision.
    pub fn tool_schema_tokens(&self, tool: &ToolSpec) -> u64 {
        self.count_json(&tool.schema)
    }

    /// Estimate every part of `request` and its output reserve.
    ///
    /// Everything before the last user message is history; the last user
    /// message and the tool exchange after it are the current turn.
    pub fn estimate(&self, request: &ChatRequest) -> TokenEstimate {
        let system = self.count_text(&request.system);
        let tools = request
            .tools
            .iter()
            .map(|tool| self.tool_spec_tokens(tool))
            .fold(0, u64::saturating_add);
        let split = request
            .messages
            .iter()
            .rposition(|message| message.role == Role::User)
            .unwrap_or(request.messages.len());
        let history = request.messages[..split]
            .iter()
            .map(|message| self.count_message(message))
            .fold(0, u64::saturating_add);
        let current_turn = request.messages[split..]
            .iter()
            .map(|message| self.count_message(message))
            .fold(
                self.count_text(&request.dynamic_environment),
                u64::saturating_add,
            );
        let output_reserve = u64::from(request.max_output).min(OUTPUT_RESERVE_CAP);
        let total = system
            .saturating_add(tools)
            .saturating_add(history)
            .saturating_add(current_turn)
            .saturating_add(output_reserve);
        TokenEstimate {
            system,
            tools,
            history,
            current_turn,
            output_reserve,
            total,
        }
    }
}

#[cfg(test)]
mod tests;
