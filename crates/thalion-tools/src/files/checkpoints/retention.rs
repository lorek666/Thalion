use std::collections::BTreeSet;
use std::io;
use std::{
    sync::{Arc, TryLockError},
    thread,
    time::{Duration, SystemTime},
};

use super::journal::{self, Journal, Record};
use super::{FileCheckpointStore, sync_directory};
use thalion_core::tool::{CancelToken, EffectState};

const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_BYTES: u64 = 1_000_000_000;
#[cfg(any(test, feature = "offline-eval"))]
type ProgressObserver = dyn Fn(f64, &CancelToken) + Send + Sync;

/// Retention thresholds for checkpoint cleanup.
#[derive(Clone, Copy, Debug)]
pub struct CheckpointRetention {
    /// Remove safe checkpoints at least this old.
    pub max_age: Duration,
    /// Keep eligible checkpoint data at or below this size where possible.
    pub max_bytes: u64,
}

impl Default for CheckpointRetention {
    fn default() -> Self {
        Self {
            max_age: MAX_AGE,
            max_bytes: MAX_BYTES,
        }
    }
}

/// A cancellable adapter that runs checkpoint cleanup off the async executor.
pub struct CheckpointGcJob {
    store: Arc<FileCheckpointStore>,
    active: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    retention: CheckpointRetention,
    now: Option<SystemTime>,
    #[cfg(any(test, feature = "offline-eval"))]
    observer: Option<Arc<ProgressObserver>>,
}

impl CheckpointGcJob {
    /// Build a handler using the live active-task source and default retention.
    pub fn new(
        store: Arc<FileCheckpointStore>,
        active: impl Fn() -> Vec<String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            store,
            active: Arc::new(active),
            retention: CheckpointRetention::default(),
            now: None,
            #[cfg(any(test, feature = "offline-eval"))]
            observer: None,
        }
    }

    /// Override retention thresholds, primarily for bounded tests.
    pub fn with_retention(mut self, retention: CheckpointRetention) -> Self {
        self.retention = retention;
        self
    }

    /// Supply a stable clock for deterministic cleanup.
    pub fn with_time(mut self, now: SystemTime) -> Self {
        self.now = Some(now);
        self
    }

    /// Test synchronization only. The observer runs while retention owns the
    /// store lock and must never call into the store or ignore cancellation.
    #[cfg(any(test, feature = "offline-eval"))]
    #[doc(hidden)]
    pub fn with_progress_observer(
        mut self,
        observer: impl Fn(f64, &CancelToken) + Send + Sync + 'static,
    ) -> Self {
        self.observer = Some(Arc::new(observer));
        self
    }
}

#[async_trait::async_trait]
impl thalion_core::jobs::JobHandler for CheckpointGcJob {
    async fn run(
        &self,
        execution: thalion_core::jobs::JobExecution,
    ) -> thalion_core::jobs::JobRunOutcome {
        use thalion_core::jobs::{JobKind, JobRunOutcome};
        if execution.kind() != JobKind::CheckpointGc {
            return JobRunOutcome::Failed;
        }
        let store = self.store.clone();
        let active = self.active.clone();
        let retention = self.retention;
        let now = self.now.unwrap_or_else(SystemTime::now);
        let cancel = execution.cancel_token();
        #[cfg(any(test, feature = "offline-eval"))]
        let observer = self.observer.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut report = |value| {
                execution.report_progress(value);
                #[cfg(any(test, feature = "offline-eval"))]
                if let Some(observer) = &observer {
                    observer(value, &cancel);
                }
            };
            store.collect_garbage(now, &active(), retention, &cancel, &mut report)
        })
        .await;
        collection_outcome(result)
    }
}

fn collection_outcome(
    result: Result<io::Result<bool>, tokio::task::JoinError>,
) -> thalion_core::jobs::JobRunOutcome {
    use thalion_core::jobs::JobRunOutcome;
    match result {
        Ok(Ok(true)) => JobRunOutcome::Succeeded,
        Ok(Ok(false)) => JobRunOutcome::Cancelled,
        Ok(Err(_)) | Err(_) => JobRunOutcome::Failed,
    }
}

impl FileCheckpointStore {
    pub(super) fn prune(&self, now: SystemTime, active: Option<&str>) -> io::Result<()> {
        let active = active.into_iter().map(str::to_owned).collect::<Vec<_>>();
        self.collect_locked(
            now,
            &active,
            CheckpointRetention::default(),
            None,
            |_| {},
            false,
        )
        .map(|_| ())
    }

