use rusqlite::params;
use serde_json::json;
use std::thread;
use tempfile::tempdir;

use super::{NewMessage, Store};
use crate::event::{AssistantMessage, EVENT_VERSION, Event, EventMeta, UserMessage};
use crate::provider::ToolCall;
use crate::session::{ContextWindowId, Message, Part, Role};
use crate::store::AsyncStore;
use crate::store::test_support::{SESSION, WORKSPACE, meta, session_record, timestamp};

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        parts: vec![Part::Text(text.to_owned())],
        interrupted: false,
    }
}

fn assistant_with_call() -> Message {
    Message {
        role: Role::Assistant,
        parts: vec![
            Part::Text("Working".to_owned()),
            Part::ToolCall(ToolCall {
                id: "call-1".to_owned(),
                name: "write_file".to_owned(),
                args: json!({
                    "path": "notes.txt",
                    "content": "secret body"
                }),
                provider_state: Some(json!({
                    "functionCall": {
                        "name": "write_file",
                        "args": {
                            "path": "notes.txt",
                            "content": "secret body"
                        }
                    },
                    "thoughtSignature": "signature-exact"
                })),
            }),
        ],
        interrupted: true,
    }
}

fn tool_result() -> Message {
    Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: "call-1".to_owned(),
            content: "wrote 1 file".to_owned(),
            is_error: false,
        }],
        interrupted: false,
    }
}

fn user_event(index: u64) -> Event {
    Event::UserMessage(UserMessage {
        message_id: "not-the-store-id".to_owned(),
        chars: 0,
        meta: meta(SESSION, index),
    })
}

fn assistant_event(index: u64) -> Event {
    Event::AssistantMessage(AssistantMessage {
        message_id: "not-the-store-id".to_owned(),
        step: 3,
        chars: 0,
        has_tool_calls: false,
        interrupted: false,
        meta: EventMeta {
            v: EVENT_VERSION,
            ..meta(SESSION, index)
        },
    })
}

fn store_with_session() -> (tempfile::TempDir, Store) {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open_at(directory.path()).expect("store opens");
    store
        .upsert_session(&session_record(SESSION, WORKSPACE))
        .expect("session insert");
    (directory, store)
}

#[test]
fn append_generates_the_message_id_and_writes_it_into_the_event() {
    let (_directory, mut store) = store_with_session();
    let appended = store
        .append_message(
            SESSION,
            NewMessage::new(ContextWindowId::from("cw-1"), user("hello"), timestamp())
                .with_event(user_event(1)),
        )
        .expect("append message");

    assert_eq!(appended.message.seq, 1);
    assert_eq!(appended.message.message, user("hello"));
    assert_eq!(
        appended.message.created_at,
        timestamp()
            .format(&time::format_description::well_known::Rfc3339)
            .expect("RFC 3339")
    );
    assert_eq!(appended.message.role, Role::User);
    assert!(appended.message.id.len() == 26);
    let event = match appended.event {
        Some(Event::UserMessage(event)) => event,
        other => {
            assert!(matches!(other, Some(Event::UserMessage(_))));
            return;
        }
    };
    assert_eq!(event.message_id, appended.message.id);
    assert_eq!(event.chars, 5);
    assert_eq!(event.meta.seq, 1);
    assert_eq!(event.meta.v, EVENT_VERSION);
    assert_eq!(
        store.message(&appended.message.id).expect("read"),
        Some(appended.message)
    );
}

#[test]
fn appending_a_message_preserves_the_event_payload_version() {
    let (_directory, mut store) = store_with_session();
    let mut event = user_event(1);
    let expected_version = EVENT_VERSION + 41;
    if let Event::UserMessage(user) = &mut event {
        user.meta.v = expected_version;
    }

    let appended = store
        .append_message(
            SESSION,
            NewMessage::new(ContextWindowId::from("cw-1"), user("hello"), timestamp())
                .with_event(event),
        )
        .expect("append message");

    assert_eq!(appended.event.expect("event").meta().v, expected_version);
    assert_eq!(
        store.events(SESSION).expect("stored events")[0].meta().v,
        expected_version
    );
}

