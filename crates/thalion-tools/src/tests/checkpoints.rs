mod indexed_completion;
mod undo_interrupted;

use super::*;
use crate::FileCheckpointStore;
use thalion_core::tool::{EffectState, EffectTarget, sha256_hex};

struct Fixture {
    workspace: TempDir,
    home: TempDir,
    ctx: ToolCtx,
    store: Arc<FileCheckpointStore>,
    registry: ToolRegistry,
    permission: DefaultPermissionService,
}

impl Fixture {
    fn new() -> Self {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let mut ctx = context(&workspace, "session", "task");
        let store = Arc::new(FileCheckpointStore::open(home.path(), &ctx.workspace).unwrap());
        ctx.checkpoints = store.clone();
        Self {
            workspace,
            home,
            ctx,
            store,
            registry: registry(),
            permission: DefaultPermissionService::new(),
        }
    }

    async fn run(&self, id: &str, name: &str, args: Value) -> ToolResult {
        let output = result(
            invoke_approved(
                &self.registry,
                call(id, name, args),
                &self.ctx,
                &self.permission,
            )
            .await,
        );
        assert!(!output.is_error, "{output:?}");
        output
    }
}

#[tokio::test]
async fn a_completed_file_undo_has_a_durable_index_and_journal_time() {
    let fixture = Fixture::new();
    let path = fixture.workspace.path().join("checkpoint.txt");
    fs::write(&path, "before").unwrap();
    fixture
        .run(
            "read-checkpoint",
            "read_file",
            json!({"path":"checkpoint.txt"}),
        )
        .await;
    fixture
        .run(
            "edit-checkpoint",
            "edit_file",
            json!({
                "path":"checkpoint.txt", "old_string":"before", "new_string":"after"
            }),
        )
        .await;
    assert!(
        fixture
            .home
            .path()
            .join(thalion_core::store::DATABASE_FILE)
            .is_file(),
        "taking a checkpoint must register a durable SQLite index"
    );
    let index = thalion_core::store::Store::open_at(fixture.home.path()).unwrap();
    let before = index.task_checkpoints("task").unwrap();
    assert_eq!(before.len(), 1);
    let row = &before[0];
    assert_eq!(
        row.path,
        fixture
            .ctx
            .workspace
            .join("checkpoint.txt")
            .to_str()
            .unwrap()
    );
    assert_eq!(row.op, "modify");
    assert!(row.existed_before);
    assert_eq!(
        fs::read_to_string(fixture.home.path().join(row.backup_path.as_ref().unwrap())).unwrap(),
        "before"
    );
    assert!(!row.created_at.is_empty());
    assert!(row.restored_at.is_none());
    assert_eq!(fixture.store.undo_task("task").unwrap().files_restored, 1);
    let completed = index.task_checkpoints("task").unwrap();
    let timestamp = completed[0].restored_at.as_deref().unwrap();
    assert_eq!(completed[0].id, row.id);
    assert_eq!(completed[0].created_at, row.created_at);
    assert_eq!(fixture.store.undo_task("task").unwrap().files_restored, 0);
    assert_eq!(index.task_checkpoints("task").unwrap(), completed);
    let text =
        fs::read_to_string(fixture.home.path().join("checkpoints/task/journal.jsonl")).unwrap();
    assert!(
        text.lines().any(|line| {
            let record: Value = serde_json::from_str(line).unwrap();
            record["type"] == "undo_completed"
                && record["indexed"]["restored_at"] == timestamp
                && record["indexed"]["checkpoint_ids"] == json!([row.id])
        }),
        "the index must match the authoritative undo completion"
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "before");
}

#[tokio::test]
async fn a_mismatched_checkpoint_index_stops_undo_and_restart_without_replaying() {
    let fixture = Fixture::new();
    let note = fixture.ctx.workspace.join("new.txt");
    fixture
        .run(
            "write-mismatch",
            "write_file",
            json!({"path":"new.txt","content":"keep me"}),
        )
        .await;
    let index = thalion_core::store::Store::open_at(fixture.home.path()).unwrap();
    let before = index.task_checkpoints("task").unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].op, "create");
    assert!(before[0].backup_path.is_none());
    assert!(!before[0].existed_before);
    let journal = fixture.home.path().join("checkpoints/task/journal.jsonl");
    let before_journal = fs::read(&journal).unwrap();
    index.delete_task_checkpoints("task").unwrap();

    let error = fixture.store.undo_task("task").unwrap_err();
    assert!(
        matches!(error, CheckpointError::Io(error) if error.kind() == std::io::ErrorKind::InvalidData)
    );
    assert_eq!(fs::read_to_string(&note).unwrap(), "keep me");
    assert_eq!(fs::read(&journal).unwrap(), before_journal);

    let Fixture {
        ctx,
        store,
        workspace: _workspace,
        home,
        ..
    } = fixture;
    let root = ctx.workspace.clone();
    drop(ctx);
    drop(store);
    let error = FileCheckpointStore::open(home.path(), &root)
        .err()
        .expect("missing index is detected on restart");
    assert!(
        matches!(error, CheckpointError::Io(error) if error.kind() == std::io::ErrorKind::InvalidData)
    );
    assert_eq!(fs::read_to_string(&note).unwrap(), "keep me");
    assert_eq!(fs::read(&journal).unwrap(), before_journal);
}

