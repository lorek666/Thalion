use std::path::PathBuf;

use serde_json::json;
use tempfile::tempdir;
use time::format_description::well_known::Rfc3339;

use crate::context::tool_output::ArtifactStore;
use crate::event::{
    AssistantMessage, EVENT_VERSION, Event, EventMeta, PermissionDecided, ToolFinished,
    ToolProposed, ToolStarted, UserMessage,
};
use crate::permission::{DecisionKind, DenyReason};
use crate::provider::ToolCall;
use crate::session::{ContextWindowId, Message, Part, Role};
use crate::store::test_support::{SESSION, TASK, meta, session_record, timestamp};
use crate::store::{Store, StoreError};
use crate::tool::ResultKind;

const DIGEST: &str = "0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f";

fn meta_at(session_id: &str, index: u64, seconds: i64, task_id: &str) -> EventMeta {
    EventMeta {
        task_id: Some(task_id.to_owned()),
        ts: timestamp() + time::Duration::seconds(seconds),
        ..meta(session_id, index)
    }
}

fn timestamp_text(seconds: i64) -> String {
    (timestamp() + time::Duration::seconds(seconds))
        .format(&Rfc3339)
        .expect("RFC 3339")
}

fn text_message(role: Role, text: &str) -> Message {
    Message {
        role,
        parts: vec![Part::Text(text.to_owned())],
        interrupted: false,
    }
}

fn assistant_call(call: ToolCall) -> Message {
    Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(call)],
        interrupted: false,
    }
}

fn tool_result(call_id: &str, content: &str, is_error: bool) -> Message {
    Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: call_id.to_owned(),
            content: content.to_owned(),
            is_error,
        }],
        interrupted: false,
    }
}

fn proposal(index: u64, call: &ToolCall) -> Event {
    Event::ToolProposed(ToolProposed {
        tool_call_id: call.id.clone(),
        tool: call.name.clone(),
        step: 1,
        args: serde_json::Value::Null,
        provider_state: None,
        meta: meta(SESSION, index),
    })
}

fn allow(index: u64) -> Event {
    Event::PermissionDecided(PermissionDecided {
        tool_call_id: "call-1".to_owned(),
        decision: DecisionKind::Allow,
        risk: None,
        reason: None,
        approval_digest: Some(DIGEST.to_owned()),
        meta: meta(SESSION, index),
    })
}

fn deny(index: u64) -> Event {
    Event::PermissionDecided(PermissionDecided {
        tool_call_id: "call-1".to_owned(),
        decision: DecisionKind::Deny,
        risk: None,
        reason: Some(DenyReason::UserDenied),
        approval_digest: Some(DIGEST.to_owned()),
        meta: meta(SESSION, index),
    })
}

fn started(index: u64, seconds: i64) -> Event {
    Event::ToolStarted(ToolStarted {
        tool_call_id: "call-1".to_owned(),
        meta: meta_at(SESSION, index, seconds, TASK),
    })
}

fn finished(index: u64, seconds: i64, kind: ResultKind, is_error: bool) -> Event {
    Event::ToolFinished(ToolFinished {
        tool_call_id: "call-1".to_owned(),
        is_error,
        error_code: None,
        effect: None,
        targets: None,
        result_kind: kind,
        bytes: 70_000,
        duration_ms: 15,
        meta: meta_at(SESSION, index, seconds, TASK),
    })
}

fn append_message_with_event(store: &mut Store, message: Message, event: Event, window: &str) {
    let now = timestamp();
    store
        .append_message(
            SESSION,
            crate::store::NewMessage::new(ContextWindowId::from(window), message, now)
                .with_event(event),
        )
        .expect("message");
}

fn assistant_event(index: u64, task_id: &str) -> Event {
    Event::AssistantMessage(AssistantMessage {
        message_id: "placeholder".to_owned(),
        step: 1,
        chars: 0,
        has_tool_calls: true,
        interrupted: false,
        meta: EventMeta {
            v: EVENT_VERSION,
            ..meta_at(SESSION, index, 0, task_id)
        },
    })
}

fn user_event(index: u64) -> Event {
    Event::UserMessage(UserMessage {
        message_id: "placeholder".to_owned(),
        chars: 0,
        meta: meta(SESSION, index),
    })
}

