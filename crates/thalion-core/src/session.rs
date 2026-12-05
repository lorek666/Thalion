//! Conversation history and how a task ends.

use serde::{Deserialize, Serialize};

use crate::provider::{ProviderErrorKind, ToolCall};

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

/// Which of the four loop limits stopped the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    Steps,
    Duration,
    Tokens,
    /// The same call, with identical arguments, three times in a row.
    RepeatedCalls,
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
    Limit(LimitKind),
    Error(ProviderErrorKind),
}

#[cfg(test)]
mod tests;
