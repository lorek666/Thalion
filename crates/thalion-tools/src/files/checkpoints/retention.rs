use std::io;
use std::time::{Duration, SystemTime};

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
            let Some(journal) = self.load(&dir, false)? else {
                continue;
            };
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
