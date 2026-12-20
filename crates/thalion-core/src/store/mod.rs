//! Durable SQLite storage: schema migrations, sessions, tasks and events.
//!
//! [`Store`] is synchronous. Use it on a blocking thread, or use
//! [`AsyncStore`], which runs every operation on tokio's blocking pool.

mod busy;
mod capabilities;
mod checkpoints;
mod dashboard;
mod events;
mod explicit_memory;
mod jobs;
mod language_preferences;
mod lock;
mod mcp_credentials;
mod mcp_directory;
mod mcp_private;
mod messages;
mod migrate;
mod model_selection;
mod resume;
mod scheduled_jobs;
mod tool_calls;
mod trace;
mod usage;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::fs;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::event::Event;

pub use capabilities::{CapabilityCheckLock, CapabilityPersistence, SelfCheckRecord};
pub use checkpoints::CheckpointRecord;
pub use dashboard::{
    CacheShare, MeasuredTokens, UsageAxis, UsageGroup, UsageGroupKey, UsagePage, read_usage_page,
};
pub use events::{event_json_line, events_to_jsonl, redact_args};
pub use explicit_memory::{
    ExplicitMemory, MemoryEntry, MemoryError, MemoryIntent, MemoryScope, memory_intent,
    sensitive_memory,
};
pub(crate) use jobs::JobQueueLock;
pub use jobs::{JobAttempt, JobError, JobKind, JobOutcome, JobQueue, JobRecord, JobStatus};
pub use language_preferences::{LanguagePreferences, SavedLanguage, UiLanguage};
use lock::FileLockGuard;
pub use mcp_credentials::{
    McpCredentialError, McpCredentialStore, McpSecretToken, keyring_service_name,
    validate_mcp_account,
};
pub use mcp_directory::{PublicMcpDirectoryCache, PublicMcpDirectoryError};
pub use mcp_private::{McpPrivateDirectoryCache, PrivateMcpDirectoryError, mcp_account_partition};
pub use messages::{AppendedMessage, NewMessage, StoredMessage};
pub use model_selection::{ModelSelectionIndex, ModelSelectionRef, SavedModelRef};
pub use resume::{ResumeReport, UNKNOWN_TOOL_RESULT_CONTENT};
pub use scheduled_jobs::{
    MAX_SCHEDULED_JOBS, MissedSchedule, MissedSummary, NewScheduledJob, ScheduledJob,
    ScheduledJobError, ScheduledJobStore,
};
pub use tool_calls::ToolCallRecord;
pub use trace::StoredSpan;
pub use usage::{UsageFilter, UsageRecord};

/// The database file below `THALION_HOME` (or `~/.thalion`).
pub const DATABASE_FILE: &str = "thalion.db";
const DATABASE_OPEN_LOCK: &str = "thalion.db.open.lock";
const HISTORY_LOCK: &str = "thalion.db.history.lock";

