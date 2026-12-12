//! The one durable event write path.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::Value;
use time::format_description::well_known::Rfc3339;

use super::{Store, StoreError};
use crate::event::{Event, project_tool_proposed};
use crate::telemetry::redact;

impl Store {
    /// Append one event and assign its session sequence number.
    ///
    /// `assistant_delta` is streamed to the UI only and returns `None`. Every
    /// other event is stored with the whole event JSON in `payload_json`.
    pub fn append_event(&mut self, event: Event) -> Result<Option<Event>, StoreError> {
        Ok(self.append_events([event])?.pop())
    }

    /// Commit a batch atomically and return its durable events in input order.
    /// Sequence numbers are assigned per session. UI-only deltas are skipped.
    pub fn append_events(
        &mut self,
        events: impl IntoIterator<Item = Event>,
    ) -> Result<Vec<Event>, StoreError> {
        let mut durable: Vec<_> = events
            .into_iter()
            .filter(|event| !matches!(event, Event::AssistantDelta(_)))
            .collect();
        if durable.is_empty() {
            return Ok(durable);
        }

        let _writer = self.history_writer()?;
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut last_sequence = HashMap::new();
        for event in &mut durable {
            append_event_in_transaction(&transaction, event, &mut last_sequence)?;
        }
        transaction.commit()?;
        Ok(durable)
    }

    /// Read a session's events in sequence order.
    pub fn events(&self, session_id: &str) -> Result<Vec<Event>, StoreError> {
        let lines = self.stored_event_lines(session_id)?;
        let mut events = Vec::with_capacity(lines.len());
        for line in lines {
            let mut event = serde_json::from_str(&line)?;
            project_tool_proposed(&mut event);
            events.push(event);
        }
        Ok(events)
    }

    /// Read one event by ID.
    pub fn event(&self, id: &str) -> Result<Option<Event>, StoreError> {
        let payload = self
            .conn
            .query_row(
                "SELECT payload_json FROM events WHERE id = ?1",
                params![id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        payload
            .map(|json| {
                let mut event = serde_json::from_str(&json)?;
                project_tool_proposed(&mut event);
                Ok(event)
            })
            .transpose()
    }

    /// Every projected JSON line of a session, oldest first.
    pub fn event_lines(&self, session_id: &str) -> Result<Vec<String>, StoreError> {
        self.events(session_id)?
            .iter()
            .map(event_json_line)
            .collect()
    }

    fn stored_event_lines(&self, session_id: &str) -> Result<Vec<String>, StoreError> {
        let mut statement = self
            .conn
            .prepare("SELECT payload_json FROM events WHERE session_id = ?1 ORDER BY seq")?;
        let rows = statement.query_map(params![session_id], |row| row.get::<_, String>(0))?;
        let mut lines = Vec::new();
        for row in rows {
            lines.push(row?);
        }
        Ok(lines)
    }

    /// A session's projected events as JSONL, without rewriting stored rows.
    pub fn events_jsonl(&self, session_id: &str) -> Result<String, StoreError> {
        let mut output = String::new();
        for line in self.event_lines(session_id)? {
            output.push_str(&line);
            output.push('\n');
        }
        Ok(output)
    }
}

/// Append one event inside an existing transaction, assigning its session
/// sequence number and applying the same redaction/projection as the public
/// event path. Message writes use this to keep their event atomic.
pub(super) fn append_event_in_transaction(
    transaction: &Transaction<'_>,
    event: &mut Event,
    last_sequence: &mut HashMap<String, i64>,
) -> Result<Event, StoreError> {
    if matches!(event, Event::SessionStarted(_) | Event::MemorySuperseded(_)) {
        event.meta_mut().task_id = None;
    }
    if !matches!(event, Event::SessionStarted(_)) {
        project_tool_proposed(event);
        let workspace = session_workspace(transaction, &event.meta().session_id)?;
        match event {
            Event::ToolProposed(proposed) => {
                proposed.args = redact_args(&proposed.args, &workspace)
            }
            Event::UsageRecorded(record) => {
                record.provider = redact(&record.provider, &workspace);
                record.model = redact(&record.model, &workspace);
            }
            _ => {}
        }
    }
    let session_id = event.meta().session_id.clone();
    let previous: i64 = match last_sequence.get(&session_id) {
        Some(seq) => *seq,
        None => transaction.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM events WHERE session_id = ?1",
            [session_id.as_str()],
            |row| row.get(0),
        )?,
    };
    let next_seq = previous
        .checked_add(1)
        .ok_or(StoreError::SequenceOverflow)?;
    last_sequence.insert(session_id, next_seq);
    event.meta_mut().seq = u64::try_from(next_seq).map_err(|_| StoreError::SequenceOverflow)?;
    let payload_json = event_json_line(event)?;
    let meta = event.meta();
    let ts = meta.ts.format(&Rfc3339)?;
    transaction.execute(
        "INSERT INTO events (id, session_id, task_id, seq, type, payload_json, ts)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            meta.id.to_string(),
            meta.session_id.as_str(),
            meta.task_id.as_deref(),
            next_seq,
            event.kind(),
            payload_json.as_str(),
            ts.as_str(),
        ],
    )?;
    if let Event::UsageRecorded(record) = event {
        super::usage::insert_usage(transaction, record)?;
    }
    Ok(event.clone())
}

fn session_workspace(conn: &rusqlite::Connection, session_id: &str) -> Result<PathBuf, StoreError> {
    conn.query_row(
        "SELECT workspace FROM sessions WHERE id = ?1",
        params![session_id],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .map(PathBuf::from)
    .ok_or_else(|| StoreError::SessionNotFound(session_id.to_owned()))
}

/// Serialize one event to the canonical single-line JSON.
pub fn event_json_line(event: &Event) -> Result<String, StoreError> {
    serde_json::to_string(event).map_err(StoreError::from)
}

/// Serialize events as `events.jsonl` using the same canonical function.
pub fn events_to_jsonl(events: &[Event]) -> Result<String, StoreError> {
    let mut output = String::new();
    for event in events {
        output.push_str(&event_json_line(event)?);
        output.push('\n');
    }
    Ok(output)
}

/// Redact every string in tool arguments before the event reaches SQLite.
pub fn redact_args(value: &Value, workspace: &Path) -> Value {
    match value {
        Value::String(text) => Value::String(redact(text, workspace)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| redact_args(item, workspace))
                .collect(),
        ),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| (key.clone(), redact_args(value, workspace)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests;
