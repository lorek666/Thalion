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
use time::OffsetDateTime;
use tokio::sync::{Semaphore, mpsc, oneshot};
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

struct GatedCleanupHandler {
    starts: mpsc::UnboundedSender<(Ulid, JobKind)>,
    cleaning: mpsc::UnboundedSender<Ulid>,
    cleanup_gate: Arc<Semaphore>,
}

#[async_trait]
impl JobHandler for GatedCleanupHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        let _ = self.starts.send((execution.id(), execution.kind()));
        execution.cancel_token().cancelled().await;
        let _ = self.cleaning.send(execution.id());
        if let Ok(permit) = self.cleanup_gate.acquire().await {
            permit.forget();
        }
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

#[tokio::test]
async fn stop_all_starts_jobs_enqueued_during_worker_cleanup() {
    let home = tempdir().unwrap();
    let (starts, mut started) = mpsc::unbounded_channel();
    let (cleanups, mut cleaning) = mpsc::unbounded_channel();
    let cleanup_gate = Arc::new(Semaphore::new(0));
    let mut runner = JobRunner::open_at(
        home.path(),
        GatedCleanupHandler {
            starts,
            cleaning: cleanups,
            cleanup_gate: cleanup_gate.clone(),
        },
    )
    .unwrap();
    let active = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    assert_eq!(started.recv().await.unwrap().0, active);

    let queued_during_cleanup = {
        let stop = runner.stop_all();
        tokio::pin!(stop);
        tokio::select! {
            result = &mut stop => std::panic::resume_unwind(Box::new(format!(
                "stop_all returned before cleanup: {result:?}"
            ))),
            id = cleaning.recv() => assert_eq!(id.unwrap(), active),
        }
        let queued_during_cleanup = runner
            .enqueue(JobKind::Scheduled, Ulid::generate())
            .await
            .unwrap();
        cleanup_gate.add_permits(1);
        stop.as_mut().await.unwrap();
        queued_during_cleanup
    };

    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), started.recv())
            .await
            .unwrap()
            .unwrap()
            .0,
        queued_during_cleanup
    );
    cleanup_gate.add_permits(1);
    runner.cancel(queued_during_cleanup).await.unwrap();
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn repeated_stop_all_does_not_make_late_cancel_report_a_change() {
    let home = tempdir().unwrap();
    let (starts, mut started) = mpsc::unbounded_channel();
    let (cleanups, mut cleaning) = mpsc::unbounded_channel();
    let cleanup_gate = Arc::new(Semaphore::new(0));
    let mut runner = JobRunner::open_at(
        home.path(),
        GatedCleanupHandler {
            starts,
            cleaning: cleanups,
            cleanup_gate: cleanup_gate.clone(),
        },
    )
    .unwrap();
    let active = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    assert_eq!(started.recv().await.unwrap().0, active);

    let (first_stop_reply, first_stop_result) = oneshot::channel();
    runner
        .commands
        .send(actor::Command::Stop(false, Some(first_stop_reply)))
        .unwrap();
    assert_eq!(cleaning.recv().await.unwrap(), active);
    assert_eq!(
        runner
            .list()
            .await
            .unwrap()
            .iter()
            .find(|job| job.id == active)
            .unwrap()
            .status,
        JobStatus::Cancelled
    );

    let (cancel_reply, cancel_result) = oneshot::channel();
    runner
        .commands
        .send(actor::Command::Cancel(active, cancel_reply))
        .unwrap();
    let (second_stop_reply, second_stop_result) = oneshot::channel();
    runner
        .commands
        .send(actor::Command::Stop(false, Some(second_stop_reply)))
        .unwrap();

    cleanup_gate.add_permits(1);
    let (cancel, first_stop, second_stop) =
        tokio::join!(cancel_result, first_stop_result, second_stop_result,);
    runner.shutdown().await.unwrap();

    assert!(!cancel.unwrap().unwrap());
    first_stop.unwrap().unwrap();
    second_stop.unwrap().unwrap();
    let queue = crate::store::JobQueue::open_at(home.path()).unwrap();
    assert_eq!(queue.list().unwrap()[0].status, JobStatus::Cancelled);
}