#[tokio::test]
async fn a_stale_sqlite_undo_completion_never_replays_the_durable_file_change() {
    let fixture = Fixture::new();
    let note = fixture.ctx.workspace.join("new.txt");
    fixture
        .run(
            "write-complete",
            "write_file",
            json!({"path":"new.txt","content":"temporary"}),
        )
        .await;
    assert_eq!(fixture.store.undo_task("task").unwrap().files_restored, 1);
    assert!(!note.exists());
    let journal = fixture.home.path().join("checkpoints/task/journal.jsonl");
    let original_log = fs::read(&journal).unwrap();
    let index = thalion_core::store::Store::open_at(fixture.home.path()).unwrap();
    let mut rows = index.task_checkpoints("task").unwrap();
    assert!(rows[0].restored_at.is_some());
    // Model the crash after the journal was fsynced, but before the SQL update.
    index.delete_task_checkpoints("task").unwrap();
    rows[0].restored_at = None;
    index.insert_checkpoint(&rows[0]).unwrap();
    fs::write(&note, "user replacement").unwrap();

    let Fixture {
        ctx,
        store,
        workspace: _workspace,
        home,
        ..
    } = fixture;
    let root = ctx.workspace.clone();
    drop(ctx);
    drop(store);
    let error = FileCheckpointStore::open(home.path(), &root)
        .err()
        .expect("unindexed completion is detected");
    assert!(
        matches!(error, CheckpointError::Io(error) if error.kind() == std::io::ErrorKind::InvalidData)
    );
    assert_eq!(fs::read_to_string(&note).unwrap(), "user replacement");
    assert_eq!(fs::read(journal).unwrap(), original_log);
    assert_eq!(index.task_checkpoints("task").unwrap(), rows);
}

#[tokio::test]
async fn legacy_journals_undo_without_inventing_historical_timestamps() {
    let fixture = Fixture::new();
    let note = fixture.ctx.workspace.join("old.txt");
    fixture
        .run(
            "write-legacy",
            "write_file",
            json!({"path":"old.txt","content":"created"}),
        )
        .await;
    let Fixture {
        ctx,
        store,
        workspace: _workspace,
        home,
        ..
    } = fixture;
    let root = ctx.workspace.clone();
    drop(ctx);
    drop(store);

    let journal = home.path().join("checkpoints/task/journal.jsonl");
    let frames = fs::read_to_string(&journal).unwrap();
    let legacy = frames
        .lines()
        .map(|line| {
            let mut frame: Value = serde_json::from_str(line).unwrap();
            if frame["type"] == "checkpoint" {
                frame["backup"]
                    .as_object_mut()
                    .unwrap()
                    .remove("created_at");
            }
            frame.to_string() + "\n"
        })
        .collect::<String>();
    fs::write(&journal, legacy).unwrap();
    let index = thalion_core::store::Store::open_at(home.path()).unwrap();
    index.delete_task_checkpoints("task").unwrap();

    let store = FileCheckpointStore::open(home.path(), &root).unwrap();
    assert_eq!(store.undo_task("task").unwrap().files_restored, 1);
    assert!(!note.exists());
    assert!(index.task_checkpoints("task").unwrap().is_empty());
    assert!(!fs::read_to_string(journal).unwrap().contains("restored_at"));
}

