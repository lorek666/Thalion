use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use cap_std::{ambient_authority, fs::Dir};
use serde_json::{Value, json};
use tempfile::TempDir;
use thalion_core::context::tool_output::{ArtifactReadError, ArtifactStore, INLINE_LIMIT_BYTES};
use thalion_core::permission::{
    CallOrigin, Decision, DefaultPermissionService, DenyReason, PermissionService, UserAnswer,
    normalize_path,
};
use thalion_core::provider::ToolCall;
use thalion_core::tool::{
    AccessKind, AccessRequest, CancelToken, CheckpointError, CheckpointOp, CheckpointStore, Effect,
    Intent, ReadLedger, ResultKind, Tool, ToolCtx, ToolErrorCode, ToolResult, UndoReport,
};

use crate::{InvocationStatus, ToolRegistry, register_file_tools};

mod compactor;

#[derive(Default)]
struct RecordingCheckpointStore {
    sequence: Mutex<Vec<String>>,
    intents: Mutex<Vec<Intent>>,
    effects: Mutex<Vec<Effect>>,
    stage_existed_at_write_intent: Mutex<Vec<bool>>,
    cancel_on_intent: Mutex<Option<CancelToken>>,
}

impl CheckpointStore for RecordingCheckpointStore {
    fn checkpoint(
        &self,
        task_id: &str,
        path: &Path,
        op: CheckpointOp,
    ) -> Result<String, CheckpointError> {
        self.sequence
            .lock()
            .unwrap()
            .push(format!("checkpoint:{op:?}:{}:{task_id}", path.display()));
        Ok("checkpoint-1".to_owned())
    }

    fn log_intent(&self, _task_id: &str, intent: &Intent) -> Result<(), CheckpointError> {
        if matches!(intent.tool.as_str(), "write_file" | "edit_file") {
            self.stage_existed_at_write_intent
                .lock()
                .unwrap()
                .push(intent.targets[1].path.try_exists().unwrap());
        }
        self.sequence.lock().unwrap().push("intent".to_owned());
        self.intents.lock().unwrap().push(intent.clone());
        if let Some(cancel) = self.cancel_on_intent.lock().unwrap().take() {
            cancel.cancel();
        }
        Ok(())
    }

    fn log_effect(&self, _task_id: &str, effect: &Effect) -> Result<(), CheckpointError> {
        self.sequence.lock().unwrap().push("effect".to_owned());
        self.effects.lock().unwrap().push(effect.clone());
        Ok(())
    }

    fn undo_task(&self, _task_id: &str) -> Result<UndoReport, CheckpointError> {
        Ok(UndoReport {
            files_restored: 0,
            conflicts: Vec::new(),
        })
    }

    fn undo_file(&self, _task_id: &str, _path: &Path) -> Result<UndoReport, CheckpointError> {
        self.undo_task("unused")
    }
}

struct RejectWrites;

impl PermissionService for RejectWrites {
    fn decide(
        &self,
        _origin: &CallOrigin<'_>,
        _call: &ToolCall,
        _schema_sha256: &str,
        request: &AccessRequest,
    ) -> Decision {
        if request.kind == AccessKind::Write {
            Decision::Deny(DenyReason::OutsideWorkspace)
        } else {
            Decision::Allow
        }
    }

    fn record_answer(
        &self,
        _origin: &CallOrigin<'_>,
        _tool_call_id: &str,
        _approval_digest: &str,
        _answer: UserAnswer,
    ) {
    }

    fn mark_untrusted_service_data(&self, _: &CallOrigin<'_>) {}

    fn clear_untrusted_service_data(&self, _: &CallOrigin<'_>) {}
}

#[cfg(unix)]
struct AllowAll;

#[cfg(unix)]
impl PermissionService for AllowAll {
    fn decide(
        &self,
        _origin: &CallOrigin<'_>,
        _call: &ToolCall,
        _schema_sha256: &str,
        _request: &AccessRequest,
    ) -> Decision {
        Decision::Allow
    }

    // Exercise the file tool's own sensitive-name check independently of the policy.
    fn decide_with_paths(
        &self,
        origin: &CallOrigin<'_>,
        call: &ToolCall,
        schema: &str,
        request: &mut AccessRequest,
    ) -> Decision {
        for path in &mut request.paths {
            *path = normalize_path(path, origin.workspace).unwrap();
        }
        self.decide(origin, call, schema, request)
    }

    fn record_answer(
        &self,
        _origin: &CallOrigin<'_>,
        _tool_call_id: &str,
        _approval_digest: &str,
        _answer: UserAnswer,
    ) {
    }

    fn mark_untrusted_service_data(&self, _: &CallOrigin<'_>) {}

    fn clear_untrusted_service_data(&self, _: &CallOrigin<'_>) {}
}

struct InvalidSchemaTool;

#[async_trait]
impl Tool for InvalidSchemaTool {
    fn name(&self) -> &str {
        "invalid_schema"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"path": {"type": "string", "pattern": ".*"}},
            "required": ["path"],
            "additionalProperties": false
        })
    }

    fn access(&self, _args: &Value) -> AccessRequest {
        AccessRequest {
            kind: AccessKind::Read,
            paths: Vec::new(),
            argv: None,
        }
    }

    async fn run(&self, _args: Value, _ctx: &ToolCtx) -> ToolResult {
        ToolResult {
            content: "must not run".to_owned(),
            is_error: false,
            error_code: None,
            artifact_id: None,
        }
    }
}

struct RunCountFixture(Arc<std::sync::atomic::AtomicUsize>);

#[async_trait]
impl Tool for RunCountFixture {
    fn name(&self) -> &str {
        "run_count_fixture"
    }

    fn schema(&self) -> Value {
        json!({"type":"object","properties":{},"required":[],"additionalProperties":false})
    }

    fn access(&self, _args: &Value) -> AccessRequest {
        AccessRequest {
            kind: AccessKind::Write,
            paths: Vec::new(),
            argv: None,
        }
    }

    async fn run(&self, _args: Value, _ctx: &ToolCtx) -> ToolResult {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ToolResult {
            content: "ran".into(),
            is_error: false,
            error_code: None,
            artifact_id: None,
        }
    }
}

#[tokio::test]
async fn cancellation_after_tool_started_prevents_a_tool_that_ignores_cancellation() {
    let workspace = tempfile::tempdir().unwrap();
    let ctx = context(&workspace, "session", "task");
    let mut registry = registry();
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    registry
        .register(Arc::new(RunCountFixture(runs.clone())))
        .unwrap();
    let permissions = DefaultPermissionService::new();
    let call = call("write", "run_count_fixture", json!({}));
    let status = registry
        .invoke_inner(call.clone(), &ctx, &permissions, &mut |_, _| {})
        .await
        .0;
    assert!(matches!(status, InvocationStatus::NeedsApproval { .. }));
    let InvocationStatus::NeedsApproval {
        approval_digest, ..
    } = status
    else {
        return;
    };
    let origin = CallOrigin {
        session_id: &ctx.session_id,
        task_id: &ctx.task_id,
        workspace: &ctx.workspace,
    };
    permissions.record_answer(&origin, &call.id, &approval_digest, UserAnswer::Approved);
    let status = registry
        .invoke_inner(call, &ctx, &permissions, &mut |_, _| ctx.cancel.cancel())
        .await
        .0;
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(matches!(
        status,
        InvocationStatus::Completed(ToolResult {
            error_code: Some(ToolErrorCode::Cancelled),
            is_error: true,
            ..
        })
    ));
}

fn registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    register_file_tools(&mut registry).unwrap();
    registry
}

struct LargeAsyncTool;

