//! Exercise the real queue lifecycle without starting any external service.
use std::{path::PathBuf, time::SystemTime};

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, ensure};
use async_trait::async_trait;
use thalion_core::tool::new_tool_id;
use thalion_core::{
    jobs::{JobExecution, JobHandler, JobRunOutcome, JobRunner},
    permission::{CallOrigin, Decision, DefaultPermissionService, PermissionService, UserAnswer},
    provider::ToolCall,
    store::{JobKind, JobOutcome, JobQueue, JobStatus},
    tool::{AccessKind, AccessRequest},
};
use tokio::sync::mpsc;

pub(super) const ID: &str = "z13-job-recovery";
pub(super) const RUNNER_ID: &str = "z14-job-runner";

struct RunnerHandler {
    permissions: Arc<DefaultPermissionService>,
    workspace: PathBuf,
    starts: mpsc::UnboundedSender<(String, JobKind, String, Decision, bool)>,
    cleanup: mpsc::UnboundedSender<String>,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

#[async_trait]
impl JobHandler for RunnerHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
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
        let _ = self.starts.send((
            execution.id().to_string(),
            execution.kind(),
            execution.attempt_id().to_string(),
            decision,
            grant,
        ));
        execution.cancel_token().cancelled().await;
        let _ = self.cleanup.send(execution.id().to_string());
        tokio::time::sleep(Duration::from_millis(40)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        JobRunOutcome::Cancelled
    }
}

pub(super) async fn recover(home: PathBuf, output: PathBuf) -> anyhow::Result<()> {
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let now = SystemTime::UNIX_EPOCH.into();
        let mut queue = JobQueue::open_at(&home)?;
        let id = queue.enqueue(JobKind::McpRefresh, new_tool_id().parse()?, now)?;
        queue.enqueue(JobKind::Scheduled, new_tool_id().parse()?, now)?;
        let previous = queue
            .claim()?
            .ok_or_else(|| anyhow::anyhow!("Missing first claim"))?;
        ensure!(previous.id == id && queue.report(&previous, 0.25)?);
        // Simulate an interruption without a graceful shutdown.
        drop(queue);
        let mut queue = JobQueue::open_at(&home)?;
        let reopened = queue.list()?;
        let started_automatically = queue.claim()?.is_some();
        ensure!(queue.resume(id)?);
        let resumed = queue
            .claim()?
            .ok_or_else(|| anyhow::anyhow!("Missing resumed claim"))?;
        ensure!(resumed.id == id && resumed.target == previous.target);
        let stale_accepted = queue.finish(&previous, JobOutcome::Failed)?;
        ensure!(queue.finish(&resumed, JobOutcome::Succeeded)?);
        let proof = serde_json::json!({
            "reopened": reopened,
            "started_automatically": started_automatically,
            "stale_accepted": stale_accepted,
        });
        std::fs::write(output.join("recovery.json"), serde_json::to_vec(&proof)?)?;
        Ok(())
    })
    .await?
}