#[tokio::test]
async fn restores_multiple_edits_and_deletes_only_the_tasks_new_file() {
    let fixture = Fixture::new();
    let file = fixture.workspace.path().join("note.txt");
    let created = fixture.workspace.path().join("new.txt");
    let modified = fixture.workspace.path().join("modified.txt");
    fs::write(&file, b"\xef\xbb\xbffirst\r\n").unwrap();
    fixture
        .run("read", "read_file", json!({"path":"note.txt"}))
        .await;
    fixture
        .run(
            "edit",
            "edit_file",
            json!({"path":"note.txt","old_string":"first","new_string":"second"}),
        )
        .await;
    fixture
        .run(
            "write",
            "write_file",
            json!({"path":"note.txt","content":"third\n"}),
        )
        .await;
    fixture
        .run(
            "new",
            "write_file",
            json!({"path":"new.txt","content":"new"}),
        )
        .await;
    fixture
        .run(
            "modified",
            "write_file",
            json!({"path":"modified.txt","content":"new"}),
        )
        .await;
    fs::write(&modified, b"outside edit").unwrap();
    assert!(
        fixture
            .home
            .path()
            .join("checkpoints/task/journal.jsonl")
            .is_file()
    );
    assert!(
        fixture
            .store
            .undo_file("task", &fixture.ctx.workspace.join("note.txt"))
            .unwrap()
            .conflicts
            .is_empty()
    );
    assert_eq!(fs::read(&file).unwrap(), b"\xef\xbb\xbffirst\r\n");
    assert!(created.is_file());
    let report = fixture.store.undo_task("task").unwrap();
    assert_eq!(report.files_restored, 1);
    assert_eq!(
        report.conflicts,
        [fixture.ctx.workspace.join("modified.txt")]
    );
    assert!(!created.exists());
    assert_eq!(fs::read(&modified).unwrap(), b"outside edit");
    fs::write(&created, b"new").unwrap();
    assert_eq!(fixture.store.undo_task("task").unwrap().files_restored, 0);
    assert_eq!(fs::read(&created).unwrap(), b"new");
}

#[tokio::test]
async fn mixed_batch_restores_only_successful_moves_and_preserves_occupied_sources() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace.path();
    fs::create_dir(workspace.join("existing")).unwrap();
    for (name, content) in [
        ("a", "alpha"),
        ("b", "beta"),
        ("c", "gamma"),
        ("existing/c", "occupied"),
        ("d", "delta"),
    ] {
        fs::write(workspace.join(name), content).unwrap();
    }
    let result = fixture
        .run(
            "move",
            "move_files",
            json!({"moves":[
                {"from":"a","to":"new/nested/a"},{"from":"b","to":"keep/b"},
                {"from":"c","to":"existing/c"},{"from":"missing","to":"unused/missing"},
                {"from":"d","to":"existing/d"}
            ]}),
        )
        .await;
    assert!(
        result.content.starts_with("moved 3, skipped 1, failed 1"),
        "{result:?}"
    );
    fs::write(workspace.join("b"), "recreated").unwrap();
    fs::write(workspace.join("new/user-file"), "keep").unwrap();
    let report = fixture.store.undo_task("task").unwrap();
    assert_eq!(report.files_restored, 2);
    assert!(report.conflicts.contains(&fixture.ctx.workspace.join("b")));
    assert_eq!(fs::read(workspace.join("b")).unwrap(), b"recreated");
    assert_eq!(fs::read(workspace.join("keep/b")).unwrap(), b"beta");
    assert_eq!(fs::read(workspace.join("a")).unwrap(), b"alpha");
    assert_eq!(fs::read(workspace.join("d")).unwrap(), b"delta");
    assert_eq!(fs::read(workspace.join("existing/c")).unwrap(), b"occupied");
    assert_eq!(fs::read(workspace.join("c")).unwrap(), b"gamma");
    assert_eq!(fs::read(workspace.join("new/user-file")).unwrap(), b"keep");
    assert!(!workspace.join("new/nested").exists());
    assert!(!workspace.join("existing/d").exists());
    assert_eq!(fixture.store.undo_task("task").unwrap().files_restored, 0);
}