#[async_trait]
impl Tool for LargeAsyncTool {
    fn name(&self) -> &str {
        "large_async"
    }

    fn schema(&self) -> Value {
        json!({"type":"object","properties":{},"additionalProperties":false})
    }

    fn access(&self, _: &Value) -> AccessRequest {
        AccessRequest {
            kind: AccessKind::Read,
            paths: vec![],
            argv: None,
        }
    }

    async fn run(&self, _: Value, _: &ToolCtx) -> ToolResult {
        ToolResult {
            content: format!("😀{}", "q".repeat(99_996)),
            is_error: false,
            error_code: None,
            artifact_id: None,
        }
    }
}

pub(crate) fn context(workspace: &TempDir, session_id: &str, task_id: &str) -> ToolCtx {
    ToolCtx {
        session_id: session_id.to_owned(),
        task_id: task_id.to_owned(),
        workspace: normalize_path(workspace.path(), workspace.path())
            .expect("temporary workspace path should normalize"),
        workspace_dir: Arc::new(
            Dir::open_ambient_dir(workspace.path(), ambient_authority())
                .expect("temporary workspace directory should open"),
        ),
        cancel: CancelToken::new(),
        ledger: Arc::new(ReadLedger::default()),
        checkpoints: Arc::new(RecordingCheckpointStore::default()),
    }
}

pub(crate) fn call(id: &str, name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        args,
        provider_state: None,
    }
}

async fn invoke_approved(
    registry: &ToolRegistry,
    tool_call: ToolCall,
    ctx: &ToolCtx,
    permissions: &DefaultPermissionService,
) -> InvocationStatus {
    match registry.invoke(tool_call.clone(), ctx, permissions).await {
        InvocationStatus::NeedsApproval {
            approval_digest, ..
        } => {
            let origin = CallOrigin {
                session_id: &ctx.session_id,
                task_id: &ctx.task_id,
                workspace: &ctx.workspace,
            };
            permissions.record_answer(
                &origin,
                &tool_call.id,
                &approval_digest,
                UserAnswer::Approved,
            );
            registry.invoke(tool_call, ctx, permissions).await
        }
        status => status,
    }
}

fn result(status: InvocationStatus) -> ToolResult {
    let (result, completed) = match status {
        InvocationStatus::Completed(result) => (result, true),
        _ => (
            ToolResult {
                content: String::new(),
                is_error: true,
                error_code: Some(ToolErrorCode::IoError),
                artifact_id: None,
            },
            false,
        ),
    };
    assert!(completed, "expected a completed tool call");
    result
}

#[tokio::test]
async fn file_tool_schemas_are_strict_and_stably_sorted() {
    let registry = registry();
    let names: Vec<_> = registry
        .schemas("session-1")
        .into_iter()
        .map(|schema| schema.name)
        .collect();

    assert_eq!(
        names,
        [
            "edit_file".to_owned(),
            "list_dir".to_owned(),
            "move_files".to_owned(),
            "read_file".to_owned(),
            "write_file".to_owned()
        ]
    );

    let mut invalid_registry = ToolRegistry::new();
    let error = invalid_registry.register(Arc::new(InvalidSchemaTool));
    assert!(error.unwrap_err().to_string().contains("pattern"));
}

#[tokio::test]
async fn registry_remove_and_contains_keep_names_exact_and_sorted() {
    let mut registry = registry();
    assert!(registry.contains("list_dir"));
    assert!(!registry.contains("missing_tool"));
    assert!(!registry.remove(thalion_core::context::catalog::SEARCH));
    assert!(!registry.remove("missing_tool"));

    assert!(registry.remove("list_dir"));
    assert!(!registry.contains("list_dir"));
    assert_eq!(
        registry
            .schemas("session-1")
            .into_iter()
            .map(|schema| schema.name)
            .collect::<Vec<_>>(),
        ["edit_file", "move_files", "read_file", "write_file"]
    );

    let workspace = tempfile::tempdir().unwrap();
    let status = registry
        .invoke(
            call("removed-tool", "list_dir", json!({"path":"."})),
            &context(&workspace, "session-1", "task-1"),
            &DefaultPermissionService::new(),
        )
        .await;
    let result = match status {
        InvocationStatus::Completed(result) => Some(result),
        InvocationStatus::NeedsApproval { .. } | InvocationStatus::Denied(_) => None,
    };
    assert!(
        result.is_some(),
        "removed tool should return a completed error"
    );
    let Some(result) = result else {
        return;
    };
    assert!(result.is_error);
    assert_eq!(result.content, "unknown tool");
}

#[tokio::test]
async fn nested_move_schema_error_names_the_invalid_field() {
    let workspace = tempfile::tempdir().unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let status = registry()
        .invoke(
            call(
                "call-1",
                "move_files",
                json!({"moves": [{"from": "a.txt"}]}),
            ),
            &ctx,
            &DefaultPermissionService::new(),
        )
        .await;
    let error = result(status);

    assert_eq!(error.error_code, Some(ToolErrorCode::InvalidArguments));
    assert!(error.content.contains("moves[0].to"));

    let unknown_nested_field = result(
        registry()
            .invoke(
                call(
                    "call-2",
                    "move_files",
                    json!({"moves": [{"from": "a.txt", "to": "b.txt", "unexpected": true}]}),
                ),
                &ctx,
                &DefaultPermissionService::new(),
            )
            .await,
    );
    assert_eq!(
        unknown_nested_field.error_code,
        Some(ToolErrorCode::InvalidArguments)
    );
    assert!(unknown_nested_field.content.contains("moves[0].unexpected"));
}

#[tokio::test]
async fn small_read_returns_line_numbers_and_records_only_its_task_snapshot() {
    let workspace = tempfile::tempdir().unwrap();
    fs::write(workspace.path().join("notes.txt"), b"first\nsecond\n").unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let error_or_result = result(
        registry()
            .invoke(
                call("call-1", "read_file", json!({"path": "notes.txt"})),
                &ctx,
                &DefaultPermissionService::new(),
            )
            .await,
    );

    assert!(!error_or_result.is_error);
    assert_eq!(
        error_or_result.content,
        "     1\tfirst\n     2\tsecond\n\n2 lines total"
    );
    let path = ctx.workspace.join("notes.txt");
    let snapshot = ctx.ledger.get("task-1", &path).unwrap();
    assert_eq!(snapshot.len, 13);
    assert_eq!(
        snapshot.sha256,
        "dbea9325179efe46ea2add94f7b6b745ca983fabb208dc6d34aa064623d7ee23"
    );
    assert!(snapshot.mtime_unix_nanos > 0);
    assert!(ctx.ledger.get("task-2", &path).is_none());
}

#[tokio::test]
async fn five_kilobyte_chinese_file_is_returned_without_losing_its_middle() {
    let workspace = tempfile::tempdir().unwrap();
    let document = format!(
        "开始{}中间关键内容{}结尾",
        "中文段落。".repeat(150),
        "校验文字。".repeat(150)
    );
    assert!(document.len() > 4_096 && document.len() < 8_192);
    fs::write(workspace.path().join("chinese.txt"), document.as_bytes()).unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let read = result(
        registry()
            .invoke(
                call("read-chinese", "read_file", json!({"path": "chinese.txt"})),
                &ctx,
                &DefaultPermissionService::new(),
            )
            .await,
    );

    assert!(!read.is_error);
    assert!(read.content.contains("中间关键内容"));
    assert!(read.content.contains("校验文字。"));
    assert!(read.artifact_id.is_some());
    assert!(
        ctx.ledger
            .is_fully_read("task-1", &ctx.workspace.join("chinese.txt"))
    );
}

