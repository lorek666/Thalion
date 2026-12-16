use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use futures::{StreamExt, stream};
use tempfile::TempDir;
use tokio::sync::{Semaphore, mpsc};
use ulid::Ulid;

use super::*;
use crate::{
    memory_extract::{MemoryExtractInput, MemoryExtractJob},
    provider::{
        CacheInputAccounting, CapabilitySource, ChatRequest, ModelCapabilities, ModelInfo,
        Provider, ProviderError, SelfCheckReport, StopReason, StreamEvent,
    },
    session::{Message, Part, Role},
    store::{ExplicitMemory, JobKind, JobStatus},
};

struct Fixture {
    _temporary: TempDir,
    profile: PathBuf,
    workspace: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let workspace = temporary.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        Self {
            _temporary: temporary,
            profile,
            workspace,
        }
    }
}

#[derive(Clone)]
struct Started {
    id: Ulid,
    kind: JobKind,
    target: Ulid,
    permission_scope: String,
    cancel: crate::tool::CancelToken,
}

struct GatedHandler {
    starts: mpsc::UnboundedSender<Started>,
    gate: Arc<Semaphore>,
}

#[async_trait]
impl JobHandler for GatedHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        execution.report_progress(0.25);
        let cancel = execution.cancel_token();
        let _ = self.starts.send(Started {
            id: execution.id(),
            kind: execution.kind(),
            target: execution.target(),
            permission_scope: execution.permission_scope(),
            cancel: execution.cancel_token(),
        });
        tokio::select! {
            _ = cancel.cancelled() => JobRunOutcome::Cancelled,
            permit = self.gate.acquire() => match permit {
                Ok(permit) => {
                    permit.forget();
                    execution.report_progress(0.75);
                    JobRunOutcome::Succeeded
                }
                Err(_) => JobRunOutcome::Failed,
            }
        }
    }
}

struct FixedProvider {
    response: String,
    requests: Arc<AtomicUsize>,
    last_request: Arc<Mutex<Option<ChatRequest>>>,
}

impl FixedProvider {
    fn new(response: impl Into<String>) -> Self {
        Self {
            response: response.into(),
            requests: Arc::new(AtomicUsize::new(0)),
            last_request: Arc::new(Mutex::new(None)),
        }
    }
}

#[async_trait]
impl Provider for FixedProvider {
    fn id(&self) -> &str {
        "router-integration-provider"
    }

    fn capabilities(&self, _model: &str) -> ModelCapabilities {
        ModelCapabilities {
            context_window: 8_192,
            max_output: 1_024,
            tools: false,
            streaming: true,
            thinking: false,
            image_input: false,
            pdf_input: false,
            prompt_cache: false,
            price_step: None,
            source: CapabilitySource::Builtin,
        }
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(Vec::new())
    }

    fn cache_input_accounting(&self) -> CacheInputAccounting {
        CacheInputAccounting::Unknown
    }

    async fn self_check(&self, _model: &str) -> SelfCheckReport {
        SelfCheckReport { items: Vec::new() }
    }