#[test]
fn restart_reconciles_intents_without_replaying_any_effect() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = context(&temp, "session", "task").workspace;
    let home = tempfile::tempdir().unwrap();
    let store = FileCheckpointStore::open(home.path(), &workspace).unwrap();
    for (task, file, interruption) in [
        ("01", "applied", b"after".as_slice()),
        ("02", "not-applied", b"before"),
        ("03", "unknown", b"external"),
    ] {
        let path = workspace.join(file);
        fs::write(&path, b"before").unwrap();
        store.checkpoint(task, &path, CheckpointOp::Modify).unwrap();
        store
            .log_intent(
                task,
                &Intent {
                    tool: "write_file".into(),
                    tool_call_id: file.into(),
                    approval_digest: "approved".into(),
                    targets: vec![EffectTarget {
                        path: path.clone(),
                        before_sha256: Some(sha256_hex(b"before")),
                        after_sha256: Some(sha256_hex(b"after")),
                    }],
                },
            )
            .unwrap();
        fs::write(&path, interruption).unwrap();
    }
    drop(store);
    let store = FileCheckpointStore::open(home.path(), &workspace).unwrap();
    let reports = store.recover_interrupted().unwrap();
    assert_eq!(
        reports.iter().map(|item| item.state).collect::<Vec<_>>(),
        [
            EffectState::Applied,
            EffectState::NoneApplied,
            EffectState::Unknown
        ]
    );
    assert_eq!(reports[2].targets, [workspace.join("unknown")]);
    assert_eq!(fs::read(workspace.join("applied")).unwrap(), b"after");
    assert_eq!(fs::read(workspace.join("not-applied")).unwrap(), b"before");
    assert_eq!(fs::read(workspace.join("unknown")).unwrap(), b"external");
    let undo = store.undo_task("01").unwrap();
    assert_eq!(undo.files_restored, 1);
    assert!(undo.conflicts.is_empty());
    assert_eq!(
        store.undo_task("03").unwrap().conflicts,
        [workspace.join("unknown")]
    );
    assert_eq!(fs::read(workspace.join("applied")).unwrap(), b"before");
}

#[test]
fn restart_does_not_attribute_an_unproven_creation_with_identical_contents() {
    let fixture = Fixture::new();
    let path = fixture.ctx.workspace.join("new.txt");
    fixture
        .store
        .checkpoint("task", &path, CheckpointOp::Create)
        .unwrap();
    fixture
        .store
        .log_intent(
            "task",
            &Intent {
                tool: "write_file".into(),
                tool_call_id: "write".into(),
                approval_digest: "approved".into(),
                targets: vec![EffectTarget {
                    path: path.clone(),
                    before_sha256: None,
                    after_sha256: Some(sha256_hex(b"same")),
                }],
            },
        )
        .unwrap();
    fs::write(&path, b"same").unwrap();
    let Fixture {
        workspace: _workspace,
        home,
        ctx,
        store,
        ..
    } = fixture;
    let root = ctx.workspace.clone();
    drop(ctx);
    drop(store);
    let store = FileCheckpointStore::open(home.path(), &root).unwrap();
    assert_eq!(
        store.recover_interrupted().unwrap()[0].state,
        EffectState::Unknown
    );
    assert_eq!(
        store.undo_task("task").unwrap().conflicts,
        std::slice::from_ref(&path)
    );
    assert_eq!(fs::read(path).unwrap(), b"same");
}

#[tokio::test]
async fn restart_uses_the_identity_journaled_by_the_registered_writer() {
    for replace in [false, true] {
        let fixture = Fixture::new();
        fixture
            .run(
                "write",
                "write_file",
                json!({"path":"new.txt","content":"same"}),
            )
            .await;
        let path = fixture.ctx.workspace.join("new.txt");
        let Fixture {
            workspace: _workspace,
            home,
            ctx,
            store,
            ..
        } = fixture;
        let root = ctx.workspace.clone();
        drop(ctx);
        drop(store);

        let journal = home.path().join("checkpoints/task/journal.jsonl");
        let log = fs::read_to_string(&journal).unwrap();
        let (durable_intent, effect) = log.trim_end().rsplit_once('\n').unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(effect).unwrap()["type"],
            "effect"
        );
        fs::write(journal, format!("{durable_intent}\n{{\"type\":")).unwrap();
        if replace {
            fs::rename(&path, root.join("original-inode")).unwrap();
            fs::write(&path, b"same").unwrap();
        }

        let store = FileCheckpointStore::open(home.path(), &root).unwrap();
        let report = store.recover_interrupted().unwrap();
        let undo = store.undo_task("task").unwrap();
        if replace {
            assert_eq!(report[0].state, EffectState::Unknown);
            assert!(undo.conflicts.contains(&path));
            assert_eq!(fs::read(&path).unwrap(), b"same");
        } else {
            assert_eq!(report[0].state, EffectState::Applied);
            assert!(undo.conflicts.is_empty());
            assert_eq!(undo.files_restored, 1);
            assert!(!path.exists());
        }
    }
}

