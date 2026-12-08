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
    let call: ToolCall = serde_json::from_value(json!({
        "id": "call-1",
        "name": "echo",
        "args": { "text": "hi" },
        "provider_state": {
            "functionCall": { "name": "echo", "args": { "text": "hi" } },
            "thoughtSignature": "sig-abc"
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
            "functionCall": { "name": "echo", "args": { "text": "hi" } },
            "thoughtSignature": "sig-abc"
        })
    );
    assert!(matches!(events[0], Event::ToolProposed(_)));
}