#[tokio::test]
async fn partial_read_only_authorizes_edits_to_text_that_was_shown() {
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().join("notes.txt");
    fs::write(&path, "first\nsecond\nthird\nfourth\n").unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let permissions = DefaultPermissionService::new();
    let registry = registry();
    let read = result(
        registry
            .invoke(
                call(
                    "partial-read",
                    "read_file",
                    json!({"path": "notes.txt", "offset": 2, "limit": 1}),
                ),
                &ctx,
                &permissions,
            )
            .await,
    );
    assert!(read.content.contains("second"));
    assert!(!ctx.ledger.is_fully_read("task-1", &path));

    let blind_edit = result(
        invoke_approved(
            &registry,
            call(
                "blind-edit",
                "edit_file",
                json!({"path": "notes.txt", "old_string": "fourth", "new_string": "changed"}),
            ),
            &ctx,
            &permissions,
        )
        .await,
    );
    assert!(blind_edit.is_error);
    assert_eq!(blind_edit.error_code, Some(ToolErrorCode::Conflict));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "first\nsecond\nthird\nfourth\n"
    );

    let visible_edit = result(
        invoke_approved(
            &registry,
            call(
                "visible-edit",
                "edit_file",
                json!({"path": "notes.txt", "old_string": "second", "new_string": "updated"}),
            ),
            &ctx,
            &permissions,
        )
        .await,
    );
    assert!(!visible_edit.is_error);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "first\nupdated\nthird\nfourth\n"
    );
    assert!(!ctx.ledger.is_fully_read("task-1", &path));
}

#[tokio::test]
async fn default_read_page_stops_at_a_safe_byte_boundary_and_reports_next_line() {
    let workspace = tempfile::tempdir().unwrap();
    let content = (0..400)
        .map(|line| format!("line-{line:04}-{}", "x".repeat(100)))
        .collect::<Vec<_>>()
        .join("\n");
    let path = workspace.path().join("many-lines.txt");
    fs::write(&path, content).unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let path = ctx.workspace.join("many-lines.txt");
    let read = result(
        registry()
            .invoke(
                call(
                    "bounded-read",
                    "read_file",
                    json!({"path": "many-lines.txt"}),
                ),
                &ctx,
                &DefaultPermissionService::new(),
            )
            .await,
    );

    assert!(read.content.len() <= 12 * 1024);
    assert!(read.content.contains("Continue with offset"));
    assert!(ctx.ledger.covers("task-1", &path, 0..9));
    assert!(!ctx.ledger.covers("task-1", &path, 44289..44298));
    assert!(!ctx.ledger.is_fully_read("task-1", &path));
}

#[test]
fn tool_results_preserve_medium_output_and_archive_larger_results() {
    let artifacts = ArtifactStore::default();
    let small = "a".repeat(1_999);
    assert_eq!(
        crate::registry::grade_content("session-1", &small, &artifacts).content,
        small
    );
    assert_eq!(
        crate::registry::grade_content("session-1", &"a".repeat(2_047), &artifacts).content,
        "a".repeat(2_047)
    );
    let at_small_limit =
        crate::registry::grade_content("session-1", &"a".repeat(INLINE_LIMIT_BYTES), &artifacts);
    assert_eq!(at_small_limit.content, "a".repeat(INLINE_LIMIT_BYTES));
    assert!(at_small_limit.artifact_id.is_some());

    let medium = "b".repeat(4_096);
    let preserved = crate::registry::grade_content("session-1", &medium, &artifacts);
    assert_eq!(preserved.content, medium);
    assert!(preserved.artifact_id.is_some());

    let large = "c".repeat(INLINE_LIMIT_BYTES + 1);
    let artifact = crate::registry::grade_content("session-1", &large, &artifacts);
    let id = artifact.artifact_id.unwrap();
    assert!(
        artifact
            .content
            .contains(&format!("{} bytes", INLINE_LIMIT_BYTES + 1))
    );
    assert_eq!(artifacts.read("session-1", &id, 0, 3).unwrap(), b"ccc");
    assert!(artifacts.read("session-2", &id, 0, 3).is_err());
    let exact_inline_limit =
        crate::registry::grade_content("session-1", &"d".repeat(INLINE_LIMIT_BYTES), &artifacts);
    assert_eq!(exact_inline_limit.content, "d".repeat(INLINE_LIMIT_BYTES));
    assert!(exact_inline_limit.artifact_id.is_some());
}

#[tokio::test]
async fn long_file_line_is_paged_inline_and_partial_read_does_not_authorize_overwrite() {
    let workspace = tempfile::tempdir().unwrap();
    fs::write(workspace.path().join("large.txt"), vec![b'x'; 70_000]).unwrap();
    let registry = registry();
    let ctx = context(&workspace, "session-1", "task-1");
    let read = result(
        registry
            .invoke(
                call("read", "read_file", json!({"path": "large.txt"})),
                &ctx,
                &DefaultPermissionService::new(),
            )
            .await,
    );
    assert!(!read.is_error);
    assert!(read.artifact_id.is_some());
    assert!(read.content.len() <= 12 * 1024);
    assert!(read.content.contains("column_offset"));
    assert!(
        !ctx.ledger
            .is_fully_read("task-1", &ctx.workspace.join("large.txt"))
    );
}

#[tokio::test]
async fn all_tool_execution_paths_use_the_core_grading_rules() {
    let workspace = tempfile::tempdir().unwrap();
    fs::write(workspace.path().join("large.txt"), vec![b'x'; 70_000]).unwrap();
    let mut registry = registry();
    registry.register(Arc::new(LargeAsyncTool)).unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let permissions = DefaultPermissionService::new();

    let (file_status, file_kind, file_bytes, _) = registry
        .invoke_inner(
            call("file-call", "read_file", json!({"path": "large.txt"})),
            &ctx,
            &permissions,
            &mut |_, _| {},
        )
        .await;
    let file = result(file_status);
    assert_eq!(file_kind, ResultKind::Artifact);
    assert_eq!(file_bytes, file.content.len() as u64);
    assert!(file.artifact_id.is_some());

    let (async_status, async_kind, async_bytes, _) = registry
        .invoke_inner(
            call("async-call", "large_async", json!({})),
            &ctx,
            &permissions,
            &mut |_, _| {},
        )
        .await;
    let asynchronous = result(async_status);
    assert_eq!(async_kind, ResultKind::Artifact);
    assert_eq!(async_bytes, asynchronous.content.len() as u64);
    assert!(asynchronous.artifact_id.is_some());
    assert_ne!(file.artifact_id, asynchronous.artifact_id);
}

#[tokio::test]
async fn artifacts_survive_registry_restart_and_are_session_scoped() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let permissions = DefaultPermissionService::new();

    let mut first = ToolRegistry::at(home.path());
    register_file_tools(&mut first).unwrap();
    first.register(Arc::new(LargeAsyncTool)).unwrap();
    let stored = result(
        first
            .invoke(
                call("read-large", "large_async", json!({})),
                &ctx,
                &permissions,
            )
            .await,
    );
    let artifact_id = stored.artifact_id.unwrap();
    drop(first);

    let mut second = ToolRegistry::at(home.path());
    register_file_tools(&mut second).unwrap();
    second.register(Arc::new(LargeAsyncTool)).unwrap();
    assert!(
        second
            .schemas("session-1")
            .iter()
            .any(|schema| schema.name == "read_artifact")
    );
    assert!(
        !second
            .schemas("session-2")
            .iter()
            .any(|schema| schema.name == "read_artifact")
    );
    let page = result(
        second
            .invoke(
                call(
                    "read-page",
                    "read_artifact",
                    json!({"id": artifact_id, "offset": 0, "limit": 8}),
                ),
                &ctx,
                &permissions,
            )
            .await,
    );
    assert_eq!(page.content, format!("😀{}", "q".repeat(4)));

    let other_session = context(&workspace, "session-2", "task-2");
    let denied = result(
        second
            .invoke(
                call(
                    "read-other-session",
                    "read_artifact",
                    json!({"id": artifact_id}),
                ),
                &other_session,
                &permissions,
            )
            .await,
    );
    assert_eq!(denied.error_code, Some(ToolErrorCode::NotFound));
}

