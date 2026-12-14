use super::journal::UndoAttempt;
use super::*;
use std::time::{Duration, SystemTime};
use thalion_core::jobs::{JobEvent, JobKind, JobRunner, JobStatus};

fn finished(store: &FileCheckpointStore, task: &str, bytes: usize, age: u64) {
    let path = store.workspace.join(task);
    fs::write(&path, vec![b'x'; bytes]).unwrap();
    let backup = store.checkpoint(task, &path, CheckpointOp::Modify).unwrap();
    let dir = store.task_dir(task, false).unwrap();
    let mut journal = store.bound(&dir, false).unwrap();
    append(
        &dir,
        &mut journal.end,
        &Record::EffectIntended {
            tool: "write_file".into(),
            tool_call_id: task.into(),
            approval_digest: "approved".into(),
            targets: Vec::new(),
            backups: vec![backup],
        },
    )
    .unwrap();
    append(
        &dir,
        &mut journal.end,
        &Record::Effect {
            tool_call_id: task.into(),
            state: EffectState::Applied,
            targets: Vec::new(),
            recovered: false,
        },
    )
    .unwrap();
    dir.open_with("journal.jsonl", cap_std::fs::OpenOptions::new().write(true))
        .unwrap()
        .into_std()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(age))
        .unwrap();
}

fn store_path(home: &Path, task: &str) -> PathBuf {
    home.join("checkpoints").join(task)
}

fn assert_present(home: &Path, store: &FileCheckpointStore, task: &str, present: bool) {
    assert_eq!(
        store_path(home, task).is_dir(),
        present,
        "directory for {task}"
    );
    assert_eq!(
        !store
            .checkpoint_index()
            .unwrap()
            .task_checkpoints(task)
            .unwrap()
            .is_empty(),
        present,
        "index for {task}"
    );
}

#[test]
fn checkpoint_gc_clears_expired_and_preserves_workspace_and_safe_journals() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = FileCheckpointStore::open(home.path(), workspace.path()).unwrap();
    for task in ["expired", "active", "undo", "unknown", "pending"] {
        finished(&store, task, 10, 1);
    }
    for (task, record) in [
        (
            "undo",
            Record::UndoStarted {
                tool_call_id: "undo".into(),
                index: 0,
                attempt: UndoAttempt {
                    expected: None,
                    staged: None,
                },
            },
        ),
        (
            "unknown",
            Record::EffectIntended {
                tool: "run_command".into(),
                tool_call_id: "unknown-extra".into(),
                approval_digest: "approved".into(),
                targets: Vec::new(),
                backups: Vec::new(),
            },
        ),
        (
            "pending",
            Record::EffectIntended {
                tool: "write_file".into(),
                tool_call_id: "pending-extra".into(),
                approval_digest: "approved".into(),
                targets: Vec::new(),
                backups: Vec::new(),
            },
        ),
    ] {
        let dir = store.task_dir(task, false).unwrap();
        let mut journal = store.bound(&dir, false).unwrap();
        append(&dir, &mut journal.end, &record).unwrap();
        if task == "unknown" {
            append(
                &dir,
                &mut journal.end,
                &Record::Effect {
                    tool_call_id: "unknown-extra".into(),
                    state: EffectState::Unknown,
                    targets: Vec::new(),
                    recovered: false,
                },
            )
            .unwrap();
        }
    }
    let path = store.workspace.join("unclaimed");
    fs::write(&path, b"unclaimed data").unwrap();
    store
        .checkpoint("unclaimed", &path, CheckpointOp::Modify)
        .unwrap();
    let mut progress = Vec::new();
    assert!(
        store
            .collect_garbage(
                SystemTime::now() + Duration::from_secs(31 * 86400),
                &["active".into()],
                CheckpointRetention::default(),
                &CancelToken::new(),
                |p| progress.push(p)
            )
            .unwrap()
    );
    assert_present(home.path(), &store, "expired", false);
    for task in ["active", "undo", "unknown", "pending", "unclaimed"] {
        assert_present(home.path(), &store, task, true);
    }
    assert_eq!(
        fs::read(workspace.path().join("expired")).unwrap(),
        vec![b'x'; 10]
    );
    assert_eq!(progress.first(), Some(&0.0));
    assert_eq!(progress.last(), Some(&1.0));
    assert!(progress.windows(2).all(|pair| pair[0] <= pair[1]));
}

#[test]
fn checkpoint_gc_capacity_prunes_oldest_to_the_configured_limit() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = FileCheckpointStore::open(home.path(), workspace.path()).unwrap();
    finished(&store, "oldest", 50, 1);
    finished(&store, "newest", 50, 2);
    let newest_size = fs::read_dir(store_path(home.path(), "newest"))
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .sum();
    let retention = CheckpointRetention {
        max_age: Duration::MAX,
        max_bytes: newest_size,
    };
    assert!(
        store
            .collect_garbage(
                SystemTime::UNIX_EPOCH + Duration::from_secs(3),
                &[],
                retention,
                &CancelToken::new(),
                |_| {}
            )
            .unwrap()
    );
    assert_present(home.path(), &store, "oldest", false);
    assert_present(home.path(), &store, "newest", true);
}

