//! Single-profile Tokio workers with blocking storage owned by a dedicated thread.
mod actor;
#[cfg(test)]
mod tests;

pub use crate::store::{JobError, JobKind, JobRecord, JobStatus};
use crate::{
    context::compactor::BackgroundTask,
    store::{JobAttempt, JobQueue},
    tool::CancelToken,
};
use async_trait::async_trait;
use std::{path::Path, sync::Arc, thread::JoinHandle};
use tokio::sync::{broadcast, mpsc, oneshot};
use ulid::Ulid;

/// Safe lifecycle projection; contains neither targets nor handler errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobEvent {
    pub id: Ulid,
    pub kind: JobKind,
    pub status: JobStatus,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobRunOutcome {
    Succeeded,
    Failed,
    Cancelled,
}
/// Handlers must observe cancellation and finish their cleanup before returning.
#[async_trait]
pub trait JobHandler: Send + Sync + 'static {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome;
}
#[derive(Clone)]
pub struct JobExecution {
    attempt: Arc<JobAttempt>,
    cancel: CancelToken,
    commands: mpsc::UnboundedSender<actor::Command>,
}
impl JobExecution {
    pub fn id(&self) -> Ulid {
        self.attempt.id
    }
    pub fn kind(&self) -> JobKind {
        self.attempt.kind
    }
    pub fn target(&self) -> Ulid {
        self.attempt.target
    }
    pub fn attempt_id(&self) -> Ulid {
        self.attempt.attempt_id()
    }
    /// Use as CallOrigin.session_id so a retry cannot inherit session grants.
    pub fn permission_scope(&self) -> String {
        format!("job:{}:attempt:{}", self.id(), self.attempt_id())
    }
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }
    /// Non-finite, out-of-range, decreasing and revoked reports are ignored.
    pub fn report_progress(&self, progress: f64) {
        let _ = self
            .commands
            .send(actor::Command::Progress(self.attempt.clone(), progress));
    }
}
pub struct JobRunner {
    commands: mpsc::UnboundedSender<actor::Command>,
    events: broadcast::Sender<JobEvent>,
    thread: Option<JoinHandle<()>>,
}
impl JobRunner {
    /// Reserve the lock synchronously. SQLite opens on the actor; initialization
    /// failures surface as Unavailable from async operations, including shutdown.
    pub fn open_at(home: impl AsRef<Path>, handler: impl JobHandler) -> Result<Self, JobError> {
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| JobError::Unavailable)?;
        let home = home.as_ref().to_path_buf();
        let owner = JobQueue::reserve(&home)?;
        let (commands, rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(64);
        let start = actor::Start {
            home,
            owner,
            runtime,
            handler: Arc::new(handler),
            commands: commands.clone(),
            events: events.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("thalion-job-queue".into())
            .spawn(move || actor::run(start, rx))
            .map_err(|_| JobError::Unavailable)?;
        Ok(Self {
            commands,
            events,
            thread: Some(thread),
        })
    }
    pub fn subscribe(&self) -> broadcast::Receiver<JobEvent> {
        self.events.subscribe()
    }
    pub async fn enqueue(&self, kind: JobKind, target: Ulid) -> Result<Ulid, JobError> {
        self.query(move |queue| queue.enqueue(kind, target, time::OffsetDateTime::now_utc()))
            .await
    }
    pub async fn list(&self) -> Result<Vec<JobRecord>, JobError> {
        self.query(|queue| queue.list()).await
    }
    pub async fn running(&self) -> Result<Vec<BackgroundTask>, JobError> {
        self.query(|queue| queue.running()).await
    }
    pub async fn resume(&self, id: Ulid) -> Result<bool, JobError> {
        self.query(move |queue| queue.resume(id)).await
    }
    pub async fn cancel(&self, id: Ulid) -> Result<bool, JobError> {
        self.request(|reply| actor::Command::Cancel(id, reply))
            .await
    }
    pub async fn stop_all(&self) -> Result<(), JobError> {
        self.request(|reply| actor::Command::Stop(false, Some(reply)))
            .await
    }
    /// Pause, wait for cleanup and join before releasing this profile to a new runner.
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
impl Drop for JobRunner {
    fn drop(&mut self) {
        if self.thread.is_some() {
            let _ = self.commands.send(actor::Command::Stop(true, None));
        }
    }
}
