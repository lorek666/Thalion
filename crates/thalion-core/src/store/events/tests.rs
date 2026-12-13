use std::path::PathBuf;
use std::thread;

use rusqlite::{Connection, params};
use serde_json::json;
use tempfile::tempdir;

use super::{event_json_line, events_to_jsonl};
use crate::event::{
    AssistantDelta, AssistantMessage, CheckpointCreated, Compacted, EffectIntended, ErrorEvent,
    Event, EventMeta, LimitReached, PermissionDecided, SessionStarted, TaskFinished, ToolFinished,
    ToolProposed, ToolStarted, USAGE_RECORDED_VERSION, UndoApplied, UsageRecorded, UserMessage,
};
use crate::permission::{DecisionKind, Risk};
use crate::provider::{ProviderErrorKind, Usage};
use crate::session::{ContextWindowId, LimitKind, TaskEndKind, TaskOutcome};
use crate::store::test_support::{SESSION, TASK, WORKSPACE, meta, session_record, user_message};
use crate::store::{AsyncStore, Store};
use crate::tool::{CheckpointOp, EffectState, EffectTarget, ResultKind};

const CALL: &str = "call-1";
const DIGEST: &str = "0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f";

fn target(after_sha256: Option<&str>) -> EffectTarget {
    EffectTarget {
        path: PathBuf::from("notes/plan.md"),
        before_sha256: Some("11".to_owned()),
        after_sha256: after_sha256.map(str::to_owned),
    }
}

