use std::io;
use std::time::{Duration, SystemTime};

use super::journal::{self, Journal, Record};
use super::{FileCheckpointStore, sync_directory};
use thalion_core::tool::EffectState;

const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_BYTES: u64 = 1_000_000_000;

impl FileCheckpointStore {
    pub(super) fn prune(&self, now: SystemTime) -> io::Result<()> {
        let mut candidates = Vec::new();
        let mut total = 0u64;
        for task in self.task_ids()? {
            use cap_fs_ext::DirExt;
            let dir = self.root.open_dir_nofollow(&task)?;
            let size = dir.entries()?.try_fold(0u64, |size, entry| {
                let entry = entry?;
                let len = if entry.file_type()?.is_file() {
                    entry.metadata()?.len()
                } else {
                    0
                };
                Ok::<_, io::Error>(size.saturating_add(len))
            })?;
            total = total.saturating_add(size);
            // Retention covers the entire application home. It only needs journal
            // metadata and never opens the files in another workspace.
            let (records, end) = journal::read(&dir)?;
            let mut records = records.into_iter();
            if !matches!(records.next(), Some(Record::Workspace { .. })) {
                continue;
            }
            let journal = Journal::parse(records.collect(), end)?;
            if journal.calls.iter().any(|call| {
                call.effect
                    .as_ref()
                    .is_none_or(|(state, _)| *state == EffectState::Unknown)
                    || call
                        .undo_started
                        .iter()
                        .any(|index| !call.undone.contains_key(index))
            }) {
                continue;
            }
            let updated =
                super::modified_time(&dir.symlink_metadata("journal.jsonl")?).unwrap_or(now);
            candidates.push((updated, task, size));
        }
        candidates.sort_unstable();
        for (updated, task, size) in candidates {
            if total > MAX_BYTES || now.duration_since(updated).is_ok_and(|age| age >= MAX_AGE) {
                self.root.remove_dir_all(task)?;
                total = total.saturating_sub(size);
            }
        }
        sync_directory(&self.root)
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
        let path = first.path().join("note");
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
