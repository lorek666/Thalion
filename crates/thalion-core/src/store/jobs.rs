//! Persistent queue owned by a single scheduler per profile.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{fs, path::Path, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use ulid::Ulid;

use super::{ProfileConnection, open_lock_file};
use crate::context::compactor::BackgroundTask;

const LIMIT: i64 = 2;
// Bound synchronous actor writes so SQLite contention cannot stall cancellation.
pub(super) const JOB_QUEUE_BUSY_TIMEOUT: Duration = Duration::from_millis(150);

/// Recognized job categories. A row never contains executable text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    /// Compress a conversation before it reaches the context limit.
    Compact,
    /// Extract candidate memories from a completed task.
    MemoryExtract,
    /// Refresh a public MCP tool directory.
    McpRefresh,
    /// Remove obsolete checkpoints.
    CheckpointGc,
    /// Run a user configured scheduled task.
    Scheduled,
}

impl JobKind {
    fn label(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::MemoryExtract => "memory_extract",
            Self::McpRefresh => "mcp_refresh",
            Self::CheckpointGc => "checkpoint_gc",
            Self::Scheduled => "scheduled",
        }
    }
}

/// Persisted lifecycle states, matching the existing database constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// Waiting for an available worker.
    Queued,
    /// Claimed by an active worker.
    Running,
    /// Paused until the user explicitly resumes the job.
    Paused,
    /// Completed successfully.
    Succeeded,
    /// The worker reported a failure.
    Failed,
    /// Cancelled by the user or handler.
    Cancelled,
}

/// A completed worker reports only a fixed outcome, never a raw error or output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobOutcome {
    /// The job completed successfully.
    Succeeded,
    /// The job failed.
    Failed,
}

/// Data safe for display. The target reference and worker identity stay private.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct JobRecord {
    /// Persistent job identifier.
    pub id: Ulid,
    /// Registered category of the job.
    pub kind: JobKind,
    /// Current persisted lifecycle state.
    pub status: JobStatus,
    /// Monotonic progress in the inclusive range from 0 to 1.
    pub progress: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    target: Ulid,
    attempt: Option<Ulid>,
}

/// The unique claim of one worker. Restarting a job invalidates its old claim.
#[derive(Debug)]
pub struct JobAttempt {
    /// Persistent job identifier.
    pub id: Ulid,
    /// Registered category of the job.
    pub kind: JobKind,
    /// Host-managed target reference.
    pub target: Ulid,
    attempt: Ulid,
}

impl JobAttempt {
    fn payload(&self) -> Result<String, JobError> {
        payload(self.target, Some(self.attempt))
    }

    pub(crate) fn attempt_id(&self) -> Ulid {
        self.attempt
    }
}

/// Queue errors do not expose paths or database contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum JobError {
    /// Another scheduler already owns this profile.
    #[error("another scheduler owns this profile")]
    AlreadyRunning,
    /// The queue could not be opened or updated.
    #[error("job queue unavailable")]
    Unavailable,
}

impl From<rusqlite::Error> for JobError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Unavailable
    }
}

fn payload(target: Ulid, attempt: Option<Ulid>) -> Result<String, JobError> {
    serde_json::to_string(&Payload { target, attempt }).map_err(|_| JobError::Unavailable)
}

/// Blocking storage for one local scheduler. Run on a blocking thread.
pub struct JobQueue {
    conn: ProfileConnection,
    _owner: JobQueueLock,
}

pub(crate) struct JobQueueLock(fs::File);

impl JobQueueLock {
    #[cfg(all(test, unix))]
    pub(super) fn try_clone(&self) -> std::io::Result<fs::File> {
        self.0.try_clone()
    }
}

impl Drop for JobQueueLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl JobQueue {
    /// Acquire ownership before recovering interrupted jobs. Ordinary profile readers
    /// never perform this transition. Queued work also needs consent after restart.
    pub fn open_at(home: &Path) -> Result<Self, JobError> {
        Self::open_reserved(home, Self::reserve(home)?)
    }

