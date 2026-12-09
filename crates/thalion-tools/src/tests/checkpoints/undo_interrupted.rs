use std::path::PathBuf;

use super::*;

fn index_before_undo_completion(home: &std::path::Path) {
    let index = thalion_core::store::Store::open_at(home).unwrap();
    let mut rows = index.task_checkpoints("task").unwrap();
    // The fixture truncates the completed journal after giving the real undo
    // code a chance to publish. Recreate the index as it was at that same
    // point, before the completion frame or the index update became durable.
    index.delete_task_checkpoints("task").unwrap();
    for row in &mut rows {
        row.restored_at = None;
        index.insert_checkpoint(row).unwrap();
    }
}

async fn write_note(fixture: &Fixture, id: &str, content: &str) {
    fixture
        .run("read", "read_file", json!({"path":"note"}))
        .await;
    fixture
        .run(id, "write_file", json!({"path":"note","content":content}))
        .await;
}

#[tokio::test]
async fn interrupted_legacy_undo_preserves_an_external_copy_of_the_backup() {
    use std::io::Write;

    let fixture = Fixture::new();
    let note = fixture.ctx.workspace.join("note");
    fs::write(&note, "first").unwrap();
    write_note(&fixture, "write-middle", "middle").await;
    write_note(&fixture, "write-last", "last").await;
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
    let journal = home.path().join("checkpoints/task/journal.jsonl");
    let mut journal = fs::OpenOptions::new().append(true).open(journal).unwrap();
    writeln!(
        journal,
        "{}",
        json!({"type":"undo_started", "tool_call_id":"write-last", "index":0})
    )
    .unwrap();
    journal.sync_all().unwrap();
    drop(journal);
    fs::rename(&note, workspace.path().join("previous-entry")).unwrap();
    fs::write(&note, "middle").unwrap();

    let store = FileCheckpointStore::open(home.path(), &root).unwrap();
    for report in [
        store.undo_task("task").unwrap(),
        store.undo_file("task", &note).unwrap(),
    ] {
        assert_eq!(fs::read(&note).unwrap(), b"middle");
        assert_eq!(report.files_restored, 0);
        assert_eq!(report.conflicts, std::slice::from_ref(&note));
    }
}

#[tokio::test]
async fn recovering_a_published_undo_requires_its_original_file_identity() {
    for replace in [false, true] {
        let fixture = Fixture::new();
        let note = fixture.ctx.workspace.join("note");
        fs::write(&note, "first").unwrap();
        write_note(&fixture, "write", "last").await;
        assert_eq!(fixture.store.undo_task("task").unwrap().files_restored, 1);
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
        let journal = home.path().join("checkpoints/task/journal.jsonl");
        let log = fs::read_to_string(&journal).unwrap();
        let (prefix, completion) = log.trim_end().rsplit_once('\n').unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(completion).unwrap()["type"],
            "undo_completed"
        );
        fs::write(journal, format!("{prefix}\n")).unwrap();
        index_before_undo_completion(home.path());
        if replace {
            fs::rename(&note, workspace.path().join("published-entry")).unwrap();
            fs::write(&note, "first").unwrap();
        }
        let store = FileCheckpointStore::open(home.path(), &root).unwrap();
        let report = store.undo_task("task").unwrap();
        assert_eq!(report.files_restored, 0);
        if replace {
            assert_eq!(report.conflicts, std::slice::from_ref(&note));
        } else {
            assert!(report.conflicts.is_empty());
        }
        assert_eq!(fs::read(&note).unwrap(), b"first");
    }
}

#[tokio::test]
async fn undo_chain_stops_at_an_external_replacement_between_two_edits() {
    let fixture = Fixture::new();
    let note = fixture.ctx.workspace.join("note");
    fs::write(&note, "first").unwrap();
    write_note(&fixture, "write-middle", "middle").await;
    fs::rename(&note, fixture.workspace.path().join("previous-entry")).unwrap();
    fs::write(&note, "middle").unwrap();
    write_note(&fixture, "write-last", "last").await;
    let report = fixture.store.undo_task("task").unwrap();
    assert_eq!(fs::read(&note).unwrap(), b"middle");
    assert_eq!(report.files_restored, 1);
    assert_eq!(report.conflicts, std::slice::from_ref(&note));
    assert_eq!(
        fixture.store.undo_file("task", &note).unwrap().conflicts,
        [note]
    );
}