async fn terminal<T: Copy + Send + std::fmt::Display + 'static>(
    runner: &JobRunner,
    id: T,
) -> JobStatus {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let row = runner
                .list()
                .await
                .unwrap()
                .into_iter()
                .find(|row| row.id.to_string() == id.to_string())
                .unwrap();
            if !matches!(row.status, JobStatus::Queued | JobStatus::Running) {
                return row.status;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn checkpoint_gc_runner_cancels_between_candidates_and_keeps_index_consistent() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = Arc::new(FileCheckpointStore::open(home.path(), workspace.path()).unwrap());
    finished(&store, "first", 10, 1);
    finished(&store, "second", 10, 2);
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let handler = CheckpointGcJob::new(store.clone(), Vec::new)
        .with_time(SystemTime::now() + Duration::from_secs(31 * 86400))
        .with_progress_observer(move |progress, cancel| {
            if progress > 0.0 && progress < 1.0 {
                sent.send(progress).unwrap();
                while !cancel.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        });
    let mut runner = JobRunner::open_at(home.path(), handler).unwrap();
    let id = runner
        .enqueue(
            JobKind::CheckpointGc,
            "01JGF4M2V0AAAAAAAAAAAAAAAA".parse().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), received.recv())
            .await
            .unwrap(),
        Some(0.5)
    );
    let began = std::time::Instant::now();
    assert!(runner.cancel(id).await.unwrap());
    assert!(began.elapsed() < Duration::from_secs(1));
    assert_eq!(terminal(&runner, id).await, JobStatus::Cancelled);
    assert_present(home.path(), &store, "first", false);
    assert_present(home.path(), &store, "second", true);
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn checkpoint_gc_real_runner_cleans_expired_and_rejects_other_kinds() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = Arc::new(FileCheckpointStore::open(home.path(), workspace.path()).unwrap());
    finished(&store, "expired", 10, 1);
    let handler = CheckpointGcJob::new(store.clone(), Vec::new)
        .with_time(SystemTime::now() + Duration::from_secs(31 * 86400));
    let mut runner = JobRunner::open_at(home.path(), handler).unwrap();
    let target = "01JGF4M2V0AAAAAAAAAAAAAAAA".parse().unwrap();
    let other = runner
        .enqueue(JobKind::MemoryExtract, target)
        .await
        .unwrap();
    assert_eq!(terminal(&runner, other).await, JobStatus::Failed);
    assert_present(home.path(), &store, "expired", true);
    let gc = runner.enqueue(JobKind::CheckpointGc, target).await.unwrap();
    assert_eq!(terminal(&runner, gc).await, JobStatus::Succeeded);
    assert_present(home.path(), &store, "expired", false);
    assert_eq!(
        fs::read(workspace.path().join("expired")).unwrap(),
        vec![b'x'; 10]
    );
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn checkpoint_gc_failure_is_a_fixed_status_without_filesystem_path() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = Arc::new(FileCheckpointStore::open(home.path(), workspace.path()).unwrap());
    finished(&store, "broken", 10, 1);
    let journal = store_path(home.path(), "broken").join("journal.jsonl");
    fs::remove_file(&journal).unwrap();
    fs::create_dir(journal).unwrap();
    let mut runner =
        JobRunner::open_at(home.path(), CheckpointGcJob::new(store, Vec::new)).unwrap();
    let mut events = runner.subscribe();
    let id = runner
        .enqueue(
            JobKind::CheckpointGc,
            "01JGF4M2V0AAAAAAAAAAAAAAAA".parse().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(terminal(&runner, id).await, JobStatus::Failed);
    let event: JobEvent = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.id == id && event.status == JobStatus::Failed {
                break event;
            }
        }
    })
    .await
    .unwrap();
    assert!(!format!("{event:?}").contains(home.path().to_str().unwrap()));
    runner.shutdown().await.unwrap();
}

#[test]
fn checkpoint_gc_reports_bounded_progress_and_one_completion_after_sync() {
    for count in 0..=2 {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let store = FileCheckpointStore::open(home.path(), workspace.path()).unwrap();
        finished(&store, "protected", 10, 1);
        for n in 0..count {
            finished(&store, &format!("eligible-{n}"), 10, 1);
        }
        let mut progress = Vec::new();
        assert!(
            store
                .collect_garbage(
                    SystemTime::now(),
                    &["protected".into()],
                    CheckpointRetention::default(),
                    &CancelToken::new(),
                    |p| progress.push(p)
                )
                .unwrap()
        );
        assert_eq!(progress.first(), Some(&0.0));
        assert_eq!(progress.last(), Some(&1.0));
        assert!(progress.iter().all(|p| (0.0..=1.0).contains(p)));
        assert!(progress.windows(2).all(|pair| pair[0] < pair[1]));
        assert_present(home.path(), &store, "protected", true);
    }
}
