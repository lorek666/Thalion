use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use tempfile::tempdir;
use tokio::sync::mpsc;
use ulid::Ulid;

use super::*;
use crate::{
    permission::{CallOrigin, Decision, DefaultPermissionService, PermissionService, UserAnswer},
    provider::ToolCall,
    store::{JobKind, JobStatus},
    tool::{AccessKind, AccessRequest},
};

struct WaitingHandler {
    starts: mpsc::UnboundedSender<(Ulid, JobKind)>,
    cleanup: mpsc::UnboundedSender<Ulid>,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

#[async_trait]
impl JobHandler for WaitingHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
        let _ = self.starts.send((execution.id(), execution.kind()));
        execution.cancel_token().cancelled().await;
        let _ = self.cleanup.send(execution.id());
        tokio::time::sleep(Duration::from_millis(40)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        JobRunOutcome::Cancelled
    }
}

#[tokio::test]
async fn runner_caps_workers_prioritizes_compact_and_waits_for_cancel_cleanup() {
    let home = tempdir().unwrap();
    let (starts, mut started) = mpsc::unbounded_channel();
    let (cleanup, mut cleaning) = mpsc::unbounded_channel();
    let peak = Arc::new(AtomicUsize::new(0));
    let handler = WaitingHandler {
        starts: starts.clone(),
        cleanup,
        active: Arc::new(AtomicUsize::new(0)),
        peak: peak.clone(),
    };
    let mut runner = JobRunner::open_at(home.path(), handler).unwrap();
    let mut events = runner.subscribe();

    let first = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    assert_eq!(
        events.recv().await.unwrap(),
        JobEvent {
            id: first,
            kind: JobKind::Scheduled,
            status: JobStatus::Queued,
        }
    );
    assert_eq!(
        events.recv().await.unwrap(),
        JobEvent {
            id: first,
            kind: JobKind::Scheduled,
            status: JobStatus::Running,
        }
    );
    let second = runner
        .enqueue(JobKind::McpRefresh, Ulid::generate())
        .await
        .unwrap();
    let started_one = started.recv().await.unwrap();
    let started_two = started.recv().await.unwrap();
    assert_eq!(
        [started_one.0, started_two.0]
            .into_iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        2
    );

    let older = runner
        .enqueue(JobKind::MemoryExtract, Ulid::generate())
        .await
        .unwrap();
    let compact = runner
        .enqueue(JobKind::Compact, Ulid::generate())
        .await
        .unwrap();
    assert!(started.try_recv().is_err());
    let began = tokio::time::Instant::now();
    let observed_cleanup = async {
        assert_eq!(cleaning.recv().await.unwrap(), first);
        assert!(started.try_recv().is_err());
    };
    let (cancelled, ()) = tokio::join!(runner.cancel(first), observed_cleanup);
    assert!(cancelled.unwrap());
    assert!(began.elapsed() < Duration::from_secs(1));

    let third = tokio::time::timeout(Duration::from_secs(1), started.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((third.0, third.1), (compact, JobKind::Compact));
    assert!(runner.cancel(second).await.unwrap());
    runner.stop_all().await.unwrap();
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    assert_eq!(
        runner
            .list()
            .await
            .unwrap()
            .iter()
            .find(|row| row.id == older)
            .unwrap()
            .status,
        JobStatus::Cancelled
    );
    assert!(runner.running().await.unwrap().is_empty());
    while started.try_recv().is_ok() {}
    let available = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    assert_eq!(started.recv().await.unwrap().0, available);
    assert!(runner.cancel(available).await.unwrap());
    runner.shutdown().await.unwrap();
}

struct PermissionHandler {
    permissions: Arc<DefaultPermissionService>,
    workspace: PathBuf,
    starts: mpsc::UnboundedSender<(Ulid, Decision, bool)>,
}

#[async_trait]
impl JobHandler for PermissionHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        let scope = execution.permission_scope();
        let task_id = execution.id().to_string();
        let origin = CallOrigin {
            session_id: &scope,
            task_id: &task_id,
            workspace: &self.workspace,
        };
        let call = ToolCall {
            id: "write-note".to_owned(),
            name: "write_file".to_owned(),
            args: serde_json::json!({"path":"note.txt","content":"safe"}),
            provider_state: None,
        };
        let request = AccessRequest {
            kind: AccessKind::Write,
            paths: vec![self.workspace.join("note.txt")],
            argv: None,
        };
        let decision = self.permissions.decide(&origin, &call, "schema", &request);
        if let Decision::AskUser {
            approval_digest, ..
        } = &decision
        {
            self.permissions.record_answer(
                &origin,
                &call.id,
                approval_digest,
                UserAnswer::ApprovedForSession,
            );
        }
        let next_call = ToolCall {
            id: "next-write".into(),
            ..call.clone()
        };
        let grant = matches!(
            self.permissions
                .decide(&origin, &next_call, "schema", &request),
            Decision::Allow
        );
        let _ = self.starts.send((execution.attempt_id(), decision, grant));
        execution.cancel_token().cancelled().await;
        JobRunOutcome::Cancelled
    }
}

