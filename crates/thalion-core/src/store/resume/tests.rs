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
        .tool_call("call-1")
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
        .tool_call("call-1")
        .expect("tool read")
        .expect("tool row");
    assert_eq!(record.status, "unknown");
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
    store.sync_tool_calls(SESSION).expect("running projection");

    let report = store.resume_session(SESSION, timestamp()).expect("resume");
    assert!(report.appended_results.is_empty());
    assert_eq!(report.messages.len(), 2);
    let record = store.tool_call("call-1").expect("read").expect("row");
    assert_eq!(record.status, "running");
    assert_eq!(record.finished_at, None);
    let persisted = store.task(TASK).expect("task").expect("exists");
    assert_eq!(persisted.status, TaskStatus::Running);
}
