use std::{path::PathBuf, sync::Arc, time::Duration};

use async_trait::async_trait;
use tempfile::tempdir;
use thalion_core::jobs::{JobExecution, JobHandler, JobKind, JobRunOutcome, JobStatus};
use thalion_core::memory_extract::{MemoryExtractInput, MemoryExtractJob};
use thalion_core::session::{Message, Part, Role};
use thalion_core::tool::CancelToken;
use thalion_providers::mock::{MockProvider, Reply};
use tokio::sync::{Semaphore, mpsc};

use super::jobs_host::JobsHost;

#[derive(Clone)]
struct Started {
    id: String,
    target: String,
    permission_scope: String,
    cancel: thalion_core::tool::CancelToken,
}

struct ControlledHandler {
    starts: mpsc::UnboundedSender<Started>,
    gate: Arc<Semaphore>,
}

#[async_trait]
impl JobHandler for ControlledHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        let cancel = execution.cancel_token();
        let _ = self.starts.send(Started {
            id: execution.id().to_string(),
            target: execution.target().to_string(),
            permission_scope: execution.permission_scope(),
            cancel: cancel.clone(),
        });
        tokio::select! {
            _ = cancel.cancelled() => JobRunOutcome::Cancelled,
            permit = self.gate.acquire() => match permit {
                Ok(permit) => {
                    permit.forget();
                    JobRunOutcome::Succeeded
                }
                Err(_) => JobRunOutcome::Failed,
            }
        }
    }
}

fn handler(starts: mpsc::UnboundedSender<Started>, gate: Arc<Semaphore>) -> Arc<dyn JobHandler> {
    Arc::new(ControlledHandler { starts, gate })
}

