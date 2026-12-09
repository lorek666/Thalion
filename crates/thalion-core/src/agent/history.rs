use std::sync::{Arc, Mutex, PoisonError};

use time::OffsetDateTime;
use ulid::Ulid;

use crate::context::compactor::ContextWindow;
use crate::event::{EVENT_VERSION, Event, EventMeta, project_tool_proposed};
use crate::session::{ContextWindowId, Message, Part, Role, TaskOutcome};
use crate::store::NewMessage;
use crate::telemetry::TaskTelemetry;
use crate::tool::ToolCtx;

/// Append-only conversation and durable-event projection for one session.
#[derive(Default)]
pub struct SessionHistory {
    pub(super) messages: Vec<Message>,
    journal: Arc<Mutex<Journal>>,
    pub(super) telemetry: TaskTelemetry,
    public_outputs: Vec<usize>,
    restored: bool,
    pub(super) active_window: Option<ActiveWindow>,
}

/// The summary replaces an older prefix only in the request projection. Its
/// retained messages always come from current display indices, not a cloned
/// tail that could overwrite decisions or results appended during a summary.
pub(super) struct ActiveWindow {
    pub(super) window: ContextWindow,
    pub(super) retained_from: usize,
    pub(super) summary: Message,
}

pub(super) struct RequestProjection {
    pub(super) messages: Vec<Message>,
    pub(super) current_turn_at: usize,
}

#[derive(Default)]
struct Journal {
    events: Vec<Event>,
    seq: u64,
}

type Observer = dyn FnMut(&Event) + Send;

const MAX_RESUMABLE_TEXT: usize = 16 * 1024;

fn safe_text_char(ch: char) -> bool {
    !ch.is_control() || matches!(ch, '\n' | '\r' | '\t')
}

/// Appends task events and forwards them to the application observer.
#[derive(Clone)]
pub struct ToolEventSink {
    journal: Arc<Mutex<Journal>>,
    observer: Arc<Mutex<Observer>>,
    session_id: Arc<str>,
    task_id: Arc<str>,
}

impl SessionHistory {
    /// The append-only conversation displayed to the user.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Restore only even, complete text pairs whose canonical provenance was
    /// verified by the application. Never hydrate tool state or an old window.
    pub fn from_resumable_text(messages: Vec<Message>) -> Option<Self> {
        if messages.is_empty() || !messages.len().is_multiple_of(2) {
            return None;
        }
        for pair in messages.as_chunks::<2>().0 {
            if pair[0].role != Role::User
                || pair[1].role != Role::Assistant
                || pair.iter().any(|message| {
                    message.interrupted
                        || !matches!(message.parts.as_slice(), [Part::Text(text)] if !text.trim().is_empty() && text.len() <= MAX_RESUMABLE_TEXT && text.chars().all(safe_text_char))
                })
            {
                return None;
            }
        }
        Some(Self {
            messages,
            restored: true,
            ..Self::default()
        })
    }

    /// Produce this completed task's single private, redacted, resumable text
    /// pair. Public references mark the whole task unsuitable for re-use.
    /// Keep the existing in-memory display and provider-private Parts unchanged.
    pub fn resumable_text(
        &self,
        start: usize,
        finish: &crate::event::TaskFinished,
        workspace: &std::path::Path,
    ) -> Option<[NewMessage; 2]> {
        if finish.outcome != TaskOutcome::Completed
            || self
                .public_outputs
                .last()
                .is_some_and(|index| *index >= start)
        {
            return None;
        }
        let task_id = finish.meta.task_id.as_ref()?;
        let messages = self.messages.get(start..)?;
        let user = messages
            .first()
            .filter(|message| message.role == Role::User)?;
        let answer = messages
            .last()
            .filter(|message| message.role == Role::Assistant)?;
        let journal = self.journal.lock().unwrap_or_else(PoisonError::into_inner);
        let mut own = journal
            .events
            .iter()
            .rev()
            .take_while(|event| event.meta().task_id.as_ref() == Some(task_id));
        let assistant_event = own.find(|event| {
            matches!(event,
            Event::AssistantMessage(record) if !record.has_tool_calls && !record.interrupted)
        })?;
        let user_event = own.find(|event| matches!(event, Event::UserMessage(_)))?;
        let window = self
            .window_id()
            .cloned()
            .unwrap_or_else(ContextWindowId::new);
        let new_row = |message: &Message, source: &Event| {
            // Do not extract anything from tool parts for the resumable copy.
            let [Part::Text(text)] = message.parts.as_slice() else {
                return None;
            };
            if message.interrupted || text.trim().is_empty() || text.len() > MAX_RESUMABLE_TEXT {
                return None;
            }
            let text = crate::telemetry::redact(text, workspace)
                .chars()
                .filter(|ch| safe_text_char(*ch))
                .collect::<String>();
            if text.trim().is_empty() || text.len() > MAX_RESUMABLE_TEXT {
                return None;
            }
            Some(
                NewMessage::new(
                    window.clone(),
                    Message {
                        role: message.role,
                        parts: vec![Part::Text(text)],
                        interrupted: false,
                    },
                    source.meta().ts,
                )
                .with_event(source.clone()),
            )
        };
        Some([
            new_row(user, user_event)?,
            new_row(answer, assistant_event)?,
        ])
    }