fn setup() -> (tempfile::TempDir, tempfile::TempDir, Store) {
    let home = tempdir().expect("home");
    let workspace = tempdir().expect("workspace");
    let store = Store::open_at(home.path()).expect("store opens");
    store
        .upsert_session(&session_record(
            SESSION,
            workspace.path().to_str().expect("workspace path"),
        ))
        .expect("session");
    (home, workspace, store)
}

#[test]
fn complete_call_uses_message_arguments_and_event_lifecycle() {
    let (home, workspace, mut store) = setup();
    let body = "complete-private-body";
    let signature = "signature-exact";
    let call = ToolCall {
        id: "call-1".to_owned(),
        name: "write_file".to_owned(),
        args: json!({
            "path": workspace.path().join("notes.txt").to_string_lossy(),
            "secret": "sk-FAKE_T10",
            "outside": "/private/secret.txt",
            "content": body
        }),
        provider_state: Some(json!({
            "functionCall": {
                "name": "write_file",
                "args": {
                    "path": workspace.path().join("notes.txt").to_string_lossy(),
                    "content": body
                }
            },
            "thoughtSignature": signature
        })),
    };
    let artifact = ArtifactStore::at(home.path());
    artifact
        .store(SESSION, "call-1", &"x".repeat(70_000), workspace.path())
        .expect("artifact");

    append_message_with_event(
        &mut store,
        text_message(Role::User, "go"),
        user_event(1),
        "cw-1",
    );
    append_message_with_event(
        &mut store,
        assistant_call(call.clone()),
        assistant_event(2, TASK),
        "cw-1",
    );
    store
        .append_message(
            SESSION,
            crate::store::NewMessage::new(
                ContextWindowId::from("cw-1"),
                tool_result("call-1", "ok", false),
                timestamp(),
            ),
        )
        .expect("result");
    for event in [
        proposal(3, &call),
        allow(4),
        started(5, 1),
        finished(6, 2, ResultKind::Artifact, false),
    ] {
        store.append_event(event).expect("event");
    }

    let records = store.sync_tool_calls(SESSION).expect("sync");
    assert_eq!(records.len(), 1);
    let record = store
        .tool_call(SESSION, "call-1")
        .expect("read")
        .expect("row");
    assert_eq!(record.task_id, TASK);
    assert_eq!(record.tool, "write_file");
    assert_eq!(record.decision, "allow");
    assert_eq!(record.status, "finished");
    assert_eq!(record.result_kind, Some(ResultKind::Artifact));
    let expected_start = timestamp_text(1);
    let expected_finish = timestamp_text(2);
    assert_eq!(record.started_at.as_deref(), Some(expected_start.as_str()));
    assert_eq!(
        record.finished_at.as_deref(),
        Some(expected_finish.as_str())
    );
    assert_eq!(record.error, None);

    let args_text = serde_json::to_string(&record.args).expect("args json");
    assert!(record.args.get("content").is_none());
    assert!(!args_text.contains(body));
    assert!(!args_text.contains("sk-FAKE_T10"));
    assert!(!args_text.contains("/private/secret.txt"));
    assert_eq!(record.args["secret"], "[REDACTED]");
    assert_eq!(record.args["outside"], "<outside>");

    let state = record.provider_state.expect("projected state");
    assert_eq!(state["thoughtSignature"], signature);
    assert!(
        state
            .get("functionCall")
            .and_then(|part| part.get("args"))
            .is_none()
    );
    let state_text = serde_json::to_string(&state).expect("state json");
    assert!(!state_text.contains(body));

    let expected_path: PathBuf = artifact
        .artifact_path_for_tool_call(SESSION, "call-1")
        .expect("artifact path");
    assert_eq!(record.artifact_path, Some(expected_path.clone()));
    assert!(expected_path.is_file());

    let again = store.sync_tool_calls(SESSION).expect("idempotent sync");
    assert_eq!(again, records);
    assert_eq!(store.session_tool_calls(SESSION).expect("list"), records);
}

