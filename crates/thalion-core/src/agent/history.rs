use std::sync::{Arc, Mutex, PoisonError};

use time::OffsetDateTime;
use ulid::Ulid;

use crate::event::{EVENT_VERSION, Event, EventMeta, project_tool_proposed};
use crate::session::{Message, Part};
use crate::telemetry::TaskTelemetry;
use crate::tool::ToolCtx;

/// Append-only conversation and durable-event projection for one session.
#[derive(Default)]
pub struct SessionHistory {
    pub(super) messages: Vec<Message>,
    journal: Arc<Mutex<Journal>>,
    pub(super) telemetry: TaskTelemetry,
    public_outputs: Vec<usize>,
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

    pub(super) fn messages_for_request(&self, task_start: usize) -> Vec<Message> {
        let mut messages = self.messages.clone();
        // Keep public bodies and their derived summaries in display history,
        // but not in a later task's tool-capable model context.
        for &index in self
            .public_outputs
            .iter()
            .take_while(|&&index| index < task_start)
        {
            for part in &mut messages[index].parts {
                match part {
                    Part::Text(text) | Part::ToolResult { content: text, .. } => {
                        *text = "Earlier untrusted public reference omitted.".into();
                    }
                    _ => {}
                }
            }
        }
        messages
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