#[test]
fn configured_home_is_honored_after_delete_and_restart() {
    const CHILD: &str = "THALION_T06_HOME_TEST";
    if std::env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::checkpoints::configured_home_is_honored_after_delete_and_restart",
            ])
            .env("THALION_HOME", home.path())
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(home.path().join("checkpoints/task/journal.jsonl").is_file());
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let workspace = context(&temp, "session", "task").workspace;
    let file = workspace.join("delete.txt");
    fs::write(&file, b"original\0\xff").unwrap();
    let store = FileCheckpointStore::from_environment(&workspace).unwrap();
    let backup = store
        .checkpoint("task", &file, CheckpointOp::Delete)
        .unwrap();
    let target = EffectTarget {
        path: file.clone(),
        before_sha256: Some(sha256_hex(b"original\0\xff")),
        after_sha256: None,
    };
    store
        .log_intent(
            "task",
            &Intent {
                tool: "delete_file".into(),
                tool_call_id: "delete".into(),
                approval_digest: "approved".into(),
                targets: vec![target],
            },
        )
        .unwrap();
    let home = std::path::PathBuf::from(std::env::var_os("THALION_HOME").unwrap());
    assert_eq!(
        fs::read(home.join("checkpoints/task").join(backup)).unwrap(),
        b"original\0\xff"
    );
    fs::remove_file(&file).unwrap();
    drop(store);
    let store = FileCheckpointStore::from_environment(&workspace).unwrap();
    assert_eq!(
        store.recover_interrupted().unwrap()[0].state,
        EffectState::Applied
    );
    assert_eq!(
        store
            .undo_file("task", Path::new("delete.txt"))
            .unwrap()
            .files_restored,
        1
    );
    assert_eq!(fs::read(&file).unwrap(), b"original\0\xff");
}

#[tokio::test]
async fn deleting_a_replacement_with_identical_bytes_is_a_conflict() {
    let fixture = Fixture::new();
    fixture
        .run(
            "create",
            "write_file",
            json!({"path":"new.txt","content":"same"}),
        )
        .await;
    let path = fixture.workspace.path().join("new.txt");
    fs::rename(&path, fixture.workspace.path().join("old.txt")).unwrap();
    fs::write(&path, b"same").unwrap();
    let result = fixture.store.undo_task("task").unwrap();
    assert_eq!(result.files_restored, 0);
    assert_eq!(result.conflicts, [fixture.ctx.workspace.join("new.txt")]);
    assert_eq!(fs::read(path).unwrap(), b"same");
}

#[cfg(unix)]
#[tokio::test]
async fn undo_does_not_follow_replaced_parent_or_accept_an_unrelated_workspace() {
    let fixture = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    let dir = fixture.workspace.path().join("nested");
    fs::create_dir(&dir).unwrap();
    fixture
        .run(
            "create",
            "write_file",
            json!({"path":"nested/note.txt","content":"same"}),
        )
        .await;
    fs::rename(&dir, fixture.workspace.path().join("old-nested")).unwrap();
    let external = outside.path().join("note.txt");
    fs::write(&external, b"same").unwrap();
    std::os::unix::fs::symlink(outside.path(), &dir).unwrap();
    let report = fixture.store.undo_task("task").unwrap();
    assert_eq!(report.files_restored, 0);
    assert_eq!(
        report.conflicts,
        [fixture.ctx.workspace.join("nested/note.txt")]
    );
    assert_eq!(fs::read(&external).unwrap(), b"same");
    let Fixture {
        home, store, ctx, ..
    } = fixture;
    drop(ctx);
    drop(store);
    let other =
        FileCheckpointStore::open(home.path(), &outside.path().canonicalize().unwrap()).unwrap();
    assert!(other.undo_task("task").is_err());
    assert_eq!(fs::read(external).unwrap(), b"same");
}

#[tokio::test]
async fn an_already_removed_created_file_does_not_block_restoring_earlier_edits() {
    let fixture = Fixture::new();
    fixture
        .run(
            "create",
            "write_file",
            json!({"path":"new.txt","content":"same"}),
        )
        .await;
    let path = fixture.workspace.path().join("new.txt");
    fs::remove_file(&path).unwrap();
    let report = fixture.store.undo_task("task").unwrap();
    assert_eq!(report.files_restored, 0);
    assert!(report.conflicts.is_empty());
    fs::write(&path, "same").unwrap();
    assert!(
        fixture
            .store
            .undo_task("task")
            .unwrap()
            .conflicts
            .is_empty()
    );
    assert_eq!(fs::read(path).unwrap(), b"same");
}