#[test]
fn denied_calls_use_the_permission_reason_as_error() {
    let (_home, _workspace, mut store) = setup();
    let call = ToolCall {
        id: "call-1".to_owned(),
        name: "run_command".to_owned(),
        args: json!({ "argv": ["echo", "hi"] }),
        provider_state: None,
    };
    append_message_with_event(
        &mut store,
        text_message(Role::User, "go"),
        user_event(1),
        "cw-1",
    );
    append_message_with_event(
        &mut store,
        assistant_call(call.clone()),
        assistant_event(2, TASK),
        "cw-1",
    );
    store
        .append_message(
            SESSION,
            crate::store::NewMessage::new(
                ContextWindowId::from("cw-1"),
                tool_result("call-1", "permission_denied: user_denied", true),
                timestamp(),
            ),
        )
        .expect("result");
    for event in [proposal(3, &call), deny(4)] {
        store.append_event(event).expect("event");
    }

    store.sync_tool_calls(SESSION).expect("sync");
    let record = store
        .tool_call(SESSION, "call-1")
        .expect("read")
        .expect("row");
    assert_eq!(record.decision, "deny");
    assert_eq!(record.status, "denied");
    assert_eq!(record.error.as_deref(), Some("user_denied"));
    assert_eq!(record.result_kind, None);
    assert_eq!(record.started_at, None);
    assert_eq!(record.finished_at, None);
    assert_eq!(record.provider_state, None);
    assert_eq!(record.artifact_path, None);
    assert_eq!(record.args, json!({ "argv": ["echo", "hi"] }));
}