#[tokio::test]
async fn denied_calls_do_not_store_artifacts() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let path = outside.path().join("large.txt");
    fs::write(&path, vec![b'x'; 70_000]).unwrap();
    let registry = registry();
    let ctx = context(&workspace, "session-1", "task-1");

    let status = registry
        .invoke(
            call(
                "denied-call",
                "read_file",
                json!({"path": path.to_str().unwrap()}),
            ),
            &ctx,
            &DefaultPermissionService::new(),
        )
        .await;
    assert!(matches!(status, InvocationStatus::Denied(_)));
    assert!(!registry.artifacts().has_artifact("session-1"));
    assert!(
        registry
            .artifacts()
            .artifact_path_for_tool_call("session-1", "denied-call")
            .is_none()
    );
}

#[tokio::test]
async fn concurrent_registries_keep_their_own_invocation_identity() {
    struct ReadIdentity(Arc<tokio::sync::Barrier>);

    #[async_trait]
    impl Tool for ReadIdentity {
        fn name(&self) -> &str {
            "read_identity"
        }
        fn schema(&self) -> Value {
            json!({"type":"object","properties":{},"additionalProperties":false})
        }
        fn access(&self, _: &Value) -> AccessRequest {
            AccessRequest {
                kind: AccessKind::Read,
                paths: vec![],
                argv: None,
            }
        }
        async fn run(&self, _: Value, _: &ToolCtx) -> ToolResult {
            self.0.wait().await;
            let (id, _) = crate::registry::invocation_identity().unwrap();
            self.0.wait().await;
            ToolResult {
                content: id,
                is_error: false,
                error_code: None,
                artifact_id: None,
            }
        }
    }

    let workspace = tempfile::tempdir().unwrap();
    let ctx = context(&workspace, "session", "task");
    let tool = Arc::new(ReadIdentity(Arc::new(tokio::sync::Barrier::new(2))));
    let mut first = ToolRegistry::new();
    let mut second = ToolRegistry::new();
    first.register(tool.clone()).unwrap();
    second.register(tool).unwrap();
    let permissions = DefaultPermissionService::new();
    let (a, b) = tokio::join!(
        first.invoke(
            call("first", "read_identity", json!({})),
            &ctx,
            &permissions
        ),
        second.invoke(
            call("second", "read_identity", json!({})),
            &ctx,
            &permissions
        ),
    );
    assert_eq!(result(a).content, "first");
    assert_eq!(result(b).content, "second");
}

#[tokio::test]
async fn artifact_reader_returns_complete_default_and_maximum_pages() {
    let workspace = tempfile::tempdir().unwrap();
    let document = format!("😀{}", "q".repeat(99_996));
    let mut registry = registry();
    registry.register(Arc::new(LargeAsyncTool)).unwrap();
    let ctx = context(&workspace, "session", "task");
    let permissions = DefaultPermissionService::new();
    let stored = result(
        registry
            .invoke(call("read", "large_async", json!({})), &ctx, &permissions)
            .await,
    );
    let id = stored.artifact_id.unwrap();
    let formatted = document;
    let page = result(
        registry
            .invoke(
                call("first", "read_artifact", json!({"id":id})),
                &ctx,
                &permissions,
            )
            .await,
    );
    assert_eq!(page.content.len(), 16_384);
    assert_eq!(page.content, formatted[..16_384]);
    let page = result(
        registry
            .invoke(
                call(
                    "second",
                    "read_artifact",
                    json!({"id":id,"offset":16_384,"limit":65_536}),
                ),
                &ctx,
                &permissions,
            )
            .await,
    );
    assert_eq!(page.content.len(), 65_536);
    assert_eq!(page.content, formatted[16_384..81_920]);
    let last = result(
        registry
            .invoke(
                call(
                    "third",
                    "read_artifact",
                    json!({"id":id,"offset":81_920,"limit":65_536}),
                ),
                &ctx,
                &permissions,
            )
            .await,
    );
    assert_eq!(last.content, formatted[81_920..]);
}