#[tokio::test]
async fn an_uncertain_move_blocks_undo_by_either_name() {
    let fixture = Fixture::new();
    let path = fixture.ctx.workspace.join("source");
    let target = fixture.ctx.workspace.join("destination");
    fs::write(&path, b"original").unwrap();
    fixture
        .run("edit", "read_file", json!({"path":"source"}))
        .await;
    fixture
        .run(
            "write",
            "write_file",
            json!({"path":"source","content":"updated"}),
        )
        .await;
    fixture
        .store
        .checkpoint("task", &path, CheckpointOp::Move)
        .unwrap();
    fixture
        .store
        .checkpoint("task", &target, CheckpointOp::Create)
        .unwrap();
    let hash = Some(sha256_hex(b"updated"));
    fixture
        .store
        .log_intent(
            "task",
            &Intent {
                tool: "move_files".into(),
                tool_call_id: "move".into(),
                approval_digest: "approved".into(),
                targets: vec![
                    EffectTarget {
                        path: path.clone(),
                        before_sha256: hash.clone(),
                        after_sha256: None,
                    },
                    EffectTarget {
                        path: target.clone(),
                        before_sha256: None,
                        after_sha256: hash,
                    },
                    EffectTarget {
                        path: fixture.ctx.workspace.join(".thalion-move-fixture/entry"),
                        before_sha256: None,
                        after_sha256: None,
                    },
                ],
            },
        )
        .unwrap();
    // The unresolved intent could have performed another mutation concurrently.
    let report = fixture.store.undo_file("task", &path).unwrap();
    assert_eq!(report.files_restored, 0);
    assert!(report.conflicts.contains(&path));
    assert_eq!(fs::read(&path).unwrap(), b"updated");
}

#[tokio::test]
async fn repeated_move_source_does_not_block_undo_and_other_moves_restore_after_restart() {
    let fixture = Fixture::new();
    for (name, bytes) in [("a", b"one"), ("b", b"two")] {
        fs::write(fixture.ctx.workspace.join(name), bytes).unwrap();
    }
    fs::create_dir(fixture.ctx.workspace.join("existing")).unwrap();
    let moved = fixture
        .run(
            "batch",
            "move_files",
            json!({"moves":[
                {"from":"a","to":"existing/a"},
                {"from":"a","to":"existing/other"},
                {"from":"b","to":"fresh/b"}
            ]}),
        )
        .await;
    assert!(moved.content.starts_with("moved 2"));
    let Fixture {
        workspace,
        home,
        ctx,
        store,
        ..
    } = fixture;
    let root = ctx.workspace.clone();
    drop(ctx);
    drop(store);
    let store = FileCheckpointStore::open(home.path(), &root).unwrap();
    let report = store.undo_task("task").unwrap();
    assert!(report.conflicts.is_empty(), "{report:?}");
    assert_eq!(report.files_restored, 2);
    assert_eq!(fs::read(workspace.path().join("a")).unwrap(), b"one");
    assert_eq!(fs::read(workspace.path().join("b")).unwrap(), b"two");
    assert!(!root.join("fresh").exists());
    assert!(root.join("existing").is_dir());
    assert_eq!(fs::read_dir(root.join("existing")).unwrap().count(), 0);
}

#[tokio::test]
async fn undo_by_current_name_restores_edits_made_before_moves() {
    let fixture = Fixture::new();
    let original = fixture.ctx.workspace.join("a");
    fs::write(&original, b"original").unwrap();
    fixture.run("read", "read_file", json!({"path":"a"})).await;
    fixture
        .run(
            "edit",
            "write_file",
            json!({"path":"a","content":"changed"}),
        )
        .await;
    fixture
        .run(
            "move1",
            "move_files",
            json!({"moves":[{"from":"a","to":"b"}]}),
        )
        .await;
    fixture
        .run(
            "move2",
            "move_files",
            json!({"moves":[{"from":"b","to":"c"}]}),
        )
        .await;
    let report = fixture.store.undo_file("task", Path::new("c")).unwrap();
    assert!(report.conflicts.is_empty(), "{report:?}");
    assert_eq!(report.files_restored, 1);
    assert_eq!(fs::read(original).unwrap(), b"original");
    assert!(!fixture.ctx.workspace.join("b").exists());
    assert!(!fixture.ctx.workspace.join("c").exists());
    assert_eq!(
        fixture
            .store
            .undo_file("task", Path::new("c"))
            .unwrap()
            .files_restored,
        0
    );
}