/// Errors from opening or using the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("event serialization failed: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("timestamp formatting failed: {0}")]
    Timestamp(#[from] time::error::Format),
    #[error("schema version {found} is newer than supported {supported}")]
    FutureSchema { found: u32, supported: u32 },
    #[error("schema downgrade from {current} to {requested} is not supported")]
    SchemaDowngrade { requested: u32, current: u32 },
    #[error("sqlite did not enable WAL mode (got `{0}`)")]
    WalUnavailable(String),
    #[error("session `{0}` does not exist")]
    SessionNotFound(String),
    #[error("task `{0}` does not exist")]
    TaskNotFound(String),
    #[error("task has an invalid status `{0}`")]
    InvalidTaskStatus(String),
    #[error("task step count {0} is out of range")]
    InvalidTaskSteps(i64),
    #[error("the session sequence number overflowed")]
    SequenceOverflow,
    #[error("message `{0}` has an invalid role `{1}`")]
    InvalidMessageRole(String, String),
    #[error("the event does not match the stored message role")]
    MessageEventMismatch,
    #[error("message `{id}` stores role `{stored}` but its content declares `{content}`")]
    MessageRoleMismatch {
        id: String,
        stored: String,
        content: String,
    },
    #[error("event session `{actual}` does not match `{expected}`")]
    EventSessionMismatch { expected: String, actual: String },
    #[error("tool call `{0}` appears more than once")]
    DuplicateToolCall(String),
    #[error("tool call `{0}` is not present in any assistant message")]
    ToolCallWithoutMessage(String),
    #[error("tool call `{0}` has no task ID")]
    ToolCallTaskMissing(String),
    #[error("tool call `{0}` has conflicting task IDs")]
    ToolCallTaskMismatch(String),
    #[error("tool call `{0}` message and event tool names disagree")]
    ToolNameMismatch(String),
    #[error("tool call `{0}` has no recorded artifact")]
    ArtifactMissing(String),
    #[error("tool result references unknown tool call `{0}`")]
    OrphanToolResult(String),
    #[error("tool call `{0}` has more than one result")]
    DuplicateToolResult(String),
    #[error("tool result for `{0}` appears before its call")]
    ToolResultBeforeCall(String),
    #[error("tool call `{0}` projection changed after it was stored")]
    ToolCallChanged(String),
    #[error("the capability override file is invalid")]
    InvalidCapabilityOverrides,
    #[error("the telemetry batch does not match its task, usage events, or span parents")]
    InvalidTelemetryBatch,
    #[error("a usage count exceeds SQLite integer range")]
    UsageCountOutOfRange,
    #[error("the usage cursor does not match the requested grouping")]
    InvalidUsageCursor,
    #[error("a consistent read-only usage snapshot is unavailable")]
    UsageSnapshotUnavailable,
    #[error("the blocking store worker stopped")]
    WorkerStopped,
}

/// `THALION_HOME`, or `~/.thalion` when it is not set.
pub fn thalion_home() -> PathBuf {
    resolve_home(std::env::var_os("THALION_HOME"))
}

fn resolve_home(thalion_home: Option<OsString>) -> PathBuf {
    if let Some(home) = thalion_home {
        return PathBuf::from(home);
    }
    std::env::home_dir()
        .map(|home| home.join(".thalion"))
        .unwrap_or_else(|| PathBuf::from(".thalion"))
}

/// One row of `sessions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: String,
    pub title: Option<String>,
    pub workspace: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// The six `tasks.status` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Running,
    Completed,
    LimitReached,
    Cancelled,
    Truncated,
    Error,
}

impl TaskStatus {
    /// The value stored in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::LimitReached => "limit_reached",
            Self::Cancelled => "cancelled",
            Self::Truncated => "truncated",
            Self::Error => "error",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "running" => Some(Self::Running),
            "completed" => Some(Self::Completed),
            "limit_reached" => Some(Self::LimitReached),
            "cancelled" => Some(Self::Cancelled),
            "truncated" => Some(Self::Truncated),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// One row of `tasks`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRecord {
    pub id: String,
    pub session_id: String,
    pub user_message_id: String,
    pub status: TaskStatus,
    pub outcome_detail: Option<String>,
    pub steps: u32,
    pub started_at: String,
    pub finished_at: Option<String>,
}

/// One open SQLite database.
pub struct Store {
    pub(crate) conn: ProfileConnection,
    path: PathBuf,
    active_lock: FileLockGuard,
    history_lock_path: PathBuf,
}

impl Store {
    /// Open `THALION_HOME` (or `~/.thalion`) and finish any interrupted task.
    pub fn open() -> Result<Self, StoreError> {
        Self::open_at(thalion_home())
    }

