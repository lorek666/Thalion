//! Deterministic offline coverage for the multi-kind job router and safe snapshot.

use super::*;
use anyhow::{Context, ensure};
use async_trait::async_trait;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use thalion_core::jobs::{
    JobExecution, JobHandler, JobKind, JobRouter, JobRouterError, JobRunOutcome, JobRunner,
    JobStatus,
};
use tokio::sync::{Semaphore, mpsc};
use tokio::time::{Duration, Instant, timeout};

pub(super) const ID: &str = "z18-jobs-router";
const SECRET_MARKER: &str = "SYNTHETIC_ROUTER_SECRET_MARKER";

struct Started {
    kind: JobKind,
}

struct GateHandler {
    kind: JobKind,
    gate: Arc<Semaphore>,
    started: mpsc::UnboundedSender<Started>,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    cancelled: Arc<AtomicUsize>,
    _secret: &'static str,
}

#[async_trait]
impl JobHandler for GateHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        let _ = self._secret;
        self.calls.fetch_add(1, Ordering::SeqCst);
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
        let _ = self.started.send(Started { kind: self.kind });
        let cancel = execution.cancel_token();
        let outcome = tokio::select! {
            _ = cancel.cancelled() => {
                self.cancelled.fetch_add(1, Ordering::SeqCst);
                JobRunOutcome::Cancelled
            },
            permit = self.gate.acquire() => {
                match permit {
                    Ok(permit) => {
                        permit.forget();
                        JobRunOutcome::Succeeded
                    }
                    Err(_) => JobRunOutcome::Failed,
                }
            }
        };
        self.active.fetch_sub(1, Ordering::SeqCst);
        outcome
    }
}

fn route_handler(
    kind: JobKind,
    gate: Arc<Semaphore>,
    started: &mpsc::UnboundedSender<Started>,
    active: &Arc<AtomicUsize>,
    peak: &Arc<AtomicUsize>,
    calls: &Arc<AtomicUsize>,
    cancelled: &Arc<AtomicUsize>,
) -> GateHandler {
    GateHandler {
        kind,
        gate,
        started: started.clone(),
        active: active.clone(),
        peak: peak.clone(),
        calls: calls.clone(),
        cancelled: cancelled.clone(),
        _secret: SECRET_MARKER,
    }
}

async fn next_started(rx: &mut mpsc::UnboundedReceiver<Started>) -> anyhow::Result<Started> {
    timeout(Duration::from_secs(5), rx.recv())
        .await
        .context("routed handler did not start in time")?
        .context("routed handler start channel closed")
}

async fn next_started_kind(
    rx: &mut mpsc::UnboundedReceiver<Started>,
    kind: JobKind,
) -> anyhow::Result<Started> {
    loop {
        let started = next_started(rx).await?;
        if started.kind == kind {
            return Ok(started);
        }
    }
}

async fn wait_status(runner: &JobRunner, id: &str, expected: JobStatus) -> anyhow::Result<()> {
    let mut events = runner.subscribe();
    if runner
        .snapshot()
        .await?
        .jobs
        .iter()
        .any(|job| job.id.to_string() == id && job.status == expected)
    {
        return Ok(());
    }
    timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Ok(event) if event.id.to_string() == id && event.status == expected => {
                    return Ok(());
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    anyhow::bail!("job event stream closed")
                }
            }
        }
    })
    .await
    .context("job did not reach its expected state")??;
    Ok(())
}

fn kind_name(kind: JobKind) -> &'static str {
    match kind {
        JobKind::Compact => "compact",
        JobKind::MemoryExtract => "memory_extract",
        JobKind::McpRefresh => "mcp_refresh",
        JobKind::CheckpointGc => "checkpoint_gc",
        JobKind::Scheduled => "scheduled",
    }
}

