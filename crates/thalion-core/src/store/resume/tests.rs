use serde_json::json;
use tempfile::tempdir;

use crate::event::{
    AssistantMessage, EVENT_VERSION, Event, PermissionDecided, TaskFinished, ToolFinished,
    ToolProposed, ToolStarted, UserMessage,
};
use crate::permission::DecisionKind;
use crate::provider::ToolCall;
use crate::session::{ContextWindowId, Message, Part, Role, TaskOutcome};
use crate::store::test_support::{SESSION, TASK, meta, session_record, task_record, timestamp};
use crate::store::{NewMessage, Store, StoreError, TaskStatus};
use crate::tool::ResultKind;

const DIGEST: &str = "0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f";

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

fn user_message(text: &str) -> Message {
    Message {
        role: Role::User,
        parts: vec![Part::Text(text.to_owned())],
        interrupted: false,
    }
}

fn assistant_message(call: ToolCall) -> Message {
    Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(call)],
        interrupted: false,
    }
}

fn tool_message(call_id: &str, content: &str, is_error: bool) -> Message {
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

fn user_event(index: u64) -> Event {
    Event::UserMessage(UserMessage {
        message_id: "placeholder".to_owned(),
        chars: 0,
        meta: meta(SESSION, index),
    })
}

fn assistant_event(index: u64) -> Event {
    Event::AssistantMessage(AssistantMessage {
        message_id: "placeholder".to_owned(),
        step: 1,
        chars: 0,
        has_tool_calls: true,
        interrupted: false,
        meta: meta(SESSION, index),
    })
}

fn append_call_messages(
    store: &mut Store,
    call: &ToolCall,
) -> (crate::store::StoredMessage, crate::store::StoredMessage) {
    let user = store
        .append_message(
            SESSION,
            NewMessage::new(
                ContextWindowId::from("cw-1"),
                user_message("make the change"),
                timestamp(),
            )
            .with_event(user_event(1)),
        )
        .expect("user");
    let assistant = store
        .append_message(
            SESSION,
            NewMessage::new(
                ContextWindowId::from("cw-1"),
                assistant_message(call.clone()),
                timestamp(),
            )
            .with_event(assistant_event(2)),
        )
        .expect("assistant");
    (user.message, assistant.message)
}

fn proposal(call: &ToolCall) -> Event {
    Event::ToolProposed(ToolProposed {
        tool_call_id: call.id.clone(),
        tool: call.name.clone(),
        step: 1,
        args: json!({}),
        provider_state: call.provider_state.clone(),
        meta: meta(SESSION, 3),
    })
}

fn allow() -> Event {
    Event::PermissionDecided(PermissionDecided {
        tool_call_id: "call-1".to_owned(),
        decision: DecisionKind::Allow,
        risk: None,
        reason: None,
        approval_digest: Some(DIGEST.to_owned()),
        meta: meta(SESSION, 4),
    })
}

fn started() -> Event {
    Event::ToolStarted(ToolStarted {
        tool_call_id: "call-1".to_owned(),
        meta: meta(SESSION, 5),
    })
}

fn finished() -> Event {
    Event::ToolFinished(ToolFinished {
        tool_call_id: "call-1".to_owned(),
        is_error: false,
        error_code: None,
        effect: None,
        targets: None,
        result_kind: ResultKind::Inline,
        bytes: 2,
        duration_ms: 5,
        meta: meta(SESSION, 6),
    })
}

fn task_finished() -> Event {
    Event::TaskFinished(TaskFinished {
        outcome: TaskOutcome::Completed,
        kind: None,
        steps: 1,
        duration_ms: 5,
        meta: meta(SESSION, 7),
    })
}

#[test]
fn restart_restores_identical_history_and_matching_ids() {
    let (home, _workspace, mut store) = setup();
    let call = ToolCall {
        id: "call-1".to_owned(),
        name: "read_file".to_owned(),
        args: json!({ "path": "notes.txt" }),
        provider_state: Some(json!({
            "functionCall": { "name": "read_file", "args": { "path": "notes.txt" } },
            "thoughtSignature": "signature-exact"
        })),
    };
    let (user, assistant) = append_call_messages(&mut store, &call);
    let mut task = task_record(SESSION);
    task.user_message_id = user.id.clone();
    store.insert_task(&task).expect("task");
    store
        .append_message(
            SESSION,
            NewMessage::new(
                ContextWindowId::from("cw-1"),
                tool_message("call-1", "contents", false),
                timestamp(),
            ),
        )
        .expect("result");
    for event in [
        proposal(&call),
        allow(),
        started(),
        finished(),
        task_finished(),
    ] {
        store.append_event(event).expect("event");
    }
    store.sync_tool_calls(SESSION).expect("sync");
    store
        .finish_task(TASK, TaskStatus::Completed, None, 1, "2026-12-08T00:00:10Z")
        .expect("finish");
    let before = store.session_messages(SESSION).expect("before");
    assert_eq!(before.len(), 3, "history before restart: {before:#?}");
    assert_eq!(before[1].message.parts[0], assistant.message.parts[0]);
    drop(store);

    let mut reopened = Store::open_at(home.path()).expect("reopen");
    let report = reopened
        .resume_session(SESSION, timestamp())
        .expect("resume");
    assert!(report.appended_results.is_empty());
    assert_eq!(report.messages, before);

    let persisted_task = reopened.task(TASK).expect("task").expect("exists");
    assert_eq!(persisted_task.status, TaskStatus::Completed);
    assert_eq!(persisted_task.user_message_id, before[0].id);
    let events = reopened.events(SESSION).expect("events");
    let user_event_id = events
        .iter()
        .find_map(|event| match event {
            Event::UserMessage(event) => Some(event.message_id.as_str()),
            _ => None,
        })
        .expect("user event");
    let assistant_event_id = events
        .iter()
        .find_map(|event| match event {
            Event::AssistantMessage(event) => Some(event.message_id.as_str()),
            _ => None,
        })
        .expect("assistant event");
    assert_eq!(user_event_id, before[0].id);
    assert_eq!(assistant_event_id, before[1].id);

    let record = reopened
        .tool_call(SESSION, "call-1")
        .expect("tool read")
        .expect("tool row");
    assert_eq!(record.task_id, TASK);
    let proposed_id = events
        .iter()
        .find_map(|event| match event {
            Event::ToolProposed(event) => Some(event.tool_call_id.as_str()),
            _ => None,
        })
        .expect("proposal event");
    assert_eq!(proposed_id, record.id);
    let finished_outcome = events
        .iter()
        .find_map(|event| match event {
            Event::TaskFinished(event) => Some(event.outcome),
            _ => None,
        })
        .expect("task finish event");
    assert_eq!(finished_outcome, TaskOutcome::Completed);
    assert_eq!(
        EVENT_VERSION,
        events[0].meta().v,
        "ordinary events stay at v1"
    );
}

#[test]
fn a_crash_between_call_and_result_is_repaired_once_without_side_effects() {
    let (home, workspace, mut store) = setup();
    let output = workspace.path().join("should-not-be-written.txt");
    let call = ToolCall {
        id: "call-1".to_owned(),
        name: "write_file".to_owned(),
        args: json!({
            "path": output.to_string_lossy(),
            "content": "should not be replayed"
        }),
        provider_state: Some(json!({
            "functionCall": {
                "name": "write_file",
                "args": { "path": output.to_string_lossy() }
            }
        })),
    };
    let (user, _assistant) = append_call_messages(&mut store, &call);
    let mut task = task_record(SESSION);
    task.user_message_id = user.id;
    store.insert_task(&task).expect("running task");
    for event in [proposal(&call), allow(), started()] {
        store.append_event(event).expect("event");
    }
    store
        .sync_tool_calls(SESSION)
        .expect("sync before the crash");
    std::fs::write(&output, "side effect already happened")
        .expect("simulate a completed side effect before the crash");
    drop(store);

    let mut reopened = Store::open_at(home.path()).expect("reopen");
    let recovered = reopened.task(TASK).expect("task").expect("exists");
    assert_eq!(recovered.status, TaskStatus::Error);
    assert_eq!(
        recovered.outcome_detail.as_deref(),
        Some("interrupted_by_crash")
    );
    let report = reopened
        .resume_session(SESSION, timestamp())
        .expect("resume");
    assert_eq!(report.appended_results.len(), 1);
    let repaired = &report.appended_results[0];
    assert_eq!(repaired.message.role, Role::Tool);
    assert_eq!(
        repaired.message.parts,
        [Part::ToolResult {
            tool_call_id: "call-1".to_owned(),
            content: crate::store::UNKNOWN_TOOL_RESULT_CONTENT.to_owned(),
            is_error: true,
        }]
    );
    assert_eq!(report.messages.len(), 3);
    assert_eq!(
        std::fs::read_to_string(&output).expect("existing side effect remains"),
        "side effect already happened",
        "resume must not replay or overwrite the write"
    );

    let record = reopened
        .tool_call(SESSION, "call-1")
        .expect("tool read")
        .expect("tool row");
    assert_eq!(record.status, "unknown");
    assert_eq!(record.decision, "allow");
    assert_eq!(record.error.as_deref(), Some("result_unknown"));
    assert!(record.finished_at.is_some());

    let second = reopened
        .resume_session(SESSION, timestamp())
        .expect("idempotent resume");
    assert!(second.appended_results.is_empty());
    assert_eq!(second.messages, report.messages);
    assert_eq!(
        std::fs::read_to_string(&output).expect("existing side effect remains"),
        "side effect already happened",
        "idempotent resume must not replay the write"
    );
}

#[test]
fn file_edit_bodies_stay_in_private_history() {
    let (home, _workspace, mut store) = setup();
    let args = json!({
        "path": "notes.txt",
        "old_string": "First garden notes for autumn.",
        "new_string": "Updated garden notes for autumn.",
        "replace_all": true
    });
    let call = ToolCall {
        id: "call-1".to_owned(),
        name: "edit_file".to_owned(),
        args: args.clone(),
        provider_state: Some(json!({
            "functionCall": {
                "name": "edit_file",
                "id": "call-1",
                "args": args,
                "partialArgs": [{
                    "jsonPath": "$.new_string",
                    "stringValue": "Revised autumn notes."
                }],
                "willContinue": false
            },
            "thoughtSignature": "fixture-signature",
            "partMetadata": { "source": "Ordinary local note." }
        })),
    };
    let expected_args = json!({ "path": "notes.txt", "replace_all": true });
    let expected_state = json!({
        "functionCall": { "name": "edit_file", "id": "call-1" },
        "thoughtSignature": "fixture-signature"
    });
    let (user, assistant) = append_call_messages(&mut store, &call);
    let mut task = task_record(SESSION);
    task.user_message_id = user.id;
    store.insert_task(&task).expect("task");

    let mut event = proposal(&call);
    let Event::ToolProposed(proposed) = &mut event else {
        unreachable!("expected a tool proposal");
    };
    proposed.args = call.args.clone();
    let line = crate::store::event_json_line(&event).expect("export raw proposal");
    let exported: serde_json::Value = serde_json::from_str(&line).expect("decode exported event");
    assert_eq!(exported["args"], expected_args);
    assert_eq!(exported["provider_state"], expected_state);
    for event in [event, allow(), started(), finished(), task_finished()] {
        store.append_event(event).expect("event");
    }
    store
        .append_message(
            SESSION,
            NewMessage::new("cw-1", tool_message("call-1", "edited", false), timestamp()),
        )
        .expect("tool result");
    store
        .finish_task(TASK, TaskStatus::Completed, None, 1, "2026-12-08T00:00:10Z")
        .expect("finish task");
    drop(store);

    let mut reopened = Store::open_at(home.path()).expect("reopen");
    let report = reopened
        .resume_session(SESSION, timestamp())
        .expect("restore history");
    assert_eq!(report.messages[1], assistant);
    assert!(report.appended_results.is_empty());

    let event_json: String = reopened
        .conn
        .query_row(
            "SELECT payload_json FROM events WHERE session_id = ?1 AND type = 'tool_proposed'",
            [SESSION],
            |row| row.get(0),
        )
        .expect("stored event payload");
    let stored_event: serde_json::Value =
        serde_json::from_str(&event_json).expect("decode stored event");
    assert_eq!(stored_event["args"], expected_args);
    assert_eq!(stored_event["provider_state"], expected_state);

    let (args_json, state_json): (String, String) = reopened
        .conn
        .query_row(
            "SELECT args_json, provider_state_json FROM tool_calls WHERE session_id = ?1 AND id = ?2",
            [SESSION, "call-1"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read tool call projection");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&args_json).expect("decode projected args"),
        expected_args
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&state_json).expect("decode projected state"),
        expected_state
    );
}

#[test]
fn a_crash_before_permission_does_not_record_an_allow() {
    let (home, _workspace, mut store) = setup();
    let call = ToolCall {
        id: "call-1".to_owned(),
        name: "read_file".to_owned(),
        args: json!({ "path": "notes.txt" }),
        provider_state: None,
    };
    let (user, _assistant) = append_call_messages(&mut store, &call);
    let mut task = task_record(SESSION);
    task.user_message_id = user.id;
    store.insert_task(&task).expect("running task");
    store.append_event(proposal(&call)).expect("proposal");
    drop(store);

    let mut reopened = Store::open_at(home.path()).expect("reopen");
    let report = reopened
        .resume_session(SESSION, timestamp())
        .expect("resume");
    assert_eq!(report.appended_results.len(), 1);

    let record = reopened
        .tool_call(SESSION, "call-1")
        .expect("read")
        .expect("row");
    assert_eq!(record.status, "unknown");
    assert_eq!(record.decision, "pending");
    assert_eq!(record.started_at, None);
}

#[test]
fn a_result_without_a_call_is_rejected() {
    let (_home, _workspace, mut store) = setup();
    store
        .append_message(
            SESSION,
            NewMessage::new(
                ContextWindowId::from("cw-1"),
                user_message("go"),
                timestamp(),
            )
            .with_event(user_event(1)),
        )
        .expect("user");
    store
        .append_message(
            SESSION,
            NewMessage::new(
                ContextWindowId::from("cw-1"),
                tool_message("ghost", "orphan", false),
                timestamp(),
            ),
        )
        .expect("orphan result");
    assert!(matches!(
        store.resume_session(SESSION, timestamp()),
        Err(StoreError::OrphanToolResult(id)) if id == "ghost"
    ));
}

#[tokio::test]
async fn the_same_provider_call_id_resumes_independently_in_two_sessions() {
    let (home, workspace, mut store) = setup();
    let other_session = "session-2";
    store
        .upsert_session(&session_record(
            other_session,
            workspace.path().to_str().expect("workspace path"),
        ))
        .expect("second session");
    let sessions = [
        (SESSION, TASK, "first.txt", 10_u64),
        (other_session, "task-2", "second.txt", 20_u64),
    ];
    for (session_id, task_id, path, first_index) in sessions {
        let scope = |mut event: Event, index: u64| {
            *event.meta_mut() = meta(session_id, first_index + index);
            event.meta_mut().task_id = Some(task_id.to_owned());
            event
        };
        let user = store
            .append_message(
                session_id,
                NewMessage::new("cw-1", user_message("Read this file."), timestamp())
                    .with_event(scope(user_event(0), 0)),
            )
            .expect("user message");
        let mut task = task_record(session_id);
        task.id = task_id.to_owned();
        task.user_message_id = user.message.id;
        store.insert_task(&task).expect("task");
        let call = ToolCall {
            id: "call-1".to_owned(),
            name: "read_file".to_owned(),
            args: json!({ "path": path }),
            provider_state: None,
        };
        store
            .append_message(
                session_id,
                NewMessage::new("cw-1", assistant_message(call), timestamp())
                    .with_event(scope(assistant_event(0), 1)),
            )
            .expect("assistant tool call");
        store
            .append_event(scope(finished(), 2))
            .expect("tool finished");
        store
            .append_message(
                session_id,
                NewMessage::new("cw-1", tool_message("call-1", "done", false), timestamp()),
            )
            .expect("tool result");
        store
            .finish_task(
                task_id,
                TaskStatus::Completed,
                None,
                1,
                "2026-12-08T00:00:10Z",
            )
            .expect("finish task");
    }
    drop(store);

    let mut reopened = Store::open_at(home.path()).expect("reopen");
    for (session_id, task_id, path, _) in sessions {
        let report = reopened
            .resume_session(session_id, timestamp())
            .expect("resume independent session");
        assert!(report.appended_results.is_empty());
        assert!(matches!(
            report.messages[1].message.parts.as_slice(),
            [Part::ToolCall(call)] if call.id == "call-1" && call.args["path"] == path
        ));
        let calls = reopened.session_tool_calls(session_id).expect("list calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call-1");
        assert_eq!(calls[0].session_id, session_id);
        assert_eq!(calls[0].task_id, task_id);
        assert_eq!(calls[0].args, json!({ "path": path }));
        assert_eq!(
            reopened
                .tool_call(session_id, "call-1")
                .expect("read")
                .as_ref(),
            calls.first()
        );
    }
    assert!(
        reopened
            .tool_call("unknown", "call-1")
            .expect("read")
            .is_none()
    );
    drop(reopened);

    let store = crate::store::AsyncStore::open_at(home.path().to_path_buf())
        .await
        .expect("open async store");
    for (session_id, _, path, _) in sessions {
        let call = store
            .tool_call(session_id.to_owned(), "call-1".to_owned())
            .await
            .expect("read async")
            .expect("call");
        assert_eq!(call.session_id, session_id);
        assert_eq!(call.args, json!({ "path": path }));
    }
}

#[test]
fn a_live_running_task_is_not_repaired_until_it_stops() {
    let (_home, _workspace, mut store) = setup();
    let call = ToolCall {
        id: "call-1".to_owned(),
        name: "read_file".to_owned(),
        args: json!({ "path": "notes.txt" }),
        provider_state: None,
    };
    let (user, _assistant) = append_call_messages(&mut store, &call);
    let mut task = task_record(SESSION);
    task.user_message_id = user.id;
    store.insert_task(&task).expect("running task");
    for event in [proposal(&call), allow(), started()] {
        store.append_event(event).expect("event");
    }
    let report = store.resume_session(SESSION, timestamp()).expect("resume");
    assert!(report.appended_results.is_empty());
    assert_eq!(report.messages.len(), 2);
    assert!(store.tool_call(SESSION, "call-1").expect("read").is_none());
    let persisted = store.task(TASK).expect("task").expect("exists");
    assert_eq!(persisted.status, TaskStatus::Running);
}