    /// Open `home/thalion.db`. The first live connection recovers interrupted tasks.
    pub fn open_at(home: impl AsRef<Path>) -> Result<Self, StoreError> {
        let home = home.as_ref();
        // Serialize opens, including the transition to a shared lifetime lock.
        // Both locks are released by the OS even when the process is killed.
        let opening = lock_database_open(home)?;
        let mut active = FileLockGuard::new(open_lock_file(&home.join("thalion.db.active.lock"))?);
        let first_connection = match active.try_lock() {
            Ok(()) => true,
            Err(fs::TryLockError::WouldBlock) => false,
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        };
        let (conn, path) = open_and_migrate(home)?;
        let mut store = Self {
            conn: ProfileConnection { conn, gate: None },
            path,
            active_lock: active,
            history_lock_path: std::path::absolute(home.join(HISTORY_LOCK))?,
        };
        if first_connection {
            store.recover_running_tasks(OffsetDateTime::now_utc())?;
            store.active_lock.unlock()?;
        }
        store.active_lock.lock_shared()?;
        store.conn.coordinate_close(opening)?;
        Ok(store)
    }

    /// The database file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn history_writer(&self) -> Result<FileLockGuard, StoreError> {
        let mut permit = FileLockGuard::new(open_lock_file(&self.history_lock_path)?);
        permit.lock()?;
        Ok(permit)
    }

    /// Insert or update a session.
    pub fn upsert_session(&self, session: &SessionRecord) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO sessions (id, title, workspace, provider, model, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
               title = excluded.title,
               workspace = excluded.workspace,
               provider = excluded.provider,
               model = excluded.model,
               updated_at = excluded.updated_at",
            params![
                session.id,
                session.title,
                session.workspace,
                session.provider,
                session.model,
                session.created_at,
                session.updated_at,
            ],
        )?;
        Ok(())
    }

    /// Read one session.
    pub fn session(&self, id: &str) -> Result<Option<SessionRecord>, StoreError> {
        self.conn
            .query_row(
                "SELECT id, title, workspace, provider, model, created_at, updated_at
                 FROM sessions WHERE id = ?1",
                params![id],
                session_from_row,
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// Read every session, oldest first.
    pub fn list_sessions(&self) -> Result<Vec<SessionRecord>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT id, title, workspace, provider, model, created_at, updated_at
             FROM sessions ORDER BY created_at, id",
        )?;
        let rows = statement.query_map([], session_from_row)?;
        let mut sessions = Vec::new();
        for row in rows {
            sessions.push(row?);
        }
        Ok(sessions)
    }

    /// Insert a task. The caller supplies the stable task and message IDs.
    pub fn insert_task(&self, task: &TaskRecord) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO tasks
             (id, session_id, user_message_id, status, outcome_detail, steps, started_at, finished_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                task.id,
                task.session_id,
                task.user_message_id,
                task.status.as_str(),
                task.outcome_detail,
                i64::from(task.steps),
                task.started_at,
                task.finished_at,
            ],
        )?;
        Ok(())
    }

    /// Read one task.
    pub fn task(&self, id: &str) -> Result<Option<TaskRecord>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT id, session_id, user_message_id, status, outcome_detail,
                        steps, started_at, finished_at
                 FROM tasks WHERE id = ?1",
                params![id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, Option<String>>(7)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            id,
            session_id,
            user_message_id,
            status,
            outcome_detail,
            steps,
            started_at,
            finished_at,
        )) = row
        else {
            return Ok(None);
        };
        let status = TaskStatus::parse(&status)
            .ok_or_else(|| StoreError::InvalidTaskStatus(status.clone()))?;
        let steps = u32::try_from(steps).map_err(|_| StoreError::InvalidTaskSteps(steps))?;
        Ok(Some(TaskRecord {
            id,
            session_id,
            user_message_id,
            status,
            outcome_detail,
            steps,
            started_at,
            finished_at,
        }))
    }

    /// Finish a task and record its outcome.
    pub fn finish_task(
        &self,
        id: &str,
        status: TaskStatus,
        outcome_detail: Option<&str>,
        steps: u32,
        finished_at: &str,
    ) -> Result<(), StoreError> {
        let changed = self.conn.execute(
            "UPDATE tasks SET status = ?2, outcome_detail = ?3, steps = ?4, finished_at = ?5
             WHERE id = ?1",
            params![
                id,
                status.as_str(),
                outcome_detail,
                i64::from(steps),
                finished_at
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::TaskNotFound(id.to_owned()));
        }
        Ok(())
    }

    /// D6: a task still marked `running` was interrupted by a crash.
    pub fn recover_running_tasks(&self, now: OffsetDateTime) -> Result<usize, StoreError> {
        let finished_at = now.format(&Rfc3339)?;
        let changed = self.conn.execute(
            "UPDATE tasks
             SET status = 'error', outcome_detail = 'interrupted_by_crash', finished_at = ?1
             WHERE status = 'running'",
            params![finished_at],
        )?;
        Ok(changed)
    }
}