#[tokio::test]
async fn repeated_cancel_reports_first_change_and_keeps_cancelled_on_shutdown() {
    let home = tempdir().unwrap();
    let (starts, mut started) = mpsc::unbounded_channel();
    let (cleanups, mut cleaning) = mpsc::unbounded_channel();
    let cleanup_gate = Arc::new(Semaphore::new(0));
    let mut runner = JobRunner::open_at(
        home.path(),
        GatedCleanupHandler {
            starts,
            cleaning: cleanups,
            cleanup_gate: cleanup_gate.clone(),
        },
    )
    .unwrap();
    let active = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    assert_eq!(started.recv().await.unwrap().0, active);

    let (first_cancel_reply, first_cancel_result) = oneshot::channel();
    runner
        .commands
        .send(actor::Command::Cancel(active, first_cancel_reply))
        .unwrap();
    let (second_cancel_reply, second_cancel_result) = oneshot::channel();
    runner
        .commands
        .send(actor::Command::Cancel(active, second_cancel_reply))
        .unwrap();
    assert_eq!(cleaning.recv().await.unwrap(), active);
    // A query sent after both cancels forms an actor-ordering barrier.
    assert_eq!(runner.list().await.unwrap()[0].status, JobStatus::Running);

    let (shutdown_reply, shutdown_result) = oneshot::channel();
    runner
        .commands
        .send(actor::Command::Stop(true, Some(shutdown_reply)))
        .unwrap();
    cleanup_gate.add_permits(1);
    let (first_cancel, second_cancel, shutdown) =
        tokio::join!(first_cancel_result, second_cancel_result, shutdown_result,);
    let thread = runner.thread.take().unwrap();
    tokio::task::spawn_blocking(move || thread.join())
        .await
        .unwrap()
        .unwrap();

    assert!(first_cancel.unwrap().unwrap());
    assert!(!second_cancel.unwrap().unwrap());
    shutdown.unwrap().unwrap();
    let queue = crate::store::JobQueue::open_at(home.path()).unwrap();
    assert_eq!(queue.list().unwrap()[0].status, JobStatus::Cancelled);
}

#[tokio::test]
async fn active_cancel_skips_database_pump_before_finishing_the_worker() {
    let home = tempdir().unwrap();
    let (starts, mut started) = mpsc::unbounded_channel();
    let (cleanups, mut cleaning) = mpsc::unbounded_channel();
    let cleanup_gate = Arc::new(Semaphore::new(0));
    let mut runner = JobRunner::open_at(
        home.path(),
        GatedCleanupHandler {
            starts,
            cleaning: cleanups,
            cleanup_gate: cleanup_gate.clone(),
        },
    )
    .unwrap();
    let active = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    assert_eq!(started.recv().await.unwrap().0, active);
    // Starting the handler does not mean the actor has finished its initial pump.
    runner.synchronize_actor().await.unwrap();

    let mut blocker =
        rusqlite::Connection::open(home.path().join(crate::store::DATABASE_FILE)).unwrap();
    blocker.busy_timeout(Duration::from_secs(2)).unwrap();
    let transaction = blocker
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();

    let (cancel_reply, cancel_result) = oneshot::channel();
    runner
        .commands
        .send(actor::Command::Cancel(active, cancel_reply))
        .unwrap();
    assert_eq!(cleaning.recv().await.unwrap(), active);

    let (query_entered, query_was_entered) = oneshot::channel();
    let (query_release, release_query) = std::sync::mpsc::channel();
    runner
        .commands
        .send(actor::Command::Query(Box::new(move |_| {
            let _ = query_entered.send(());
            let _ = release_query.recv();
        })))
        .unwrap();
    let query_was_entered = query_was_entered.await.is_ok();

    // Release every gate before asserting, so the regression cannot strand the actor.
    transaction.commit().unwrap();
    let _ = query_release.send(());
    cleanup_gate.add_permits(1);
    let cancel = cancel_result.await.unwrap();
    let shutdown = runner.shutdown().await;

    assert!(
        query_was_entered,
        "active Cancel performed a blocking database pump before receiving the next command"
    );
    assert!(cancel.unwrap());
    shutdown.unwrap();
    let queue = crate::store::JobQueue::open_at(home.path()).unwrap();
    assert_eq!(queue.list().unwrap()[0].status, JobStatus::Cancelled);
}