    async fn stream(
        &self,
        request: ChatRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, Result<StreamEvent, ProviderError>>,
        ProviderError,
    > {
        self.requests.fetch_add(1, Ordering::SeqCst);
        *self.last_request.lock().unwrap() = Some(request);
        Ok(stream::iter([
            Ok(StreamEvent::TextDelta(self.response.clone())),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ])
        .boxed())
    }
}

struct PanicHandler;

#[async_trait]
impl JobHandler for PanicHandler {
    async fn run(&self, _execution: JobExecution) -> JobRunOutcome {
        std::panic::resume_unwind(Box::new("synthetic handler panic marker"));
    }
}

struct SuccessHandler;

#[async_trait]
impl JobHandler for SuccessHandler {
    async fn run(&self, _execution: JobExecution) -> JobRunOutcome {
        JobRunOutcome::Succeeded
    }
}

async fn terminal_status(runner: &JobRunner, id: Ulid) -> JobStatus {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let snapshot = runner.snapshot().await.unwrap();
            if let Some(job) = snapshot.jobs.iter().find(|job| job.id == id)
                && matches!(
                    job.status,
                    JobStatus::Succeeded | JobStatus::Failed | JobStatus::Cancelled
                )
            {
                return job.status;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

fn gated_route(
    builder: JobRouterBuilder,
    kind: JobKind,
    starts: &mpsc::UnboundedSender<Started>,
    gate: Arc<Semaphore>,
) -> JobRouterBuilder {
    builder
        .route(
            kind,
            GatedHandler {
                starts: starts.clone(),
                gate,
            },
        )
        .unwrap()
}

#[tokio::test]
async fn mixed_router_jobs_preserve_limit_priority_snapshot_cancel_and_memory_extract() {
    let fixture = Fixture::new();
    let (starts_tx, mut starts_rx) = mpsc::unbounded_channel();
    let scheduled_gate = Arc::new(Semaphore::new(0));
    let mcp_gate = Arc::new(Semaphore::new(0));
    let compact_gate = Arc::new(Semaphore::new(0));
    let provider = FixedProvider::new(
        r#"{"candidates":[{"scope":"workspace","content":"Prefer concise weekday notes"}]}"#,
    );
    let provider_requests = provider.requests.clone();
    let last_request = provider.last_request.clone();
    let enabled: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
    let memory_job = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider),
        "router-test-model",
        512,
        enabled,
    );
    let input = MemoryExtractInput::from_messages(
        &[Message {
            role: Role::User,
            parts: vec![Part::Text(
                "I prefer concise notes: private-job-marker".into(),
            )],
            interrupted: false,
        }],
        Some("Summarize the completed writing task."),
        &fixture.workspace,
    )
    .unwrap();
    let memory_target = memory_job.stage(fixture.workspace.clone(), input).unwrap();

    let builder = gated_route(
        JobRouter::builder(),
        JobKind::Scheduled,
        &starts_tx,
        scheduled_gate.clone(),
    );
    let builder = gated_route(builder, JobKind::McpRefresh, &starts_tx, mcp_gate.clone());
    let builder = gated_route(builder, JobKind::Compact, &starts_tx, compact_gate.clone());
    let builder = gated_route(
        builder,
        JobKind::CheckpointGc,
        &starts_tx,
        Arc::new(Semaphore::new(0)),
    );
    let router = builder
        .route(JobKind::MemoryExtract, memory_job)
        .unwrap()
        .build()
        .unwrap();
    let mut runner = JobRunner::open_at(&fixture.profile, router).unwrap();

    let scheduled_target = Ulid::generate();
    let scheduled = runner
        .enqueue(JobKind::Scheduled, scheduled_target)
        .await
        .unwrap();
    let mcp_target = Ulid::generate();
    let mcp = runner
        .enqueue(JobKind::McpRefresh, mcp_target)
        .await
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), starts_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(2), starts_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        [first.id, second.id]
            .into_iter()
            .collect::<std::collections::HashSet<_>>(),
        [scheduled, mcp].into_iter().collect()
    );
    let (scheduled_started, mcp_started) = if first.id == scheduled {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(scheduled_started.kind, JobKind::Scheduled);
    assert_eq!(mcp_started.kind, JobKind::McpRefresh);
    assert_eq!(scheduled_started.target, scheduled_target);
    assert_eq!(mcp_started.target, mcp_target);
    assert!(scheduled_started.permission_scope.starts_with("job:"));
    assert!(mcp_started.permission_scope.starts_with("job:"));
    assert!(!scheduled_started.cancel.is_cancelled());
    assert!(!mcp_started.cancel.is_cancelled());

    let memory_id = runner
        .enqueue(JobKind::MemoryExtract, memory_target)
        .await
        .unwrap();
    let compact_target = Ulid::generate();
    let compact = runner
        .enqueue(JobKind::Compact, compact_target)
        .await
        .unwrap();

    let snapshot = runner.snapshot().await.unwrap();
    assert_eq!(snapshot.jobs.len(), 4);
    assert_eq!(snapshot.running_count, 2);
    assert_eq!(snapshot.queued_count, 2);
    assert_eq!(snapshot.paused_count, 0);
    assert_eq!(
        snapshot.running_count,
        snapshot
            .jobs
            .iter()
            .filter(|job| job.status == JobStatus::Running)
            .count()
    );
    assert_eq!(
        snapshot.queued_count,
        snapshot
            .jobs
            .iter()
            .filter(|job| job.status == JobStatus::Queued)
            .count()
    );
    assert_eq!(
        snapshot.paused_count,
        snapshot
            .jobs
            .iter()
            .filter(|job| job.status == JobStatus::Paused)
            .count()
    );
    let snapshot_json = serde_json::to_string(&snapshot).unwrap();
    for private in [
        scheduled_target.to_string(),
        mcp_target.to_string(),
        memory_target.to_string(),
        compact_target.to_string(),
        "private-job-marker".to_owned(),
        fixture.workspace.to_string_lossy().into_owned(),
    ] {
        assert!(!snapshot_json.contains(&private));
    }
    assert!(snapshot_json.contains("runningCount"));
    assert!(snapshot_json.contains("queuedCount"));
    assert!(snapshot_json.contains("pausedCount"));
    let encoded: serde_json::Value = serde_json::from_str(&snapshot_json).unwrap();
    for job in encoded["jobs"].as_array().unwrap() {
        let fields = job.as_object().unwrap();
        assert_eq!(fields.len(), 4);
        for field in ["id", "kind", "status", "progress"] {
            assert!(fields.contains_key(field));
        }
    }

    let started = tokio::time::Instant::now();
    assert!(
        tokio::time::timeout(Duration::from_millis(900), runner.cancel(scheduled))
            .await
            .unwrap()
            .unwrap()
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(!mcp_started.cancel.is_cancelled());
    assert_eq!(
        terminal_status(&runner, scheduled).await,
        JobStatus::Cancelled
    );

    let compact_started = tokio::time::timeout(Duration::from_secs(2), starts_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (compact_started.id, compact_started.kind),
        (compact, JobKind::Compact)
    );
    assert_eq!(compact_started.target, compact_target);
    assert!(
        starts_rx.try_recv().is_err(),
        "queued memory work bypassed Compact"
    );
    assert_eq!(provider_requests.load(Ordering::SeqCst), 0);

    mcp_gate.add_permits(1);
    assert_eq!(terminal_status(&runner, mcp).await, JobStatus::Succeeded);
    assert_eq!(
        terminal_status(&runner, memory_id).await,
        JobStatus::Succeeded
    );
    assert_eq!(provider_requests.load(Ordering::SeqCst), 1);
    let request = last_request.lock().unwrap().clone().unwrap();
    assert!(request.tools.is_empty());
    assert!(request.cache_key.is_none());
    let request_text = serde_json::to_string(&request.messages).unwrap();
    assert!(request_text.contains("I prefer concise notes: private-job-marker"));
    assert!(request_text.contains("Summarize the completed writing task."));
    let memory = ExplicitMemory::open_at(&fixture.profile, &fixture.workspace).unwrap();
    let candidates = memory.list_inbox().unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].content, "Prefer concise weekday notes");
    assert!(memory.recall("concise weekday").unwrap().is_empty());
    let stored = rusqlite::Connection::open(fixture.profile.join("thalion.db")).unwrap();
    let state: (String, String) = stored
        .query_row(
            "SELECT status,source FROM memories WHERE id=?1",
            [candidates[0].id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, ("inbox".into(), "auto".into()));

    compact_gate.add_permits(1);
    assert_eq!(
        terminal_status(&runner, compact).await,
        JobStatus::Succeeded
    );
    let stopped = [
        runner
            .enqueue(JobKind::Scheduled, Ulid::generate())
            .await
            .unwrap(),
        runner
            .enqueue(JobKind::McpRefresh, Ulid::generate())
            .await
            .unwrap(),
        runner
            .enqueue(JobKind::CheckpointGc, Ulid::generate())
            .await
            .unwrap(),
    ];
    let _ = tokio::time::timeout(Duration::from_secs(2), starts_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(2), starts_rx.recv())
        .await
        .unwrap()
        .unwrap();
    runner.stop_all().await.unwrap();
    let stopped_snapshot = runner.snapshot().await.unwrap();
    assert_eq!(stopped_snapshot.running_count, 0);
    assert_eq!(stopped_snapshot.queued_count, 0);
    assert_eq!(stopped_snapshot.paused_count, 0);
    let records = runner.list().await.unwrap();
    assert!(stopped.iter().all(|id| {
        records
            .iter()
            .find(|record| record.id == *id)
            .is_some_and(|record| record.status == JobStatus::Cancelled)
    }));
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_pauses_mixed_routes_until_explicit_resume_with_new_scope() {
    let fixture = Fixture::new();
    let (starts_tx, mut starts_rx) = mpsc::unbounded_channel();
    let gate = Arc::new(Semaphore::new(0));
    let make_router = || {
        let mut builder = JobRouter::builder();
        for kind in [
            JobKind::Scheduled,
            JobKind::McpRefresh,
            JobKind::CheckpointGc,
        ] {
            builder = builder
                .route(
                    kind,
                    GatedHandler {
                        starts: starts_tx.clone(),
                        gate: gate.clone(),
                    },
                )
                .unwrap();
        }
        builder.build().unwrap()
    };

    let mut runner = JobRunner::open_at(&fixture.profile, make_router()).unwrap();
    let running_one = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    let running_two = runner
        .enqueue(JobKind::McpRefresh, Ulid::generate())
        .await
        .unwrap();
    let queued = runner
        .enqueue(JobKind::CheckpointGc, Ulid::generate())
        .await
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), starts_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(2), starts_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        [first.id, second.id]
            .into_iter()
            .collect::<std::collections::HashSet<_>>(),
        [running_one, running_two].into_iter().collect()
    );
    assert_eq!(runner.snapshot().await.unwrap().running_count, 2);
    assert_eq!(runner.snapshot().await.unwrap().queued_count, 1);
    runner.shutdown().await.unwrap();

    let mut reopened = JobRunner::open_at(&fixture.profile, make_router()).unwrap();
    let snapshot = reopened.snapshot().await.unwrap();
    assert_eq!(snapshot.running_count, 0);
    assert_eq!(snapshot.queued_count, 0);
    assert_eq!(snapshot.paused_count, 3);
    assert!(
        snapshot
            .jobs
            .iter()
            .all(|job| job.status == JobStatus::Paused)
    );
    assert!(snapshot.jobs.iter().any(|job| job.id == queued));
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(starts_rx.try_recv().is_err(), "paused jobs ran on reopen");

    assert!(reopened.resume(first.id).await.unwrap());
    let resumed = tokio::time::timeout(Duration::from_secs(2), starts_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.id, first.id);
    assert_ne!(resumed.permission_scope, first.permission_scope);
    gate.add_permits(1);
    assert_eq!(
        terminal_status(&reopened, first.id).await,
        JobStatus::Succeeded
    );
    let after_resume = reopened.snapshot().await.unwrap();
    assert_eq!(after_resume.paused_count, 2);
    assert_eq!(after_resume.running_count, 0);
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn panic_in_one_route_fails_only_its_job() {
    let fixture = Fixture::new();
    let router = JobRouter::builder()
        .route(JobKind::Scheduled, PanicHandler)
        .unwrap()
        .route(JobKind::CheckpointGc, SuccessHandler)
        .unwrap()
        .build()
        .unwrap();
    let mut runner = JobRunner::open_at(&fixture.profile, router).unwrap();
    let failed = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    let succeeded = runner
        .enqueue(JobKind::CheckpointGc, Ulid::generate())
        .await
        .unwrap();
    assert_eq!(terminal_status(&runner, failed).await, JobStatus::Failed);
    assert_eq!(
        terminal_status(&runner, succeeded).await,
        JobStatus::Succeeded
    );
    let records = runner.list().await.unwrap();
    assert_eq!(
        records
            .iter()
            .find(|record| record.id == failed)
            .unwrap()
            .status,
        JobStatus::Failed
    );
    assert_eq!(
        records
            .iter()
            .find(|record| record.id == succeeded)
            .unwrap()
            .status,
        JobStatus::Succeeded
    );
    runner.shutdown().await.unwrap();
}

#[test]
fn job_snapshot_counts_records_without_changing_order() {
    let records = vec![
        JobRecord {
            id: Ulid::generate(),
            kind: JobKind::Scheduled,
            status: JobStatus::Queued,
            progress: 0.0,
        },
        JobRecord {
            id: Ulid::generate(),
            kind: JobKind::Compact,
            status: JobStatus::Running,
            progress: 0.4,
        },
        JobRecord {
            id: Ulid::generate(),
            kind: JobKind::MemoryExtract,
            status: JobStatus::Paused,
            progress: 0.3,
        },
    ];
    let expected_order: Vec<_> = records.iter().map(|record| record.id).collect();
    let snapshot = JobSnapshot::from_records(records);
    assert_eq!(snapshot.running_count, 1);
    assert_eq!(snapshot.queued_count, 1);
    assert_eq!(snapshot.paused_count, 1);
    assert_eq!(
        snapshot
            .jobs
            .iter()
            .map(|record| record.id)
            .collect::<Vec<_>>(),
        expected_order
    );
}