#[test]
fn interrupted_messages_tool_pairs_and_provider_state_round_trip() {
    let (_directory, mut store) = store_with_session();
    let first = store
        .append_message(
            SESSION,
            NewMessage::new(
                ContextWindowId::from("cw-1"),
                user("write notes"),
                timestamp(),
            )
            .with_event(user_event(1)),
        )
        .expect("user");
    let second = store
        .append_message(
            SESSION,
            NewMessage::new(
                ContextWindowId::from("cw-1"),
                assistant_with_call(),
                timestamp(),
            )
            .with_event(assistant_event(2)),
        )
        .expect("assistant");
    let third = store
        .append_message(
            SESSION,
            NewMessage::new(ContextWindowId::from("cw-1"), tool_result(), timestamp()),
        )
        .expect("tool result");

    let event = match second.event.clone() {
        Some(Event::AssistantMessage(event)) => event,
        other => {
            assert!(matches!(other, Some(Event::AssistantMessage(_))));
            return;
        }
    };
    assert_eq!(event.message_id, second.message.id);
    assert_eq!(event.chars, 7);
    assert!(event.has_tool_calls);
    assert!(event.interrupted);

    let history = store.session_messages(SESSION).expect("history");
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].message, user("write notes"));
    assert_eq!(history[1].message, assistant_with_call());
    assert_eq!(history[2].message, tool_result());
    assert_eq!(history[0].context_window_id.as_str(), "cw-1");
    assert_eq!(history[1].id, second.message.id);
    assert_ne!(first.message.id, second.message.id);
    assert_eq!(history[2].id, third.message.id);
    assert_eq!(history[1].message.parts[1], assistant_with_call().parts[1]);
}

#[test]
fn older_message_json_without_provider_state_reads_as_none() {
    let (_directory, store) = store_with_session();
    let raw = r#"{"role":"assistant","parts":[{"tool_call":{"id":"legacy-call","name":"read_file","args":{}}}],"interrupted":false}"#;
    store
        .conn
        .execute(
            "INSERT INTO messages
             (id, session_id, seq, role, content_json, context_window_id, created_at)
             VALUES ('legacy', ?1, 1, 'assistant', ?2, 'cw-legacy', '2026-12-08T00:00:00Z')",
            params![SESSION, raw],
        )
        .expect("legacy insert");

    let stored = store.message("legacy").expect("read").expect("exists");
    let Part::ToolCall(call) = &stored.message.parts[0] else {
        assert!(stored.message.parts.len() == 1);
        return;
    };
    assert_eq!(call.provider_state, None);
}

#[test]
fn a_duplicate_event_rolls_back_the_message_and_its_sequence() {
    let (_directory, mut store) = store_with_session();
    let first = store
        .append_message(
            SESSION,
            NewMessage::new(ContextWindowId::from("cw-1"), user("first"), timestamp())
                .with_event(user_event(1)),
        )
        .expect("first");
    let duplicate_event = first.event.expect("event");
    let second = NewMessage::new(ContextWindowId::from("cw-1"), user("second"), timestamp())
        .with_event(duplicate_event);
    let result = store.append_messages(SESSION, vec![second]);
    assert!(matches!(result, Err(crate::store::StoreError::Sqlite(_))));
    assert_eq!(store.session_messages(SESSION).expect("history").len(), 1);

    let retry = store
        .append_message(
            SESSION,
            NewMessage::new(ContextWindowId::from("cw-1"), user("retry"), timestamp())
                .with_event(user_event(2)),
        )
        .expect("retry");
    assert_eq!(retry.message.seq, 2);
}

#[test]
fn role_and_event_must_match() {
    let (_directory, mut store) = store_with_session();
    let message = Message {
        role: Role::Assistant,
        parts: vec![Part::Text("answer".to_owned())],
        interrupted: false,
    };
    let result = store.append_message(
        SESSION,
        NewMessage::new(ContextWindowId::from("cw-1"), message, timestamp())
            .with_event(user_event(1)),
    );
    assert!(matches!(
        result,
        Err(crate::store::StoreError::MessageEventMismatch)
    ));
    assert!(store.session_messages(SESSION).expect("history").is_empty());
}

#[test]
fn existing_messages_are_never_rewritten() {
    let (_directory, mut store) = store_with_session();
    let first = store
        .append_message(
            SESSION,
            NewMessage::new(ContextWindowId::from("cw-1"), user("first"), timestamp())
                .with_event(user_event(1)),
        )
        .expect("first");
    let before = store
        .message(&first.message.id)
        .expect("read")
        .expect("row");
    store
        .append_message(
            SESSION,
            NewMessage::new(ContextWindowId::from("cw-1"), user("second"), timestamp())
                .with_event(user_event(2)),
        )
        .expect("second");
    assert_eq!(
        store.message(&first.message.id).expect("read"),
        Some(before)
    );
}

