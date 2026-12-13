//! Everything that happened in a session, in order.
//!
//! An event is stored as one JSON object per line. `type` and the fields of
//! [`EventMeta`] sit at the top level, next to the payload. A field that does
//! not apply is left out rather than written as `null`.

use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::path::PathBuf;
use time::OffsetDateTime;
use ulid::Ulid;

use crate::permission::{DecisionKind, DenyReason, Risk};
use crate::provider::{ProviderErrorKind, Usage};
use crate::session::{ContextWindowId, LimitKind, TaskEndKind, TaskOutcome};
use crate::tool::{CheckpointOp, EffectState, EffectTarget, ResultKind, ToolErrorCode};

/// Version of event payloads that have not changed.
pub const EVENT_VERSION: u32 = 1;
/// The first version with optional provider usage counts.
pub const USAGE_RECORDED_VERSION: u32 = 2;

/// The fields every event carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventMeta {
    /// Version of this event's payload, starting at 1.
    pub v: u32,
    pub id: Ulid,
    pub session_id: String,
    /// Missing for events that happen outside any task, such as `session_started`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// RFC 3339.
    #[serde(with = "time::serde::rfc3339")]
    pub ts: OffsetDateTime,
    /// Increases by one within a session.
    pub seq: u64,
}

/// One thing that happened. The events of a tool call are linked by `tool_call_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    SessionStarted(SessionStarted),
    UserMessage(UserMessage),
    /// Streamed to the interface only; never stored.
    AssistantDelta(AssistantDelta),
    AssistantMessage(AssistantMessage),
    /// The model proposed a call. File bodies stay in the private messages.
    ToolProposed(ToolProposed),
    /// A call that was refused never reaches [`Event::ToolStarted`].
    PermissionDecided(PermissionDecided),
    /// Recorded, and flushed to the task journal, before anything changes.
    EffectIntended(EffectIntended),
    ToolStarted(ToolStarted),
    ToolFinished(ToolFinished),
    CheckpointCreated(CheckpointCreated),
    UsageRecorded(UsageRecorded),
    Compacted(Compacted),
    LimitReached(LimitReached),
    TaskFinished(TaskFinished),
    UndoApplied(UndoApplied),
    MemorySuperseded(MemorySuperseded),
    Error(ErrorEvent),
}

/// Keep only supported replay metadata in diagnostics; the original Part stays
/// in the private assistant message. Tool arguments and provider extensions
/// (including streamed argument fragments) are not diagnostic metadata.
pub(crate) fn project_provider_state(state: &Value) -> Option<Value> {
    let state = state.as_object()?;
    let mut projected = Map::new();
    copy_string_metadata(
        state,
        &mut projected,
        &["thoughtSignature", "thought_signature"],
    );
    if let Some(call) = state.get("functionCall").and_then(Value::as_object) {
        let mut discriminator = Map::new();
        copy_string_metadata(call, &mut discriminator, &["name", "id"]);
        if !discriminator.is_empty() {
            projected.insert("functionCall".to_owned(), Value::Object(discriminator));
        }
    }
    (!projected.is_empty()).then_some(Value::Object(projected))
}

fn copy_string_metadata(
    source: &Map<String, Value>,
    target: &mut Map<String, Value>,
    keys: &[&str],
) {
    for &key in keys {
        if let Some(Value::String(value)) = source.get(key)
            && !value.is_empty()
        {
            target.insert(key.to_owned(), Value::String(value.clone()));
        }
    }
}

/// Omit the documented file-body fields from persisted or exported arguments.
pub(crate) fn project_tool_arguments<'a>(tool: &str, args: &'a Value) -> Cow<'a, Value> {
    let body_fields: &[&str] = match tool {
        "write_file" => &["content"],
        "edit_file" => &["old_string", "new_string"],
        _ => return Cow::Borrowed(args),
    };
    let Some(fields) = args.as_object() else {
        return Cow::Owned(Value::Null);
    };
    if !body_fields.iter().any(|key| fields.contains_key(*key)) {
        return Cow::Borrowed(args);
    }
    Cow::Owned(Value::Object(
        fields
            .iter()
            .filter(|(key, _)| !body_fields.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    ))
}

