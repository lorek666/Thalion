use std::io::Write;
use std::path::Path;

use thalion_core::store::Store;

use super::*;

#[derive(Clone, Copy)]
enum Completion {
    Correct,
    Missing,
    MissingTime,
    Partial,
    WrongSibling,
}

#[tokio::test]
async fn missing_metadata_on_timestamped_undo_is_invalid() {
    check_completion(Completion::Missing).await;
}

#[tokio::test]
async fn missing_timestamp_inside_indexed_undo_is_invalid_data() {
    check_completion(Completion::MissingTime).await;
}

#[tokio::test]
async fn partial_metadata_on_timestamped_move_undo_is_invalid() {
    check_completion(Completion::Partial).await;
}

#[tokio::test]
async fn indexed_completion_must_not_claim_a_retained_sibling_checkpoint() {
    check_completion(Completion::WrongSibling).await;
}

#[tokio::test]
async fn correctly_linked_undo_does_not_mark_a_retained_sibling_checkpoint() {
    check_completion(Completion::Correct).await;
}

fn checkpoint_id(rows: &[thalion_core::store::CheckpointRecord], path: &Path) -> String {
    rows.iter()
        .find(|row| Path::new(&row.path) == path)
        .unwrap()
        .id
        .clone()
}

async fn check_completion(completion: Completion) {
    let fixture = Fixture::new();
    let source = fixture.ctx.workspace.join("draft.txt");
    let directory = fixture.ctx.workspace.join("sorted");
    let destination = directory.join("draft.txt");
    fs::write(&source, "draft").unwrap();
    fixture
        .run(
            "move-restore",
            "move_files",
            json!({"moves": [{"from": "draft.txt", "to": "sorted/draft.txt"}]}),
        )
        .await;
    let retained = directory.join("user-file");
    fs::write(&retained, "independent file").unwrap();
    let report = fixture.store.undo_task("task").unwrap();
    assert_eq!(report.files_restored, 1);
    assert!(report.conflicts.is_empty());
    assert_eq!(fs::read_to_string(&source).unwrap(), "draft");
    assert!(!destination.exists());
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

    let index = Store::open_at(home.path()).unwrap();
    let mut rows = index.task_checkpoints("task").unwrap();
    assert_eq!(rows.len(), 3);
    let source_id = checkpoint_id(&rows, &source);
    let destination_id = checkpoint_id(&rows, &destination);
    let directory_id = checkpoint_id(&rows, &directory);
    for row in &rows {
        assert!(row.created_at.ends_with('Z'));
        assert_eq!(row.restored_at.is_some(), row.id != directory_id);
    }

    let log = home.path().join("checkpoints/task/journal.jsonl");
    if !matches!(completion, Completion::Correct) {
        let text = fs::read_to_string(&log).unwrap();
        let mut frames = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        let frame = frames
            .iter_mut()
            .find(|frame| frame["type"] == "undo_completed")
            .unwrap();
        assert_eq!(
            frame["indexed"]["checkpoint_ids"],
            json!([source_id, destination_id])
        );
        let kept = match completion {
            Completion::Correct => unreachable!("correct completion is not edited"),
            Completion::Missing => {
                frame.as_object_mut().unwrap().remove("indexed");
                vec![]
            }
            Completion::MissingTime => {
                frame["indexed"]
                    .as_object_mut()
                    .unwrap()
                    .remove("restored_at");
                vec![source_id, destination_id]
            }
            Completion::Partial => vec![source_id],
            Completion::WrongSibling => vec![source_id, directory_id],
        };
        // Make SQLite faithfully mirror the incorrect frame. Only validating
        // against the completed filesystem action can catch the discrepancy.
        if !kept.is_empty() {
            frame["indexed"]["checkpoint_ids"] = json!(kept);
        }
        let recorded_time = rows.iter().find_map(|row| row.restored_at.clone()).unwrap();
        index.delete_task_checkpoints("task").unwrap();
        for row in &mut rows {
            row.restored_at = kept.contains(&row.id).then(|| recorded_time.clone());
            index.insert_checkpoint(row).unwrap();
        }
        let mut journal = fs::File::create(&log).unwrap();
        for record in frames {
            writeln!(journal, "{record}").unwrap();
        }
        journal.sync_all().unwrap();
    }

    fs::write(&source, "user replacement").unwrap();
    let before_log = fs::read(&log).unwrap();
    let reopened = FileCheckpointStore::open(home.path(), &root);
    if matches!(completion, Completion::Correct) {
        assert_eq!(
            reopened.unwrap().undo_task("task").unwrap().files_restored,
            0
        );
    } else {
        let error = reopened
            .err()
            .expect("incorrect completion linkage must be rejected");
        assert!(matches!(error, CheckpointError::Io(error)
            if error.kind() == std::io::ErrorKind::InvalidData));
    }
    assert_eq!(fs::read(&log).unwrap(), before_log);
    assert_eq!(fs::read_to_string(source).unwrap(), "user replacement");
    assert_eq!(fs::read_to_string(retained).unwrap(), "independent file");
    assert!(!destination.exists());
    assert_eq!(index.task_checkpoints("task").unwrap(), rows);
}