    /// Acquire the cross-process lock before starting any scheduler thread.
    pub(crate) fn reserve(home: &Path) -> Result<JobQueueLock, JobError> {
        fs::create_dir_all(home).map_err(|_| JobError::Unavailable)?;
        let owner = open_lock_file(&home.join("thalion.db.jobs.lock"))
            .map_err(|_| JobError::Unavailable)?;
        owner.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => JobError::AlreadyRunning,
            fs::TryLockError::Error(_) => JobError::Unavailable,
        })?;
        Ok(JobQueueLock(owner))
    }

    /// Open SQLite on the storage actor after ownership has already been reserved.
    pub(crate) fn open_reserved(home: &Path, owner: JobQueueLock) -> Result<Self, JobError> {
        let conn = ProfileConnection::open_with_timeout(home, JOB_QUEUE_BUSY_TIMEOUT)
            .map_err(|_| JobError::Unavailable)?;
        let mut queue = Self {
            conn,
            _owner: owner,
        };
        queue.pause_all()?;
        Ok(queue)
    }

    /// Enqueue a reference to a host-managed target, never a prompt, command or path.
    pub fn enqueue(
        &mut self,
        kind: JobKind,
        target: Ulid,
        now: OffsetDateTime,
    ) -> Result<Ulid, JobError> {
        let id = Ulid::generate();
        let created = now
            .to_offset(time::UtcOffset::UTC)
            .format(&Rfc3339)
            .map_err(|_| JobError::Unavailable)?;
        self.conn.execute(
            "INSERT INTO jobs (id,kind,status,progress,payload_json,created_at)
            VALUES (?1,?2,'queued',0,?3,?4)",
            params![
                id.to_string(),
                kind.label(),
                payload(target, None)?,
                created
            ],
        )?;
        Ok(id)
    }

    /// List supported jobs in insertion order without exposing worker payloads.
    pub fn list(&self) -> Result<Vec<JobRecord>, JobError> {
        Ok(rows(&self.conn, None)?
            .into_iter()
            .map(|(record, _)| record)
            .collect())
    }

    /// Project the running jobs for the existing compaction manifest.
    pub fn running(&self) -> Result<Vec<BackgroundTask>, JobError> {
        Ok(rows(&self.conn, Some("running"))?
            .into_iter()
            .map(|(record, _)| {
                BackgroundTask::new(
                    record.id.to_string(),
                    record.kind.label(),
                    format!("{:.0}%", record.progress * 100.0),
                )
            })
            .collect())
    }

    /// Reserve a slot, preferring compaction before the oldest remaining task.
    pub fn claim(&mut self) -> Result<Option<JobAttempt>, JobError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let running: i64 = tx.query_row(
            "SELECT count(*) FROM jobs WHERE status='running'",
            [],
            |r| r.get(0),
        )?;
        if running >= LIMIT {
            return Ok(None);
        }
        let next = rows(&tx, Some("queued"))?
            .into_iter()
            .min_by_key(|(record, _)| record.kind != JobKind::Compact);
        let Some((record, data)) = next else {
            return Ok(None);
        };
        let job = JobAttempt {
            id: record.id,
            kind: record.kind,
            target: data.target,
            attempt: Ulid::generate(),
        };
        let updated = tx.execute(
            "UPDATE jobs SET status='running',payload_json=?2 WHERE id=?1 AND status='queued'",
            params![job.id.to_string(), job.payload()?],
        )?;
        if updated != 1 {
            return Err(JobError::Unavailable);
        }
        tx.commit()?;
        Ok(Some(job))
    }

    /// Accept monotonic, finite progress only from the current worker.
    pub fn report(&mut self, job: &JobAttempt, progress: f64) -> Result<bool, JobError> {
        if !(0.0..=1.0).contains(&progress) {
            return Ok(false);
        }
        Ok(self.conn.execute(
            "UPDATE jobs SET progress=?3 WHERE id=?1 AND status='running'
            AND payload_json=?2 AND progress<=?3",
            params![job.id.to_string(), job.payload()?, progress],
        )? == 1)
    }

    /// Retire a running claim. A late result cannot overwrite a cancellation or restart.
    pub fn finish(&mut self, job: &JobAttempt, outcome: JobOutcome) -> Result<bool, JobError> {
        let state = match outcome {
            JobOutcome::Succeeded => "succeeded",
            JobOutcome::Failed => "failed",
        };
        Ok(self.conn.execute(
            "UPDATE jobs SET status=?3, payload_json=?4,
            progress=CASE WHEN ?3='succeeded' THEN 1 ELSE progress END
            WHERE id=?1 AND status='running' AND payload_json=?2",
            params![
                job.id.to_string(),
                job.payload()?,
                state,
                payload(job.target, None)?
            ],
        )? == 1)
    }

    /// Cancel unfinished work after the scheduler signals its cancellation token.
    pub fn cancel(&mut self, id: Ulid) -> Result<bool, JobError> {
        self.transition(id, "cancelled")
    }

    /// Cancel only the still-current running attempt.
    pub(crate) fn cancel_attempt(&mut self, job: &JobAttempt) -> Result<bool, JobError> {
        Ok(self.conn.execute(
            "UPDATE jobs SET status='cancelled',payload_json=?3
            WHERE id=?1 AND status='running' AND payload_json=?2",
            params![
                job.id.to_string(),
                job.payload()?,
                payload(job.target, None)?
            ],
        )? == 1)
    }

    /// Atomically cancel queued and running rows and revoke every running claim.
    pub(crate) fn cancel_all(&mut self) -> Result<usize, JobError> {
        self.transition_all("cancelled")
    }

    /// Requeue one paused job following an explicit request from the user.
    pub fn resume(&mut self, id: Ulid) -> Result<bool, JobError> {
        self.transition(id, "queued")
    }

    fn transition(&mut self, id: Ulid, to: &str) -> Result<bool, JobError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let data: Option<String> = tx
            .query_row(
                "SELECT payload_json FROM jobs WHERE id=?1 AND typeof(payload_json)='text'
             AND kind IN ('compact','memory_extract','mcp_refresh','checkpoint_gc','scheduled')
             AND progress BETWEEN 0 AND 1
             AND (status='paused' OR (?2='cancelled' AND status IN ('queued','running')))",
                params![id.to_string(), to],
                |row| row.get(0),
            )
            .optional()?;
        let Some(data) = data.and_then(|value| serde_json::from_str::<Payload>(&value).ok()) else {
            return Ok(false);
        };
        tx.execute(
            "UPDATE jobs SET status=?2,payload_json=?3 WHERE id=?1",
            params![id.to_string(), to, payload(data.target, None)?],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Revoke all outstanding claims on exit or restart, without starting any work.
    pub fn pause_all(&mut self) -> Result<usize, JobError> {
        self.transition_all("paused")
    }

    fn transition_all(&mut self, status: &str) -> Result<usize, JobError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (record, data) in rows(&tx, Some("running"))? {
            tx.execute(
                "UPDATE jobs SET payload_json=?2 WHERE id=?1",
                params![record.id.to_string(), payload(data.target, None)?],
            )?;
        }
        let paused = tx.execute(
            "UPDATE jobs SET status=?1 WHERE status IN ('queued','running')",
            [status],
        )?;
        tx.commit()?;
        Ok(paused)
    }
}