#[test]
fn reading_old_tool_rows_keeps_bodies_out_of_the_projection() {
    let (_home, _workspace, store) = setup();
    let body = "Garden notes for autumn.";
    let args = json!({ "path": "notes.txt", "content": body }).to_string();
    let state = json!({
        "functionCall": {
            "name": "write_file",
            "id": "call-1",
            "partialArgs": [{ "jsonPath": "$.content", "stringValue": body }]
        },
        "thought_signature": "fixture-signature",
        "partMetadata": { "note": body }
    })
    .to_string();
    store
        .conn
        .execute(
            "INSERT INTO tool_calls
             (id, session_id, task_id, tool, args_json, provider_state_json, decision, status)
             VALUES ('call-1', ?1, ?2, 'write_file', ?3, ?4, 'allow', 'finished')",
            rusqlite::params![SESSION, TASK, args, state],
        )
        .expect("seed the old projection");

    let row = store
        .tool_call(SESSION, "call-1")
        .expect("read")
        .expect("row");
    assert_eq!(row.args, json!({ "path": "notes.txt" }));
    assert_eq!(
        row.provider_state,
        Some(json!({
            "functionCall": { "name": "write_file", "id": "call-1" },
            "thought_signature": "fixture-signature"
        }))
    );
    assert_eq!(store.session_tool_calls(SESSION).expect("list"), vec![row]);
    let stored: (String, String) = store
        .conn
        .query_row(
            "SELECT args_json, provider_state_json FROM tool_calls",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read physical row");
    assert_eq!(stored, (args, state), "old rows are not rewritten");
}

#[test]
fn recorded_results_without_finish_events_are_not_crash_placeholders() {
    for (content, is_error, code) in [
        ("Recorded output.", false, None),
        (
            "cancelled: task limit reached before tool execution",
            true,
            Some("cancelled"),
        ),
        (
            "invalid_arguments: path is required",
            true,
            Some("invalid_arguments"),
        ),
        (
            "result_unknown: ordinary tool text",
            true,
            Some("tool_error"),
        ),
    ] {
        let (_home, _workspace, mut store) = setup();
        let call = ToolCall {
            id: "call-1".to_owned(),
            name: "read_file".to_owned(),
            args: json!({ "path": "notes.txt" }),
            provider_state: None,
        };
        append_message_with_event(
            &mut store,
            assistant_call(call.clone()),
            assistant_event(1, TASK),
            "cw-1",
        );
        store.append_event(proposal(2, &call)).expect("proposal");
        store
            .append_message(
                SESSION,
                crate::store::NewMessage::new(
                    "cw-1",
                    tool_result("call-1", content, is_error),
                    timestamp(),
                ),
            )
            .expect("durable result message");

        let calls = store.sync_tool_calls(SESSION).expect("project the result");
        assert_eq!(calls.len(), 1);
        let record = &calls[0];
        assert_eq!(record.status, "finished", "{content}");
        assert_eq!(record.decision, "pending");
        assert_eq!(record.error.as_deref(), code);
        assert_eq!(record.started_at, None);
        assert_eq!(
            record.finished_at.as_deref(),
            Some(timestamp_text(0).as_str())
        );
        assert_eq!(record.result_kind, None);
    }
}

#[test]
fn conflicting_task_ids_are_rejected() {
    let (_home, _workspace, mut store) = setup();
    let call = ToolCall {
        id: "call-1".to_owned(),
        name: "read_file".to_owned(),
        args: json!({ "path": "notes.txt" }),
        provider_state: None,
    };
    append_message_with_event(
        &mut store,
        text_message(Role::User, "go"),
        user_event(1),
        "cw-1",
    );
    let mut event = proposal(2, &call);
    if let Event::ToolProposed(proposed) = &mut event {
        proposed.meta.task_id = Some("task-other".to_owned());
    }
    append_message_with_event(
        &mut store,
        assistant_call(call),
        assistant_event(3, TASK),
        "cw-1",
    );
    store.append_event(event).expect("event");

    let result = store.sync_tool_calls(SESSION);
    assert!(matches!(
        result,
        Err(StoreError::ToolCallTaskMismatch(id)) if id == "call-1"
    ));
}

#[test]
fn artifact_result_without_a_file_is_an_error() {
    let (_home, _workspace, mut store) = setup();
    let call = ToolCall {
        id: "call-1".to_owned(),
        name: "read_file".to_owned(),
        args: json!({ "path": "notes.txt" }),
        provider_state: None,
    };
    append_message_with_event(
        &mut store,
        text_message(Role::User, "go"),
        user_event(1),
        "cw-1",
    );
    append_message_with_event(
        &mut store,
        assistant_call(call.clone()),
        assistant_event(2, TASK),
        "cw-1",
    );
    store
        .append_message(
            SESSION,
            crate::store::NewMessage::new(
                ContextWindowId::from("cw-1"),
                tool_result("call-1", "artifact", false),
                timestamp(),
            ),
        )
        .expect("result");
    for event in [
        proposal(3, &call),
        allow(4),
        started(5, 1),
        finished(6, 2, ResultKind::Artifact, false),
    ] {
        store.append_event(event).expect("event");
    }

    assert!(matches!(
        store.sync_tool_calls(SESSION),
        Err(StoreError::ArtifactMissing(id)) if id == "call-1"
    ));
}

#[test]
fn projection_is_written_once_the_call_is_terminal() {
    let (_home, _workspace, mut store) = setup();
    let call = ToolCall {
        id: "call-1".to_owned(),
        name: "read_file".to_owned(),
        args: json!({ "path": "notes.txt" }),
        provider_state: None,
    };
    append_message_with_event(
        &mut store,
        text_message(Role::User, "go"),
        user_event(1),
        "cw-1",
    );
    append_message_with_event(
        &mut store,
        assistant_call(call.clone()),
        assistant_event(2, TASK),
        "cw-1",
    );
    store.append_event(proposal(3, &call)).expect("proposal");
    assert!(
        store
            .sync_tool_calls(SESSION)
            .expect("sync proposed")
            .is_empty()
    );
    for event in [allow(4), started(5, 1)] {
        store.append_event(event).expect("event");
    }
    assert!(
        store
            .sync_tool_calls(SESSION)
            .expect("sync running")
            .is_empty()
    );
    assert!(store.tool_call(SESSION, "call-1").expect("read").is_none());

    store
        .append_event(finished(6, 2, ResultKind::Inline, false))
        .expect("finish");
    let terminal = store.sync_tool_calls(SESSION).expect("terminal projection");
    assert_eq!(terminal.len(), 1);
    assert_eq!(terminal[0].status, "finished");

    store
        .append_event(finished(7, 3, ResultKind::Inline, true))
        .expect("inconsistent finish event");
    assert!(matches!(
        store.sync_tool_calls(SESSION),
        Err(StoreError::ToolCallChanged(id)) if id == "call-1"
    ));
    assert_eq!(
        store.tool_call(SESSION, "call-1").expect("read").as_ref(),
        terminal.first()
    );
}