#[tokio::test]
async fn retry_gets_a_new_permission_scope_and_asks_again() {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    std::fs::write(workspace.path().join("note.txt"), "original").unwrap();
    let (starts, mut attempts) = mpsc::unbounded_channel();
    let permissions = Arc::new(DefaultPermissionService::new());
    let handler = PermissionHandler {
        permissions: permissions.clone(),
        workspace: workspace.path().to_path_buf(),
        starts: starts.clone(),
    };
    let mut runner = JobRunner::open_at(home.path(), handler).unwrap();
    let id = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    let (first_attempt, first_decision, first_grant) = attempts.recv().await.unwrap();
    assert!(matches!(first_decision, Decision::AskUser { .. }));
    assert!(first_grant);
    runner.shutdown().await.unwrap();

    let mut resumed = JobRunner::open_at(
        home.path(),
        PermissionHandler {
            permissions,
            workspace: workspace.path().to_path_buf(),
            starts,
        },
    )
    .unwrap();
    assert_eq!(resumed.list().await.unwrap()[0].status, JobStatus::Paused);
    assert!(resumed.resume(id).await.unwrap());
    let (second_attempt, second_decision, second_grant) = attempts.recv().await.unwrap();
    assert_ne!(first_attempt, second_attempt);
    assert!(matches!(second_decision, Decision::AskUser { .. }));
    assert!(second_grant);
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn runner_reserves_lock_synchronously_and_shutdown_releases_it() {
    let home = tempdir().unwrap();
    let (starts, _started) = mpsc::unbounded_channel();
    let (cleanup, _cleaning) = mpsc::unbounded_channel();
    let handler = WaitingHandler {
        starts,
        cleanup,
        active: Arc::new(AtomicUsize::new(0)),
        peak: Arc::new(AtomicUsize::new(0)),
    };
    let mut runner = JobRunner::open_at(home.path(), handler).unwrap();
    let second = JobRunner::open_at(
        home.path(),
        WaitingHandler {
            starts: mpsc::unbounded_channel().0,
            cleanup: mpsc::unbounded_channel().0,
            active: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
        },
    );
    assert!(matches!(second, Err(JobError::AlreadyRunning)));
    runner.shutdown().await.unwrap();
    let reopened = JobRunner::open_at(
        home.path(),
        WaitingHandler {
            starts: mpsc::unbounded_channel().0,
            cleanup: mpsc::unbounded_channel().0,
            active: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
        },
    );
    assert!(reopened.is_ok());
    reopened.unwrap().shutdown().await.unwrap();
}

#[tokio::test]
async fn sqlite_initialization_waits_off_the_tokio_thread() {
    let home = tempdir().unwrap();
    let gate = std::fs::File::create(home.path().join("thalion.db.open.lock")).unwrap();
    gate.lock().unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        drop(gate);
    });
    let before = std::time::Instant::now();
    let mut runner = JobRunner::open_at(
        home.path(),
        PanicOnce {
            calls: AtomicUsize::new(0),
            starts: mpsc::unbounded_channel().0,
        },
    )
    .unwrap();
    assert!(before.elapsed() < Duration::from_millis(100));
    tokio::time::timeout(Duration::from_millis(100), tokio::task::yield_now())
        .await
        .unwrap();
    assert!(runner.list().await.unwrap().is_empty());
    release.join().unwrap();
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_initialization_still_joins_and_releases_ownership() {
    let home = tempdir().unwrap();
    std::fs::create_dir(home.path().join("thalion.db")).unwrap();
    let mut runner = JobRunner::open_at(
        home.path(),
        PanicOnce {
            calls: AtomicUsize::new(0),
            starts: mpsc::unbounded_channel().0,
        },
    )
    .unwrap();
    assert!(matches!(runner.list().await, Err(JobError::Unavailable)));
    assert!(matches!(
        runner.shutdown().await,
        Err(JobError::Unavailable)
    ));
    std::fs::remove_dir(home.path().join("thalion.db")).unwrap();
    let mut reopened = JobRunner::open_at(
        home.path(),
        PanicOnce {
            calls: AtomicUsize::new(0),
            starts: mpsc::unbounded_channel().0,
        },
    )
    .unwrap();
    assert!(reopened.list().await.unwrap().is_empty());
    reopened.shutdown().await.unwrap();
}

struct ProgressHandler(mpsc::UnboundedSender<Ulid>);

