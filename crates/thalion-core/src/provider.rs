//! The model-facing contract: what a provider is asked and what it returns.

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};

use crate::session::Message;

/// A model service that completes a conversation.
#[async_trait]
pub trait Provider: Send + Sync {
    /// Stable name, as recorded in usage and events.
    fn id(&self) -> &str;
    /// Capability table entry for `model`.
    fn capabilities(&self, model: &str) -> ModelCapabilities;
    /// The models the endpoint offers.
    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError>;
    /// Whether this provider's reported input contains cached tokens. An
    /// ambiguous relay must leave this unknown, not assume a wire dialect.
    fn cache_input_accounting(&self) -> CacheInputAccounting {
        CacheInputAccounting::Unknown
    }
    /// The four compatibility checks, in a fixed order.
    async fn self_check(&self, model: &str) -> SelfCheckReport;
    /// Stream one completion. The arguments of a tool call arrive fully assembled.
    async fn stream(
        &self,
        req: ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError>;
}

/// What one model can do, and where that knowledge comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCapabilities {
    pub context_window: u32,
    pub max_output: u32,
    pub tools: bool,
    pub streaming: bool,
    pub thinking: bool,
    pub image_input: bool,
    pub pdf_input: bool,
    pub prompt_cache: bool,
    /// The context threshold at which input pricing increases, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_step: Option<u32>,
    pub source: CapabilitySource,
}

/// Where a capability entry came from. A user override beats a self-check,
/// which beats the built-in table, which beats the conservative default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySource {
    Builtin,
    SelfCheck,
    UserOverride,
    /// The conservative default: 128k context, 4k output, everything off but streaming.
    Default,
}

/// One item a completion stream produces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamEvent {
    TextDelta(String),
    ToolCall(ToolCall),
    Usage(Usage),
    Done(StopReason),
}

/// The supported interpretations of a provider's raw input token counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheInputAccounting {
    /// The input total already includes cache read and write tokens.
    Inclusive,
    /// Input excludes both cache read and cache write tokens.
    Uncached,
    /// There is not enough evidence to compute a cache-hit denominator.
    Unknown,
}

/// Token counts of one model call, as the provider reports them.
/// `None` means no count was reported; `Some(0)` is an explicit zero.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_output: Option<u64>,
    /// The provider's explicit total, when supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

impl Usage {
    /// D17 hit rate for an observation with an explicit compatible denominator.
    /// An unreported value or empty denominator is not a zero-percent observation.
    pub fn cache_hit_rate(&self, basis: CacheInputAccounting) -> Option<f64> {
        let (read, input) =
            cache_ratio_counts(basis, self.input, self.cached_input, self.cache_write_input)?;
        Some(read as f64 / input as f64)
    }
}

pub(crate) fn cache_ratio_counts(
    basis: CacheInputAccounting,
    input: Option<u64>,
    read: Option<u64>,
    write: Option<u64>,
) -> Option<(u128, u128)> {
    let input = u128::from(input?);
    let read = u128::from(read?);
    let denom = match basis {
        CacheInputAccounting::Uncached => input + read + u128::from(write?),
        CacheInputAccounting::Inclusive
            if read + u128::from(write.unwrap_or_default()) <= input =>
        {
            input
        }
        CacheInputAccounting::Inclusive | CacheInputAccounting::Unknown => return None,
    };
    (denom > 0).then_some((read, denom))
}

/// Why a model call failed. Never carries the API key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    #[error("the base URL is not a valid endpoint")]
    BadUrl,
    #[error("the API key was rejected")]
    InvalidKey,
    #[error("the account has no remaining balance")]
    InsufficientBalance,
    #[error("the provider is rate limiting requests")]
    RateLimited,
    #[error("the request timed out")]
    Timeout,
    #[error("the request exceeded the model's context window")]
    ContextOverflow,
    #[error("the provider does not support this: {0}")]
    Unsupported(String),
    /// The status code, with a detail that is not shown to users.
    #[error("the provider answered with HTTP {0}")]
    Http(u16, String),
    #[error("the connection failed: {0}")]
    Network(String),
    /// Safe to retry before the first stream event. Contains only parsed delay metadata.
    #[error("{source}")]
    Retryable {
        source: Box<ProviderError>,
        retry_after: Option<std::time::Duration>,
    },
}

/// The category of a [`ProviderError`], without any detail, safe to keep in events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderErrorKind {
    BadUrl,
    InvalidKey,
    InsufficientBalance,
    RateLimited,
    Timeout,
    ContextOverflow,
    Unsupported,
    Http,
    Network,
}

impl ProviderError {
    /// A safe classification without provider-supplied diagnostic text.
    pub fn category(&self) -> ProviderErrorKind {
        match self {
            ProviderError::BadUrl => ProviderErrorKind::BadUrl,
            ProviderError::InvalidKey => ProviderErrorKind::InvalidKey,
            ProviderError::InsufficientBalance => ProviderErrorKind::InsufficientBalance,
            ProviderError::RateLimited => ProviderErrorKind::RateLimited,
            ProviderError::Timeout => ProviderErrorKind::Timeout,
            ProviderError::ContextOverflow => ProviderErrorKind::ContextOverflow,
            ProviderError::Unsupported(_) => ProviderErrorKind::Unsupported,
            ProviderError::Http(..) => ProviderErrorKind::Http,
            ProviderError::Network(_) => ProviderErrorKind::Network,
            ProviderError::Retryable { source, .. } => source.category(),
        }
    }
}

/// One completion request, assembled in cache-friendly order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatRequest {
    pub model: String,
    pub system: String,
    pub messages: Vec<Message>,
    /// Ephemeral host context sent after the current turn, never part of history.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dynamic_environment: String,
    /// Already sorted by name.
    pub tools: Vec<ToolSpec>,
    pub max_output: u32,
    /// OpenAI's `prompt_cache_key`, set to the session id.
    pub cache_key: Option<String>,
}

/// One tool offered to the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema: serde_json::Value,
}

/// One tool call the model proposed. `id` is the one the provider gave, or a
/// generated one when the provider gave none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Complete arguments.
    pub args: serde_json::Value,
    /// Provider-private replay metadata, opaque to the core loop. Gemini uses
    /// it for the raw `functionCall` part, including `thoughtSignature`.
    /// Providers must replay the original part instead of rebuilding it from
    /// `id`, `name` and `args`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_state: Option<serde_json::Value>,
}

/// Why the model stopped answering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    ContentFilter,
    Other(String),
}

/// One entry of the model list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub context_window: Option<u32>,
}

/// The result of the four compatibility checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfCheckReport {
    /// Exactly four items: tools, streaming, long context, prompt cache.
    pub items: Vec<SelfCheckItem>,
}

/// The result of one compatibility check. `detail_key` names the text shown
/// to the user; the raw error stays out of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfCheckItem {
    pub kind: SelfCheckKind,
    pub passed: bool,
    pub detail_key: String,
}

/// The four compatibility checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelfCheckKind {
    Tools,
    Streaming,
    LongContext,
    PromptCache,
}

#[cfg(test)]
mod tests;
