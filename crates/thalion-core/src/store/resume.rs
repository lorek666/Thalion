//! Session resume without model calls or side-effect replay.

use std::collections::{BTreeMap, BTreeSet};

use time::OffsetDateTime;

use super::{NewMessage, Store, StoreError, StoredMessage, TaskStatus};
use crate::event::Event;
use crate::session::{ContextWindowId, Message, Part, Role};

/// The text used when a crash left a proposed tool call without a result.
pub const UNKNOWN_TOOL_RESULT_CONTENT: &str = "result_unknown: the process stopped before the tool result was recorded; the call was not replayed";

/// A resumed session, with any repaired tool results called out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeReport {
    pub messages: Vec<StoredMessage>,
    pub appended_results: Vec<StoredMessage>,
}

struct CallSite {
    id: String,
    message_id: String,
    context_window_id: ContextWindowId,
    order: u64,
}

impl Store {
    /// Restore a session and repair dangling tool calls for interrupted tasks.
    ///
    /// This only reads the database and appends a synthetic tool result. It
    /// never calls a model, dispatches a tool, or replays a side effect.
    pub fn resume_session(
        &mut self,
        session_id: &str,
        now: OffsetDateTime,
    ) -> Result<ResumeReport, StoreError> {
        let mut calls = BTreeMap::<String, CallSite>::new();
        let mut results = BTreeMap::<String, u64>::new();
        let mut order = 0_u64;
        for message in self.session_messages(session_id)? {
            for part in message.message.parts {
                match part {
                    Part::ToolCall(call) => {
                        if calls.contains_key(&call.id) {
                            return Err(StoreError::DuplicateToolCall(call.id));
                        }
                        calls.insert(
                            call.id.clone(),
                            CallSite {
                                id: call.id,
                                message_id: message.id.clone(),
                                context_window_id: message.context_window_id.clone(),
                                order,
                            },
                        );
                    }
                    Part::ToolResult { tool_call_id, .. } => {
                        if results.contains_key(&tool_call_id) {
                            return Err(StoreError::DuplicateToolResult(tool_call_id));
                        }
                        results.insert(tool_call_id, order);
                    }
                    Part::Text(_) => {}
                }
                order = order.saturating_add(1);
            }
        }

        for (tool_call_id, result_order) in &results {
            let Some(call) = calls.get(tool_call_id) else {
                return Err(StoreError::OrphanToolResult(tool_call_id.clone()));
            };
            if *result_order < call.order {
                return Err(StoreError::ToolResultBeforeCall(tool_call_id.clone()));
            }
        }

        let task_ids = call_task_ids(&calls, &self.events(session_id)?)?;
        let mut dangling = Vec::new();
        for (id, call) in &calls {
            if results.contains_key(id) {
                continue;
            }
            let Some(task_id) = task_ids.get(id) else {
                return Err(StoreError::ToolCallTaskMissing(id.clone()));
            };
            let interrupted = self
                .task(task_id)?
                .is_none_or(|task| task.status != TaskStatus::Running);
            if interrupted {
                dangling.push(call);
            }
        }
        dangling.sort_by_key(|call| call.order);

        let mut repaired = Vec::new();
        if !dangling.is_empty() {
            let messages = dangling
                .iter()
                .map(|call| {
                    NewMessage::new(
                        call.context_window_id.clone(),
                        Message {
                            role: Role::Tool,
                            parts: vec![Part::ToolResult {
                                tool_call_id: call.id.clone(),
                                content: UNKNOWN_TOOL_RESULT_CONTENT.to_owned(),
                                is_error: true,
                            }],
                            interrupted: false,
                        },
                        now,
                    )
                })
                .collect();
            repaired = self
                .append_messages(session_id, messages)?
                .into_iter()
                .map(|appended| appended.message)
                .collect();
        }

        self.sync_tool_calls(session_id)?;
        Ok(ResumeReport {
            messages: self.session_messages(session_id)?,
            appended_results: repaired,
        })
    }
}

fn call_task_ids(
    calls: &BTreeMap<String, CallSite>,
    events: &[Event],
) -> Result<BTreeMap<String, String>, StoreError> {
    let mut task_ids = BTreeMap::<String, BTreeSet<String>>::new();
    for event in events {
        let Some(task_id) = event.meta().task_id.as_ref() else {
            continue;
        };
        match event {
            Event::AssistantMessage(message) => {
                for (id, call) in calls {
                    if call.message_id == message.message_id {
                        task_ids
                            .entry(id.clone())
                            .or_default()
                            .insert(task_id.clone());
                    }
                }
            }
            Event::ToolProposed(proposed) => {
                add_task_id(&mut task_ids, &proposed.tool_call_id, task_id);
            }
            Event::PermissionDecided(decided) => {
                add_task_id(&mut task_ids, &decided.tool_call_id, task_id);
            }
            Event::ToolStarted(started) => {
                add_task_id(&mut task_ids, &started.tool_call_id, task_id);
            }
            Event::ToolFinished(finished) => {
                add_task_id(&mut task_ids, &finished.tool_call_id, task_id);
            }
            _ => {}
        }
    }
    let mut resolved = BTreeMap::new();
    for (id, values) in task_ids {
        if values.len() > 1 {
            return Err(StoreError::ToolCallTaskMismatch(id));
        }
        if let Some(task_id) = values.into_iter().next() {
            resolved.insert(id, task_id);
        }
    }
    Ok(resolved)
}

fn add_task_id(
    task_ids: &mut BTreeMap<String, BTreeSet<String>>,
    tool_call_id: &str,
    task_id: &str,
) {
    task_ids
        .entry(tool_call_id.to_owned())
        .or_default()
        .insert(task_id.to_owned());
}

#[cfg(test)]
mod tests;