fn rows(conn: &Connection, status: Option<&str>) -> Result<Vec<(JobRecord, Payload)>, JobError> {
    let mut query = conn.prepare(
        "SELECT id,kind,status,progress,payload_json FROM jobs
        WHERE (?1 IS NULL OR status=?1) AND progress BETWEEN 0 AND 1
        AND typeof(id)='text' AND typeof(kind)='text' AND typeof(payload_json)='text'
        ORDER BY rowid",
    )?;
    let mut cursor = query.query([status])?;
    let mut records = Vec::new();
    while let Some(row) = cursor.next()? {
        // Leave unreadable or future job formats in storage without executing them.
        let key = row.get::<_, String>(0)?;
        let Ok(id) = key.parse::<Ulid>() else {
            continue;
        };
        if key != id.to_string() {
            continue;
        }
        let Ok(kind) = serde_json::from_value(serde_json::Value::String(row.get(1)?)) else {
            continue;
        };
        let status = serde_json::from_value(serde_json::Value::String(row.get(2)?))
            .map_err(|_| JobError::Unavailable)?;
        let Some(data) = row
            .get::<_, Option<String>>(4)?
            .and_then(|v| serde_json::from_str(&v).ok())
        else {
            continue;
        };
        records.push((
            JobRecord {
                id,
                kind,
                status,
                progress: row.get(3)?,
            },
            data,
        ));
    }
    Ok(records)
}

#[cfg(test)]
mod tests;
