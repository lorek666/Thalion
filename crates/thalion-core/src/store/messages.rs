//! Append-only conversation messages and their matching lifecycle events.

use std::collections::HashMap;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use ulid::Ulid;

use super::events::append_event_in_transaction;
use super::{DATABASE_FILE, Store, StoreError};
use crate::event::Event;
use crate::session::{ContextWindowId, Message, Part, Role};

/// One message to append. The store generates the message ID.
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub context_window_id: ContextWindowId,
    pub message: Message,
    pub created_at: OffsetDateTime,
    /// A user or assistant lifecycle event; tool messages have none.
    pub event: Option<Event>,
}

impl NewMessage {
    /// A message without a lifecycle event.
    pub fn new(
        context_window_id: impl Into<ContextWindowId>,
        message: Message,
        created_at: OffsetDateTime,
    ) -> Self {
        Self {
            context_window_id: context_window_id.into(),
            message,
            created_at,
            event: None,
        }
    }

    /// Attach the lifecycle event written atomically with this message.
    pub fn with_event(mut self, event: Event) -> Self {
        self.event = Some(event);
        self
    }
}

/// One row of `messages`, with its complete serialized message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredMessage {
    pub id: String,
    pub session_id: String,
    pub seq: u64,
    pub role: Role,
    pub message: Message,
    pub context_window_id: ContextWindowId,
    pub created_at: String,
}

/// A message plus the lifecycle event committed in the same transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppendedMessage {
    pub message: StoredMessage,
    pub event: Option<Event>,
}

impl Store {
    /// Append messages in order and return the generated IDs.
    ///
    /// The whole batch is one transaction. Each user or assistant message must
    /// carry its matching lifecycle event; the store replaces that event's
    /// `message_id` and derived fields with the durable values. Tool messages
    /// carry no event.
    pub fn append_messages(
        &mut self,
        session_id: &str,
        messages: Vec<NewMessage>,
    ) -> Result<Vec<AppendedMessage>, StoreError> {
        if messages.is_empty() {
            return Ok(Vec::new());
        }
        let _writer = self.history_writer()?;
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM messages WHERE session_id = ?1",
            [session_id],
            |row| row.get(0),
        )?;
        let mut next_seq = u64::try_from(current)
            .map_err(|_| StoreError::SequenceOverflow)?
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        let mut last_event_sequence = HashMap::new();
        let mut appended = Vec::with_capacity(messages.len());
        for new_message in messages {
            let NewMessage {
                context_window_id,
                message,
                created_at,
                event,
            } = new_message;
            validate_event(session_id, &message, event.as_ref())?;
            let id = Ulid::generate().to_string();
            let role = role_name(message.role);
            let content_json = serde_json::to_string(&message)?;
            let created_at_text = created_at.format(&Rfc3339)?;
            transaction.execute(
                "INSERT INTO messages
                 (id, session_id, seq, role, content_json, context_window_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    id.as_str(),
                    session_id,
                    i64::try_from(next_seq).map_err(|_| StoreError::SequenceOverflow)?,
                    role,
                    content_json.as_str(),
                    context_window_id.as_str(),
                    created_at_text.as_str(),
                ],
            )?;
            let event = match event {
                Some(mut event) => {
                    prepare_message_event(&id, &message, &mut event);
                    Some(append_event_in_transaction(
                        &transaction,
                        &mut event,
                        &mut last_event_sequence,
                    )?)
                }
                None => None,
            };
            appended.push(AppendedMessage {
                message: StoredMessage {
                    id,
                    session_id: session_id.to_owned(),
                    seq: next_seq,
                    role: message.role,
                    message,
                    context_window_id,
                    created_at: created_at_text,
                },
                event,
            });
            next_seq = next_seq
                .checked_add(1)
                .ok_or(StoreError::SequenceOverflow)?;
        }
        transaction.commit()?;
        Ok(appended)
    }

    /// Append one message.
    pub fn append_message(
        &mut self,
        session_id: &str,
        message: NewMessage,
    ) -> Result<AppendedMessage, StoreError> {
        let mut appended = self.append_messages(session_id, vec![message])?;
        appended.pop().ok_or(StoreError::WorkerStopped)
    }

    /// Read a session's history in sequence order.
    pub fn session_messages(&self, session_id: &str) -> Result<Vec<StoredMessage>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT id, session_id, seq, role, content_json, context_window_id, created_at
             FROM messages WHERE session_id = ?1 ORDER BY seq",
        )?;
        let rows = statement.query_map([session_id], raw_message_from_row)?;
        let mut messages = Vec::new();
        for row in rows {
            messages.push(stored_message(row?)?);
        }
        Ok(messages)
    }

    /// Read a bounded, lifecycle-linked text tail of an existing session.
    /// This never creates, migrates, or recovers a database.
    pub fn existing_text_session_tail(
        home: &std::path::Path,
        session_id: &str,
        workspace: &str,
        provider: &str,
        model: &str,
        max_messages: u16,
    ) -> Result<Option<Vec<StoredMessage>>, StoreError> {
        if max_messages == 0 || max_messages > 128 || !max_messages.is_multiple_of(2) {
            return Err(StoreError::MessageEventMismatch);
        }
        let mut connection = Connection::open_with_flags(
            home.join(DATABASE_FILE),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        connection.busy_timeout(std::time::Duration::from_secs(2))?;
        let transaction = connection.transaction()?;
        let matching: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions
                WHERE id = ?1 AND workspace = ?2 AND provider = ?3 AND model = ?4)",
            params![session_id, workspace, provider, model],
            |row| row.get(0),
        )?;
        if !matching {
            return Ok(None);
        }
        let mut query = transaction.prepare(
            "SELECT m.id, m.session_id, m.seq, m.role,
                    CASE WHEN length(CAST(m.content_json AS BLOB)) <= 35000 THEN m.content_json END,
                    m.context_window_id, m.created_at,
                    (SELECT CASE WHEN count(*) = 1 THEN min(e.task_id) END
                     FROM events e
                     WHERE e.session_id = m.session_id AND e.task_id IS NOT NULL
                       AND json_extract(e.payload_json, '$.message_id') = m.id
                       AND ((m.role = 'user' AND e.type = 'user_message')
                         OR (m.role = 'assistant' AND e.type = 'assistant_message'
                           AND json_extract(e.payload_json, '$.has_tool_calls') = 0
                           AND json_extract(e.payload_json, '$.interrupted') = 0)))
             FROM messages m WHERE m.session_id = ?1 ORDER BY m.seq DESC LIMIT ?2",
        )?;
        let mut rows = query.query(params![session_id, max_messages])?;
        let mut messages = Vec::new();
        while let Some(assistant) = rows.next()? {
            let link: Option<String> = assistant.get(7)?;
            let assistant = stored_message(raw_message_from_row(assistant)?)?;
            let Some(user) = rows.next()? else {
                return Err(StoreError::MessageEventMismatch);
            };
            let user_link: Option<String> = user.get(7)?;
            let user = stored_message(raw_message_from_row(user)?)?;
            if user.role != Role::User
                || assistant.role != Role::Assistant
                || link.is_none()
                || link != user_link
            {
                return Err(StoreError::MessageEventMismatch);
            }
            messages.extend([assistant, user]);
        }
        messages.reverse();
        Ok(Some(messages))
    }

    /// Read one message by ID.
    pub fn message(&self, id: &str) -> Result<Option<StoredMessage>, StoreError> {
        let raw = self
            .conn
            .query_row(
                "SELECT id, session_id, seq, role, content_json, context_window_id, created_at
                 FROM messages WHERE id = ?1",
                [id],
                raw_message_from_row,
            )
            .optional()?;
        raw.map(stored_message).transpose()
    }
}