fn session_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRecord> {
    Ok(SessionRecord {
        id: row.get(0)?,
        title: row.get(1)?,
        workspace: row.get(2)?,
        provider: row.get(3)?,
        model: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

fn lock_database_open(home: &Path) -> Result<FileLockGuard, StoreError> {
    fs::create_dir_all(home)?;
    let mut lock = FileLockGuard::new(open_lock_file(&home.join(DATABASE_OPEN_LOCK))?);
    lock.lock()?;
    Ok(lock)
}

pub(crate) struct ProfileConnection {
    // Fields drop in declaration order: close SQLite before unlocking its gate.
    conn: Connection,
    gate: Option<FileLockGuard>,
}

impl ProfileConnection {
    fn open(home: &Path) -> Result<Self, StoreError> {
        Self::open_with_timeout(home, Duration::from_secs(5))
    }

    fn open_with_timeout(home: &Path, busy_timeout: Duration) -> Result<Self, StoreError> {
        let opening = lock_database_open(home)?;
        let (conn, _) = open_and_migrate_with_timeout(home, busy_timeout)?;
        let mut profile = Self { conn, gate: None };
        profile.coordinate_close(opening)?;
        Ok(profile)
    }

    fn coordinate_close(&mut self, mut opening: FileLockGuard) -> Result<(), StoreError> {
        opening.unlock()?;
        self.gate = Some(opening);
        Ok(())
    }

    fn lock_for_close(&mut self) {
        if let Some(gate) = &mut self.gate
            && let Err(error) = gate.lock()
        {
            tracing::warn!(kind = ?error.kind(), "profile close lock unavailable");
        }
    }
}

impl Deref for ProfileConnection {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        &self.conn
    }
}

impl DerefMut for ProfileConnection {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.conn
    }
}

impl Drop for ProfileConnection {
    fn drop(&mut self) {
        self.lock_for_close();
    }
}

fn open_and_migrate(home: &Path) -> Result<(Connection, PathBuf), StoreError> {
    open_and_migrate_with_timeout(home, Duration::from_secs(5))
}

fn open_and_migrate_with_timeout(
    home: &Path,
    busy_timeout: Duration,
) -> Result<(Connection, PathBuf), StoreError> {
    let path = home.join(DATABASE_FILE);
    let mut conn = Connection::open(&path)?;
    configure(&mut conn, busy_timeout)?;
    migrate::migrate(&mut conn)?;
    Ok((conn, path))
}

fn open_lock_file(path: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn configure(conn: &mut Connection, busy_timeout: Duration) -> Result<(), StoreError> {
    busy::install(conn, busy_timeout)?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StoreError::WalUnavailable(mode));
    }
    Ok(())
}

/// An async facade that runs [`Store`] work on tokio's blocking pool.
#[derive(Clone)]
pub struct AsyncStore {
    inner: Arc<Mutex<Store>>,
}

impl AsyncStore {
    /// Open the default database on the blocking pool.
    pub async fn open() -> Result<Self, StoreError> {
        Self::open_at(thalion_home()).await
    }

    /// Open `home/thalion.db` on the blocking pool.
    pub async fn open_at(home: PathBuf) -> Result<Self, StoreError> {
        let store = tokio::task::spawn_blocking(move || Store::open_at(home))
            .await
            .map_err(|_| StoreError::WorkerStopped)??;
        Ok(Self {
            inner: Arc::new(Mutex::new(store)),
        })
    }

