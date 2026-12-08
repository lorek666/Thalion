//! Conversation history and how a task ends.

use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::provider::{ProviderErrorKind, ToolCall};

/// Identity of one post-compaction context window.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContextWindowId(String);

impl ContextWindowId {
    /// Generate a fresh ULID.
    pub fn new() -> Self {
        Self(Ulid::generate().to_string())
    }

    /// The identifier as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for ContextWindowId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for ContextWindowId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

impl From<String> for ContextWindowId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for ContextWindowId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Who wrote a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    Tool,
}

/// One entry of the conversation history. History is append-only: an answer
/// that was cut off is kept and marked `interrupted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
    /// Incomplete, because the task was stopped before the message was done.
    pub interrupted: bool,
}

/// A piece of a message. Every `ToolCall` is answered by exactly one
/// `ToolResult`, also when it was refused, cancelled or failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Text(String),
    ToolCall(ToolCall),
    ToolResult {
        tool_call_id: String,
        content: String,
        is_error: bool,
    },
}

/// Which loop limit stopped the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    Steps,
    Duration,
    Tokens,
    /// The same call, with identical arguments, three times in a row.
    RepeatedCalls,
    /// Three consecutive compactions still left the context over its threshold.
    CompactionExhausted,
    /// A limit written by a newer version that this reader does not know.
    #[serde(other)]
    Unknown,
}

/// How a task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutcome {
    Completed,
    LimitReached,
    Cancelled,
    /// The output reached `max_output` before a complete tool call.
    Truncated,
    Error,
}

/// The detail of a task that hit a limit or failed: which limit, or which error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TaskEndKind {
    Error(ProviderErrorKind),
    Limit(LimitKind),
}

#[cfg(test)]
mod tests;