    /// Remove safe expired or excess checkpoints. Returns false when cancelled.
    pub(super) fn collect_garbage(
        &self,
        now: SystemTime,
        active_tasks: &[String],
        retention: CheckpointRetention,
        cancel: &CancelToken,
        mut progress: impl FnMut(f64),
    ) -> io::Result<bool> {
        let _guard = loop {
            if cancel.is_cancelled() {
                return Ok(false);
            }
            match self.state.try_lock() {
                Ok(guard) => break guard,
                Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(5)),
                Err(TryLockError::Poisoned(_)) => {
                    return Err(io::Error::other("checkpoint store lock was poisoned"));
                }
            }
        };
        self.collect_locked(
            now,
            active_tasks,
            retention,
            Some(cancel),
            &mut progress,
            true,
        )
    }

    fn collect_locked(
        &self,
        now: SystemTime,
        active_tasks: &[String],
        retention: CheckpointRetention,
        cancel: Option<&CancelToken>,
        mut progress: impl FnMut(f64),
        strict: bool,
    ) -> io::Result<bool> {
        let mut candidates = Vec::new();
        let mut total = 0u64;
        for task in self.task_ids()? {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Ok(false);
            }
            use cap_fs_ext::DirExt;
            let dir = self.root.open_dir_nofollow(&task)?;
            let mut size = 0u64;
            for entry in dir.entries()? {
                if cancel.is_some_and(CancelToken::is_cancelled) {
                    return Ok(false);
                }
                let entry = entry?;
                let len = if entry.file_type()?.is_file() {
                    entry.metadata()?.len()
                } else {
                    0
                };
                size = size.saturating_add(len);
            }
            total = total.saturating_add(size);
            if active_tasks.iter().any(|active| active == &task) {
                continue;
            }
            // Retention covers the entire application home. It only needs journal
            // metadata and never opens the files in another workspace.
            let (records, end) = journal::read(&dir)?;
            let recovered = records
                .iter()
                .filter_map(|record| match record {
                    Record::Effect {
                        tool_call_id,
                        recovered: true,
                        ..
                    } => Some(tool_call_id.clone()),
                    _ => None,
                })
                .collect::<BTreeSet<_>>();
            let mut records = records.into_iter();
            if !matches!(records.next(), Some(Record::Workspace { .. })) {
                continue;
            }
            let journal = Journal::parse(records.collect(), end)?;
            if strict || !active_tasks.is_empty() {
                // A concurrent tool may have saved its backups and still be
                // collecting the rest of its intent. Keep these until restart.
                let claimed: BTreeSet<_> = journal
                    .calls
                    .iter()
                    .flat_map(|call| &call.backups)
                    .collect();
                if journal.backups.keys().any(|id| !claimed.contains(id)) {
                    continue;
                }
            }
            if journal.calls.iter().any(|call| {
                call.effect.as_ref().is_none_or(|(state, _)| {
                    *state == EffectState::Unknown
                        && (strict || call.tool != "run_command" || recovered.contains(&call.id))
                }) || call
                    .undo_started
                    .keys()
                    .any(|index| !call.undone.contains_key(index))
            }) {
                continue;
            }
            let updated =
                super::modified_time(&dir.symlink_metadata("journal.jsonl")?).unwrap_or(now);
            self.verify_index(&task, &journal)?;
            candidates.push((updated, task, size));
        }
        candidates.sort_unstable();
        progress(0.0);
        let count = candidates.len();
        for (index, (updated, task, size)) in candidates.into_iter().enumerate() {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Ok(false);
            }
            if total > retention.max_bytes
                || now
                    .duration_since(updated)
                    .is_ok_and(|age| age >= retention.max_age)
            {
                self.root.remove_dir_all(&task)?;
                sync_directory(&self.root)?;
                self.checkpoint_index()?
                    .delete_task_checkpoints(&task)
                    .map_err(io::Error::other)?;
                total = total.saturating_sub(size);
            }
            if index + 1 < count {
                progress((index + 1) as f64 / count as f64);
            }
        }
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Ok(false);
        }
        sync_directory(&self.root)?;
        progress(1.0);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use thalion_core::tool::{CheckpointOp, CheckpointStore};

    #[test]
    fn opening_a_different_workspace_prunes_expired_backups() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let store = FileCheckpointStore::open(home.path(), first.path()).unwrap();
        let path = store.workspace.join("note");
        fs::write(&path, b"old").unwrap();
        store
            .checkpoint("old", &path, CheckpointOp::Modify)
            .unwrap();
        drop(store);
        let task = home.path().join("checkpoints/old");
        fs::OpenOptions::new()
            .write(true)
            .open(task.join("journal.jsonl"))
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
        let _store = FileCheckpointStore::open(home.path(), second.path()).unwrap();
        assert!(!task.exists());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        let index = thalion_core::store::Store::open_at(home.path()).unwrap();
        assert!(index.task_checkpoints("old").unwrap().is_empty());
    }

    #[test]
    fn a_new_intent_expires_a_finished_command_task_without_restarting() {
        use thalion_core::tool::{Effect, Intent};
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let store = FileCheckpointStore::open(home.path(), workspace.path()).unwrap();
        let command = Intent {
            tool: "run_command".into(),
            tool_call_id: "command".into(),
            approval_digest: "approved".into(),
            targets: Vec::new(),
        };
        store.log_intent("old", &command).unwrap();
        store
            .log_effect(
                "old",
                &Effect {
                    tool_call_id: command.tool_call_id.clone(),
                    state: EffectState::Unknown,
                    targets: Vec::new(),
                },
            )
            .unwrap();
        let old = home.path().join("checkpoints/old");
        fs::OpenOptions::new()
            .write(true)
            .open(old.join("journal.jsonl"))
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
        store.log_intent("next", &command).unwrap();
        assert!(!old.exists());
        assert!(home.path().join("checkpoints/next/journal.jsonl").is_file());
    }

    #[test]
    fn checkpoint_storage_cannot_be_selected_as_a_workspace() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("checkpoints");
        let sub = root.join("another-task");
        fs::create_dir_all(&sub).unwrap();
        for path in [&root, &sub] {
            assert!(FileCheckpointStore::open(home.path(), path).is_err());
        }
    }
}

#[test]
fn checkpoint_gc_io_failure_stays_failed_after_concurrent_cancellation() {
    use thalion_core::jobs::JobRunOutcome;
    let result = collection_outcome(Ok(Err(io::Error::other("synthetic failure"))));
    assert_eq!(result, JobRunOutcome::Failed);
    assert_eq!(collection_outcome(Ok(Ok(false))), JobRunOutcome::Cancelled);
    assert_eq!(collection_outcome(Ok(Ok(true))), JobRunOutcome::Succeeded);
}