#[test]
fn concurrent_message_appends_do_not_duplicate_seq() {
    let (directory, store) = store_with_session();
    drop(store);
    let path = directory.path().to_path_buf();
    let mut handles = Vec::new();
    for thread_index in 0..4_u64 {
        let path = path.clone();
        handles.push(thread::spawn(move || {
            let mut store = Store::open_at(&path).expect("store opens");
            for offset in 0..25_u64 {
                let index = thread_index * 25 + offset;
                store
                    .append_message(
                        SESSION,
                        NewMessage::new(
                            ContextWindowId::from("cw-1"),
                            user(&format!("message {index}")),
                            timestamp(),
                        )
                        .with_event(user_event(index)),
                    )
                    .expect("append");
            }
        }));
    }
    for handle in handles {
        handle.join().expect("thread");
    }

    let store = Store::open_at(&path).expect("reopen");
    let messages = store.session_messages(SESSION).expect("history");
    assert_eq!(messages.len(), 100);
    let mut sequences = messages
        .iter()
        .map(|message| message.seq)
        .collect::<Vec<_>>();
    sequences.sort_unstable();
    assert_eq!(sequences, (1..=100_u64).collect::<Vec<_>>());
}

#[test]
fn concurrent_history_writers_do_not_depend_on_sqlite_busy_polling() {
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    let (directory, observer) = store_with_session();
    let writers: Vec<_> = (0..4)
        .map(|_| {
            let store = Store::open_at(directory.path()).unwrap();
            store.conn.busy_timeout(Duration::ZERO).unwrap();
            store
        })
        .collect();
    let start = Arc::new(Barrier::new(writers.len()));
    let workers: Vec<_> = writers
        .into_iter()
        .enumerate()
        .map(|(index, mut store)| {
            let start = Arc::clone(&start);
            thread::spawn(move || {
                start.wait();
                for offset in 0..12 {
                    let id = (index * 12 + offset) as u64;
                    if index % 2 == 0 {
                        store.append_message(
                            SESSION,
                            NewMessage::new("cw-1", user("item"), timestamp())
                                .with_event(user_event(id)),
                        )?;
                    } else {
                        store.append_event(Event::Compacted(crate::event::Compacted {
                            context_window_id: "cw-2".into(),
                            before_tokens: 140,
                            after_tokens: 30,
                            meta: meta(SESSION, id),
                        }))?;
                    }
                }
                Ok::<_, crate::store::StoreError>(())
            })
        })
        .collect();
    let results: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    for result in results {
        result.unwrap();
    }
    let messages = observer.session_messages(SESSION).unwrap();
    let events = observer.events(SESSION).unwrap();
    assert_eq!(
        messages.iter().map(|row| row.seq).collect::<Vec<_>>(),
        (1..=24).collect::<Vec<_>>()
    );
    assert_eq!(
        events
            .iter()
            .map(|event| event.meta().seq)
            .collect::<Vec<_>>(),
        (1..=48).collect::<Vec<_>>()
    );
    let linked: std::collections::HashSet<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::UserMessage(user) => Some(user.message_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(linked, messages.iter().map(|row| row.id.as_str()).collect());
}

#[test]
fn a_foreign_busy_writer_returns_an_error_without_partial_or_duplicate_history() {
    let (_directory, mut store) = store_with_session();
    let foreign = rusqlite::Connection::open(store.path()).unwrap();
    foreign.execute_batch("BEGIN IMMEDIATE").unwrap();
    store.conn.busy_timeout(std::time::Duration::ZERO).unwrap();
    let append = |store: &mut Store| {
        store.append_message(
            SESSION,
            NewMessage::new("cw-1", user("one"), timestamp()).with_event(user_event(7)),
        )
    };
    let result = append(&mut store);
    assert!(
        matches!(result, Err(crate::store::StoreError::Sqlite(error))
        if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy))
    );
    assert!(store.session_messages(SESSION).unwrap().is_empty());
    assert!(store.events(SESSION).unwrap().is_empty());
    foreign.execute_batch("ROLLBACK").unwrap();
    assert_eq!(append(&mut store).unwrap().message.seq, 1);
    assert_eq!(store.events(SESSION).unwrap().len(), 1);
}

#[tokio::test]
async fn async_store_persists_messages_on_the_blocking_pool() {
    let (directory, mut store) = store_with_session();
    let first = store
        .append_message(
            SESSION,
            NewMessage::new(ContextWindowId::from("cw-1"), user("first"), timestamp())
                .with_event(user_event(1)),
        )
        .expect("first");
    drop(store);

    let store = AsyncStore::open_at(directory.path().to_owned())
        .await
        .expect("async store");
    let history = store
        .session_messages(SESSION.to_owned())
        .await
        .expect("messages");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].id, first.message.id);
    let second = store
        .append_message(
            SESSION.to_owned(),
            NewMessage::new(ContextWindowId::from("cw-1"), user("second"), timestamp())
                .with_event(user_event(2)),
        )
        .await
        .expect("append");
    assert_eq!(second.message.seq, 2);
    assert_eq!(
        store
            .message(second.message.id)
            .await
            .expect("read")
            .expect("exists")
            .message,
        user("second")
    );
}
