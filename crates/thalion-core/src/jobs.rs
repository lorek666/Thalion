//! Single-profile Tokio workers with blocking storage owned by a dedicated thread.
mod actor;
mod router;
#[cfg(test)]
mod router_integration_tests;
#[cfg(test)]
mod router_tests;
mod schedule;
#[cfg(test)]
mod tests;
mod ticker;

pub use router::{JobRouter, JobRouterBuilder, JobRouterError};
pub use schedule::{CronError, CronSchedule, MissedRuns};
pub use ticker::{
    DenySideEffects, JobEnqueuer, ScheduleClock, ScheduleClockError, ScheduleNow,
    ScheduleTickEvent, ScheduleTicker, ScheduleTickerConfig, ScheduledSideEffectGate,
    ScheduledTickError, ScheduledTickRunner, SideEffectGateError, TickReport,
};

pub use crate::store::{JobError, JobKind, JobRecord, JobStatus};
use crate::{
    context::compactor::BackgroundTask,
    store::{JobAttempt, JobQueue},
    tool::CancelToken,
};
use async_trait::async_trait;
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    thread::JoinHandle,
};
use tokio::sync::{broadcast, mpsc, oneshot};
use ulid::Ulid;

/// One consistent, safe-to-display view of persisted job state.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSnapshot {
    /// Safe job fields in persistent insertion order.
    pub jobs: Vec<JobRecord>,
    /// Number of currently running jobs.
    pub running_count: usize,
    /// Number of jobs waiting for a worker.
    pub queued_count: usize,
    /// Number of jobs paused for explicit recovery.
    pub paused_count: usize,
}

impl JobSnapshot {
    /// Build counts from the same records returned to the caller.
    pub fn from_records(jobs: Vec<JobRecord>) -> Self {
        let running_count = jobs
            .iter()
            .filter(|job| job.status == JobStatus::Running)
            .count();
        let queued_count = jobs
            .iter()
            .filter(|job| job.status == JobStatus::Queued)
            .count();
        let paused_count = jobs
            .iter()
            .filter(|job| job.status == JobStatus::Paused)
            .count();
        Self {
            jobs,
            running_count,
            queued_count,
            paused_count,
        }
    }
}

type ActiveCancels = Arc<Mutex<HashMap<Ulid, CancelToken>>>;

/// A lifecycle event safe for subscribers; it contains no target or handler error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobEvent {
    /// Stable identifier of the job.
    pub id: Ulid,
    /// Registered category of the job.
    pub kind: JobKind,
    /// Current persisted lifecycle state.
    pub status: JobStatus,
}

/// Fixed outcomes a handler can report when its work finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobRunOutcome {
    /// The work completed successfully.
    Succeeded,
    /// The work failed without exposing an error string to the job store.
    Failed,
    /// The handler observed cancellation and completed its cleanup.
    Cancelled,
}

/// Runs one job at a time per worker and cooperates with cancellation.
///
/// Implementations must observe [`JobExecution::cancel_token`] and finish cleanup
/// before returning. The runner does not forcibly abort handler futures.
#[async_trait]
pub trait JobHandler: Send + Sync + 'static {
    /// Execute the job and report its fixed terminal outcome.
    async fn run(&self, execution: JobExecution) -> JobRunOutcome;
}

/// Read-only source for the safe running-job projection used by compaction.
#[async_trait]
pub trait RunningJobsSource: Send + Sync {
    /// Return identifiers, registered kinds, and formatted progress only.
    async fn running_jobs(&self) -> Result<Vec<BackgroundTask>, JobError>;
}