async fn terminal(host: &JobsHost, id: &str, expected: JobStatus) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if host
                .read()
                .await
                .unwrap()
                .jobs
                .iter()
                .any(|job| job.id.to_string() == id && job.status == expected)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn jobs_host_rejects_relative_profiles_and_reads_an_empty_safe_view_lazily() {
    let (starts, _) = mpsc::unbounded_channel();
    let invalid = JobsHost::with_handler(
        PathBuf::from("relative-profile"),
        handler(starts, Arc::new(Semaphore::new(0))),
    );
    assert_eq!(invalid.read().await, Err("unavailable"));
    let empty = JobsHost::with_handler(
        PathBuf::new(),
        handler(mpsc::unbounded_channel().0, Arc::new(Semaphore::new(0))),
    );
    assert_eq!(empty.read().await, Err("unavailable"));

    let home = tempdir().unwrap();
    let (starts, _) = mpsc::unbounded_channel();
    let host = JobsHost::with_handler(
        home.path().to_owned(),
        handler(starts, Arc::new(Semaphore::new(0))),
    );
    let view = host.read().await.unwrap();
    assert!(view.jobs.is_empty());
    assert_eq!(
        (view.running_count, view.queued_count, view.paused_count),
        (0, 0, 0)
    );
    let json = serde_json::to_string(&view).unwrap();
    assert!(!json.contains("target"));
    assert!(!json.contains(&home.path().to_string_lossy().to_string()));
    assert_eq!(host.resume("not-a-ulid").await, Err("invalid_id"));
    assert_eq!(host.cancel("not-a-ulid").await, Err("invalid_id"));
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_all_does_not_open_a_runner_when_no_background_runner_exists() {
    let home = tempdir().unwrap();
    let (starts, _) = mpsc::unbounded_channel();
    let host = JobsHost::with_handler(
        home.path().to_owned(),
        handler(starts, Arc::new(Semaphore::new(0))),
    );
    let before = std::fs::read_dir(home.path()).unwrap().count();

    host.stop_all().await.unwrap();

    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), before);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn jobs_host_counts_cancels_and_stops_real_queued_jobs() {
    let home = tempdir().unwrap();
    let (starts, mut started) = mpsc::unbounded_channel();
    let host = JobsHost::with_handler(
        home.path().to_owned(),
        handler(starts, Arc::new(Semaphore::new(0))),
    );
    let _ = host.read().await.unwrap();
    let targets = [
        thalion_core::tool::new_tool_id(),
        thalion_core::tool::new_tool_id(),
        thalion_core::tool::new_tool_id(),
    ];
    let mut ids = Vec::new();
    for (kind, target) in [
        (JobKind::MemoryExtract, targets[0].clone()),
        (JobKind::McpRefresh, targets[1].clone()),
        (JobKind::CheckpointGc, targets[2].clone()),
    ] {
        ids.push(host.enqueue_for_test(kind, &target).await.unwrap());
    }
    let first = tokio::time::timeout(Duration::from_secs(2), started.recv())
        .await
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(2), started.recv())
        .await
        .unwrap()
        .unwrap();
    let view = host.read().await.unwrap();
    assert_eq!(view.jobs.len(), 3);
    assert_eq!(
        (view.running_count, view.queued_count, view.paused_count),
        (2, 1, 0)
    );
    assert_eq!(
        view.jobs
            .iter()
            .filter(|job| job.status == JobStatus::Running)
            .count(),
        view.running_count
    );
    let json = serde_json::to_string(&view).unwrap();
    for private in &targets {
        assert!(!json.contains(private));
    }

    let began = std::time::Instant::now();
    assert!(host.cancel(&first.id).await.unwrap());
    assert!(began.elapsed() < Duration::from_secs(1));
    assert!(!second.cancel.is_cancelled());
    terminal(&host, &first.id, JobStatus::Cancelled).await;
    let third = tokio::time::timeout(Duration::from_secs(2), started.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(third.id, ids[2]);
    assert_eq!(third.target, targets[2]);

    host.stop_all().await.unwrap();
    let stopped = host.read().await.unwrap();
    assert_eq!((stopped.running_count, stopped.queued_count), (0, 0));
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_pauses_jobs_and_only_an_explicit_resume_runs_them_again() {
    let home = tempdir().unwrap();
    let (starts, mut started) = mpsc::unbounded_channel();
    let gate = Arc::new(Semaphore::new(0));
    let host = JobsHost::with_handler(
        home.path().to_owned(),
        handler(starts.clone(), gate.clone()),
    );
    let _ = host.read().await.unwrap();
    let mut ids = Vec::new();
    for kind in [
        JobKind::Scheduled,
        JobKind::MemoryExtract,
        JobKind::McpRefresh,
    ] {
        ids.push(
            host.enqueue_for_test(kind, &thalion_core::tool::new_tool_id())
                .await
                .unwrap(),
        );
    }
    let first = tokio::time::timeout(Duration::from_secs(2), started.recv())
        .await
        .unwrap()
        .unwrap();
    let _second = tokio::time::timeout(Duration::from_secs(2), started.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(ids.contains(&first.id));
    host.shutdown().await.unwrap();

    let reopened = JobsHost::with_handler(
        home.path().to_owned(),
        handler(starts.clone(), gate.clone()),
    );
    let paused = reopened.read().await.unwrap();
    assert_eq!(
        (
            paused.running_count,
            paused.queued_count,
            paused.paused_count
        ),
        (0, 0, 3)
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(started.try_recv().is_err());
    assert!(reopened.resume(&first.id).await.unwrap());
    let resumed = tokio::time::timeout(Duration::from_secs(2), started.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.id, first.id);
    assert_ne!(resumed.permission_scope, first.permission_scope);
    gate.add_permits(1);
    terminal(&reopened, &first.id, JobStatus::Succeeded).await;
    assert_eq!(reopened.read().await.unwrap().paused_count, 2);
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_closes_the_host_before_waiting_and_late_reads_cannot_reopen_it() {
    let home = tempdir().unwrap();
    let (started, mut started_rx) = mpsc::unbounded_channel();
    let (cleaning, mut cleaning_rx) = mpsc::unbounded_channel();
    let cleanup = Arc::new(Semaphore::new(0));
    let host = JobsHost::with_handler(
        home.path().to_owned(),
        Arc::new(ShutdownHandler {
            started,
            cleaning,
            cleanup: cleanup.clone(),
        }),
    );
    let _ = host.read().await.unwrap();
    host.enqueue_for_test(JobKind::Compact, &thalion_core::tool::new_tool_id())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), started_rx.recv())
        .await
        .unwrap()
        .unwrap();

    let closing = {
        let host = host.clone();
        tokio::spawn(async move { host.shutdown().await })
    };
    tokio::time::timeout(Duration::from_secs(2), cleaning_rx.recv())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(host.read().await, Err("unavailable"));
    assert_eq!(
        host.resume("01ARZ3NDEKTSV4RRFFQ69G5FAV").await,
        Err("unavailable")
    );
    cleanup.add_permits(1);
    closing.await.unwrap().unwrap();
    assert_eq!(host.read().await, Err("unavailable"));
}

#[tokio::test]
async fn application_router_dispatches_memory_extract_into_the_unconfirmed_inbox() {
    use thalion_core::provider::{StopReason, StreamEvent};
    use thalion_core::store::ExplicitMemory;

    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(MockProvider::new([Reply::Stream(vec![
        Ok(StreamEvent::TextDelta(
            r#"{"candidates":[{"scope":"workspace","content":"Use concise summaries."}]}"#.into(),
        )),
        Ok(StreamEvent::Done(StopReason::EndTurn)),
    ])]));
    let input = MemoryExtractInput::from_messages(
        &[Message {
            role: Role::User,
            parts: vec![Part::Text("I prefer short summaries.".into())],
            interrupted: false,
        }],
        Some("Folder task completed successfully."),
        workspace.path(),
    )
    .unwrap();
    let job = MemoryExtractJob::new(
        home.path(),
        provider.clone(),
        "fixture-model",
        256,
        Arc::new(|| true),
    );
    let host = JobsHost::new(
        home.path().to_owned(),
        Arc::new(crate::model_commands::chat::Document::default()),
    );

    let id = host
        .enqueue_memory_extract(job, workspace.path().to_owned(), input, CancelToken::new())
        .await
        .unwrap();
    terminal(&host, &id, JobStatus::Succeeded).await;

    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].tools.is_empty());
    assert!(
        !requests[0]
            .dynamic_environment
            .contains("private-job-marker")
    );
    let memory = ExplicitMemory::open_at(home.path(), workspace.path()).unwrap();
    let inbox = memory.list_inbox().unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].content, "Use concise summaries.");
    assert!(memory.list_active().unwrap().is_empty());
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_cancels_unfinished_memory_extract_instead_of_leaving_a_resumable_job() {
    use thalion_core::provider::StreamEvent;

    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(MockProvider::new([Reply::PendingStream(vec![Ok(
        StreamEvent::TextDelta("{".into()),
    )])]));
    let input = MemoryExtractInput::from_messages(
        &[Message {
            role: Role::User,
            parts: vec![Part::Text("Remember a safe preference.".into())],
            interrupted: false,
        }],
        None,
        workspace.path(),
    )
    .unwrap();
    let job = MemoryExtractJob::new(
        home.path(),
        provider,
        "fixture-model",
        256,
        Arc::new(|| true),
    );
    let host = JobsHost::new(
        home.path().to_owned(),
        Arc::new(crate::model_commands::chat::Document::default()),
    );
    let id = host
        .enqueue_memory_extract(job, workspace.path().to_owned(), input, CancelToken::new())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if host
                .read()
                .await
                .unwrap()
                .jobs
                .iter()
                .any(|job| job.id.to_string() == id && job.status == JobStatus::Running)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();

    host.shutdown().await.unwrap();
    let reopened = JobsHost::new(
        home.path().to_owned(),
        Arc::new(crate::model_commands::chat::Document::default()),
    );
    let snapshot = reopened.read().await.unwrap();
    assert!(snapshot.jobs.iter().any(|job| {
        job.id.to_string() == id
            && job.kind == JobKind::MemoryExtract
            && job.status == JobStatus::Cancelled
    }));
    assert_eq!(snapshot.paused_count, 0);
    reopened.shutdown().await.unwrap();
}

struct ShutdownHandler {
    started: mpsc::UnboundedSender<()>,
    cleaning: mpsc::UnboundedSender<()>,
    cleanup: Arc<Semaphore>,
}

#[async_trait]
impl JobHandler for ShutdownHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        let cancel = execution.cancel_token();
        let _ = self.started.send(());
        cancel.cancelled().await;
        let _ = self.cleaning.send(());
        match self.cleanup.acquire().await {
            Ok(permit) => {
                permit.forget();
                JobRunOutcome::Cancelled
            }
            Err(_) => JobRunOutcome::Failed,
        }
    }
}