#[tokio::test]
async fn closing_rejects_cancel_and_stop_all_and_joins_repeated_shutdown() {
    let home = tempdir().unwrap();
    let (starts, mut started) = mpsc::unbounded_channel();
    let (cleanups, mut cleaning) = mpsc::unbounded_channel();
    let cleanup_gate = Arc::new(Semaphore::new(0));
    let mut runner = JobRunner::open_at(
        home.path(),
        GatedCleanupHandler {
            starts,
            cleaning: cleanups,
            cleanup_gate: cleanup_gate.clone(),
        },
    )
    .unwrap();
    let first = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    let second = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    let paused = runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    let running: std::collections::HashSet<_> = [
        started.recv().await.unwrap().0,
        started.recv().await.unwrap().0,
    ]
    .into_iter()
    .collect();
    assert_eq!(running.len(), 2);
    assert_eq!(running, [first, second].into_iter().collect());

    let (shutdown_reply, mut shutdown_result) = oneshot::channel();
    runner
        .commands
        .send(actor::Command::Stop(true, Some(shutdown_reply)))
        .unwrap();
    let cleaned: std::collections::HashSet<_> = [
        cleaning.recv().await.unwrap(),
        cleaning.recv().await.unwrap(),
    ]
    .into_iter()
    .collect();
    assert_eq!(cleaned, running);

    let (cancel_reply, cancel_result) = oneshot::channel();
    runner
        .commands
        .send(actor::Command::Cancel(paused, cancel_reply))
        .unwrap();
    let (stop_reply, stop_result) = oneshot::channel();
    runner
        .commands
        .send(actor::Command::Stop(false, Some(stop_reply)))
        .unwrap();
    let (repeat_reply, mut repeat_result) = oneshot::channel();
    runner
        .commands
        .send(actor::Command::Stop(true, Some(repeat_reply)))
        .unwrap();
    assert!(matches!(
        cancel_result.await.unwrap(),
        Err(JobError::Unavailable)
    ));
    assert!(matches!(
        stop_result.await.unwrap(),
        Err(JobError::Unavailable)
    ));

    assert_eq!(runner.list().await, Err(JobError::Unavailable));
    assert_eq!(
        shutdown_result.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    );
    assert_eq!(
        repeat_result.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    );
    cleanup_gate.add_permits(2);
    shutdown_result.await.unwrap().unwrap();
    repeat_result.await.unwrap().unwrap();
    let thread = runner.thread.take().unwrap();
    tokio::task::spawn_blocking(move || thread.join())
        .await
        .unwrap()
        .unwrap();

    let queue = crate::store::JobQueue::open_at(home.path()).unwrap();
    let rows = queue.list().unwrap();
    assert!(rows.iter().all(|row| row.status == JobStatus::Paused));
    assert_eq!(rows.len(), 3);
}

#[test]
fn runtime_shutdown_drops_worker_and_releases_runner_profile_lock() {
    let home = tempdir().unwrap();
    let (starts, mut started) = mpsc::unbounded_channel();
    let (cleanups, _cleaning) = mpsc::unbounded_channel();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let runner = runtime.block_on(async {
        let runner = JobRunner::open_at(
            home.path(),
            GatedCleanupHandler {
                starts,
                cleaning: cleanups,
                cleanup_gate: Arc::new(Semaphore::new(0)),
            },
        )
        .unwrap();
        runner
            .enqueue(JobKind::Scheduled, Ulid::generate())
            .await
            .unwrap();
        started.recv().await.unwrap();
        runner
    });
    drop(runtime);
    drop(runner);

    let started_at = std::time::Instant::now();
    let queue = loop {
        match crate::store::JobQueue::open_at(home.path()) {
            Ok(queue) => break queue,
            Err(JobError::AlreadyRunning) if started_at.elapsed() < Duration::from_secs(1) => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => std::panic::resume_unwind(Box::new(format!(
                "runner did not release its profile lock: {error}"
            ))),
        }
    };
    assert!(started_at.elapsed() < Duration::from_secs(1));
    assert_eq!(queue.list().unwrap()[0].status, JobStatus::Paused);
}

