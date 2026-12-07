use super::*;

// Interpose only at the boundary between actual publication and journaling it.
struct BeforeMoveEffect<F> {
    store: Arc<FileCheckpointStore>,
    change: F,
}

impl<F: Fn() + Send + Sync> CheckpointStore for BeforeMoveEffect<F> {
    fn checkpoint(
        &self,
        task: &str,
        path: &Path,
        op: CheckpointOp,
    ) -> Result<String, CheckpointError> {
        self.store.checkpoint(task, path, op)
    }

    fn log_intent(&self, task: &str, intent: &Intent) -> Result<(), CheckpointError> {
        self.store.log_intent(task, intent)
    }

    fn log_effect(&self, task: &str, effect: &Effect) -> Result<(), CheckpointError> {
        self.store.log_effect(task, effect)
    }

    fn log_move_effect(
        &self,
        task: &str,
        effect: &Effect,
        directories: &std::collections::BTreeMap<std::path::PathBuf, Option<cap_std::fs::Metadata>>,
    ) -> Result<(), CheckpointError> {
        (self.change)();
        self.store.log_move_effect(task, effect, directories)
    }

    fn undo_task(&self, task: &str) -> Result<UndoReport, CheckpointError> {
        self.store.undo_task(task)
    }

    fn undo_file(&self, task: &str, path: &Path) -> Result<UndoReport, CheckpointError> {
        self.store.undo_file(task, path)
    }
}

#[tokio::test]
async fn preserving_source_identity_rejects_a_same_byte_destination_before_effect() {
    let mut fixture = Fixture::new();
    let root = fixture.ctx.workspace.clone();
    fs::write(root.join("source"), b"same").unwrap();
    fixture.ctx.checkpoints = Arc::new(BeforeMoveEffect {
        store: fixture.store.clone(),
        change: move || {
            fs::rename(root.join("target"), root.join("moved-aside")).unwrap();
            fs::write(root.join("target"), b"same").unwrap();
        },
    });
    fixture
        .run(
            "move",
            "move_files",
            json!({"moves":[{"from":"source","to":"target"}]}),
        )
        .await;
    let root = &fixture.ctx.workspace;
    let report = fixture.store.undo_task("task").unwrap();
    assert!(
        report.conflicts.contains(&root.join("target")),
        "{report:?}"
    );
    assert_eq!(report.files_restored, 0);
    assert!(!root.join("source").exists());
    assert_eq!(fs::read(root.join("target")).unwrap(), b"same");
}

#[tokio::test]
async fn replacing_a_created_directory_before_effect_keeps_the_external_empty_directory() {
    let mut fixture = Fixture::new();
    let root = fixture.ctx.workspace.clone();
    fs::write(root.join("source"), b"same").unwrap();
    fixture.ctx.checkpoints = Arc::new(BeforeMoveEffect {
        store: fixture.store.clone(),
        change: move || {
            fs::rename(root.join("created"), root.join("moved-aside")).unwrap();
            fs::create_dir(root.join("created")).unwrap();
        },
    });
    fixture
        .run(
            "move",
            "move_files",
            json!({"moves":[{"from":"source","to":"created/file"}]}),
        )
        .await;
    let root = &fixture.ctx.workspace;
    let report = fixture.store.undo_task("task").unwrap();
    assert!(
        report.conflicts.contains(&root.join("created")),
        "{report:?}"
    );
    assert!(root.join("created").is_dir());
    assert_eq!(fs::read(root.join("moved-aside/file")).unwrap(), b"same");
}

#[tokio::test]
async fn interrupted_move_requires_the_original_identity_at_either_end() {
    for (executed, replace) in [(true, true), (false, true), (true, false), (false, false)] {
        let fixture = Fixture::new();
        let root = fixture.ctx.workspace.clone();
        let source = root.join("source");
        let target = root.join("target");
        fs::write(&source, b"same").unwrap();
        fixture
            .run(
                "move",
                "move_files",
                json!({"moves":[{"from":"source","to":"target"}]}),
            )
            .await;
        let Fixture {
            workspace: _workspace,
            home,
            ctx,
            store,
            ..
        } = fixture;
        drop(ctx);
        drop(store);
        let journal = home.path().join("checkpoints/task/journal.jsonl");
        let log = fs::read_to_string(&journal).unwrap();
        let (intent, effect) = log.trim_end().rsplit_once('\n').unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(effect).unwrap()["type"],
            "effect"
        );
        fs::write(journal, format!("{intent}\n")).unwrap();
        let current = if executed {
            &target
        } else {
            fs::rename(&target, &source).unwrap();
            &source
        };
        if replace {
            fs::rename(current, root.join("moved-aside")).unwrap();
            fs::write(current, b"same").unwrap();
        }
        let store = FileCheckpointStore::open(home.path(), &root).unwrap();
        let expected = match (executed, replace) {
            (_, true) => EffectState::Unknown,
            (true, false) => EffectState::Applied,
            (false, false) => EffectState::NoneApplied,
        };
        assert_eq!(
            store.recover_interrupted().unwrap()[0].state,
            expected,
            "{executed}/{replace}"
        );
        let undo = store.undo_task("task").unwrap();
        if replace {
            assert_eq!(undo.files_restored, 0);
            assert!(undo.conflicts.contains(current));
            assert_eq!(fs::read(current).unwrap(), b"same");
        } else {
            assert!(undo.conflicts.is_empty());
            assert_eq!(fs::read(&source).unwrap(), b"same");
        }
    }
}