struct RawMessage {
    id: String,
    session_id: String,
    seq: i64,
    role: String,
    content_json: String,
    context_window_id: String,
    created_at: String,
}

fn raw_message_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawMessage> {
    Ok(RawMessage {
        id: row.get(0)?,
        session_id: row.get(1)?,
        seq: row.get(2)?,
        role: row.get(3)?,
        content_json: row.get(4)?,
        context_window_id: row.get(5)?,
        created_at: row.get(6)?,
    })
}

fn stored_message(raw: RawMessage) -> Result<StoredMessage, StoreError> {
    let seq = u64::try_from(raw.seq).map_err(|_| StoreError::SequenceOverflow)?;
    let role = parse_role(&raw.id, &raw.role)?;
    let message: Message = serde_json::from_str(&raw.content_json)?;
    if role != message.role {
        return Err(StoreError::MessageRoleMismatch {
            id: raw.id,
            stored: raw.role,
            content: role_name(message.role).to_owned(),
        });
    }
    Ok(StoredMessage {
        id: raw.id,
        session_id: raw.session_id,
        seq,
        role,
        message,
        context_window_id: ContextWindowId::from(raw.context_window_id),
        created_at: raw.created_at,
    })
}

fn validate_event(
    session_id: &str,
    message: &Message,
    event: Option<&Event>,
) -> Result<(), StoreError> {
    let matches = matches!(
        (message.role, event),
        (Role::User, Some(Event::UserMessage(_)))
            | (Role::Assistant, Some(Event::AssistantMessage(_)))
            | (Role::Tool, None)
    );
    if !matches {
        return Err(StoreError::MessageEventMismatch);
    }
    if let Some(event) = event {
        let actual = event.meta().session_id.clone();
        if actual != session_id {
            return Err(StoreError::EventSessionMismatch {
                expected: session_id.to_owned(),
                actual,
            });
        }
    }
    Ok(())
}

fn prepare_message_event(id: &str, message: &Message, event: &mut Event) {
    let chars = message_chars(message);
    let has_tool_calls = message
        .parts
        .iter()
        .any(|part| matches!(part, Part::ToolCall(_)));
    match event {
        Event::UserMessage(user) => {
            user.message_id = id.to_owned();
            user.chars = chars;
        }
        Event::AssistantMessage(assistant) => {
            assistant.message_id = id.to_owned();
            assistant.chars = chars;
            assistant.has_tool_calls = has_tool_calls;
            assistant.interrupted = message.interrupted;
        }
        _ => {}
    }
}

fn message_chars(message: &Message) -> u64 {
    message
        .parts
        .iter()
        .map(|part| match part {
            Part::Text(text) => text.chars().count() as u64,
            _ => 0,
        })
        .sum()
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

fn parse_role(id: &str, stored: &str) -> Result<Role, StoreError> {
    match stored {
        "user" => Ok(Role::User),
        "assistant" => Ok(Role::Assistant),
        "tool" => Ok(Role::Tool),
        other => Err(StoreError::InvalidMessageRole(
            id.to_owned(),
            other.to_owned(),
        )),
    }
}

#[cfg(test)]
mod tests;