fn one_of_each_event() -> Vec<(&'static str, Event)> {
    vec![
        (
            "session_started",
            Event::SessionStarted(SessionStarted {
                workspace: PathBuf::from(WORKSPACE),
                provider: "relay".to_owned(),
                model: "m1".to_owned(),
                meta: EventMeta {
                    task_id: None,
                    ..meta(SESSION, 1)
                },
            }),
        ),
        (
            "user_message",
            Event::UserMessage(UserMessage {
                message_id: "msg-1".to_owned(),
                chars: 12,
                meta: meta(SESSION, 2),
            }),
        ),
        (
            "assistant_delta",
            Event::AssistantDelta(AssistantDelta {
                text: "Hel".to_owned(),
                meta: meta(SESSION, 3),
            }),
        ),
        (
            "assistant_message",
            Event::AssistantMessage(AssistantMessage {
                message_id: "msg-2".to_owned(),
                step: 1,
                chars: 120,
                has_tool_calls: true,
                interrupted: false,
                meta: meta(SESSION, 4),
            }),
        ),
        (
            "tool_proposed",
            Event::ToolProposed(ToolProposed {
                tool_call_id: CALL.to_owned(),
                tool: "write_file".to_owned(),
                step: 1,
                args: json!({ "path": "notes/plan.md", "content": "x" }),
                provider_state: Some(json!({ "thoughtSignature": "sig-abc" })),
                meta: meta(SESSION, 5),
            }),
        ),
        (
            "permission_decided",
            Event::PermissionDecided(PermissionDecided {
                tool_call_id: CALL.to_owned(),
                decision: DecisionKind::AskUser,
                risk: Some(Risk::Normal),
                reason: None,
                approval_digest: Some(DIGEST.to_owned()),
                meta: meta(SESSION, 6),
            }),
        ),
        (
            "effect_intended",
            Event::EffectIntended(EffectIntended {
                tool_call_id: CALL.to_owned(),
                approval_digest: DIGEST.to_owned(),
                targets: vec![target(None)],
                meta: meta(SESSION, 7),
            }),
        ),
        (
            "tool_started",
            Event::ToolStarted(ToolStarted {
                tool_call_id: CALL.to_owned(),
                meta: meta(SESSION, 8),
            }),
        ),
        (
            "tool_finished",
            Event::ToolFinished(ToolFinished {
                tool_call_id: CALL.to_owned(),
                is_error: false,
                error_code: None,
                effect: Some(EffectState::Applied),
                targets: Some(vec![target(Some("22"))]),
                result_kind: ResultKind::Inline,
                bytes: 2,
                duration_ms: 15,
                meta: meta(SESSION, 9),
            }),
        ),
        (
            "checkpoint_created",
            Event::CheckpointCreated(CheckpointCreated {
                tool_call_id: CALL.to_owned(),
                checkpoint_id: "cp-1".to_owned(),
                op: CheckpointOp::Modify,
                meta: meta(SESSION, 10),
            }),
        ),
        (
            "usage_recorded",
            Event::UsageRecorded(UsageRecorded {
                step: 1,
                provider: "relay".to_owned(),
                model: "m1".to_owned(),
                usage: Usage {
                    input: Some(100),
                    cached_input: Some(64),
                    cache_write_input: Some(0),
                    output: Some(20),
                    reasoning_output: Some(0),
                    total: Some(120),
                },
                estimated_input: Some(110),
                meta: EventMeta {
                    v: USAGE_RECORDED_VERSION,
                    ..meta(SESSION, 11)
                },
            }),
        ),
        (
            "compacted",
            Event::Compacted(Compacted {
                context_window_id: ContextWindowId::from("cw-2"),
                before_tokens: 9000,
                after_tokens: 2000,
                meta: meta(SESSION, 12),
            }),
        ),
        (
            "limit_reached",
            Event::LimitReached(LimitReached {
                kind: LimitKind::Steps,
                value: 31,
                limit: 30,
                meta: meta(SESSION, 13),
            }),
        ),
        (
            "task_finished",
            Event::TaskFinished(TaskFinished {
                outcome: TaskOutcome::LimitReached,
                kind: Some(TaskEndKind::Limit(LimitKind::Steps)),
                steps: 31,
                duration_ms: 60_000,
                meta: meta(SESSION, 14),
            }),
        ),
        (
            "undo_applied",
            Event::UndoApplied(UndoApplied {
                target_task_id: TASK.to_owned(),
                files_restored: 5,
                conflicts: 0,
                meta: meta(SESSION, 15),
            }),
        ),
        (
            "memory_superseded",
            Event::MemorySuperseded(crate::event::MemorySuperseded {
                previous_id: ulid::Ulid::generate(),
                replacement_id: ulid::Ulid::generate(),
                meta: EventMeta {
                    task_id: None,
                    ..meta(SESSION, 17)
                },
            }),
        ),
        (
            "error",
            Event::Error(ErrorEvent {
                kind: ProviderErrorKind::Network,
                message_key: "errors.provider.network".to_owned(),
                meta: meta(SESSION, 16),
            }),
        ),
    ]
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
fn every_durable_event_round_trips_and_delta_is_skipped() {
    let (_directory, mut store) = store_with_session();
    let mut stored = Vec::new();
    for (kind, event) in one_of_each_event() {
        let result = store.append_event(event).expect("append");
        if kind == "assistant_delta" {
            assert!(result.is_none());
        } else {
            let event = result.expect("durable event");
            assert_eq!(event.kind(), kind);
            stored.push(event);
        }
    }
    assert_eq!(stored.len(), 16);
    let read = store.events(SESSION).expect("read events");
    assert_eq!(read, stored);
    for (index, event) in read.iter().enumerate() {
        assert_eq!(event.meta().seq, u64::try_from(index + 1).expect("seq"));
    }
    assert!(matches!(
        read.iter().find(|event| event.kind() == "usage_recorded"),
        Some(Event::UsageRecorded(usage)) if usage.meta.v == USAGE_RECORDED_VERSION
    ));
}

#[test]
fn append_preserves_incoming_payload_versions() {
    let (_directory, mut store) = store_with_session();
    let mut usage = one_of_each_event()
        .into_iter()
        .map(|(_, event)| event)
        .find(|event| matches!(event, Event::UsageRecorded(_)))
        .expect("usage fixture");
    usage.meta_mut().v = 1;
    let mut message = user_message(20, "versioned");
    message.meta_mut().v = 7;
    for event in [usage, message] {
        store.append_event(event).expect("append");
    }
    let read = store.events(SESSION).expect("read stored versions");
    let versions: Vec<_> = read.iter().map(|event| event.meta().v).collect();
    assert_eq!(versions, [1, 7]);
}

#[test]
fn batch_append_orders_durable_events_per_session() {
    let (_directory, mut store) = store_with_session();
    store.append_event(user_message(1, "prior")).expect("seed");
    store
        .upsert_session(&session_record("other", WORKSPACE))
        .expect("other session");
    let mut other = user_message(3, "other session");
    other.meta_mut().session_id = "other".to_owned();
    let delta = Event::AssistantDelta(AssistantDelta {
        text: "stream".to_owned(),
        meta: meta(SESSION, 5),
    });
    let batch = [
        user_message(2, "first"),
        delta,
        other,
        user_message(4, "last"),
    ];
    let stored = store.append_events(batch).expect("append batch");
    let ids_and_seqs: Vec<_> = stored.iter().map(|e| (e.meta().id, e.meta().seq)).collect();
    assert_eq!(
        ids_and_seqs,
        [
            (meta(SESSION, 2).id, 2),
            (meta("other", 3).id, 1),
            (meta(SESSION, 4).id, 3)
        ]
    );
    assert_eq!(
        store.events("other").expect("other events"),
        [stored[1].clone()]
    );
    let session = store.events(SESSION).expect("session events");
    assert_eq!(session[1..], [stored[0].clone(), stored[2].clone()]);
}

#[tokio::test]
async fn batch_append_failure_rolls_back_rows_and_sequence_numbers() {
    let (directory, mut seed) = store_with_session();
    let prior = seed
        .append_event(user_message(1, "prior"))
        .expect("seed")
        .expect("durable");
    drop(seed);
    let store = AsyncStore::open_at(directory.path().to_owned())
        .await
        .expect("open");
    let batch = vec![user_message(2, "would be first"), prior.clone()];
    assert!(
        matches!(store.append_events(batch).await, Err(crate::store::StoreError::Sqlite(rusqlite::Error::SqliteFailure(e, _))) if e.code == rusqlite::ErrorCode::ConstraintViolation)
    );
    assert_eq!(
        store.events(SESSION.to_owned()).await.expect("events"),
        [prior]
    );
    let retry = store
        .append_event(user_message(2, "retry"))
        .await
        .expect("retry")
        .expect("stored");
    assert_eq!(retry.meta().seq, 2);
}

#[test]
fn batch_append_skips_the_write_lock_when_nothing_is_durable() {
    let (_directory, mut store) = store_with_session();
    let writer = Connection::open(store.path()).expect("second connection");
    writer
        .execute_batch("BEGIN IMMEDIATE")
        .expect("acquire write lock");
    store
        .conn
        .busy_timeout(std::time::Duration::ZERO)
        .expect("fail immediately on contention");
    let delta = Event::AssistantDelta(AssistantDelta {
        text: "stream".to_owned(),
        meta: meta(SESSION, 5),
    });
    assert!(store.append_events([]).expect("empty batch").is_empty());
    assert!(store.append_events([delta]).expect("delta only").is_empty());
    assert!(store.events(SESSION).expect("session events").is_empty());
}

#[test]
fn session_started_never_keeps_a_task_id() {
    let (_directory, mut store) = store_with_session();
    let mut start_meta = meta(SESSION, 1);
    start_meta.task_id = Some(TASK.to_owned());
    let event = Event::SessionStarted(SessionStarted {
        workspace: PathBuf::from(WORKSPACE),
        provider: "relay".to_owned(),
        model: "m1".to_owned(),
        meta: start_meta,
    });
    let stored = store.append_event(event).expect("append").expect("stored");
    assert!(stored.meta().task_id.is_none());
    let line = store.event_lines(SESSION).expect("lines").remove(0);
    assert!(!line.contains("task_id"));
}

#[test]
fn tool_proposed_arguments_are_redacted_before_storage() {
    let (_directory, mut store) = store_with_session();
    let event = Event::ToolProposed(ToolProposed {
        tool_call_id: CALL.to_owned(),
        tool: "read_file".to_owned(),
        step: 1,
        args: json!({
            "path": "/outside/secret.txt",
            "token": "sk-test-secret",
            "relative": "notes/a.txt",
            "nested": { "home": "/home/user/private" }
        }),
        provider_state: Some(json!({ "thoughtSignature": "sig" })),
        meta: meta(SESSION, 1),
    });
    let stored = store.append_event(event).expect("append").expect("stored");
    let Event::ToolProposed(proposed) = &stored else {
        unreachable!("tool_proposed expected");
    };
    assert_eq!(proposed.args["path"], "<outside>");
    assert_eq!(proposed.args["token"], "[REDACTED]");
    assert_eq!(proposed.args["relative"], "notes/a.txt");
    assert_eq!(proposed.args["nested"]["home"], "<outside>");
    assert_eq!(
        proposed.provider_state,
        Some(json!({ "thoughtSignature": "sig" }))
    );
    let line = store.event_lines(SESSION).expect("lines").remove(0);
    assert!(!line.contains("sk-test-secret"));
    assert!(!line.contains("/outside/secret.txt"));
    assert_eq!(store.events(SESSION).expect("events"), vec![stored]);
}

#[test]
fn legacy_tool_proposed_exports_drop_raw_arguments_and_keep_signatures() {
    let (_directory, store) = store_with_session();
    let body = "legacy-private-file-body-b982";
    let signature = "legacy-signature-a810";
    let raw = serde_json::to_string(&json!({
        "type": "tool_proposed",
        "tool_call_id": CALL,
        "tool": "write_file",
        "step": 1,
        "args": { "path": "notes.txt", "content": body },
        "provider_state": {
            "functionCall": {
                "name": "write_file",
                "args": { "path": "notes.txt", "content": body },
                "partialArgs": [{ "jsonPath": "$.content", "stringValue": body }]
            },
            "thoughtSignature": signature,
            "partMetadata": { "note": body }
        },
        "v": 1,
        "id": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "session_id": SESSION,
        "task_id": TASK,
        "ts": "2026-12-08T00:00:00Z",
        "seq": 1
    }))
    .expect("legacy event serializes");
    store
        .conn
        .execute(
            "INSERT INTO events (id, session_id, task_id, seq, type, payload_json, ts)
             VALUES (?1, ?2, ?3, 1, 'tool_proposed', ?4, '2026-12-08T00:00:00Z')",
            rusqlite::params!["01ARZ3NDEKTSV4RRFFQ69G5FAV", SESSION, TASK, raw],
        )
        .expect("seed a legacy event row");

    let events = store.events(SESSION).expect("read events");
    let event = store
        .event("01ARZ3NDEKTSV4RRFFQ69G5FAV")
        .expect("read event")
        .expect("event exists");
    assert_eq!(events, vec![event.clone()]);
    let Event::ToolProposed(proposed) = event else {
        unreachable!("expected the projected proposal");
    };
    assert_eq!(proposed.args, json!({ "path": "notes.txt" }));
    let lines = store.event_lines(SESSION).expect("read event lines");
    let jsonl = store.events_jsonl(SESSION).expect("export event JSONL");
    for output in [
        serde_json::to_string(&events).expect("serialize read events"),
        lines.join("\n"),
        jsonl,
    ] {
        assert!(
            !output.contains(body),
            "legacy event export leaked body: {output}"
        );
        assert!(
            output.contains(signature),
            "legacy event export lost signature: {output}"
        );
    }
}

#[test]
fn seq_starts_at_one_and_is_allocated_per_session() {
    let (_directory, mut store) = store_with_session();
    let mut seqs = Vec::new();
    for index in 0..3 {
        let stored = store
            .append_event(user_message(index, "hello"))
            .expect("append")
            .expect("stored");
        seqs.push(stored.meta().seq);
    }
    assert_eq!(seqs, vec![1, 2, 3]);

    store
        .upsert_session(&session_record("session-2", "/workspace"))
        .expect("second session");
    let mut second_meta = meta("session-2", 20);
    second_meta.seq = 0;
    let stored = store
        .append_event(Event::UserMessage(UserMessage {
            message_id: "msg-20".to_owned(),
            chars: 5,
            meta: second_meta,
        }))
        .expect("append")
        .expect("stored");
    assert_eq!(stored.meta().seq, 1);
}

#[test]
fn concurrent_appends_do_not_duplicate_seq() {
    let (directory, store) = store_with_session();
    drop(store);
    let path = directory.path().to_path_buf();
    let mut handles = Vec::new();
    for thread_index in 0..4_u64 {
        let path = path.clone();
        handles.push(thread::spawn(move || {
            let mut store = Store::open_at(&path).expect("store opens");
            for offset in 0..25_u64 {
                store
                    .append_event(user_message(thread_index * 25 + offset, "concurrent"))
                    .expect("append")
                    .expect("stored");
            }
        }));
    }
    for handle in handles {
        handle.join().expect("thread");
    }

    let store = Store::open_at(&path).expect("reopen");
    let events = store.events(SESSION).expect("events");
    assert_eq!(events.len(), 100);
    let mut seqs = events
        .iter()
        .map(|event| event.meta().seq)
        .collect::<Vec<_>>();
    seqs.sort_unstable();
    assert_eq!(seqs, (1..=100_u64).collect::<Vec<_>>());
}

#[test]
fn old_v1_payloads_are_read() {
    let (_directory, store) = store_with_session();
    let usage_payload = json!({
        "type": "usage_recorded",
        "step": 1,
        "provider": "relay",
        "model": "m1",
        "input": 10,
        "output": 5,
        "v": 1,
        "id": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "session_id": SESSION,
        "task_id": TASK,
        "ts": "2026-12-08T00:00:00Z",
        "seq": 1
    })
    .to_string();
    let proposed_payload = json!({
        "type": "tool_proposed",
        "tool_call_id": "call-1",
        "tool": "read_file",
        "step": 1,
        "args": { "path": "notes/plan.md" },
        "v": 1,
        "id": "01ARZ3NDEKTSV4RRFFQ69G5FAW",
        "session_id": SESSION,
        "task_id": TASK,
        "ts": "2026-12-08T00:00:01Z",
        "seq": 2
    })
    .to_string();
    store
        .conn
        .execute(
            "INSERT INTO events (id, session_id, task_id, seq, type, payload_json, ts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                "01ARZ3NDEKTSV4RRFFQ69G5FAV",
                SESSION,
                TASK,
                1_i64,
                "usage_recorded",
                usage_payload,
                "2026-12-08T00:00:00Z"
            ],
        )
        .expect("usage row");
    store
        .conn
        .execute(
            "INSERT INTO events (id, session_id, task_id, seq, type, payload_json, ts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                "01ARZ3NDEKTSV4RRFFQ69G5FAW",
                SESSION,
                TASK,
                2_i64,
                "tool_proposed",
                proposed_payload,
                "2026-12-08T00:00:01Z"
            ],
        )
        .expect("tool row");

    let events = store.events(SESSION).expect("events");
    let Some(Event::UsageRecorded(usage)) = events.first() else {
        unreachable!("usage first");
    };
    assert_eq!(usage.meta.v, 1);
    assert_eq!(usage.usage.input, Some(10));
    assert_eq!(usage.usage.cached_input, None);
    assert_eq!(usage.usage.cache_write_input, None);
    assert_eq!(usage.usage.total, None);
    let Some(Event::ToolProposed(proposed)) = events.get(1) else {
        unreachable!("tool second");
    };
    assert_eq!(proposed.meta.v, 1);
    assert!(proposed.provider_state.is_none());
}