#[tokio::test]
async fn move_undo_uses_the_successful_pair_when_sources_have_identical_bytes() {
    let fixture = Fixture::new();
    let root = &fixture.ctx.workspace;
    for name in ["first", "second"] {
        fs::write(root.join(name), b"same bytes").unwrap();
    }
    let result = fixture
        .run(
            "move",
            "move_files",
            json!({"moves":[
                {"from":"first","to":"new/shared"},
                {"from":"first","to":"new/shared"},
                {"from":"second","to":"new/shared"},
                {"from":"second","to":"new/other"}
            ]}),
        )
        .await;
    assert!(
        result.content.starts_with("moved 2, skipped 2"),
        "{result:?}"
    );
    let report = fixture.store.undo_task("task").unwrap();
    assert!(report.conflicts.is_empty(), "{report:?}");
    assert_eq!(report.files_restored, 2);
    assert_eq!(fs::read(root.join("first")).unwrap(), b"same bytes");
    assert_eq!(fs::read(root.join("second")).unwrap(), b"same bytes");
    assert!(!root.join("new").exists());
}

#[test]
fn expired_completed_checkpoints_are_pruned_but_recovery_evidence_is_kept() {
    let fixture = Fixture::new();
    let file = fixture.ctx.workspace.join("note");
    fs::write(&file, b"original").unwrap();
    for task in ["complete", "uncertain"] {
        fixture
            .store
            .checkpoint(task, &file, CheckpointOp::Modify)
            .unwrap();
        let target = EffectTarget {
            path: file.clone(),
            before_sha256: Some(sha256_hex(b"original")),
            after_sha256: Some(sha256_hex(b"intended")),
        };
        fixture
            .store
            .log_intent(
                task,
                &Intent {
                    tool: "edit_file".into(),
                    tool_call_id: task.into(),
                    approval_digest: "approved".into(),
                    targets: vec![target],
                },
            )
            .unwrap();
        if task == "complete" {
            fixture
                .store
                .log_effect(
                    task,
                    &Effect {
                        tool_call_id: task.into(),
                        state: EffectState::NoneApplied,
                        targets: vec![],
                    },
                )
                .unwrap();
        }
        let journal = fixture
            .home
            .path()
            .join("checkpoints")
            .join(task)
            .join("journal.jsonl");
        fs::OpenOptions::new()
            .write(true)
            .open(journal)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
            .unwrap();
    }
    fs::write(&file, b"external").unwrap();
    let Fixture {
        workspace: _workspace,
        home,
        ctx,
        store,
        ..
    } = fixture;
    let root = ctx.workspace.clone();
    drop(ctx);
    drop(store);
    let store = FileCheckpointStore::open(home.path(), &root).unwrap();
    assert!(!home.path().join("checkpoints/complete").exists());
    assert_eq!(
        store.recover_interrupted().unwrap()[0].state,
        EffectState::Unknown
    );
    assert!(
        home.path()
            .join("checkpoints/uncertain/journal.jsonl")
            .is_file()
    );
    assert_eq!(fs::read(file).unwrap(), b"external");
}

mod move_ownership;

#[tokio::test]
async fn restart_preserves_unpublished_write_stage_and_reports_its_path() {
    for stage_contents in [b"part".as_slice(), b"entire file"] {
        let fixture = Fixture::new();
        fixture
            .run(
                "write",
                "write_file",
                json!({"path":"new.txt", "content":"entire file"}),
            )
            .await;
        let Fixture {
            workspace: _workspace,
            home,
            ctx,
            store,
            ..
        } = fixture;
        let root = ctx.workspace.clone();
        drop(ctx);
        drop(store);
        let target = root.join("new.txt");
        let journal = home.path().join("checkpoints/task/journal.jsonl");
        let log = fs::read_to_string(&journal).unwrap();
        let mut frames = Vec::new();
        let stage = log
            .lines()
            .find_map(|line| {
                frames.push(line);
                let frame: Value = serde_json::from_str(line).unwrap();
                (frame["type"] == "effect_intended").then(|| {
                    std::path::PathBuf::from(frame["targets"][1]["path"].as_str().unwrap())
                })
            })
            .unwrap();
        fs::write(journal, format!("{}\n", frames.join("\n"))).unwrap();
        fs::remove_file(&target).unwrap();
        fs::write(&stage, stage_contents).unwrap();
        for _ in 0..2 {
            let store = FileCheckpointStore::open(home.path(), &root).unwrap();
            let report = store.recover_interrupted().unwrap();
            assert_eq!(report.len(), 1);
            assert_eq!(report[0].state, EffectState::Unknown);
            assert_eq!(report[0].targets, [target.clone(), stage.clone()]);
            assert!(!target.exists());
            assert_eq!(fs::read(&stage).unwrap(), stage_contents);
        }
    }
}