#[async_trait]
impl JobHandler for ProgressHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        execution.report_progress(0.7);
        execution.report_progress(0.2);
        execution.report_progress(f64::NAN);
        let _ = self.0.send(execution.id());
        execution.cancel_token().cancelled().await;
        execution.report_progress(0.9);
        JobRunOutcome::Cancelled
    }
}

#[tokio::test]
async fn progress_is_monotonic_finite_and_attempt_guarded() {
    let home = tempdir().unwrap();
    let (started, mut starts) = mpsc::unbounded_channel();
    let mut runner = JobRunner::open_at(home.path(), ProgressHandler(started)).unwrap();
    let id = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    assert_eq!(starts.recv().await.unwrap(), id);
    let row = runner.list().await.unwrap().remove(0);
    assert_eq!(row.progress, 0.7);
    runner.cancel(id).await.unwrap();
    let row = runner.list().await.unwrap().remove(0);
    assert_eq!(row.status, JobStatus::Cancelled);
    assert_eq!(row.progress, 0.7);
    runner.shutdown().await.unwrap();
}

struct PanicOnce {
    calls: AtomicUsize,
    starts: mpsc::UnboundedSender<Ulid>,
}

struct FixedOutcomes;

#[async_trait]
impl JobHandler for FixedOutcomes {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        match execution.kind() {
            JobKind::Scheduled => JobRunOutcome::Failed,
            _ => JobRunOutcome::Succeeded,
        }
    }
}

#[tokio::test]
async fn returned_failures_and_successes_are_terminal_and_release_slots() {
    let home = tempdir().unwrap();
    let mut runner = JobRunner::open_at(home.path(), FixedOutcomes).unwrap();
    let mut events = runner.subscribe();
    for kind in [JobKind::Scheduled, JobKind::McpRefresh].repeat(3) {
        runner.enqueue(kind, Ulid::generate()).await.unwrap();
    }
    let mut completed = 0;
    while completed < 6 {
        let event = tokio::time::timeout(Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .unwrap();
        if matches!(event.status, JobStatus::Failed | JobStatus::Succeeded) {
            completed += 1;
        }
    }
    for row in runner.list().await.unwrap() {
        assert_eq!(
            row.status,
            if row.kind == JobKind::Scheduled {
                JobStatus::Failed
            } else {
                JobStatus::Succeeded
            }
        );
        if row.status == JobStatus::Succeeded {
            assert_eq!(row.progress, 1.0);
        }
        assert!(!runner.cancel(row.id).await.unwrap());
    }
    assert!(runner.running().await.unwrap().is_empty());
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn dropping_runner_stops_workers_and_eventually_releases_lock() {
    let home = tempdir().unwrap();
    let (starts, mut started) = mpsc::unbounded_channel();
    let active = Arc::new(AtomicUsize::new(0));
    let runner = JobRunner::open_at(
        home.path(),
        WaitingHandler {
            starts,
            cleanup: mpsc::unbounded_channel().0,
            active: active.clone(),
            peak: Arc::new(AtomicUsize::new(0)),
        },
    )
    .unwrap();
    runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    started.recv().await.unwrap();
    drop(runner);
    let mut reopened = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            match JobRunner::open_at(home.path(), FixedOutcomes) {
                Ok(runner) => break runner,
                Err(JobError::AlreadyRunning) => tokio::time::sleep(Duration::from_millis(5)).await,
                Err(error) => std::panic::resume_unwind(Box::new(error)),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert_eq!(reopened.list().await.unwrap()[0].status, JobStatus::Paused);
    reopened.shutdown().await.unwrap();
}

#[async_trait]
impl JobHandler for PanicOnce {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            std::panic::resume_unwind(Box::new("synthetic worker panic"));
        }
        let _ = self.starts.send(execution.id());
        execution.cancel_token().cancelled().await;
        JobRunOutcome::Cancelled
    }
}

#[tokio::test]
async fn panicking_worker_fails_and_releases_its_slot() {
    let home = tempdir().unwrap();
    let (started, mut starts) = mpsc::unbounded_channel();
    let mut runner = JobRunner::open_at(
        home.path(),
        PanicOnce {
            calls: AtomicUsize::new(0),
            starts: started,
        },
    )
    .unwrap();
    let failed = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    let waiting = runner
        .enqueue(JobKind::McpRefresh, Ulid::generate())
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), starts.recv())
            .await
            .unwrap()
            .unwrap(),
        waiting
    );
    assert_eq!(
        runner
            .list()
            .await
            .unwrap()
            .iter()
            .find(|row| row.id == failed)
            .unwrap()
            .status,
        JobStatus::Failed
    );
    assert!(runner.cancel(waiting).await.unwrap());
    runner.shutdown().await.unwrap();
}