#[test]
fn an_uncommitted_append_leaves_no_half_event() {
    let (directory, store) = store_with_session();
    let db_path = store.path().to_path_buf();
    let raw = Connection::open(&db_path).expect("raw connection");
    raw.execute_batch("BEGIN IMMEDIATE").expect("begin");
    raw.execute(
        "INSERT INTO events (id, session_id, task_id, seq, type, payload_json, ts)
         VALUES ('half', ?1, NULL, 1, 'user_message', '{\"type\":\"user_message\"}', '2026-12-08T00:00:00Z')",
        params![SESSION],
    )
    .expect("uncommitted row");
    drop(raw);
    drop(store);

    let store = Store::open_at(directory.path()).expect("reopen");
    assert!(store.events(SESSION).expect("events").is_empty());
    drop(store);

    let mut store = Store::open_at(directory.path()).expect("reopen");
    store
        .append_event(user_message(1, "committed"))
        .expect("append")
        .expect("stored");
    drop(store);
    let store = Store::open_at(directory.path()).expect("reopen");
    assert_eq!(store.events(SESSION).expect("events").len(), 1);
}

#[test]
fn jsonl_export_uses_the_exact_stored_line() {
    let (_directory, mut store) = store_with_session();
    let stored = store
        .append_event(user_message(1, "hello"))
        .expect("append")
        .expect("stored");
    let line = event_json_line(&stored).expect("line");
    assert_eq!(
        store.event_lines(SESSION).expect("lines"),
        vec![line.clone()]
    );
    assert_eq!(
        store.events_jsonl(SESSION).expect("export"),
        format!("{line}\n")
    );
    assert_eq!(
        events_to_jsonl(&[stored]).expect("events jsonl"),
        format!("{line}\n")
    );
}

