use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::model_commands::{ModelHost, chat::Document};
use async_trait::async_trait;
use serde::Serialize;
use tauri::State;
use thalion_core::jobs::{
    JobError, JobExecution, JobHandler, JobKind, JobRouter, JobRunOutcome, JobRunner, JobSnapshot,
};
use thalion_core::memory_extract::{MemoryExtractInput, MemoryExtractJob};
use thalion_core::tool::CancelToken;
use thalion_tools::CheckpointGcJob;
use tokio::sync::{Mutex, MutexGuard};

type JobsResult<T> = Result<T, &'static str>;
const MAX_STAGED_MEMORY_EXTRACTS: usize = 128;

pub(crate) type BackgroundJobsView = JobSnapshot;

#[derive(Default)]
struct JobsHostState {
    runner: Option<JobRunner>,
}

#[derive(Clone)]
pub(crate) struct JobsHost {
    home: PathBuf,
    handler: Option<Arc<dyn JobHandler>>,
    memory_extract: Arc<MemoryExtractDispatch>,
    cancel_memory_on_shutdown: bool,
    state: Arc<Mutex<JobsHostState>>,
    closed: Arc<AtomicBool>,
    shutdown_lock: Arc<Mutex<()>>,
}

struct SharedHandler(Arc<dyn JobHandler>);

#[derive(Default)]
struct MemoryExtractDispatch {
    state: StdMutex<MemoryExtractDispatchState>,
}

#[derive(Default)]
struct MemoryExtractDispatchState {
    staged: HashMap<String, MemoryExtractJob>,
    jobs: HashMap<String, MemoryJobBinding>,
}

struct MemoryJobBinding {
    target: String,
    bound: bool,
    finished: bool,
}

impl MemoryExtractDispatch {
    fn stage(&self, target: String, job: MemoryExtractJob) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if state.staged.contains_key(&target) || state.staged.len() >= MAX_STAGED_MEMORY_EXTRACTS {
            return false;
        }
        state.staged.insert(target, job);
        true
    }

    fn bind_job(&self, id: String, target: String) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(binding) = state.jobs.get_mut(&id) {
                if binding.finished {
                    state.jobs.remove(&id);
                } else {
                    binding.bound = true;
                }
            } else if state.staged.contains_key(&target) {
                state.jobs.insert(
                    id,
                    MemoryJobBinding {
                        target,
                        bound: true,
                        finished: false,
                    },
                );
            }
        }
    }

    fn begin(&self, id: String, target: String) -> Option<MemoryExtractJob> {
        let mut state = self.state.lock().ok()?;
        let job = state.staged.remove(&target)?;
        state.jobs.entry(id).or_insert(MemoryJobBinding {
            target,
            bound: false,
            finished: false,
        });
        Some(job)
    }

    fn finish(&self, id: &str) {
        if let Ok(mut state) = self.state.lock() {
            let finished_before_bind = state.jobs.get_mut(id).is_some_and(|binding| {
                if binding.bound {
                    false
                } else {
                    binding.finished = true;
                    true
                }
            });
            if !finished_before_bind {
                state.jobs.remove(id);
            }
        }
    }

    fn discard_job(&self, id: &str) {
        let target = self
            .state
            .lock()
            .ok()
            .and_then(|mut state| state.jobs.remove(id))
            .map(|binding| binding.target);
        if let Some(target) = target {
            self.discard_target(&target);
        }
    }

    fn discard_target(&self, target: &str) {
        let job = self.state.lock().ok().and_then(|mut state| {
            state
                .jobs
                .retain(|_, binding| binding.target.as_str() != target);
            state.staged.remove(target)
        });
        if let Some(job) = job
            && let Ok(target) = target.parse()
        {
            job.discard_staged(target);
        }
    }

    fn discard_all(&self) {
        let staged = self.state.lock().ok().map(|mut state| {
            state.jobs.clear();
            std::mem::take(&mut state.staged)
        });
        if let Some(staged) = staged {
            for (target, job) in staged {
                if let Ok(target) = target.parse() {
                    job.discard_staged(target);
                }
            }
        }
    }
}

struct MemoryExtractHandler(Arc<MemoryExtractDispatch>);