    pub(super) fn push_observation(&mut self, message: Message, public_data: bool) {
        if public_data {
            self.public_outputs.push(self.messages.len());
        }
        self.messages.push(message);
    }

    pub(super) fn messages_for_request(
        &self,
        task_start: usize,
        allow_current_public: bool,
    ) -> RequestProjection {
        self.project(
            self.active_window.as_ref(),
            task_start,
            allow_current_public.then_some(task_start),
        )
    }

    /// A reusable window never receives webpage observations or derived
    /// answers, including ones created in the currently running task.
    pub(super) fn messages_for_compaction(&self, task_start: usize) -> RequestProjection {
        self.project(self.active_window.as_ref(), task_start, None)
    }

    pub(super) fn projected_window(
        &self,
        window: &ActiveWindow,
        task_start: usize,
    ) -> RequestProjection {
        self.project(Some(window), task_start, None)
    }

    pub(super) fn window_id(&self) -> Option<&ContextWindowId> {
        self.active_window.as_ref().map(|active| &active.window.id)
    }

    pub(super) fn window_start(&self) -> usize {
        self.active_window
            .as_ref()
            .map_or(0, |active| active.retained_from)
    }

    /// Translate a split in the projected messages to the original history.
    pub(super) fn retained_from(&self, split: usize) -> Option<usize> {
        let retained = self
            .window_start()
            .checked_add(split.checked_sub(usize::from(self.active_window.is_some()))?)?;
        (retained < self.messages.len()).then_some(retained)
    }

    fn project(
        &self,
        window: Option<&ActiveWindow>,
        task_start: usize,
        allow_public_from: Option<usize>,
    ) -> RequestProjection {
        let start = window.map_or(0, |active| active.retained_from);
        let mut messages = self.messages[start..].to_vec();
        for &index in &self.public_outputs {
            if index < start {
                continue;
            }
            if allow_public_from.is_some_and(|allowed| index >= allowed) {
                break;
            }
            for part in &mut messages[index - start].parts {
                if let Part::Text(text) | Part::ToolResult { content: text, .. } = part {
                    *text = "Earlier untrusted public reference omitted.".into();
                }
            }
        }
        let current_turn_at = task_start.saturating_sub(start).min(messages.len());
        if let Some(active) = window {
            messages.insert(0, active.summary.clone());
        }
        RequestProjection {
            messages,
            current_turn_at: current_turn_at + usize::from(window.is_some()),
        }
    }

    /// Snapshot of stored events in session order, excluding live text deltas.
    pub fn events(&self) -> Vec<Event> {
        self.journal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .events
            .clone()
    }

    /// Transfer the just-completed task's bounded telemetry to the caller.
    pub fn take_task_telemetry(&mut self) -> TaskTelemetry {
        std::mem::take(&mut self.telemetry)
    }

    pub(super) fn has_events(&self) -> bool {
        self.restored
            || !self
                .journal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .events
                .is_empty()
    }

    pub(super) fn sink(
        &self,
        ctx: &ToolCtx,
        observer: impl FnMut(&Event) + Send + 'static,
    ) -> ToolEventSink {
        ToolEventSink {
            journal: self.journal.clone(),
            observer: Arc::new(Mutex::new(observer)),
            session_id: Arc::from(ctx.session_id.as_str()),
            task_id: Arc::from(ctx.task_id.as_str()),
        }
    }
}

impl ToolEventSink {
    /// Append an event with the next session sequence number, then notify the observer.
    /// A live text delta is forwarded without adding its text to the durable projection.
    pub fn emit(&self, build: impl FnOnce(EventMeta) -> Event) -> Event {
        let mut observer = self.observer.lock().unwrap_or_else(PoisonError::into_inner);
        let event = {
            let mut journal = self.journal.lock().unwrap_or_else(PoisonError::into_inner);
            journal.seq += 1;
            let mut event = build(EventMeta {
                v: EVENT_VERSION,
                id: Ulid::generate(),
                session_id: self.session_id.to_string(),
                task_id: Some(self.task_id.to_string()),
                ts: OffsetDateTime::now_utc(),
                seq: journal.seq,
            });
            if let Event::SessionStarted(start) = &mut event {
                start.meta.task_id = None;
            }
            project_tool_proposed(&mut event);
            event.set_payload_version();
            if !matches!(event, Event::AssistantDelta(_)) {
                journal.events.push(event.clone());
            }
            event
        };
        observer(&event);
        event
    }
}