#[test]
fn write_stage_proof_rejects_an_unrelated_open_handle() {
    let fixture = Fixture::new();
    let path = fixture.ctx.workspace.join("new");
    let stage = path.with_file_name(".thalion-tmp-recorded");
    let other = path.with_file_name("unrelated");
    let after = Some(sha256_hex(b"same"));
    fixture
        .store
        .checkpoint("task", &path, CheckpointOp::Create)
        .unwrap();
    fixture
        .store
        .log_intent(
            "task",
            &Intent {
                tool: "write_file".into(),
                tool_call_id: "write".into(),
                approval_digest: "approved".into(),
                targets: vec![
                    EffectTarget {
                        path,
                        before_sha256: None,
                        after_sha256: after,
                    },
                    EffectTarget {
                        path: stage.clone(),
                        before_sha256: None,
                        after_sha256: None,
                    },
                ],
            },
        )
        .unwrap();
    fs::write(&stage, b"same").unwrap();
    fs::write(&other, b"same").unwrap();
    let wrong = cap_std::fs::File::from_std(fs::File::open(&other).unwrap());
    assert!(
        fixture
            .store
            .log_write_stage("task", "write", &stage, &wrong)
            .is_err()
    );
    let right = cap_std::fs::File::from_std(fs::File::open(&stage).unwrap());
    assert!(
        fixture
            .store
            .log_write_stage("task", "another-call", &stage, &right)
            .is_err()
    );
    fixture
        .store
        .log_write_stage("task", "write", &stage, &right)
        .unwrap();
    assert!(
        fixture
            .store
            .log_write_stage("task", "write", &stage, &right)
            .is_err()
    );
}

#[tokio::test]
async fn restart_recognizes_same_content_rewrite_by_published_file_identity() {
    let fixture = Fixture::new();
    let path = fixture.ctx.workspace.join("note");
    fs::write(&path, b"unchanged bytes").unwrap();
    fixture
        .run("read", "read_file", json!({"path":"note"}))
        .await;
    fixture
        .run(
            "rewrite",
            "write_file",
            json!({"path":"note","content":"unchanged bytes"}),
        )
        .await;
    let Fixture {
        workspace: _workspace,
        home,
        ctx,
        store,
        ..
    } = fixture;
    let root = ctx.workspace.clone();
    drop(ctx);
    drop(store);
    let journal = home.path().join("checkpoints/task/journal.jsonl");
    let log = fs::read_to_string(&journal).unwrap();
    let (prepared, effect) = log.trim_end().rsplit_once('\n').unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(effect).unwrap()["type"],
        "effect"
    );
    fs::write(journal, format!("{prepared}\n")).unwrap();
    let store = FileCheckpointStore::open(home.path(), &root).unwrap();
    assert_eq!(
        store.recover_interrupted().unwrap()[0].state,
        EffectState::Applied
    );
}

#[test]
fn legacy_same_hash_write_with_replaced_original_is_unknown() {
    for planned in [b"same".as_slice(), b"next"] {
        legacy_replacement_is_unknown(planned);
    }
}

fn legacy_replacement_is_unknown(planned: &[u8]) {
    let fixture = Fixture::new();
    let path = fixture.ctx.workspace.join("note");
    fs::write(&path, b"same").unwrap();
    fixture
        .store
        .checkpoint("task", &path, CheckpointOp::Modify)
        .unwrap();
    let hash = Some(sha256_hex(b"same"));
    fixture
        .store
        .log_intent(
            "task",
            &Intent {
                tool: "edit_file".into(),
                tool_call_id: "edit".into(),
                approval_digest: "approved".into(),
                targets: vec![EffectTarget {
                    path: path.clone(),
                    before_sha256: hash.clone(),
                    after_sha256: Some(sha256_hex(planned)),
                }],
            },
        )
        .unwrap();
    fs::rename(&path, path.with_file_name("saved original")).unwrap();
    fs::write(&path, planned).unwrap();
    let Fixture {
        workspace: _workspace,
        home,
        ctx,
        store,
        ..
    } = fixture;
    let root = ctx.workspace.clone();
    drop(ctx);
    drop(store);
    let store = FileCheckpointStore::open(home.path(), &root).unwrap();
    assert_eq!(
        store.recover_interrupted().unwrap()[0].state,
        EffectState::Unknown
    );
    assert_eq!(
        store.undo_task("task").unwrap().conflicts,
        std::slice::from_ref(&path)
    );
    assert_eq!(fs::read(path).unwrap(), planned);
}