async fn check_retained_undo_entry(moving: bool) {
    let fixture = Fixture::new();
    let current = fixture.ctx.workspace.join("current");
    let original = fixture.ctx.workspace.join("original");
    if moving {
        fs::write(&original, b"saved bytes").unwrap();
        fixture
            .run(
                "change",
                "move_files",
                json!({"moves":[{"from":"original","to":"current"}]}),
            )
            .await;
    } else {
        fixture
            .run(
                "change",
                "write_file",
                json!({"path":"current","content":"saved bytes"}),
            )
            .await;
    }
    let retained = fixture.workspace.path().join("saved-link");
    fs::hard_link(&current, &retained).unwrap();
    assert_eq!(fixture.store.undo_task("task").unwrap().files_restored, 1);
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
    let (prefix, completion) = log.trim_end().rsplit_once('\n').unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(completion).unwrap()["type"],
        "undo_completed"
    );
    let started = serde_json::from_str::<Value>(prefix.lines().last().unwrap()).unwrap();
    let entry = PathBuf::from(
        started["staged"]
            .as_str()
            .expect("undo must persist the chosen staging entry"),
    );
    fs::write(&journal, format!("{prefix}\n")).unwrap();
    index_before_undo_completion(home.path());
    fs::create_dir(entry.parent().unwrap()).unwrap();
    fs::rename(&retained, &entry).unwrap();
    if moving {
        fs::remove_file(&original).unwrap();
        fs::write(&original, b"reoccupied original").unwrap();
    }
    fs::write(&current, b"reoccupied current").unwrap();
    let store = FileCheckpointStore::open(home.path(), &root).unwrap();
    let reports = store.recover_interrupted().unwrap();
    let report = reports
        .iter()
        .find(|report| report.tool_call_id == "change")
        .unwrap();
    assert_eq!(report.state, EffectState::Unknown);
    assert!(report.targets.contains(&entry));
    assert!(report.targets.contains(&current));
    let undo = store.undo_file("task", &current).unwrap();
    assert_eq!(undo.files_restored, 0);
    assert!(undo.conflicts.contains(&entry));
    assert!(undo.conflicts.contains(&current));
    if moving {
        assert!(report.targets.contains(&original));
        assert!(undo.conflicts.contains(&original));
        assert_eq!(fs::read(original).unwrap(), b"reoccupied original");
    }
    assert_eq!(fs::read(current).unwrap(), b"reoccupied current");
    assert_eq!(fs::read(entry).unwrap(), b"saved bytes");
}

#[tokio::test]
async fn interrupted_move_undo_reports_the_retained_entry_and_preserves_both_names() {
    check_retained_undo_entry(true).await;
}

#[tokio::test]
async fn interrupted_creation_removal_reports_the_retained_entry_and_preserves_the_occupant() {
    check_retained_undo_entry(false).await;
}

#[tokio::test]
async fn interrupted_undo_copy_preserves_its_stage_until_the_user_moves_it() {
    for copied in [false, true] {
        let fixture = Fixture::new();
        let note = fixture.ctx.workspace.join("note");
        let edited = fixture.ctx.workspace.join("edited-link");
        fs::write(&note, b"original bytes").unwrap();
        write_note(&fixture, "write", "edited bytes").await;
        fs::hard_link(&note, &edited).unwrap();
        assert_eq!(fixture.store.undo_task("task").unwrap().files_restored, 1);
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
        let lines: Vec<_> = log.lines().collect();
        let starts: Vec<_> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, line)| {
                let frame: Value = serde_json::from_str(line).unwrap();
                (frame["type"] == "undo_started").then_some((i, frame))
            })
            .collect();
        assert_eq!(
            starts.len(),
            2,
            "expected an intent followed by the synced copy's identity"
        );
        let (intent_end, intent) = &starts[0];
        let (proof_end, proof) = &starts[1];
        let stage = PathBuf::from(intent["staged"].as_str().unwrap());
        assert_eq!(stage.parent(), Some(root.as_path()));
        assert_ne!(stage, note);
        assert!(intent["expected"].is_null());
        assert_eq!(proof["staged"], intent["staged"]);
        assert!(!proof["expected"].is_null());
        let end = if copied { *proof_end } else { *intent_end };
        fs::write(&journal, format!("{}\n", lines[..=end].join("\n"))).unwrap();
        index_before_undo_completion(home.path());
        // Recreate a stop during copying, or after the identity was recorded but
        // before publication. Keep the actual edited inode at the public name.
        fs::rename(&note, &stage).unwrap();
        fs::rename(&edited, &note).unwrap();
        if !copied {
            fs::write(&stage, b"ori").unwrap();
        }
        let content: &[u8] = if copied { b"original bytes" } else { b"ori" };
        for _ in 0..2 {
            let store = FileCheckpointStore::open(home.path(), &root).unwrap();
            let reports = store.recover_interrupted().unwrap();
            assert_eq!(reports.len(), 1);
            assert_eq!(reports[0].state, EffectState::Unknown);
            assert!(reports[0].targets.contains(&stage));
            assert!(reports[0].targets.contains(&note));
            let report = store.undo_file("task", &note).unwrap();
            assert_eq!(report.files_restored, 0);
            assert!(report.conflicts.contains(&stage));
            assert_eq!(fs::read(&note).unwrap(), b"edited bytes");
            assert_eq!(fs::read(&stage).unwrap(), content);
        }
        fs::rename(&stage, root.join("retained-by-user")).unwrap();
        let store = FileCheckpointStore::open(home.path(), &root).unwrap();
        let report = store.undo_task("task").unwrap();
        assert!(report.conflicts.is_empty());
        assert_eq!(report.files_restored, 1);
        assert_eq!(fs::read(&note).unwrap(), b"original bytes");
        assert_eq!(fs::read(root.join("retained-by-user")).unwrap(), content);
    }
}