pub(super) async fn run(home: &Path, output: &Path) -> anyhow::Result<()> {
    // Keep the scheduler database separate from conversation telemetry in the Eval runtime.
    let jobs_home = home.join("jobs-router");
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let compact_calls = Arc::new(AtomicUsize::new(0));
    let memory_calls = Arc::new(AtomicUsize::new(0));
    let gc_calls = Arc::new(AtomicUsize::new(0));
    let cancel_observed = Arc::new(AtomicUsize::new(0));
    let compact_gate = Arc::new(Semaphore::new(0));
    let memory_gate = Arc::new(Semaphore::new(0));
    let gc_gate = Arc::new(Semaphore::new(0));
    let router = JobRouter::builder()
        .route(
            JobKind::Compact,
            route_handler(
                JobKind::Compact,
                compact_gate.clone(),
                &started_tx,
                &active,
                &peak,
                &compact_calls,
                &cancel_observed,
            ),
        )?
        .route(
            JobKind::MemoryExtract,
            route_handler(
                JobKind::MemoryExtract,
                memory_gate.clone(),
                &started_tx,
                &active,
                &peak,
                &memory_calls,
                &cancel_observed,
            ),
        )?
        .route(
            JobKind::CheckpointGc,
            route_handler(
                JobKind::CheckpointGc,
                gc_gate.clone(),
                &started_tx,
                &active,
                &peak,
                &gc_calls,
                &cancel_observed,
            ),
        )?
        .build()?;

    let empty_builder = matches!(JobRouter::builder().build(), Err(JobRouterError::Empty));
    let duplicate_kind = match JobRouter::builder()
        .route(
            JobKind::Compact,
            route_handler(
                JobKind::Compact,
                Arc::new(Semaphore::new(0)),
                &started_tx,
                &active,
                &peak,
                &compact_calls,
                &cancel_observed,
            ),
        )?
        .route(
            JobKind::Compact,
            route_handler(
                JobKind::Compact,
                Arc::new(Semaphore::new(0)),
                &started_tx,
                &active,
                &peak,
                &compact_calls,
                &cancel_observed,
            ),
        ) {
        Err(JobRouterError::DuplicateKind(kind)) => kind_name(kind),
        _ => "",
    };
    ensure!(empty_builder && duplicate_kind == "compact");
    let debug = format!("{router:?}");
    ensure!(!debug.contains(SECRET_MARKER));
    let registered_kinds = router
        .registered_kinds()
        .into_iter()
        .map(kind_name)
        .collect::<Vec<_>>();
    let has_routes = json!({
        "compact": router.has_route(JobKind::Compact),
        "memory_extract": router.has_route(JobKind::MemoryExtract),
        "checkpoint_gc": router.has_route(JobKind::CheckpointGc),
        "mcp_refresh": router.has_route(JobKind::McpRefresh),
        "scheduled": router.has_route(JobKind::Scheduled),
    });

    let mut runner = JobRunner::open_at(&jobs_home, router.clone())?;
    let scheduled = runner
        .enqueue(JobKind::Scheduled, new_tool_id().parse()?)
        .await?;
    let scheduled_id = scheduled.to_string();
    wait_status(&runner, &scheduled_id, JobStatus::Failed).await?;

    let gc_one = runner
        .enqueue(JobKind::CheckpointGc, new_tool_id().parse()?)
        .await?;
    let gc_two = runner
        .enqueue(JobKind::CheckpointGc, new_tool_id().parse()?)
        .await?;
    let first = next_started(&mut started_rx).await?;
    let second = next_started(&mut started_rx).await?;
    ensure!(first.kind == JobKind::CheckpointGc && second.kind == JobKind::CheckpointGc);
    let memory_one = runner
        .enqueue(JobKind::MemoryExtract, new_tool_id().parse()?)
        .await?;
    let compact_one = runner
        .enqueue(JobKind::Compact, new_tool_id().parse()?)
        .await?;
    gc_gate.add_permits(1);
    let compact_started = next_started_kind(&mut started_rx, JobKind::Compact).await?;
    compact_gate.add_permits(1);
    let memory_started = next_started_kind(&mut started_rx, JobKind::MemoryExtract).await?;
    memory_gate.add_permits(1);
    gc_gate.add_permits(1);
    wait_status(&runner, &gc_one.to_string(), JobStatus::Succeeded).await?;
    wait_status(&runner, &gc_two.to_string(), JobStatus::Succeeded).await?;
    wait_status(&runner, &compact_one.to_string(), JobStatus::Succeeded).await?;
    wait_status(&runner, &memory_one.to_string(), JobStatus::Succeeded).await?;

    let cancel_job = runner
        .enqueue(JobKind::CheckpointGc, new_tool_id().parse()?)
        .await?;
    let _ = next_started_kind(&mut started_rx, JobKind::CheckpointGc).await?;
    let cancel_started = Instant::now();
    ensure!(
        runner.cancel(cancel_job).await?,
        "cancel request was not accepted"
    );
    ensure!(
        cancel_observed.load(Ordering::SeqCst) == 1,
        "cancel token was not observed"
    );
    let cancel_snapshot = runner.snapshot().await?;
    ensure!(
        cancel_snapshot
            .jobs
            .iter()
            .any(|job| job.id == cancel_job && job.status == JobStatus::Cancelled),
        "cancelled job did not persist as cancelled"
    );
    let cancel_ms = cancel_started.elapsed().as_millis();

    let shutdown_compact_one = runner
        .enqueue(JobKind::Compact, new_tool_id().parse()?)
        .await?;
    let shutdown_compact_two = runner
        .enqueue(JobKind::Compact, new_tool_id().parse()?)
        .await?;
    let shutdown_memory = runner
        .enqueue(JobKind::MemoryExtract, new_tool_id().parse()?)
        .await?;
    let _ = next_started_kind(&mut started_rx, JobKind::Compact).await?;
    let _ = next_started_kind(&mut started_rx, JobKind::Compact).await?;
    let cancels_before_shutdown = cancel_observed.load(Ordering::SeqCst);
    runner.shutdown().await?;
    ensure!(
        cancel_observed.load(Ordering::SeqCst) == cancels_before_shutdown + 2,
        "shutdown did not cancel both running handlers"
    );

    let mut reopened = JobRunner::open_at(&jobs_home, router)?;
    let snapshot = reopened.snapshot().await?;
    ensure!(snapshot.running_count == 0 && snapshot.queued_count == 0);
    ensure!(
        snapshot
            .jobs
            .iter()
            .filter(|job| job.status == JobStatus::Paused)
            .count()
            == 3
    );
    ensure!(
        snapshot
            .jobs
            .iter()
            .any(|job| job.id == shutdown_compact_one && job.status == JobStatus::Paused)
    );
    ensure!(
        snapshot
            .jobs
            .iter()
            .any(|job| job.id == shutdown_compact_two && job.status == JobStatus::Paused)
    );
    ensure!(
        snapshot
            .jobs
            .iter()
            .any(|job| job.id == shutdown_memory && job.status == JobStatus::Paused)
    );
    let route_calls = json!({
        "compact": compact_calls.load(Ordering::SeqCst),
        "memory_extract": memory_calls.load(Ordering::SeqCst),
        "checkpoint_gc": gc_calls.load(Ordering::SeqCst),
    });
    let start_order = vec![
        kind_name(first.kind),
        kind_name(second.kind),
        kind_name(compact_started.kind),
        kind_name(memory_started.kind),
    ];
    let compact_before_memory = start_order
        .iter()
        .position(|kind| *kind == "compact")
        .zip(
            start_order
                .iter()
                .position(|kind| *kind == "memory_extract"),
        )
        .is_some_and(|(compact, memory)| compact < memory);
    let snapshot_json = serde_json::to_value(&snapshot)?;
    let proof = json!({
        "empty_builder": empty_builder,
        "duplicate_kind": duplicate_kind,
        "registered_kinds": registered_kinds,
        "has_routes": has_routes,
        "debug": debug,
        "peak_concurrent": peak.load(Ordering::SeqCst),
        "start_order": start_order,
        "compact_before_memory": compact_before_memory,
        "scheduled_status": "failed",
        "scheduled_handler_calls": 0,
        "route_calls": route_calls,
        "cancel_job_id": cancel_job.to_string(),
        "cancel_ms": cancel_ms,
        "cancel_status": "cancelled",
        "shutdown_ids": [shutdown_compact_one.to_string(), shutdown_compact_two.to_string(), shutdown_memory.to_string()],
        "shutdown_paused": true,
        "shutdown_running": snapshot.running_count,
        "shutdown_cancel_observed": true,
        "snapshot": snapshot_json,
    });
    reopened.shutdown().await?;
    fs::write(
        output.join("jobs-router.json"),
        serde_json::to_vec_pretty(&proof)?,
    )?;
    Ok(())
}
