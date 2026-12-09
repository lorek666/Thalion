//! Queryable checkpoint metadata. The file journal owns undo and crash recovery.

use std::time::SystemTime;

use rusqlite::{TransactionBehavior, params};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{Store, StoreError};

/// One checkpoint projected from the durable file journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointRecord {
    pub id: String,
    pub task_id: String,
    /// Original path; a NUL-prefixed native path representation for non-Unicode paths.
    pub path: String,
    pub op: String,
    /// Path of a retained backup relative to the runtime home, if any.
    pub backup_path: Option<String>,
    pub existed_before: bool,
    pub created_at: String,
    pub restored_at: Option<String>,
}

impl CheckpointRecord {
    /// Format a journal timestamp for an exact SQLite round trip.
    pub fn timestamp(at: SystemTime) -> Result<String, StoreError> {
        Ok(OffsetDateTime::from(at).format(&Rfc3339)?)
    }

    /// Check a timestamp read from the journal before trusting its projection.
    pub fn is_utc_timestamp(at: &str) -> bool {
        OffsetDateTime::parse(at, &Rfc3339).is_ok_and(|time| time.offset().is_utc())
    }
}

impl Store {
    /// Index a checkpoint after the journal has made it durable.
    pub fn insert_checkpoint(&self, checkpoint: &CheckpointRecord) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO checkpoints
               (id, task_id, path, op, backup_path, existed_before, created_at, restored_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                checkpoint.id,
                checkpoint.task_id,
                checkpoint.path,
                checkpoint.op,
                checkpoint.backup_path,
                checkpoint.existed_before,
                checkpoint.created_at,
                checkpoint.restored_at
            ],
        )?;
        Ok(())
    }

    /// Read a task's index entries, not a decision about which files can be restored.
    pub fn task_checkpoints(&self, task_id: &str) -> Result<Vec<CheckpointRecord>, StoreError> {
        let mut query = self.conn.prepare(
            "SELECT id, task_id, path, op, backup_path, existed_before, created_at, restored_at
             FROM checkpoints WHERE task_id = ?1 ORDER BY id",
        )?;
        let rows = query.query_map([task_id], |row| {
            Ok(CheckpointRecord {
                id: row.get(0)?,
                task_id: row.get(1)?,
                path: row.get(2)?,
                op: row.get(3)?,
                backup_path: row.get(4)?,
                existed_before: row.get(5)?,
                created_at: row.get(6)?,
                restored_at: row.get(7)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// List the tasks with an index entry so missing journals can be detected.
    pub fn checkpoint_tasks(&self) -> Result<Vec<String>, StoreError> {
        let mut query = self
            .conn
            .prepare("SELECT DISTINCT task_id FROM checkpoints")?;
        let rows = query.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Index all checkpoints covered by a single durable undo completion atomically.
    pub fn mark_checkpoints_restored(
        &mut self,
        task: &str,
        ids: &[&str],
        at: &str,
    ) -> Result<bool, StoreError> {
        if ids.is_empty() {
            return Ok(false);
        }
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for id in ids {
            if transaction.execute(
                "UPDATE checkpoints SET restored_at = ?3
                 WHERE task_id = ?1 AND id = ?2 AND restored_at IS NULL",
                params![task, id, at],
            )? != 1
            {
                return Ok(false);
            }
        }
        transaction.commit()?;
        Ok(true)
    }

    /// Drop index rows only after the checkpoint store has removed that task by retention.
    pub fn delete_task_checkpoints(&self, task_id: &str) -> Result<(), StoreError> {
        self.conn
            .execute("DELETE FROM checkpoints WHERE task_id = ?1", [task_id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
