use std::{path::PathBuf, sync::Arc};

use crate::model_commands::{ModelHost, chat::Document};
use async_trait::async_trait;
use serde::Serialize;
use tauri::State;
use thalion_core::{
    jobs::{JobError, JobExecution, JobHandler, JobKind, JobRecord, JobRunOutcome, JobRunner},
    store::JobStatus,
};
use thalion_tools::CheckpointGcJob;
use tokio::sync::{Mutex, MutexGuard};

type JobsResult<T> = Result<T, &'static str>;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundJobsView {
    pub jobs: Vec<JobRecord>,
    pub running_count: usize,
    pub queued_count: usize,
    pub paused_count: usize,
}

impl BackgroundJobsView {
    fn from_records(jobs: Vec<JobRecord>) -> Self {
        let count = |status| jobs.iter().filter(|job| job.status == status).count();
        Self {
            running_count: count(JobStatus::Running),
            queued_count: count(JobStatus::Queued),
            paused_count: count(JobStatus::Paused),
            jobs,
        }
    }
}

#[derive(Clone)]
pub(crate) struct JobsHost {
    home: PathBuf,
    handler: Arc<dyn JobHandler>,
    runner: Arc<Mutex<Option<JobRunner>>>,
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
        let Some(store) = tokio::task::spawn_blocking({
            let document = self.0.clone();
            move || document.checkpoint_gc_store()
        })
        .await
        .ok()
        .flatten() else {
            return JobRunOutcome::Failed;
        };
        CheckpointGcJob::new(store, Vec::<String>::new)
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
            runner: Arc::new(Mutex::new(None)),
        }
    }

    async fn runner(&self) -> JobsResult<MutexGuard<'_, Option<JobRunner>>> {
        if !self.home.is_absolute() {
            return Err("unavailable");
        }
        let mut slot = self.runner.lock().await;
        if slot.is_none() {
            *slot = Some(
                JobRunner::open_at(&self.home, SharedHandler(self.handler.clone()))
                    .map_err(|_| "unavailable")?,
            );
        }
        Ok(slot)
    }

    pub(crate) async fn read(&self) -> JobsResult<BackgroundJobsView> {
        let records = self
            .runner()
            .await?
            .as_ref()
            .ok_or("unavailable")?
            .list()
            .await
            .map_err(job_error)?;
        Ok(BackgroundJobsView::from_records(records))
    }

    pub(crate) async fn resume(&self, id: &str) -> JobsResult<bool> {
        let id = id.parse().map_err(|_| "invalid_id")?;
        self.runner()
            .await?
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
            .as_ref()
            .ok_or("unavailable")?
            .cancel(id)
            .await
            .map_err(job_error)
    }

    pub(crate) async fn stop_all(&self) -> JobsResult<()> {
        self.runner()
            .await?
            .as_ref()
            .ok_or("unavailable")?
            .stop_all()
            .await
            .map_err(job_error)
    }

    pub(crate) async fn shutdown(&self) -> JobsResult<()> {
        let mut slot = self.runner.lock().await;
        if let Some(runner) = slot.as_mut() {
            runner.shutdown().await.map_err(job_error)?;
        }
        *slot = None;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn with_handler(home: PathBuf, handler: Arc<dyn JobHandler>) -> Self {
        Self::create(home, handler)
    }

    #[cfg(test)]
    pub(crate) async fn enqueue_for_test(&self, kind: JobKind, target: &str) -> JobsResult<String> {
        let target = target.parse().map_err(|_| "invalid_id")?;
        let mut slot = self.runner().await?;
        slot.as_mut()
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