#[cfg(unix)]
#[tokio::test]
async fn file_read_keeps_the_approved_document_when_its_alias_is_removed() {
    #[cfg(target_os = "linux")]
    use std::os::unix::ffi::OsStringExt;
    use std::{ffi::OsString, path::PathBuf};
    struct RemoveAlias(PathBuf);
    impl PermissionService for RemoveAlias {
        fn decide(
            &self,
            origin: &CallOrigin<'_>,
            _: &ToolCall,
            _: &str,
            request: &AccessRequest,
        ) -> Decision {
            assert_eq!(request.paths, vec![self.0.clone()]);
            fs::remove_file(origin.workspace.join("shortcut")).unwrap();
            Decision::Allow
        }
        fn record_answer(&self, _: &CallOrigin<'_>, _: &str, _: &str, _: UserAnswer) {}
        fn mark_untrusted_service_data(&self, _: &CallOrigin<'_>) {}
        fn clear_untrusted_service_data(&self, _: &CallOrigin<'_>) {}
    }
    let workspace = tempfile::tempdir().unwrap();
    #[cfg(target_os = "linux")]
    let native_name = OsString::from_vec(b"notes-\xff.txt".to_vec());
    #[cfg(not(target_os = "linux"))]
    let native_name = OsString::from("notes.txt");
    fs::write(workspace.path().join(&native_name), "approved document").unwrap();
    std::os::unix::fs::symlink(&native_name, workspace.path().join("shortcut")).unwrap();
    let ctx = context(&workspace, "session", "task");
    let read = result(
        registry()
            .invoke(
                call("read", "read_file", json!({"path":"shortcut"})),
                &ctx,
                &RemoveAlias(ctx.workspace.join(native_name)),
            )
            .await,
    );
    assert_eq!(read.content, "     1\tapproved document\n\n1 lines total");
}

#[tokio::test]
async fn permission_denial_does_not_modify_the_target_file() {
    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("report.txt");
    fs::write(&target, b"original").unwrap();
    let store = Arc::new(RecordingCheckpointStore::default());
    let ctx = ToolCtx {
        checkpoints: store.clone(),
        ..context(&workspace, "session-1", "task-1")
    };
    let status = registry()
        .invoke(
            call(
                "call-1",
                "write_file",
                json!({"path": "report.txt", "content": "replacement"}),
            ),
            &ctx,
            &RejectWrites,
        )
        .await;

    assert!(matches!(
        status,
        InvocationStatus::Denied(DenyReason::OutsideWorkspace)
    ));
    assert_eq!(fs::read(target).unwrap(), b"original");
    assert!(store.sequence.lock().unwrap().is_empty());
}

#[tokio::test]
async fn recursive_listing_marks_sensitive_directories_without_enumerating_them() {
    let workspace = tempfile::tempdir().unwrap();
    for (directory, name) in [(".ssh", "private-entry"), ("docs", "public-entry")] {
        let path = workspace.path().join(directory);
        fs::create_dir(&path).unwrap();
        fs::write(path.join(name), b"fixture").unwrap();
    }
    let ctx = context(&workspace, "session-1", "task-1");
    let listing = result(
        registry()
            .invoke(
                call("list", "list_dir", json!({"path": ".", "depth": 3})),
                &ctx,
                &DefaultPermissionService::new(),
            )
            .await,
    );
    assert!(!listing.is_error, "{}", listing.content);
    assert!(listing.content.contains(".ssh [dir, sensitive]"));
    assert!(listing.content.contains("public-entry"));
    assert!(!listing.content.contains("private-entry"));
}

#[tokio::test]
async fn registered_file_reads_are_denied_for_sensitive_and_outside_paths() {
    let workspace = tempfile::tempdir().unwrap();
    let sensitive = workspace.path().join(".env");
    fs::write(&sensitive, b"secret marker").unwrap();
    let outside = workspace.path().with_extension("outside-secret.txt");
    fs::write(&outside, b"outside marker").unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let registry = registry();
    let permissions = DefaultPermissionService::new();

    let sensitive_status = registry
        .invoke(
            call("sensitive", "read_file", json!({"path": ".env"})),
            &ctx,
            &permissions,
        )
        .await;
    assert_eq!(
        sensitive_status,
        InvocationStatus::Denied(DenyReason::SensitivePath)
    );
    assert!(ctx.ledger.get("task-1", &sensitive).is_none());
    assert_eq!(fs::read(&sensitive).unwrap(), b"secret marker");

    let outside_status = registry
        .invoke(
            call(
                "outside",
                "read_file",
                json!({"path": outside.to_string_lossy()}),
            ),
            &ctx,
            &permissions,
        )
        .await;
    assert_eq!(
        outside_status,
        InvocationStatus::Denied(DenyReason::OutsideWorkspace)
    );
    assert!(ctx.ledger.get("task-1", &outside).is_none());
    assert_eq!(fs::read(&outside).unwrap(), b"outside marker");
    fs::remove_file(outside).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn sensitive_symlink_name_remains_denied_after_path_normalization() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("ordinary.txt");
    let sensitive_link = workspace.path().join(".env");
    fs::write(&target, b"private marker").unwrap();
    symlink(&target, &sensitive_link).unwrap();
    let ctx = context(&workspace, "session-1", "task-1");

    let status = registry()
        .invoke(
            call("sensitive-symlink", "read_file", json!({"path": ".env"})),
            &ctx,
            &DefaultPermissionService::new(),
        )
        .await;

    assert_eq!(status, InvocationStatus::Denied(DenyReason::SensitivePath));
    assert!(ctx.ledger.get("task-1", &target).is_none());
    assert_eq!(fs::read(target).unwrap(), b"private marker");
}

#[cfg(unix)]
#[tokio::test]
async fn resolving_sensitive_symlink_returns_permission_denied_error_code() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("ordinary.txt");
    fs::write(&target, b"private marker").unwrap();
    symlink(&target, workspace.path().join(".env")).unwrap();
    let ctx = context(&workspace, "session-1", "task-1");

    let status = registry()
        .invoke(
            call("sensitive-error-code", "read_file", json!({"path": ".env"})),
            &ctx,
            &AllowAll,
        )
        .await;

    let error = result(status);
    assert!(error.is_error);
    assert_eq!(error.error_code, Some(ToolErrorCode::PermissionDenied));
    assert!(!error.content.contains("private marker"));
    assert!(ctx.ledger.get("task-1", &target).is_none());
}

#[test]
fn artifact_pages_preserve_utf8_across_byte_boundaries() {
    let artifacts = ArtifactStore::default();
    let content = format!("{}😀{}", "a".repeat(16_382), "b".repeat(50_000));
    let artifact = crate::registry::grade_content("session-1", &content, &artifacts);
    let id = artifact.artifact_id.unwrap();
    let mut pages = Vec::new();
    let mut offset = 0;

    while offset < content.len() {
        let page = artifacts
            .read("session-1", &id, offset, 16_384)
            .expect("artifact page should be available");
        std::str::from_utf8(&page).expect("artifact page should contain complete UTF-8");
        assert!(
            page.len() <= 16_384,
            "artifact page exceeded its byte limit"
        );
        assert!(!page.is_empty(), "artifact paging must make progress");
        offset += page.len();
        pages.extend(page);
    }

    assert_eq!(String::from_utf8(pages).unwrap(), content);
}

#[test]
fn artifact_page_reports_when_limit_cannot_fit_next_utf8_character() {
    let artifacts = ArtifactStore::default();
    let content = format!("😀{}", "a".repeat(65_533));
    let artifact = crate::registry::grade_content("session-1", &content, &artifacts);
    let id = artifact.artifact_id.unwrap();

    assert!(matches!(
        artifacts.read("session-1", &id, 0, 1),
        Err(ArtifactReadError::LimitTooSmall { required: 4 })
    ));
}

#[test]
fn artifact_page_rejects_offset_inside_utf8_character() {
    let artifacts = ArtifactStore::default();
    let content = format!("x😀{}", "a".repeat(65_532));
    let artifact = crate::registry::grade_content("session-1", &content, &artifacts);
    let id = artifact.artifact_id.unwrap();

    assert!(matches!(
        artifacts.read("session-1", &id, 2, 16),
        Err(ArtifactReadError::InvalidOffset {
            next_valid_offset: 5
        })
    ));
}

#[tokio::test]
async fn read_artifact_reports_an_invalid_utf8_offset_as_invalid_arguments() {
    let workspace = tempfile::tempdir().unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let mut registry = registry();
    registry.register(Arc::new(LargeAsyncTool)).unwrap();

    let source = result(
        registry
            .invoke(
                call("large-file", "large_async", json!({})),
                &ctx,
                &DefaultPermissionService::new(),
            )
            .await,
    );
    let artifact_id = source.artifact_id.unwrap();
    let invalid_offset = result(
        registry
            .invoke(
                call(
                    "invalid-artifact-offset",
                    "read_artifact",
                    json!({"id": artifact_id.clone(), "offset": 2, "limit": 8}),
                ),
                &ctx,
                &DefaultPermissionService::new(),
            )
            .await,
    );

    assert!(invalid_offset.is_error);
    assert_eq!(
        invalid_offset.error_code,
        Some(ToolErrorCode::InvalidArguments)
    );
    assert!(invalid_offset.content.contains("byte offset is 4"));

    let too_small_limit = result(
        registry
            .invoke(
                call(
                    "small-artifact-limit",
                    "read_artifact",
                    json!({"id": artifact_id, "offset": 0, "limit": 1}),
                ),
                &ctx,
                &DefaultPermissionService::new(),
            )
            .await,
    );

    assert!(too_small_limit.is_error);
    assert_eq!(
        too_small_limit.error_code,
        Some(ToolErrorCode::InvalidArguments)
    );
    assert!(too_small_limit.content.contains("at least 4 bytes"));
}

#[tokio::test]
async fn writing_to_a_directory_returns_a_real_io_error_without_replacing_it() {
    let workspace = tempfile::tempdir().unwrap();
    fs::create_dir(workspace.path().join("folder")).unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let registry = registry();
    let written = result(
        invoke_approved(
            &registry,
            call(
                "write",
                "write_file",
                json!({"path": "folder", "content": "replacement"}),
            ),
            &ctx,
            &DefaultPermissionService::new(),
        )
        .await,
    );

    assert_eq!(written.error_code, Some(ToolErrorCode::IoError));
    assert!(workspace.path().join("folder").is_dir());
    assert_eq!(fs::read_dir(workspace.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn write_after_external_change_returns_conflict_without_overwriting() {
    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("report.txt");
    fs::write(&target, b"before").unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    let read = result(
        registry
            .invoke(
                call("read", "read_file", json!({"path": "report.txt"})),
                &ctx,
                &permissions,
            )
            .await,
    );
    assert!(!read.is_error);
    fs::write(&target, b"external edit").unwrap();

    let write = result(
        invoke_approved(
            &registry,
            call(
                "write",
                "write_file",
                json!({"path": "report.txt", "content": "agent edit"}),
            ),
            &ctx,
            &permissions,
        )
        .await,
    );

    assert_eq!(write.error_code, Some(ToolErrorCode::Conflict));
    assert_eq!(fs::read(target).unwrap(), b"external edit");
}

#[tokio::test]
async fn write_after_external_deletion_returns_conflict_without_recreating_file() {
    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("report.txt");
    fs::write(&target, b"before").unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let registry = registry();
    let permissions = DefaultPermissionService::new();

    result(
        registry
            .invoke(
                call(
                    "read-before-write",
                    "read_file",
                    json!({"path": "report.txt"}),
                ),
                &ctx,
                &permissions,
            )
            .await,
    );
    fs::remove_file(&target).unwrap();

    let write = result(
        invoke_approved(
            &registry,
            call(
                "write-after-delete",
                "write_file",
                json!({"path": "report.txt", "content": "agent edit"}),
            ),
            &ctx,
            &permissions,
        )
        .await,
    );

    assert_eq!(write.error_code, Some(ToolErrorCode::Conflict));
    assert!(!target.exists());
}

#[tokio::test]
async fn edit_after_external_deletion_returns_conflict_without_recreating_file() {
    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("report.txt");
    fs::write(&target, b"before edit").unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    result(
        registry
            .invoke(
                call(
                    "read-before-edit",
                    "read_file",
                    json!({"path": "report.txt"}),
                ),
                &ctx,
                &permissions,
            )
            .await,
    );
    fs::remove_file(&target).unwrap();

    let edit = result(
        invoke_approved(
            &registry,
            call(
                "edit-after-delete",
                "edit_file",
                json!({
                    "path": "report.txt",
                    "old_string": "before",
                    "new_string": "agent edit"
                }),
            ),
            &ctx,
            &permissions,
        )
        .await,
    );

    assert_eq!(edit.error_code, Some(ToolErrorCode::Conflict));
    assert!(!target.exists());
}

#[tokio::test]
async fn edit_preserves_utf8_bom_crlf_and_existing_permission_bits() {
    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("windows.txt");
    fs::write(&target, b"\xef\xbb\xbfalpha\r\nbeta\r\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
    }
    let ctx = context(&workspace, "session-1", "task-1");
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    result(
        registry
            .invoke(
                call("read", "read_file", json!({"path": "windows.txt"})),
                &ctx,
                &permissions,
            )
            .await,
    );

    let edited = result(
        invoke_approved(
            &registry,
            call(
                "edit",
                "edit_file",
                json!({"path": "windows.txt", "old_string": "beta\n", "new_string": "gamma\n"}),
            ),
            &ctx,
            &permissions,
        )
        .await,
    );

    assert!(!edited.is_error);
    assert_eq!(
        fs::read(&target).unwrap(),
        b"\xef\xbb\xbfalpha\r\ngamma\r\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
}

#[tokio::test]
async fn edit_reports_no_match_and_ambiguous_match_from_real_file_contents() {
    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("duplicates.txt");
    fs::write(&target, b"one needle\ntwo needle\nbanana\n").unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    result(
        registry
            .invoke(
                call("read", "read_file", json!({"path": "duplicates.txt"})),
                &ctx,
                &permissions,
            )
            .await,
    );

    let no_match = result(
        invoke_approved(
            &registry,
            call(
                "no-match",
                "edit_file",
                json!({"path": "duplicates.txt", "old_string": "missing", "new_string": "x"}),
            ),
            &ctx,
            &permissions,
        )
        .await,
    );
    assert_eq!(no_match.error_code, Some(ToolErrorCode::NoMatch));
    assert_eq!(
        fs::read(&target).unwrap(),
        b"one needle\ntwo needle\nbanana\n"
    );

    let ambiguous = result(
        invoke_approved(
            &registry,
            call(
                "ambiguous",
                "edit_file",
                json!({"path": "duplicates.txt", "old_string": "needle", "new_string": "updated"}),
            ),
            &ctx,
            &permissions,
        )
        .await,
    );
    assert_eq!(ambiguous.error_code, Some(ToolErrorCode::AmbiguousMatch));
    let overlap = result(
        invoke_approved(
            &registry,
            call(
                "overlap",
                "edit_file",
                json!({"path": "duplicates.txt", "old_string": "ana", "new_string": "x"}),
            ),
            &ctx,
            &permissions,
        )
        .await,
    );
    assert_eq!(overlap.error_code, Some(ToolErrorCode::AmbiguousMatch));
    assert_eq!(
        fs::read(target).unwrap(),
        b"one needle\ntwo needle\nbanana\n"
    );
}

#[tokio::test]
async fn file_tools_report_not_found_binary_too_large_and_cancelled_errors() {
    let workspace = tempfile::tempdir().unwrap();
    fs::write(workspace.path().join("binary.bin"), [0xff, 0xfe, 0x00]).unwrap();
    fs::write(
        workspace.path().join("large.bin"),
        vec![b'a'; 10 * 1024 * 1024 + 1],
    )
    .unwrap();
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    let ctx = context(&workspace, "session-1", "task-1");

    for (path, expected) in [
        ("missing.txt", ToolErrorCode::NotFound),
        ("binary.bin", ToolErrorCode::BinaryFile),
        ("large.bin", ToolErrorCode::TooLarge),
    ] {
        let error = result(
            registry
                .invoke(
                    call(path, "read_file", json!({"path": path})),
                    &ctx,
                    &permissions,
                )
                .await,
        );
        assert_eq!(error.error_code, Some(expected), "{path}");
    }

    let cancelled = context(&workspace, "session-2", "task-2");
    cancelled.cancel.cancel();
    let error = result(
        registry
            .invoke(
                call("cancelled", "list_dir", json!({"path": "."})),
                &cancelled,
                &permissions,
            )
            .await,
    );
    assert_eq!(error.error_code, Some(ToolErrorCode::Cancelled));
}

#[tokio::test]
async fn large_file_can_be_read_in_requested_line_segments_and_is_fully_hashed() {
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().join("paged.txt");
    let mut bytes = b"first\n".to_vec();
    bytes.extend(vec![b'x'; 10 * 1024 * 1024 + 1]);
    bytes.extend_from_slice(b"\nthird\n");
    fs::write(&path, &bytes).unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let read = result(
        registry()
            .invoke(
                call(
                    "page",
                    "read_file",
                    json!({"path": "paged.txt", "offset": 1, "limit": 1}),
                ),
                &ctx,
                &DefaultPermissionService::new(),
            )
            .await,
    );

    assert!(!read.is_error);
    assert_eq!(read.content, "     1\tfirst\n\n3 lines total");
    assert!(
        !ctx.ledger
            .is_fully_read("task-1", &ctx.workspace.join("paged.txt"))
    );
    let snapshot = ctx
        .ledger
        .get("task-1", &ctx.workspace.join("paged.txt"))
        .unwrap();
    assert_eq!(snapshot.len, bytes.len() as u64);
    assert_eq!(snapshot.sha256.len(), 64);
}

#[tokio::test]
async fn move_files_authorizes_the_manifest_once_and_preserves_collisions() {
    let workspace = tempfile::tempdir().unwrap();
    fs::write(workspace.path().join("source.txt"), b"move me").unwrap();
    fs::write(workspace.path().join("existing.txt"), b"keep me").unwrap();
    let sibling = workspace.path().join("existing-hard-link.txt");
    fs::hard_link(workspace.path().join("source.txt"), &sibling).unwrap();
    let store = Arc::new(RecordingCheckpointStore::default());
    let ctx = ToolCtx {
        checkpoints: store.clone(),
        ..context(&workspace, "session-1", "task-1")
    };
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    let moved = result(
        invoke_approved(
            &registry,
            call(
                "move",
                "move_files",
                json!({
                    "moves": [
                        {"from": "source.txt", "to": "archive/2026/source.txt"},
                        {"from": "existing.txt", "to": "archive/existing.txt"}
                    ],
                    "on_conflict": "skip"
                }),
            ),
            &ctx,
            &permissions,
        )
        .await,
    );

    assert!(!moved.is_error);
    assert_eq!(
        fs::read(workspace.path().join("archive/2026/source.txt")).unwrap(),
        b"move me"
    );
    assert_eq!(
        fs::read(workspace.path().join("archive/existing.txt")).unwrap(),
        b"keep me"
    );
    fs::write(&sibling, b"updated through an existing hard link").unwrap();
    assert_eq!(
        fs::read(workspace.path().join("archive/2026/source.txt")).unwrap(),
        b"updated through an existing hard link"
    );
    assert!(!workspace.path().join("source.txt").exists());
    assert!(moved.content.contains("moved 2"));
    let checkpoints = store.sequence.lock().unwrap();
    assert!(checkpoints.iter().any(|entry| entry
        == &format!(
            "checkpoint:Move:{}:task-1",
            ctx.workspace.join("source.txt").display()
        )));
    assert!(checkpoints.iter().any(|entry| entry
        == &format!(
            "checkpoint:Create:{}:task-1",
            ctx.workspace.join("archive").display()
        )));
    assert!(
        checkpoints.iter().any(|entry| entry
            == &format!(
                "checkpoint:Create:{}:task-1",
                ctx.workspace.join("archive").join("2026").display()
            )),
        "recorded checkpoints: {checkpoints:?}"
    );
    assert!(checkpoints.iter().any(|entry| entry
        == &format!(
            "checkpoint:Create:{}:task-1",
            ctx.workspace
                .join("archive")
                .join("2026")
                .join("source.txt")
                .display()
        )));
    assert_eq!(store.intents.lock().unwrap()[0].tool_call_id, "move");
    assert_eq!(
        store.effects.lock().unwrap()[0].state,
        thalion_core::tool::EffectState::Applied
    );
}

#[cfg(unix)]
#[tokio::test]
async fn move_files_continues_after_an_operating_system_read_denial() {
    use std::os::unix::fs::PermissionsExt;
    let workspace = tempfile::tempdir().unwrap();
    let ctx = context(&workspace, "session", "task");
    let private = ctx.workspace.join("restricted");
    fs::write(&private, b"private").unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o000)).unwrap();
    let privileged_reader = fs::File::open(&private).is_ok();
    fs::write(ctx.workspace.join("normal"), b"ok").unwrap();
    let moved = result(
        invoke_approved(
            &registry(),
            call(
                "mixed",
                "move_files",
                json!({"moves": [
                    {"from": "restricted", "to": "first"}, {"from": "normal", "to": "second"}
                ]}),
            ),
            &ctx,
            &DefaultPermissionService::new(),
        )
        .await,
    );
    assert!(!moved.is_error, "{}", moved.content);
    assert_eq!(fs::read(ctx.workspace.join("second")).unwrap(), b"ok");
    if privileged_reader {
        assert!(moved.content.contains("moved 2, skipped 0, failed 0"));
    } else {
        assert!(moved.content.contains("moved 1, skipped 0, failed 1"));
        assert!(private.exists());
        assert!(!ctx.workspace.join("first").exists());
    }
}

#[tokio::test]
async fn move_files_runs_valid_entries_and_reports_each_invalid_source() {
    let workspace = tempfile::tempdir().unwrap();
    fs::create_dir(workspace.path().join("folder")).unwrap();
    fs::write(workspace.path().join("valid.txt"), b"keep moving").unwrap();
    let store = Arc::new(RecordingCheckpointStore::default());
    let ctx = ToolCtx {
        checkpoints: store.clone(),
        ..context(&workspace, "session-1", "task-1")
    };
    let registry = registry();
    let moved = result(
        invoke_approved(
            &registry,
            call(
                "mixed",
                "move_files",
                json!({"moves": [
                    {"from": "missing.txt", "to": "unused/missing.txt"},
                    {"from": "folder", "to": "unused/folder"},
                    {"from": "valid.txt", "to": "valid.txt"},
                    {"from": "valid.txt", "to": "archive/valid.txt"}
                ]}),
            ),
            &ctx,
            &DefaultPermissionService::new(),
        )
        .await,
    );

    assert!(
        moved.content.contains("moved 1, skipped 0, failed 3"),
        "{}",
        moved.content
    );
    assert!(!moved.is_error);
    assert!(moved.content.contains("moves[0]") && moved.content.contains("missing.txt"));
    assert!(moved.content.contains("moves[1]") && moved.content.contains("folder"));
    assert!(
        moved
            .content
            .lines()
            .any(|line| line.contains("moves[2]") && line.contains("same path"))
    );
    assert!(ctx.workspace.join("folder").is_dir());
    assert!(!ctx.workspace.join("unused").exists());
    assert!(!ctx.workspace.join("valid.txt").exists());
    assert_eq!(
        fs::read(ctx.workspace.join("archive/valid.txt")).unwrap(),
        b"keep moving"
    );
    let effects = store.effects.lock().unwrap();
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0].state, thalion_core::tool::EffectState::Partial);
    assert!(effects[0].targets.iter().any(|target| target.path
        == ctx.workspace.join("archive/valid.txt")
        && target.after_sha256.is_some()));
    assert!(
        store.intents.lock().unwrap()[0]
            .targets
            .iter()
            .all(|target| !target.path.starts_with(ctx.workspace.join("unused")))
    );
}

#[tokio::test]
async fn move_files_skips_existing_destination_and_keeps_source_bytes() {
    let workspace = tempfile::tempdir().unwrap();
    fs::write(workspace.path().join("source.txt"), b"source").unwrap();
    fs::create_dir(workspace.path().join("target")).unwrap();
    fs::write(workspace.path().join("target/source.txt"), b"destination").unwrap();
    let ctx = context(&workspace, "session-1", "task-1");
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    let moved = result(
        invoke_approved(
            &registry,
            call(
                "move",
                "move_files",
                json!({"moves": [{"from": "source.txt", "to": "target/source.txt"}], "on_conflict": "skip"}),
            ),
            &ctx,
            &permissions,
        )
        .await,
    );

    assert!(moved.content.contains("skipped 1"));
    assert_eq!(
        fs::read(workspace.path().join("source.txt")).unwrap(),
        b"source"
    );
    assert_eq!(
        fs::read(workspace.path().join("target/source.txt")).unwrap(),
        b"destination"
    );
}

#[tokio::test]
async fn registered_writes_record_checkpoint_intent_effect_and_refresh_the_ledger() {
    let workspace = tempfile::tempdir().unwrap();
    let store = Arc::new(RecordingCheckpointStore::default());
    let ctx = ToolCtx {
        checkpoints: store.clone(),
        ..context(&workspace, "session-1", "task-1")
    };
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    let tool_call = call(
        "write",
        "write_file",
        json!({"path": "new.txt", "content": "new content"}),
    );
    let (approval_digest, needs_approval) =
        match registry.invoke(tool_call.clone(), &ctx, &permissions).await {
            InvocationStatus::NeedsApproval {
                approval_digest, ..
            } => (approval_digest, true),
            _ => (String::new(), false),
        };
    assert!(
        needs_approval,
        "write should require approval before execution"
    );
    assert!(!workspace.path().join("new.txt").exists());
    assert!(store.sequence.lock().unwrap().is_empty());
    let origin = CallOrigin {
        session_id: &ctx.session_id,
        task_id: &ctx.task_id,
        workspace: &ctx.workspace,
    };
    permissions.record_answer(
        &origin,
        &tool_call.id,
        &approval_digest,
        UserAnswer::Approved,
    );
    let written = result(registry.invoke(tool_call, &ctx, &permissions).await);

    assert!(!written.is_error);
    assert_eq!(
        store.sequence.lock().unwrap().as_slice(),
        [
            format!(
                "checkpoint:Create:{}:task-1",
                ctx.workspace.join("new.txt").display()
            ),
            "intent".to_owned(),
            "effect".to_owned()
        ]
    );
    assert_eq!(store.intents.lock().unwrap().len(), 1);
    assert_eq!(
        *store.stage_existed_at_write_intent.lock().unwrap(),
        [false]
    );
    assert_eq!(store.intents.lock().unwrap()[0].tool_call_id, "write");
    assert_eq!(
        store.intents.lock().unwrap()[0].approval_digest,
        approval_digest
    );
    assert_eq!(store.effects.lock().unwrap().len(), 1);
    assert!(
        ctx.ledger
            .get("task-1", &ctx.workspace.join("new.txt"))
            .is_some()
    );
}

#[tokio::test]
async fn symlink_write_uses_the_real_target_for_authorization_and_persistence() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let workspace = tempfile::tempdir().unwrap();
        fs::write(workspace.path().join("actual.txt"), b"before").unwrap();
        symlink("actual.txt", workspace.path().join("alias.txt")).unwrap();
        let ctx = context(&workspace, "session-1", "task-1");
        let registry = registry();
        let permissions = DefaultPermissionService::new();
        result(
            registry
                .invoke(
                    call("read", "read_file", json!({"path": "alias.txt"})),
                    &ctx,
                    &permissions,
                )
                .await,
        );
        let written = result(
            invoke_approved(
                &registry,
                call(
                    "write",
                    "write_file",
                    json!({"path": "alias.txt", "content": "after"}),
                ),
                &ctx,
                &permissions,
            )
            .await,
        );

        assert!(!written.is_error);
        assert_eq!(
            fs::read(workspace.path().join("actual.txt")).unwrap(),
            b"after"
        );
        assert!(
            fs::symlink_metadata(workspace.path().join("alias.txt"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}

mod checkpoints;

mod agent;

#[tokio::test]
async fn visible_pages_accumulate_only_for_one_version_and_allow_full_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "pages", "task");
    let registry = registry();
    let perm = DefaultPermissionService::new();
    let path = ctx.workspace.join("notes");
    fs::write(&path, "one\nunseen\nthree\n").unwrap();
    for (id, line) in [("a", 1), ("b", 3), ("c", 2)] {
        let page = result(
            registry
                .invoke(
                    call(
                        id,
                        "read_file",
                        json!({"path":"notes","offset":line,"limit":1}),
                    ),
                    &ctx,
                    &perm,
                )
                .await,
        );
        assert!(!page.is_error);
        let write = result(
            invoke_approved(
                &registry,
                call(
                    &format!("{id}-write"),
                    "write_file",
                    json!({"path":"notes","content":"new"}),
                ),
                &ctx,
                &perm,
            )
            .await,
        );
        if line != 2 {
            assert_eq!(write.error_code, Some(ToolErrorCode::Conflict));
            assert_eq!(fs::read_to_string(&path).unwrap(), "one\nunseen\nthree\n");
        } else {
            assert!(!write.is_error);
        }
    }
    fs::write(&path, "first\nsecond").unwrap();
    result(
        registry
            .invoke(
                call("d", "read_file", json!({"path":"notes","limit":1})),
                &ctx,
                &perm,
            )
            .await,
    );
    assert!(!ctx.ledger.is_fully_read(&ctx.task_id, &path));
}

#[tokio::test]
async fn organizer_can_page_past_five_hundred_without_an_artifact_reader() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "folder", "task");
    let mut registry = ToolRegistry::new();
    crate::register_organizer_tools(&mut registry).unwrap();
    for i in 0..513 {
        fs::write(ctx.workspace.join(format!("{i:03}")), "").unwrap();
    }
    let perm = DefaultPermissionService::new();
    for (idx, offset) in [0, 500].into_iter().enumerate() {
        let page = result(
            registry
                .invoke(
                    call(
                        &idx.to_string(),
                        "list_dir",
                        json!({"path":".","offset":offset}),
                    ),
                    &ctx,
                    &perm,
                )
                .await,
        );
        assert!(!page.is_error);
        assert!(page.artifact_id.is_none());
        assert!(
            page.content
                .contains(if idx == 0 { "offset 500" } else { "512 [file]" })
        );
    }
}