    async fn run<T, F>(&self, operation: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store) -> Result<T, StoreError> + Send + 'static,
    {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let mut store = inner.lock().unwrap_or_else(PoisonError::into_inner);
            operation(&mut store)
        })
        .await
        .map_err(|_| StoreError::WorkerStopped)?
    }

    /// Store a completed task's usage events and spans in one blocking-pool transaction.
    pub async fn append_task_telemetry(
        &self,
        session_id: String,
        task_id: String,
        workspace: PathBuf,
        telemetry: crate::telemetry::TaskTelemetry,
    ) -> Result<(), StoreError> {
        self.run(move |store| {
            store.append_task_telemetry(&session_id, &task_id, &workspace, telemetry)
        })
        .await
    }

    /// Append one durable event; `assistant_delta` is not stored.
    pub async fn append_event(&self, event: Event) -> Result<Option<Event>, StoreError> {
        self.run(move |store| store.append_event(event)).await
    }

    /// Append durable events in one blocking-pool transaction.
    pub async fn append_events(&self, events: Vec<Event>) -> Result<Vec<Event>, StoreError> {
        self.run(move |store| store.append_events(events)).await
    }

    /// Read a session's events in sequence order.
    pub async fn events(&self, session_id: String) -> Result<Vec<Event>, StoreError> {
        self.run(move |store| store.events(&session_id)).await
    }

    /// Read a session's stored JSONL, one event per line.
    pub async fn events_jsonl(&self, session_id: String) -> Result<String, StoreError> {
        self.run(move |store| store.events_jsonl(&session_id)).await
    }

    /// Append one conversation message on the blocking pool.
    pub async fn append_message(
        &self,
        session_id: String,
        message: messages::NewMessage,
    ) -> Result<messages::AppendedMessage, StoreError> {
        self.run(move |store| store.append_message(&session_id, message))
            .await
    }

    /// Append conversation messages in one transaction on the blocking pool.
    pub async fn append_messages(
        &self,
        session_id: String,
        messages: Vec<messages::NewMessage>,
    ) -> Result<Vec<messages::AppendedMessage>, StoreError> {
        self.run(move |store| store.append_messages(&session_id, messages))
            .await
    }

    /// Read a session's history on the blocking pool.
    pub async fn session_messages(
        &self,
        session_id: String,
    ) -> Result<Vec<messages::StoredMessage>, StoreError> {
        self.run(move |store| store.session_messages(&session_id))
            .await
    }

    /// Read one message on the blocking pool.
    pub async fn message(&self, id: String) -> Result<Option<messages::StoredMessage>, StoreError> {
        self.run(move |store| store.message(&id)).await
    }

    /// Write terminal tool-call projections on the blocking pool.
    pub async fn sync_tool_calls(
        &self,
        session_id: String,
    ) -> Result<Vec<tool_calls::ToolCallRecord>, StoreError> {
        self.run(move |store| store.sync_tool_calls(&session_id))
            .await
    }

    /// Read a session's tool calls on the blocking pool.
    pub async fn session_tool_calls(
        &self,
        session_id: String,
    ) -> Result<Vec<tool_calls::ToolCallRecord>, StoreError> {
        self.run(move |store| store.session_tool_calls(&session_id))
            .await
    }

    /// Read a tool call by its original provider ID within a session.
    pub async fn tool_call(
        &self,
        session_id: String,
        id: String,
    ) -> Result<Option<tool_calls::ToolCallRecord>, StoreError> {
        self.run(move |store| store.tool_call(&session_id, &id))
            .await
    }

    /// Resume a session and repair dangling tool calls on the blocking pool.
    pub async fn resume_session(
        &self,
        session_id: String,
        now: OffsetDateTime,
    ) -> Result<resume::ResumeReport, StoreError> {
        self.run(move |store| store.resume_session(&session_id, now))
            .await
    }
}