#[test]
fn partial_move_accepts_only_the_original_file_in_the_private_stage() {
    for replace in [true, false] {
        let fixture = Fixture::new();
        let root = &fixture.ctx.workspace;
        let source = root.join("source");
        let destination = root.join("destination");
        let staging = root.join(".thalion-move-test/entry");
        fs::write(&source, b"same").unwrap();
        let hash = Some(sha256_hex(b"same"));
        let targets = vec![
            EffectTarget {
                path: source.clone(),
                before_sha256: hash.clone(),
                after_sha256: None,
            },
            EffectTarget {
                path: destination.clone(),
                before_sha256: None,
                after_sha256: hash.clone(),
            },
            EffectTarget {
                path: staging.clone(),
                before_sha256: None,
                after_sha256: None,
            },
        ];
        fixture
            .store
            .checkpoint("task", &source, CheckpointOp::Move)
            .unwrap();
        fixture
            .store
            .checkpoint("task", &destination, CheckpointOp::Create)
            .unwrap();
        fixture
            .store
            .log_intent(
                "task",
                &Intent {
                    tool: "move_files".into(),
                    tool_call_id: "move".into(),
                    approval_digest: "approved".into(),
                    targets,
                },
            )
            .unwrap();
        fs::create_dir(staging.parent().unwrap()).unwrap();
        fs::rename(&source, &staging).unwrap();
        if replace {
            fs::rename(&staging, root.join("original-inode")).unwrap();
            fs::write(&staging, b"same").unwrap();
        }
        fixture
            .store
            .log_effect(
                "task",
                &Effect {
                    tool_call_id: "move".into(),
                    state: EffectState::Partial,
                    targets: vec![EffectTarget {
                        path: staging.clone(),
                        before_sha256: None,
                        after_sha256: hash,
                    }],
                },
            )
            .unwrap();
        let undo = fixture.store.undo_task("task").unwrap();
        if replace {
            assert!(undo.conflicts.contains(&staging));
            assert!(!source.exists());
            assert_eq!(fs::read(staging).unwrap(), b"same");
        } else {
            assert!(undo.conflicts.is_empty(), "{undo:?}");
            assert_eq!(fs::read(source).unwrap(), b"same");
            assert!(!staging.exists());
        }
    }
}

#[tokio::test]
async fn legacy_result_with_only_a_late_directory_observation_keeps_the_directory() {
    let fixture = Fixture::new();
    let root = fixture.ctx.workspace.clone();
    fs::write(root.join("source"), b"original").unwrap();
    fixture
        .run(
            "move",
            "move_files",
            json!({"moves":[{"from":"source","to":"created/file"}]}),
        )
        .await;
    let Fixture {
        workspace: _workspace,
        home,
        ctx,
        store,
        ..
    } = fixture;
    drop(ctx);
    drop(store);
    let journal = home.path().join("checkpoints/task/journal.jsonl");
    let log = fs::read_to_string(&journal).unwrap();
    let (intent, effect) = log.trim_end().rsplit_once('\n').unwrap();
    let mut effect: Value = serde_json::from_str(effect).unwrap();
    let directory = effect["targets"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap();
    assert_eq!(directory["path"], json!(root.join("created")));
    directory
        .as_object_mut()
        .unwrap()
        .remove("witnessed_creation");
    fs::write(journal, format!("{intent}\n{effect}\n")).unwrap();
    let reopened = FileCheckpointStore::open(home.path(), &root).unwrap();
    let report = reopened.undo_task("task").unwrap();
    assert_eq!(report.files_restored, 1);
    assert_eq!(report.conflicts, [root.join("created")]);
    assert!(root.join("created").is_dir());
    assert_eq!(fs::read(root.join("source")).unwrap(), b"original");
}