pub(super) async fn run_runner(home: PathBuf, output: PathBuf) -> anyhow::Result<()> {
    let workspace = home.join("permission-workspace");
    std::fs::create_dir_all(&workspace)?;
    std::fs::write(workspace.join("note.txt"), "original")?;
    let permissions = Arc::new(DefaultPermissionService::new());
    let (starts, mut started) = mpsc::unbounded_channel();
    let (cleanup, mut cleaning) = mpsc::unbounded_channel();
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let handler = || RunnerHandler {
        permissions: permissions.clone(),
        workspace: workspace.clone(),
        starts: starts.clone(),
        cleanup: cleanup.clone(),
        active: active.clone(),
        peak: peak.clone(),
    };
    let mut runner = JobRunner::open_at(&home, handler()).context("runner open failed")?;
    let first = runner
        .enqueue(JobKind::Scheduled, new_tool_id().parse()?)
        .await?;
    let second = runner
        .enqueue(JobKind::McpRefresh, new_tool_id().parse()?)
        .await?;
    let _ = started.recv().await.context("first worker did not start")?;
    let _ = started
        .recv()
        .await
        .context("second worker did not start")?;
    ensure!(peak.load(Ordering::SeqCst) == 2 && runner.running().await?.len() == 2);
    let older = runner
        .enqueue(JobKind::MemoryExtract, new_tool_id().parse()?)
        .await?;
    let compact = runner
        .enqueue(JobKind::Compact, new_tool_id().parse()?)
        .await?;
    let cancel_started = tokio::time::Instant::now();
    let observing_cleanup = async {
        let cleaning_id = cleaning
            .recv()
            .await
            .context("cancelled worker skipped cleanup")?;
        ensure!(cleaning_id == first.to_string());
        ensure!(
            started.try_recv().is_err(),
            "a third worker started during cancellation cleanup"
        );
        anyhow::Ok(())
    };
    let (cancelled, observed) = tokio::join!(runner.cancel(first), observing_cleanup);
    ensure!(cancelled?, "first job was not cancelled");
    observed?;
    let cancel_ms = cancel_started.elapsed().as_millis();
    let priority = tokio::time::timeout(Duration::from_secs(1), started.recv())
        .await
        .context("priority job was not scheduled")?
        .context("runner event channel closed")?;
    ensure!(priority.0 == compact.to_string() && priority.1 == JobKind::Compact);
    ensure!(runner.cancel(second).await?, "second job was not cancelled");
    runner.stop_all().await?;
    ensure!(
        active.load(Ordering::SeqCst) == 0,
        "stop_all returned before worker cleanup"
    );
    let rows = runner.list().await?;
    ensure!(runner.running().await?.is_empty());
    ensure!(
        rows.iter()
            .find(|row| row.id == older)
            .is_some_and(|row| row.status == JobStatus::Cancelled)
    );

    while started.try_recv().is_ok() {}
    let idle = runner
        .enqueue(JobKind::Scheduled, new_tool_id().parse()?)
        .await?;
    ensure!(
        started
            .recv()
            .await
            .context("scheduler did not resume after stop_all")?
            .0
            == idle.to_string()
    );
    ensure!(runner.cancel(idle).await?);

    let retry = runner
        .enqueue(JobKind::Scheduled, new_tool_id().parse()?)
        .await?;
    let first_try = started
        .recv()
        .await
        .context("permission attempt did not start")?;
    ensure!(first_try.0 == retry.to_string() && matches!(first_try.3, Decision::AskUser { .. }));
    ensure!(
        first_try.4,
        "first attempt's session approval did not take effect"
    );
    runner.shutdown().await?;
    let mut reopened = JobRunner::open_at(&home, handler())?;
    ensure!(
        reopened
            .list()
            .await?
            .iter()
            .any(|row| row.id.to_string() == retry.to_string() && row.status == JobStatus::Paused)
    );
    ensure!(
        tokio::time::timeout(Duration::from_millis(60), started.recv())
            .await
            .is_err(),
        "reopened job started without resume"
    );
    ensure!(reopened.resume(retry).await?);
    let second_try = tokio::time::timeout(Duration::from_secs(1), started.recv())
        .await
        .context("retry attempt was not scheduled")?
        .context("runner event channel closed")?;
    ensure!(second_try.0 == retry.to_string() && second_try.2 != first_try.2);
    ensure!(matches!(second_try.3, Decision::AskUser { .. }));
    ensure!(second_try.4, "retry session approval did not take effect");
    reopened.shutdown().await?;

    let proof = serde_json::json!({
        "peak_workers": peak.load(Ordering::SeqCst),
        "compact_preempted_older": true,
        "cancel_ms": cancel_ms,
        "stop_all_cleaned": true,
        "runner_reusable": true,
        "restart_paused": true,
        "attempts_differ": first_try.2 != second_try.2,
        "first_decision": "ask_user",
        "first_attempt_grant": first_try.4,
        "retry_decision": "ask_user"
    });
    std::fs::write(output.join("runner.json"), serde_json::to_vec(&proof)?)?;
    Ok(())
}