/// Apply the private-message boundary to a tool proposal in place.
pub(crate) fn project_tool_proposed(event: &mut Event) {
    if let Event::ToolProposed(proposed) = event {
        proposed.provider_state = proposed
            .provider_state
            .as_ref()
            .and_then(project_provider_state);
        if let Cow::Owned(args) = project_tool_arguments(&proposed.tool, &proposed.args) {
            proposed.args = args;
        }
    }
}

impl Event {
    /// The stable JSON tag of this event.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SessionStarted(_) => "session_started",
            Self::UserMessage(_) => "user_message",
            Self::AssistantDelta(_) => "assistant_delta",
            Self::AssistantMessage(_) => "assistant_message",
            Self::ToolProposed(_) => "tool_proposed",
            Self::PermissionDecided(_) => "permission_decided",
            Self::EffectIntended(_) => "effect_intended",
            Self::ToolStarted(_) => "tool_started",
            Self::ToolFinished(_) => "tool_finished",
            Self::CheckpointCreated(_) => "checkpoint_created",
            Self::UsageRecorded(_) => "usage_recorded",
            Self::Compacted(_) => "compacted",
            Self::LimitReached(_) => "limit_reached",
            Self::TaskFinished(_) => "task_finished",
            Self::UndoApplied(_) => "undo_applied",
            Self::MemorySuperseded(_) => "memory_superseded",
            Self::Error(_) => "error",
        }
    }

    /// The fields every event carries.
    pub fn meta(&self) -> &EventMeta {
        match self {
            Self::SessionStarted(event) => &event.meta,
            Self::UserMessage(event) => &event.meta,
            Self::AssistantDelta(event) => &event.meta,
            Self::AssistantMessage(event) => &event.meta,
            Self::ToolProposed(event) => &event.meta,
            Self::PermissionDecided(event) => &event.meta,
            Self::EffectIntended(event) => &event.meta,
            Self::ToolStarted(event) => &event.meta,
            Self::ToolFinished(event) => &event.meta,
            Self::CheckpointCreated(event) => &event.meta,
            Self::UsageRecorded(event) => &event.meta,
            Self::Compacted(event) => &event.meta,
            Self::LimitReached(event) => &event.meta,
            Self::TaskFinished(event) => &event.meta,
            Self::UndoApplied(event) => &event.meta,
            Self::MemorySuperseded(event) => &event.meta,
            Self::Error(event) => &event.meta,
        }
    }

    pub(crate) fn set_payload_version(&mut self) {
        let version = if matches!(self, Self::UsageRecorded(_)) {
            USAGE_RECORDED_VERSION
        } else {
            EVENT_VERSION
        };
        self.meta_mut().v = version;
    }

    pub(crate) fn meta_mut(&mut self) -> &mut EventMeta {
        match self {
            Self::SessionStarted(event) => &mut event.meta,
            Self::UserMessage(event) => &mut event.meta,
            Self::AssistantDelta(event) => &mut event.meta,
            Self::AssistantMessage(event) => &mut event.meta,
            Self::ToolProposed(event) => &mut event.meta,
            Self::PermissionDecided(event) => &mut event.meta,
            Self::EffectIntended(event) => &mut event.meta,
            Self::ToolStarted(event) => &mut event.meta,
            Self::ToolFinished(event) => &mut event.meta,
            Self::CheckpointCreated(event) => &mut event.meta,
            Self::UsageRecorded(event) => &mut event.meta,
            Self::Compacted(event) => &mut event.meta,
            Self::LimitReached(event) => &mut event.meta,
            Self::TaskFinished(event) => &mut event.meta,
            Self::UndoApplied(event) => &mut event.meta,
            Self::MemorySuperseded(event) => &mut event.meta,
            Self::Error(event) => &mut event.meta,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStarted {
    pub workspace: PathBuf,
    pub provider: String,
    pub model: String,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserMessage {
    pub message_id: String,
    /// Length of the message; the text itself is not recorded.
    pub chars: u64,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantDelta {
    pub text: String,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantMessage {
    pub message_id: String,
    pub step: u32,
    /// Length of the answer; the text itself is not recorded.
    pub chars: u64,
    pub has_tool_calls: bool,
    pub interrupted: bool,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ToolProposed {
    pub tool_call_id: String,
    pub tool: String,
    pub step: u32,
    pub args: Value,
    /// Provider-private replay metadata; missing in old events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_state: Option<Value>,
    #[serde(flatten)]
    pub meta: EventMeta,
}

impl Serialize for ToolProposed {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        #[derive(Serialize)]
        struct ProjectedToolProposed<'a> {
            tool_call_id: &'a str,
            tool: &'a str,
            step: u32,
            args: &'a Value,
            #[serde(skip_serializing_if = "Option::is_none")]
            provider_state: Option<Value>,
            #[serde(flatten)]
            meta: &'a EventMeta,
        }

        let args = project_tool_arguments(&self.tool, &self.args);
        ProjectedToolProposed {
            tool_call_id: &self.tool_call_id,
            tool: &self.tool,
            step: self.step,
            args: args.as_ref(),
            provider_state: self
                .provider_state
                .as_ref()
                .and_then(project_provider_state),
            meta: &self.meta,
        }
        .serialize(serializer)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionDecided {
    pub tool_call_id: String,
    pub decision: DecisionKind,
    /// Set for `AskUser`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub risk: Option<Risk>,
    /// Set for `Deny`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<DenyReason>,
    /// Set for `AskUser`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_digest: Option<String>,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectIntended {
    pub tool_call_id: String,
    pub approval_digest: String,
    /// Each target with its hash before the change.
    pub targets: Vec<EffectTarget>,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolStarted {
    pub tool_call_id: String,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolFinished {
    pub tool_call_id: String,
    pub is_error: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<ToolErrorCode>,
    /// Set for calls that change something.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect: Option<EffectState>,
    /// Each target with its hash after the change. Set for calls that change something.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub targets: Option<Vec<EffectTarget>>,
    pub result_kind: ResultKind,
    pub bytes: u64,
    pub duration_ms: u64,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointCreated {
    pub tool_call_id: String,
    pub checkpoint_id: String,
    pub op: CheckpointOp,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRecorded {
    pub step: u32,
    pub provider: String,
    pub model: String,
    #[serde(flatten)]
    pub usage: Usage,
    /// The local estimate, next to what the provider reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_input: Option<u64>,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compacted {
    pub context_window_id: ContextWindowId,
    pub before_tokens: u64,
    pub after_tokens: u64,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitReached {
    pub kind: LimitKind,
    pub value: u64,
    pub limit: u64,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskFinished {
    pub outcome: TaskOutcome,
    /// Which limit was hit, or which error ended the task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<TaskEndKind>,
    pub steps: u32,
    pub duration_ms: u64,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoApplied {
    pub target_task_id: String,
    pub files_restored: u32,
    /// Files left alone because they changed again; the user decides about them.
    pub conflicts: u32,
    #[serde(flatten)]
    pub meta: EventMeta,
}

/// A session-scoped replacement records only identities, never the remembered text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySuperseded {
    pub previous_id: Ulid,
    pub replacement_id: Ulid,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorEvent {
    pub kind: ProviderErrorKind,
    /// Names the text shown to the user. The raw error is not recorded.
    pub message_key: String,
    #[serde(flatten)]
    pub meta: EventMeta,
}

#[cfg(test)]
mod tests;
