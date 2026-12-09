//! The index mirrors fsynced records. It must never drive a filesystem undo.

use std::io;
use std::path::Path;
use std::sync::MutexGuard;
use std::time::SystemTime;

use thalion_core::store::{CheckpointRecord, Store};
use thalion_core::tool::CheckpointOp;

use super::journal::{Backup, IndexedRestore, Journal, NativePath};
use super::{FileCheckpointStore, invalid};

pub(super) fn checkpoint_timestamp() -> io::Result<String> {
    CheckpointRecord::timestamp(SystemTime::now()).map_err(io::Error::other)
}

pub(super) fn record_for(
    task: &str,
    backup: &Backup,
    restored_at: Option<String>,
) -> io::Result<Option<CheckpointRecord>> {
    let Some(created_at) = &backup.created_at else {
        // M0 journals did not record timestamps and remain journal-only.
        return Ok(None);
    };
    if !CheckpointRecord::is_utc_timestamp(created_at) {
        return Err(invalid("invalid creation time in checkpoint journal"));
    }
    let path = match &backup.path {
        NativePath::Text(text) => text.clone(),
        other => format!(
            "\0{}",
            serde_json::to_string(other).map_err(io::Error::other)?
        ),
    };
    let op = match backup.op {
        CheckpointOp::Create => "create",
        CheckpointOp::Modify => "modify",
        CheckpointOp::Move => "move",
        CheckpointOp::Delete => "delete",
    };
    let backup_path = backup.before.as_ref().map(|_| {
        Path::new("checkpoints")
            .join(task)
            .join(&backup.id)
            .to_string_lossy()
            .into_owned()
    });
    Ok(Some(CheckpointRecord {
        id: backup.id.clone(),
        task_id: task.to_owned(),
        path,
        op: op.to_owned(),
        backup_path,
        existed_before: backup.before.is_some(),
        created_at: created_at.clone(),
        restored_at,
    }))
}

pub(super) fn compare_index(
    task: &str,
    journal: &Journal,
    rows: &[CheckpointRecord],
) -> io::Result<()> {
    let mut expected = Vec::new();
    for (id, backup) in &journal.backups {
        if let Some(row) = record_for(task, backup, journal.indexed_restores.get(id).cloned())? {
            expected.push(row);
        }
    }
    if expected != rows {
        return Err(invalid(
            "checkpoint index disagrees with the authoritative journal",
        ));
    }
    Ok(())
}

impl FileCheckpointStore {
    pub(super) fn checkpoint_index(&self) -> io::Result<MutexGuard<'_, Store>> {
        self.index
            .lock()
            .map_err(|_| io::Error::other("checkpoint index lock was poisoned"))
    }

    pub(super) fn verify_index(&self, task: &str, journal: &Journal) -> io::Result<()> {
        let rows = self
            .checkpoint_index()?
            .task_checkpoints(task)
            .map_err(io::Error::other)?;
        compare_index(task, journal, &rows)
    }

    pub(super) fn verify_index_tasks(&self, task_ids: &[String]) -> io::Result<()> {
        if self
            .checkpoint_index()?
            .checkpoint_tasks()
            .map_err(io::Error::other)?
            .iter()
            .any(|id| task_ids.binary_search(id).is_err())
        {
            return Err(invalid("checkpoint index names a task with no journal"));
        }
        Ok(())
    }

    pub(super) fn write_restore_index(
        &self,
        task: &str,
        restore: &IndexedRestore,
    ) -> io::Result<()> {
        let ids: Vec<_> = restore.checkpoint_ids.iter().map(String::as_str).collect();
        if !self
            .checkpoint_index()?
            .mark_checkpoints_restored(task, &ids, &restore.restored_at)
            .map_err(|error| {
                io::Error::other(format!(
                    "undo recorded in journal but not in SQLite: {error}"
                ))
            })?
        {
            return Err(invalid(
                "durable undo completion could not be recorded in the checkpoint index",
            ));
        }
        Ok(())
    }
}
