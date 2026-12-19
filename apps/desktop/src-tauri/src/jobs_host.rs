use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::model_commands::{ModelHost, chat::Document};
use async_trait::async_trait;
use serde::Serialize;
use tauri::State;
use thalion_core::jobs::{
    JobError, JobExecution, JobHandler, JobKind, JobRunOutcome, JobRunner, JobSnapshot,
};
use thalion_tools::CheckpointGcJob;
use tokio::sync::{Mutex, MutexGuard};

type JobsResult<T> = Result<T, &'static str>;

pub(crate) type BackgroundJobsView = JobSnapshot;

#[derive(Default)]
struct JobsHostState {
    runner: Option<JobRunner>,
}

#[derive(Clone)]
pub(crate) struct JobsHost {
    home: PathBuf,
    handler: Arc<dyn JobHandler>,
    state: Arc<Mutex<JobsHostState>>,
    closed: Arc<AtomicBool>,
    shutdown_lock: Arc<Mutex<()>>,
}

struct SharedHandler(Arc<dyn JobHandler>);

#[async_trait]
impl JobHandler for SharedHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        self.0.run(execution).await
    }
}

struct CheckpointHandler(Arc<Document>);

#[async_trait]
impl JobHandler for CheckpointHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        if execution.kind() != JobKind::CheckpointGc {
            return JobRunOutcome::Failed;
        }
        let Some((store, conversation)) = tokio::task::spawn_blocking({
            let document = self.0.clone();
            move || document.checkpoint_gc_source()
        })
        .await
        .ok()
        .flatten() else {
            return JobRunOutcome::Failed;
        };
        CheckpointGcJob::new(store, move || conversation.checkpoint_gc_protected_tasks())
            .run(execution)
            .await
    }
}

impl JobsHost {
    pub(crate) fn new(home: PathBuf, document: Arc<Document>) -> Self {
        Self::create(home, Arc::new(CheckpointHandler(document)))
    }

    fn create(home: PathBuf, handler: Arc<dyn JobHandler>) -> Self {
        Self {
            home,
            handler,
            state: Arc::new(Mutex::new(JobsHostState::default())),
            closed: Arc::new(AtomicBool::new(false)),
            shutdown_lock: Arc::new(Mutex::new(())),
        }
    }

    async fn runner(&self) -> JobsResult<MutexGuard<'_, JobsHostState>> {
        if !self.home.is_absolute() || self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        let mut state = self.state.lock().await;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        if state.runner.is_none() {
            state.runner = Some(
                JobRunner::open_at(&self.home, SharedHandler(self.handler.clone()))
                    .map_err(|_| "unavailable")?,
            );
        }
        Ok(state)
    }

    pub(crate) async fn read(&self) -> JobsResult<BackgroundJobsView> {
        self.runner()
            .await?
            .runner
            .as_ref()
            .ok_or("unavailable")?
            .snapshot()
            .await
            .map_err(job_error)
    }

    pub(crate) async fn resume(&self, id: &str) -> JobsResult<bool> {
        let id = id.parse().map_err(|_| "invalid_id")?;
        self.runner()
            .await?
            .runner
            .as_ref()
            .ok_or("unavailable")?
            .resume(id)
            .await
            .map_err(job_error)
    }

    pub(crate) async fn cancel(&self, id: &str) -> JobsResult<bool> {
        let id = id.parse().map_err(|_| "invalid_id")?;
        self.runner()
            .await?
            .runner
            .as_ref()
            .ok_or("unavailable")?
            .cancel(id)
            .await
            .map_err(job_error)
    }

    pub(crate) async fn stop_all(&self) -> JobsResult<()> {
        if !self.home.is_absolute() || self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        let state = self.state.lock().await;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        let Some(runner) = state.runner.as_ref() else {
            return Ok(());
        };
        runner.stop_all().await.map_err(job_error)
    }

    pub(crate) async fn shutdown(&self) -> JobsResult<()> {
        self.closed.store(true, Ordering::Release);
        let _shutdown = self.shutdown_lock.lock().await;
        let runner = self.state.lock().await.runner.take();
        if let Some(mut runner) = runner {
            runner.shutdown().await.map_err(job_error)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn with_handler(home: PathBuf, handler: Arc<dyn JobHandler>) -> Self {
        Self::create(home, handler)
    }

    #[cfg(test)]
    pub(crate) async fn enqueue_for_test(&self, kind: JobKind, target: &str) -> JobsResult<String> {
        let target = target.parse().map_err(|_| "invalid_id")?;
        let mut state = self.runner().await?;
        state
            .runner
            .as_mut()
            .ok_or("unavailable")?
            .enqueue(kind, target)
            .await
            .map(|id| id.to_string())
            .map_err(job_error)
    }
}

fn job_error(_: JobError) -> &'static str {
    "unavailable"
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EmergencyStopReceipt {
    pub foreground_stopped: bool,
}

#[tauri::command]
pub(crate) async fn read_background_jobs(
    jobs: State<'_, JobsHost>,
) -> JobsResult<BackgroundJobsView> {
    jobs.read().await
}

#[tauri::command]
pub(crate) async fn resume_background_job(
    jobs: State<'_, JobsHost>,
    id: String,
) -> JobsResult<bool> {
    jobs.resume(&id).await
}

#[tauri::command]
pub(crate) async fn cancel_background_job(
    jobs: State<'_, JobsHost>,
    id: String,
) -> JobsResult<bool> {
    jobs.cancel(&id).await
}

#[tauri::command]
pub(crate) async fn emergency_stop_jobs(
    jobs: State<'_, JobsHost>,
    model: State<'_, ModelHost>,
) -> JobsResult<EmergencyStopReceipt> {
    let foreground_stopped = model.stop_active_task();
    jobs.stop_all().await?;
    Ok(EmergencyStopReceipt { foreground_stopped })
}
