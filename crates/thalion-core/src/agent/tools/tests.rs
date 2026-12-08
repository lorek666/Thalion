use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;

use crate::agent::SessionHistory;
use crate::event::Event;
use crate::provider::ToolCall;
use crate::tool::{
    CancelToken, CheckpointError, CheckpointOp, CheckpointStore, Effect, Intent, ReadLedger,
    ToolCtx, UndoReport,
};

use super::announce;

struct NoopStore;

impl CheckpointStore for NoopStore {
    fn checkpoint(
        &self,
        _task_id: &str,
        _path: &Path,
        _op: CheckpointOp,
    ) -> Result<String, CheckpointError> {
        Ok("checkpoint-1".to_owned())
    }

    fn log_intent(&self, _task_id: &str, _intent: &Intent) -> Result<(), CheckpointError> {
        Ok(())
    }

    fn log_effect(&self, _task_id: &str, _effect: &Effect) -> Result<(), CheckpointError> {
        Ok(())
    }

    fn undo_task(&self, _task_id: &str) -> Result<UndoReport, CheckpointError> {
        Ok(UndoReport {
            files_restored: 0,
            conflicts: Vec::new(),
        })
    }

    fn undo_file(&self, _task_id: &str, _path: &Path) -> Result<UndoReport, CheckpointError> {
        Ok(UndoReport {
            files_restored: 0,
            conflicts: Vec::new(),
        })
    }
}

#[test]
fn announce_carries_provider_state_from_the_tool_call() {
    let temp = TempDir::new().expect("create an isolated workspace");
    let ctx = ToolCtx {
        session_id: "session-1".to_owned(),
        task_id: "task-1".to_owned(),
        workspace: temp.path().to_path_buf(),
        workspace_dir: ToolCtx::open_workspace(temp.path()).expect("open workspace"),
        cancel: CancelToken::new(),
        ledger: Arc::new(ReadLedger::default()),
        checkpoints: Arc::new(NoopStore),
    };
    let history = SessionHistory::default();
    let sink = history.sink(&ctx, |_| {});
    let body = "private-file-body-7c34d4";
    let signature = "signature-exact-9a2f";
    let call: ToolCall = serde_json::from_value(json!({
        "id": "call-1",
        "name": "write_file",
        "args": { "path": "notes.txt", "content": body },
        "provider_state": {
            "functionCall": {
                "name": "write_file",
                "id": "call-1",
                "args": { "path": "notes.txt", "content": body },
                "partialArgs": [{ "jsonPath": "$.content", "stringValue": body }]
            },
            "thoughtSignature": signature
        }
    }))
    .expect("the tool call deserializes");

    announce(&sink, &call, 1, false);

    let events = history.events();
    assert_eq!(events.len(), 1);
    let stored = serde_json::to_value(&events[0]).expect("the event serializes");
    assert_eq!(stored["type"], "tool_proposed");
    assert_eq!(stored["v"], 1);
    assert_eq!(
        stored["provider_state"],
        json!({
            "functionCall": { "name": "write_file", "id": "call-1" },
            "thoughtSignature": signature
        })
    );
    assert!(
        !serde_json::to_string(&events)
            .expect("the event serializes")
            .contains(body)
    );

    let home = TempDir::new().expect("create an isolated store directory");
    let mut store = crate::store::Store::open_at(home.path()).expect("open the store");
    store
        .upsert_session(&crate::store::test_support::session_record(
            "session-1",
            temp.path().to_str().expect("workspace path is UTF-8"),
        ))
        .expect("insert session");
    let persisted = store
        .append_event(events[0].clone())
        .expect("append event")
        .expect("event is durable");
    let direct_line = crate::store::event_json_line(&persisted).expect("serialize event");
    let exported = crate::store::events_to_jsonl(&[persisted]).expect("export event");
    let stored_lines = store.events_jsonl("session-1").expect("read JSONL export");
    for output in [direct_line, exported, stored_lines] {
        assert!(
            !output.contains(body),
            "event export leaked file body: {output}"
        );
        assert!(
            output.contains(signature),
            "event export lost signature: {output}"
        );
    }
    assert!(matches!(events[0], Event::ToolProposed(_)));

    announce(&sink, &call, 2, true);
    let events = history.events();
    let Some(Event::ToolProposed(eval_proposal)) = events.get(1) else {
        unreachable!("expected the eval proposal");
    };
    assert_eq!(eval_proposal.args, json!({ "path": "notes.txt" }));
}