#[tokio::test]
async fn edits_of_visible_ranges_preserve_unseen_mixed_line_endings() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "visible", "task");
    let path = ctx.workspace.join("mixed.txt");
    fs::write(&path, b"\xef\xbb\xbfstart\r\nmiddle\nend\r\n").unwrap();
    let registry = registry();
    let perm = DefaultPermissionService::new();
    result(
        registry
            .invoke(
                call("a", "read_file", json!({"path":"mixed.txt","limit":1})),
                &ctx,
                &perm,
            )
            .await,
    );
    let edit = result(
        invoke_approved(
            &registry,
            call(
                "b",
                "edit_file",
                json!({"path":"mixed.txt","old_string":"start","new_string":"begin"}),
            ),
            &ctx,
            &perm,
        )
        .await,
    );
    assert!(!edit.is_error);
    assert_eq!(
        fs::read(path).unwrap(),
        b"\xef\xbb\xbfbegin\r\nmiddle\nend\r\n"
    );
}

#[tokio::test]
async fn long_unicode_line_reassembles_without_gaps_and_changed_artifact_cannot_grant_visibility() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "long", "task");
    let path = ctx.workspace.join("long");
    let body = "测试😀".repeat(2800);
    fs::write(&path, &body).unwrap();
    let local = registry();
    let perm = DefaultPermissionService::new();
    let mut assembled = String::new();
    for i in 0..3 {
        let page = result(
            local
                .invoke(
                    call(
                        &i.to_string(),
                        "read_file",
                        json!({"path":"long","column_offset":assembled.chars().count()+1}),
                    ),
                    &ctx,
                    &perm,
                )
                .await,
        );
        assert!(!page.is_error);
        let fragment = page
            .content
            .lines()
            .next()
            .unwrap()
            .split_once('\t')
            .unwrap()
            .1;
        assembled.push_str(fragment);
        if i < 2 {
            assert!(page.content.contains(&format!(
                "column_offset: {}.",
                assembled.chars().count() + 1
            )));
        }
        assert_eq!(ctx.ledger.is_fully_read(&ctx.task_id, &path), i == 2);
    }
    assert_eq!(assembled, body);
    let next = ToolCtx {
        task_id: "other".into(),
        ..ctx.clone()
    };
    fs::write(&path, "changed ".repeat(600)).unwrap();
    let collision = result(
        local
            .invoke(call("0", "read_file", json!({"path":"long"})), &next, &perm)
            .await,
    );
    assert_eq!(collision.error_code, Some(ToolErrorCode::IoError));
    assert!(next.ledger.get("other", &path).is_none());
}