#[async_trait]
impl JobHandler for MemoryExtractHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        if execution.kind() != JobKind::MemoryExtract {
            return JobRunOutcome::Failed;
        }
        let id = execution.id().to_string();
        let target = execution.target().to_string();
        let Some(job) = self.0.begin(id.clone(), target) else {
            return JobRunOutcome::Failed;
        };
        let outcome = job.run(execution).await;
        self.0.finish(&id);
        outcome
    }
}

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
        let memory_extract = Arc::new(MemoryExtractDispatch::default());
        let handler = JobRouter::builder()
            .route(JobKind::CheckpointGc, CheckpointHandler(document))
            .and_then(|builder| {
                builder.route(
                    JobKind::MemoryExtract,
                    MemoryExtractHandler(memory_extract.clone()),
                )
            })
            .and_then(|builder| builder.build())
            .ok()
            .map(|router| Arc::new(router) as Arc<dyn JobHandler>);
        Self::create_with_dispatch(home, handler, memory_extract, true)
    }

    #[cfg(test)]
    fn create(home: PathBuf, handler: Arc<dyn JobHandler>) -> Self {
        Self::create_with_dispatch(
            home,
            Some(handler),
            Arc::new(MemoryExtractDispatch::default()),
            false,
        )
    }

    fn create_with_dispatch(
        home: PathBuf,
        handler: Option<Arc<dyn JobHandler>>,
        memory_extract: Arc<MemoryExtractDispatch>,
        cancel_memory_on_shutdown: bool,
    ) -> Self {
        Self {
            home,
            handler,
            memory_extract,
            cancel_memory_on_shutdown,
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
            let handler = self.handler.as_ref().ok_or("unavailable")?.clone();
            state.runner = Some(
                JobRunner::open_at(&self.home, SharedHandler(handler))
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
        let state = self.runner().await?;
        let cancelled = state
            .runner
            .as_ref()
            .ok_or("unavailable")?
            .cancel(id)
            .await
            .map_err(job_error)?;
        if cancelled {
            self.memory_extract.discard_job(&id.to_string());
        }
        Ok(cancelled)
    }

    pub(crate) async fn enqueue_memory_extract(
        &self,
        job: MemoryExtractJob,
        workspace: PathBuf,
        input: MemoryExtractInput,
        cancel: CancelToken,
    ) -> JobsResult<String> {
        let state = self.runner().await?;
        if cancel.is_cancelled() || self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        let target = job.stage(workspace, input).ok_or("unavailable")?;
        let target_key = target.to_string();
        if !self.memory_extract.stage(target_key.clone(), job.clone()) {
            job.discard_staged(target);
            return Err("unavailable");
        }
        let Some(runner) = state.runner.as_ref() else {
            self.memory_extract.discard_target(&target_key);
            job.discard_staged(target);
            return Err("unavailable");
        };
        let id = match runner.enqueue(JobKind::MemoryExtract, target).await {
            Ok(id) => id,
            Err(error) => {
                self.memory_extract.discard_target(&target_key);
                job.discard_staged(target);
                return Err(job_error(error));
            }
        };
        self.memory_extract.bind_job(id.to_string(), target_key);
        if cancel.is_cancelled() || self.closed.load(Ordering::Acquire) {
            let _ = runner.cancel(id).await;
            self.memory_extract.discard_job(&id.to_string());
            return Err("unavailable");
        }
        Ok(id.to_string())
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
        runner.stop_all().await.map_err(job_error)?;
        self.memory_extract.discard_all();
        Ok(())
    }

    pub(crate) async fn shutdown(&self) -> JobsResult<()> {
        self.closed.store(true, Ordering::Release);
        let _shutdown = self.shutdown_lock.lock().await;
        let mut state = self.state.lock().await;
        let Some(mut runner) = state.runner.take() else {
            self.memory_extract.discard_all();
            return Ok(());
        };
        let mut cleanup_ok = true;
        let memory_job_ids = if self.cancel_memory_on_shutdown {
            match runner.snapshot().await {
                Ok(snapshot) => snapshot
                    .jobs
                    .into_iter()
                    .filter(|job| job.kind == JobKind::MemoryExtract)
                    .map(|job| job.id)
                    .collect::<Vec<_>>(),
                Err(_) => {
                    cleanup_ok = false;
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        for id in memory_job_ids {
            if runner.cancel(id).await.is_err() {
                cleanup_ok = false;
            }
            self.memory_extract.discard_job(&id.to_string());
        }
        self.memory_extract.discard_all();
        let shutdown = runner.shutdown().await.map_err(job_error);
        if shutdown.is_err() || !cleanup_ok {
            return Err("unavailable");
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