#[test]
fn store_and_async_store_are_sendable() {
    fn assert_send<T: Send>() {}
    assert_send::<Store>();
    assert_send::<AsyncStore>();
}

#[test]
fn t12_appending_usage_records_exactly_the_same_event_id_and_zero() {
    let home = tempdir().unwrap();
    let mut store = Store::open_at(home.path()).unwrap();
    store
        .upsert_session(&session_record(SESSION, WORKSPACE))
        .unwrap();
    let event = Event::UsageRecorded(UsageRecorded {
        step: 2,
        provider: "openai-compatible".into(),
        model: "test-model".into(),
        usage: Usage {
            input: Some(101),
            cached_input: Some(0),
            cache_write_input: None,
            output: Some(2),
            reasoning_output: None,
            total: None,
        },
        estimated_input: Some(99),
        meta: EventMeta {
            v: USAGE_RECORDED_VERSION,
            ..meta(SESSION, 42)
        },
    });
    let id = event.meta().id.to_string();
    store.append_event(event).unwrap().unwrap();
    let count: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM usage_records WHERE id=?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1, "one exact usage row per event ID");
    let actual: (u32,i64,i64,Option<i64>,i64)=store.conn.query_row(
        "SELECT turn,input,cached_input,cache_write_input,estimated_input FROM usage_records WHERE id=?1",
        [&id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))
    ).unwrap();
    assert_eq!(actual, (2, 101, 0, None, 99));
    assert_eq!(
        store.event(&id).unwrap().unwrap().meta().v,
        USAGE_RECORDED_VERSION
    );
}
