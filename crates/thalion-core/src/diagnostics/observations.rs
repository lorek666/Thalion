use std::collections::VecDeque;

use crate::event::Event;

use super::{
    DiagnosticArchive, DiagnosticCall, DiagnosticCapabilities, DiagnosticError, DiagnosticEvent,
    DiagnosticIssue, DiagnosticSnapshot, MAX_DIAGNOSTIC_OBSERVATIONS, RECENT_ERROR_LIMIT,
};

/// The bounded observations of one native session. The host owns the workspace
/// and model binding and drops these observations when that binding changes.
pub struct DiagnosticObservations {
    session_id: String,
    last_seq: u64,
    valid: bool,
    events: VecDeque<DiagnosticEvent>,
    calls: Option<VecDeque<DiagnosticCall>>,
    recent_errors: VecDeque<DiagnosticIssue>,
}

impl DiagnosticObservations {
    /// Start observing a newly bound session, before its first event.
    pub fn new(session_id: String) -> Self {
        Self {
            valid: !session_id.is_empty(),
            session_id,
            last_seq: 0,
            events: VecDeque::new(),
            calls: None,
            recent_errors: VecDeque::new(),
        }
    }

    /// Observe an event from the current agent in native emission order.
    /// Reject a snapshot if the event source, order or schema cannot be verified.
    pub fn observe(&mut self, event: &Event) {
        if !self.valid {
            return;
        }
        let meta = event.meta();
        if meta.session_id != self.session_id || meta.seq <= self.last_seq {
            self.valid = false;
            return;
        }
        self.last_seq = meta.seq;
        let (Ok(signal), Ok(issue)) = (
            DiagnosticEvent::from_observed_event(event),
            DiagnosticIssue::from_observed_event(event),
        ) else {
            self.valid = false;
            return;
        };
        if let Some(signal) = signal {
            push_bounded(&mut self.events, signal, MAX_DIAGNOSTIC_OBSERVATIONS);
        }
        if let Some(issue) = issue {
            push_bounded(&mut self.recent_errors, issue, RECENT_ERROR_LIMIT);
        }
    }

    /// Record projected spans after the host commits this session's task telemetry.
    pub fn observe_committed_calls(&mut self, calls: impl IntoIterator<Item = DiagnosticCall>) {
        let retained = self.calls.get_or_insert_with(VecDeque::new);
        for call in calls {
            push_bounded(retained, call, MAX_DIAGNOSTIC_OBSERVATIONS);
        }
    }

    /// Observe the result of a native undo in the bound session.
    pub fn observe_undo(&mut self, restored: bool, conflict: bool) {
        push_bounded(
            &mut self.events,
            DiagnosticEvent::UndoApplied { restored, conflict },
            MAX_DIAGNOSTIC_OBSERVATIONS,
        );
    }

    /// Produce an archive after the host verifies the current binding and the
    /// export authorization. Capabilities must come from the bound model only.
    pub fn build(
        &self,
        capabilities: Option<DiagnosticCapabilities>,
    ) -> Result<DiagnosticArchive, DiagnosticError> {
        if !self.valid {
            return Err(DiagnosticError::InvalidSnapshot);
        }
        let events: Vec<_> = self.events.iter().copied().collect();
        let calls = self
            .calls
            .as_ref()
            .map(|calls| calls.iter().copied().collect::<Vec<_>>());
        let recent_errors: Vec<_> = self.recent_errors.iter().copied().collect();
        DiagnosticArchive::build(DiagnosticSnapshot {
            capabilities,
            events: Some(&events),
            calls: calls.as_deref(),
            recent_errors: Some(&recent_errors),
        })
    }
}

fn push_bounded<Item>(queue: &mut VecDeque<Item>, value: Item, limit: usize) {
    if queue.len() == limit {
        queue.pop_front();
    }
    queue.push_back(value);
}