/// The attempt-specific context supplied to a [`JobHandler`].
#[derive(Clone)]
pub struct JobExecution {
    attempt: Arc<JobAttempt>,
    cancel: CancelToken,
    commands: mpsc::UnboundedSender<actor::Command>,
}
impl JobExecution {
    /// Return the persistent job identifier.
    pub fn id(&self) -> Ulid {
        self.attempt.id
    }
    /// Return the registered job category.
    pub fn kind(&self) -> JobKind {
        self.attempt.kind
    }
    /// Return the host-managed target reference.
    pub fn target(&self) -> Ulid {
        self.attempt.target
    }
    /// Return the unique identifier for this execution attempt.
    pub fn attempt_id(&self) -> Ulid {
        self.attempt.attempt_id()
    }
    /// Return a permission scope unique to this job attempt.
    ///
    /// Use this value as `CallOrigin.session_id` so a retry cannot inherit grants.
    pub fn permission_scope(&self) -> String {
        format!("job:{}:attempt:{}", self.id(), self.attempt_id())
    }
    /// Return a clone of the cooperative cancellation token.
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }
    /// Report progress in the inclusive range from 0 to 1.
    ///
    /// Non-finite, out-of-range, decreasing, and revoked reports are ignored.
    pub fn report_progress(&self, progress: f64) {
        let _ = self
            .commands
            .send(actor::Command::Progress(self.attempt.clone(), progress));
    }
}
/// Owns the per-profile Tokio worker scheduler and its SQLite storage thread.
///
/// Dropping the runner requests a pause but does not wait for active handlers to
/// finish. Call [`shutdown`](Self::shutdown) when the caller must wait for cleanup
/// and release the profile lock before continuing.
pub struct JobRunner {
    commands: mpsc::UnboundedSender<actor::Command>,
    events: broadcast::Sender<JobEvent>,
    active_cancels: ActiveCancels,
    thread: Option<JoinHandle<()>>,
}
impl JobRunner {
    /// Open a runner for one profile using the current Tokio runtime.
    ///
    /// The profile lock is reserved before this method returns. SQLite opens on
    /// the storage actor. Initialization failures surface as [`JobError::Unavailable`]
    /// from asynchronous operations, including [`Self::shutdown`].
    pub fn open_at(home: impl AsRef<Path>, handler: impl JobHandler) -> Result<Self, JobError> {
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| JobError::Unavailable)?;
        let home = home.as_ref().to_path_buf();
        let owner = JobQueue::reserve(&home)?;
        let (commands, rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(64);
        let active_cancels = Arc::new(Mutex::new(HashMap::new()));
        let start = actor::Start {
            home,
            owner,
            runtime,
            handler: Arc::new(handler),
            commands: commands.clone(),
            events: events.clone(),
            active_cancels: active_cancels.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("thalion-job-queue".into())
            .spawn(move || actor::run(start, rx))
            .map_err(|_| JobError::Unavailable)?;
        Ok(Self {
            commands,
            events,
            active_cancels,
            thread: Some(thread),
        })
    }
    /// Subscribe to lifecycle changes produced during this runner's lifetime.
    pub fn subscribe(&self) -> broadcast::Receiver<JobEvent> {
        self.events.subscribe()
    }
    /// Add a queued job with the current UTC time as its creation time.
    pub async fn enqueue(&self, kind: JobKind, target: Ulid) -> Result<Ulid, JobError> {
        self.enqueue_at(kind, target, time::OffsetDateTime::now_utc())
            .await
    }
    /// Add a queued job using an explicitly supplied creation time.
    ///
    /// This is useful when callers need a stable timestamp, such as in tests.
    pub async fn enqueue_at(
        &self,
        kind: JobKind,
        target: Ulid,
        created_at: time::OffsetDateTime,
    ) -> Result<Ulid, JobError> {
        self.query(move |queue| queue.enqueue(kind, target, created_at))
            .await
    }
    /// Return supported jobs in persistent insertion order.
    pub async fn list(&self) -> Result<Vec<JobRecord>, JobError> {
        self.query(|queue| queue.list()).await
    }
    /// Return safe job records and their counts from one storage query.
    pub async fn snapshot(&self) -> Result<JobSnapshot, JobError> {
        self.list().await.map(JobSnapshot::from_records)
    }
    /// Return the running jobs projected for conversation compaction.
    pub async fn running(&self) -> Result<Vec<BackgroundTask>, JobError> {
        self.query(|queue| queue.running()).await
    }
    /// Explicitly resume a paused job.
    pub async fn resume(&self, id: Ulid) -> Result<bool, JobError> {
        self.query(move |queue| queue.resume(id)).await
    }
    /// Cancel a queued, running, or paused job and wait for an active handler to clean up.
    pub async fn cancel(&self, id: Ulid) -> Result<bool, JobError> {
        let active_cancel = self
            .active_cancels
            .lock()
            .ok()
            .and_then(|active| active.get(&id).cloned());
        let (reply, result) = oneshot::channel();
        self.commands
            .send(actor::Command::Cancel(id, reply))
            .map_err(|_| JobError::Unavailable)?;
        if let Some(cancel) = active_cancel {
            cancel.cancel();
        }
        result.await.map_err(|_| JobError::Unavailable)?
    }
    #[cfg(test)]
    pub(crate) async fn synchronize_actor(&self) -> Result<(), JobError> {
        self.request(actor::Command::Barrier).await
    }
    /// Cancel all queued and running jobs, wait for active cleanup, then continue scheduling.
    pub async fn stop_all(&self) -> Result<(), JobError> {
        self.request(|reply| actor::Command::Stop(false, Some(reply)))
            .await
    }
    /// Pause remaining work, wait for cleanup, and join the storage actor.
    ///
    /// Joining releases the profile lock so another runner can open the profile.
    pub async fn shutdown(&mut self) -> Result<(), JobError> {
        if self.thread.is_none() {
            return Ok(());
        }
        let result = self
            .request(|reply| actor::Command::Stop(true, Some(reply)))
            .await;
        if let Some(thread) = self.thread.take() {
            tokio::task::spawn_blocking(move || thread.join())
                .await
                .map_err(|_| JobError::Unavailable)?
                .map_err(|_| JobError::Unavailable)?;
        }
        result
    }
    async fn query<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut JobQueue) -> Result<T, JobError> + Send + 'static,
    ) -> Result<T, JobError> {
        self.request(|reply| {
            actor::Command::Query(Box::new(move |queue| {
                let _ = reply.send(op(queue));
            }))
        })
        .await
    }
    async fn request<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<Result<T, JobError>>) -> actor::Command,
    ) -> Result<T, JobError> {
        let (reply, result) = oneshot::channel();
        self.commands
            .send(make(reply))
            .map_err(|_| JobError::Unavailable)?;
        result.await.map_err(|_| JobError::Unavailable)?
    }
}

#[async_trait]
impl RunningJobsSource for JobRunner {
    async fn running_jobs(&self) -> Result<Vec<BackgroundTask>, JobError> {
        self.running().await
    }
}
impl Drop for JobRunner {
    fn drop(&mut self) {
        if self.thread.is_some() {
            let _ = self.commands.send(actor::Command::Stop(true, None));
        }
    }
}
