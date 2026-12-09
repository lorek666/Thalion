use std::collections::BTreeSet;
use std::io;
use std::time::{Duration, SystemTime};

use super::journal::{self, Journal, Record};
use super::{FileCheckpointStore, sync_directory};
use thalion_core::tool::EffectState;

const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_BYTES: u64 = 1_000_000_000;

impl FileCheckpointStore {
    pub(super) fn prune(&self, now: SystemTime, active: Option<&str>) -> io::Result<()> {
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
            if active == Some(task.as_str()) {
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
            if active.is_some() {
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
                        && (call.tool != "run_command" || recovered.contains(&call.id))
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
        for (updated, task, size) in candidates {
            if total > MAX_BYTES || now.duration_since(updated).is_ok_and(|age| age >= MAX_AGE) {
                self.root.remove_dir_all(&task)?;
                sync_directory(&self.root)?;
                self.checkpoint_index()?
                    .delete_task_checkpoints(&task)
                    .map_err(io::Error::other)?;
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