#[test]
fn runtime_exit_before_first_poll_pauses_the_claim_and_releases_the_lock() {
    let home = tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let runner =
        runtime.block_on(async { JobRunner::open_at(home.path(), FixedOutcomes).unwrap() });
    // Drive only the storage thread. The Tokio thread will never poll this worker.
    let (observed, running) = std::sync::mpsc::channel();
    runner
        .commands
        .send(actor::Command::Query(Box::new(|queue| {
            queue
                .enqueue(
                    JobKind::Scheduled,
                    Ulid::generate(),
                    OffsetDateTime::UNIX_EPOCH,
                )
                .unwrap();
        })))
        .unwrap();
    runner
        .commands
        .send(actor::Command::Query(Box::new(move |queue| {
            observed.send(queue.running().unwrap().len()).unwrap();
        })))
        .unwrap();
    assert_eq!(running.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
    drop(runtime);
    let began = std::time::Instant::now();
    while !runner.thread.as_ref().unwrap().is_finished() {
        assert!(began.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(5));
    }
    let store = crate::store::Store::open_at(home.path()).unwrap();
    let state: String = store
        .conn
        .query_row("SELECT status FROM jobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(state, "paused");
    assert!(JobQueue::reserve(home.path()).is_ok());
}

#[tokio::test]
async fn first_query_does_not_broadcast_persisted_job_history() {
    let home = tempdir().unwrap();
    let mut queue = crate::store::JobQueue::open_at(home.path()).unwrap();
    let paused = queue
        .enqueue(
            JobKind::Scheduled,
            Ulid::generate(),
            OffsetDateTime::UNIX_EPOCH,
        )
        .unwrap();
    queue.claim().unwrap().unwrap();
    queue.pause_all().unwrap();
    let completed = queue
        .enqueue(
            JobKind::MemoryExtract,
            Ulid::generate(),
            OffsetDateTime::UNIX_EPOCH,
        )
        .unwrap();
    let completion = queue.claim().unwrap().unwrap();
    assert_eq!(completion.id, completed);
    queue
        .finish(&completion, crate::store::JobOutcome::Succeeded)
        .unwrap();
    assert!(
        queue
            .list()
            .unwrap()
            .iter()
            .any(|row| row.id == paused && row.status == JobStatus::Paused)
    );
    drop(queue);

    let mut runner = JobRunner::open_at(
        home.path(),
        GatedCleanupHandler {
            starts: mpsc::unbounded_channel().0,
            cleaning: mpsc::unbounded_channel().0,
            cleanup_gate: Arc::new(Semaphore::new(0)),
        },
    )
    .unwrap();
    let mut events = runner.subscribe();
    runner.list().await.unwrap();
    runner.list().await.unwrap();
    assert!(matches!(
        events.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn enqueue_at_persists_the_supplied_utc_timestamp() {
    let home = tempdir().unwrap();
    let mut runner = JobRunner::open_at(home.path(), FixedOutcomes).unwrap();
    let created_at = OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap();
    let id = runner
        .enqueue_at(JobKind::Scheduled, Ulid::generate(), created_at)
        .await
        .unwrap();
    let store = crate::store::Store::open_at(home.path()).unwrap();
    let stored: String = store
        .conn
        .query_row(
            "SELECT created_at FROM jobs WHERE id=?1",
            [id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        stored,
        created_at
            .to_offset(time::UtcOffset::UTC)
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    );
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

#[tokio::test]
async fn failed_queue_claim_closes_runner_and_leaves_work_paused() {
    let home = tempdir().unwrap();
    let store = crate::store::Store::open_at(home.path()).unwrap();
    store
        .conn
        .execute_batch(
            "CREATE TRIGGER reject_job_claim BEFORE UPDATE OF status ON jobs
            WHEN NEW.status='running' BEGIN SELECT RAISE(ABORT, 'injected claim failure'); END;",
        )
        .unwrap();
    drop(store);

    let mut runner = JobRunner::open_at(home.path(), FixedOutcomes).unwrap();
    runner
        .enqueue(JobKind::Scheduled, Ulid::generate())
        .await
        .unwrap();
    assert!(matches!(runner.list().await, Err(JobError::Unavailable)));
    assert!(matches!(
        runner.shutdown().await,
        Err(JobError::Unavailable)
    ));

    let queue = crate::store::JobQueue::open_at(home.path()).unwrap();
    assert_eq!(queue.list().unwrap()[0].status, JobStatus::Paused);
}

#[tokio::test]
async fn failed_stop_transaction_still_stops_workers_and_preserves_recovery() {
    let home = tempdir().unwrap();
    let (starts, mut started) = mpsc::unbounded_channel();
    let (cleanup, mut cleaning) = mpsc::unbounded_channel();
    let active = Arc::new(AtomicUsize::new(0));
    let mut runner = JobRunner::open_at(
        home.path(),
        WaitingHandler {
            starts,
            cleanup,
            active: active.clone(),
            peak: Arc::new(AtomicUsize::new(0)),
        },
    )
    .unwrap();
    for _ in 0..3 {
        runner
            .enqueue(JobKind::Scheduled, Ulid::generate())
            .await
            .unwrap();
    }
    let ids = [
        started.recv().await.unwrap().0,
        started.recv().await.unwrap().0,
    ];
    let store = crate::store::Store::open_at(home.path()).unwrap();
    store
        .conn
        .execute_batch(
            "CREATE TRIGGER reject_stop BEFORE UPDATE OF status ON jobs
             WHEN OLD.status='queued' AND NEW.status='cancelled'
             BEGIN SELECT RAISE(ABORT, 'injected stop failure'); END;",
        )
        .unwrap();
    assert_eq!(runner.stop_all().await, Err(JobError::Unavailable));
    assert_eq!(active.load(Ordering::SeqCst), 0);
    for _ in 0..2 {
        assert!(ids.contains(&cleaning.try_recv().unwrap()));
    }
    assert!(started.try_recv().is_err());
    assert_eq!(runner.shutdown().await, Err(JobError::Unavailable));
    // Check before reopening the queue, which would itself pause interrupted jobs.
    let paused: i64 = store.conn.query_row(
        "SELECT count(*) FROM jobs WHERE status='paused' AND json_extract(payload_json,'$.attempt') IS NULL",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(paused, 3);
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
