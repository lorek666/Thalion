use std::sync::{Arc, Mutex, PoisonError};

use time::OffsetDateTime;
use ulid::Ulid;

use crate::context::compactor::ContextWindow;
use crate::event::{EVENT_VERSION, Event, EventMeta, project_tool_proposed};
use crate::session::{ContextWindowId, Message, Part};
use crate::telemetry::TaskTelemetry;
use crate::tool::ToolCtx;

/// Append-only conversation and durable-event projection for one session.
#[derive(Default)]
pub struct SessionHistory {
    pub(super) messages: Vec<Message>,
    journal: Arc<Mutex<Journal>>,
    pub(super) telemetry: TaskTelemetry,
    public_outputs: Vec<usize>,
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
        !self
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
