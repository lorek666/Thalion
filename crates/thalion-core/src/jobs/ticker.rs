//! Application-lifetime scheduling for persisted local cron definitions.

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

use async_trait::async_trait;
use serde::ser::{Serialize, SerializeStruct, Serializer};
use time::{OffsetDateTime, PrimitiveDateTime};
use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast, mpsc, oneshot};
use ulid::Ulid;

use crate::{
    store::{JobError, JobKind, MissedSummary, ScheduledJobError, ScheduledJobStore},
    tool::CancelToken,
};

use super::JobRunner;

/// A single local wall-clock and UTC observation from the host application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduleNow {
    /// Local wall-clock value used by cron rules.
    pub local: PrimitiveDateTime,
    /// UTC timestamp used by the job queue.
    pub utc: OffsetDateTime,
}

/// A fixed error code for host wall-clock failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScheduleClockError {
    /// The host could not determine the current local and UTC times.
    #[error("schedule clock unavailable")]
    Unavailable,
}

/// Supplies application-local wall-clock time without depending on local-offset support.
pub trait ScheduleClock: Send + Sync + 'static {
    /// Read local wall-clock and UTC time, or return a fixed safe error.
    fn now(&self) -> Result<ScheduleNow, ScheduleClockError>;
}

impl<T: ScheduleClock + ?Sized> ScheduleClock for Arc<T> {
    fn now(&self) -> Result<ScheduleNow, ScheduleClockError> {
        (**self).now()
    }
}

/// Asynchronous sink that queues a job with its schedule identifier as the target.
#[async_trait]
pub trait JobEnqueuer: Send + Sync + 'static {
    /// Enqueue a registered kind using a stable schedule reference.
    async fn enqueue_at(
        &self,
        kind: JobKind,
        target: Ulid,
        created_at: OffsetDateTime,
    ) -> Result<Ulid, JobError>;
}

#[async_trait]
impl JobEnqueuer for JobRunner {
    async fn enqueue_at(
        &self,
        kind: JobKind,
        target: Ulid,
        created_at: OffsetDateTime,
    ) -> Result<Ulid, JobError> {
        JobRunner::enqueue_at(self, kind, target, created_at).await
    }
}

#[async_trait]
impl<T: JobEnqueuer + ?Sized> JobEnqueuer for Arc<T> {
    async fn enqueue_at(
        &self,
        kind: JobKind,
        target: Ulid,
        created_at: OffsetDateTime,
    ) -> Result<Ulid, JobError> {
        (**self).enqueue_at(kind, target, created_at).await
    }
}

/// A fixed error code from the scheduled side-effect approval host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SideEffectGateError {
    /// The host could not make an approval decision.
    #[error("side-effect approval unavailable")]
    Unavailable,
}

/// Host approval gate used before automatically queueing side-effecting schedules.
#[async_trait]
pub trait ScheduledSideEffectGate: Send + Sync + 'static {
    /// Approve one safe schedule reference; implementations must observe cancellation.
    async fn approve(
        &self,
        id: Ulid,
        kind: JobKind,
        cancel: CancelToken,
    ) -> Result<bool, SideEffectGateError>;
}

#[async_trait]
impl<T: ScheduledSideEffectGate + ?Sized> ScheduledSideEffectGate for Arc<T> {
    async fn approve(
        &self,
        id: Ulid,
        kind: JobKind,
        cancel: CancelToken,
    ) -> Result<bool, SideEffectGateError> {
        (**self).approve(id, kind, cancel).await
    }
}

/// Default fail-closed policy for schedules marked as having side effects.
#[derive(Debug, Clone, Copy, Default)]
pub struct DenySideEffects;

#[async_trait]
impl ScheduledSideEffectGate for DenySideEffects {
    async fn approve(
        &self,
        _id: Ulid,
        _kind: JobKind,
        _cancel: CancelToken,
    ) -> Result<bool, SideEffectGateError> {
        Ok(false)
    }
}

/// Validated periodic tick settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduleTickerConfig {
    tick_interval: Duration,
    missed_cap: u32,
}

impl ScheduleTickerConfig {
    /// Construct settings with a positive period and missed-run cap.
    pub fn new(tick_interval: Duration, missed_cap: u32) -> Result<Self, ScheduledTickError> {
        if tick_interval.is_zero() || missed_cap == 0 {
            return Err(ScheduledTickError::InvalidConfig);
        }
        Ok(Self {
            tick_interval,
            missed_cap,
        })
    }
}

/// Fixed, non-sensitive errors returned by the scheduled tick runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScheduledTickError {
    /// Tick period or missed-run cap was zero.
    #[error("invalid schedule ticker configuration")]
    InvalidConfig,
    /// The host clock could not supply a current time.
    #[error("schedule clock unavailable")]
    ClockUnavailable,
    /// The scheduled-job store is no longer available.
    #[error("scheduled job store unavailable")]
    StoreUnavailable,
    /// Persisted scheduled-job data failed validation.
    #[error("scheduled job data is invalid")]
    StoreInvalidData,
    /// No further matching schedule time is representable.
    #[error("scheduled job time is out of range")]
    StoreTimeOutOfRange,
    /// The storage worker could not be started or joined.
    #[error("scheduled job worker unavailable")]
    WorkerUnavailable,
    /// The ticker has already been shut down.
    #[error("scheduled ticker is closed")]
    Closed,
}

impl From<ScheduledJobError> for ScheduledTickError {
    fn from(error: ScheduledJobError) -> Self {
        match error {
            ScheduledJobError::Unavailable => Self::StoreUnavailable,
            ScheduledJobError::InvalidName
            | ScheduledJobError::InvalidCron
            | ScheduledJobError::LimitReached
            | ScheduledJobError::CorruptData => Self::StoreInvalidData,
            ScheduledJobError::TimeOutOfRange => Self::StoreTimeOutOfRange,
        }
    }
}

/// Safe, broadcast event emitted by the schedule ticker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleTickEvent {
    /// Startup or tick reconciliation recorded missed occurrences.
    Missed { summary: MissedSummary },
    /// A schedule was queued for its registered job kind.
    Enqueued { id: Ulid, kind: JobKind },
    /// A side-effecting schedule was denied by the approval gate.
    SideEffectDenied { id: Ulid, kind: JobKind },
    /// The approval gate failed with a fixed safe error code.
    SideEffectGateFailed { id: Ulid, kind: JobKind },
    /// Shutdown cancelled an in-flight side-effect approval request.
    SideEffectCancelled { id: Ulid, kind: JobKind },
    /// The job queue rejected one schedule.
    EnqueueFailed {
        id: Ulid,
        kind: JobKind,
        error: JobError,
    },
    /// A tick operation failed with a fixed safe error code.
    TickError { error: ScheduledTickError },
}

impl Serialize for ScheduledTickError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(match self {
            Self::InvalidConfig => "invalid_config",
            Self::ClockUnavailable => "clock_unavailable",
            Self::StoreUnavailable => "store_unavailable",
            Self::StoreInvalidData => "store_invalid_data",
            Self::StoreTimeOutOfRange => "store_time_out_of_range",
            Self::WorkerUnavailable => "worker_unavailable",
            Self::Closed => "closed",
        })
    }
}

impl Serialize for ScheduleTickEvent {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("ScheduleTickEvent", 4)?;
        match self {
            Self::Missed { summary } => {
                state.serialize_field("kind", "missed")?;
                state.serialize_field("total_added", &summary.total_added)?;
                state.serialize_field(
                    "schedules",
                    &summary
                        .schedules
                        .iter()
                        .map(|item| (item.id, item.added, item.capped, item.total))
                        .collect::<Vec<_>>(),
                )?;
            }
            Self::Enqueued { id, kind } => {
                state.serialize_field("kind", "enqueued")?;
                state.serialize_field("id", id)?;
                state.serialize_field("job_kind", kind)?;
            }
            Self::SideEffectDenied { id, kind } => {
                state.serialize_field("kind", "side_effect_denied")?;
                state.serialize_field("id", id)?;
                state.serialize_field("job_kind", kind)?;
            }
            Self::SideEffectGateFailed { id, kind } => {
                state.serialize_field("kind", "side_effect_gate_failed")?;
                state.serialize_field("id", id)?;
                state.serialize_field("job_kind", kind)?;
            }
            Self::SideEffectCancelled { id, kind } => {
                state.serialize_field("kind", "side_effect_cancelled")?;
                state.serialize_field("id", id)?;
                state.serialize_field("job_kind", kind)?;
            }
            Self::EnqueueFailed { id, kind, error } => {
                state.serialize_field("kind", "enqueue_failed")?;
                state.serialize_field("id", id)?;
                state.serialize_field("job_kind", kind)?;
                state.serialize_field("error", &job_error_code(*error))?;
            }
            Self::TickError { error } => {
                state.serialize_field("kind", "tick_error")?;
                state.serialize_field("error", error)?;
            }
        }
        state.end()
    }
}

impl fmt::Display for ScheduleTickEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missed { summary } => write!(formatter, "missed:{}", summary.total_added),
            Self::Enqueued { id, .. } => write!(formatter, "enqueued:{id}"),
            Self::SideEffectDenied { id, .. } => write!(formatter, "side_effect_denied:{id}"),
            Self::SideEffectGateFailed { id, .. } => {
                write!(formatter, "side_effect_gate_failed:{id}")
            }
            Self::SideEffectCancelled { id, .. } => write!(formatter, "side_effect_cancelled:{id}"),
            Self::EnqueueFailed { id, error, .. } => {
                write!(formatter, "enqueue_failed:{id}:{}", job_error_code(*error))
            }
            Self::TickError { error } => write!(formatter, "tick_error:{error}"),
        }
    }
}

impl Serialize for TickReport {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("TickReport", 7)?;
        state.serialize_field("missed_total", &self.missed.total_added)?;
        state.serialize_field("claimed", &self.claimed)?;
        state.serialize_field("enqueued", &self.enqueued)?;
        state.serialize_field("side_effect_denied", &self.side_effect_denied)?;
        state.serialize_field(
            "enqueue_failed",
            &self
                .enqueue_failed
                .iter()
                .map(|(id, error)| (*id, job_error_code(*error)))
                .collect::<Vec<_>>(),
        )?;
        state.serialize_field("side_effect_gate_failed", &self.side_effect_gate_failed)?;
        state.serialize_field("cancelled", &self.cancelled)?;
        state.end()
    }
}

impl fmt::Display for TickReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "tick:claimed={},enqueued={},missed={}",
            self.claimed,
            self.enqueued.len(),
            self.missed.total_added
        )
    }
}

fn job_error_code(error: JobError) -> &'static str {
    match error {
        JobError::AlreadyRunning => "already_running",
        JobError::Unavailable => "unavailable",
    }
}

/// Safe result of one periodic tick.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TickReport {
    /// Missed occurrences recorded before any due jobs were claimed.
    pub missed: MissedSummary,
    /// Number of schedules atomically claimed for this tick.
    pub claimed: usize,
    /// Schedule identifiers successfully placed on the job queue.
    pub enqueued: Vec<Ulid>,
    /// Schedule identifiers denied by the side-effect gate.
    pub side_effect_denied: Vec<Ulid>,
    /// Safe job-queue errors for schedules that failed to enqueue.
    pub enqueue_failed: Vec<(Ulid, JobError)>,
    /// Schedule identifiers whose approval gate failed.
    pub side_effect_gate_failed: Vec<Ulid>,
    /// Schedule identifiers left unqueued when shutdown cancelled a gate wait.
    pub cancelled: Vec<Ulid>,
}

/// Non-blocking control surface for one scheduled-job SQLite worker.
struct StoreWorker {
    commands: mpsc::UnboundedSender<StoreCommand>,
    thread: Mutex<Option<JoinHandle<()>>>,
    shutdown_lock: AsyncMutex<()>,
    closed: AtomicBool,
}

enum StoreCommand {
    Reconcile {
        now: ScheduleNow,
        cap: u32,
        reply: oneshot::Sender<Result<MissedSummary, ScheduledTickError>>,
    },
    Claim {
        now: ScheduleNow,
        reply: oneshot::Sender<Result<Vec<crate::store::ScheduledJob>, ScheduledTickError>>,
    },
    Shutdown(Option<oneshot::Sender<()>>),
}

impl StoreWorker {
    async fn open(home: PathBuf) -> Result<Arc<Self>, ScheduledTickError> {
        let (commands, receiver) = mpsc::unbounded_channel();
        let (ready_sender, ready_receiver) = oneshot::channel();
        let thread = std::thread::Builder::new()
            .name("thalion-scheduled-jobs".into())
            .spawn(move || store_thread(home, receiver, ready_sender))
            .map_err(|_| ScheduledTickError::WorkerUnavailable)?;
        match ready_receiver.await {
            Ok(Ok(())) => Ok(Arc::new(Self {
                commands,
                thread: Mutex::new(Some(thread)),
                shutdown_lock: AsyncMutex::new(()),
                closed: AtomicBool::new(false),
            })),
            Ok(Err(error)) => {
                let _ = tokio::task::spawn_blocking(move || thread.join()).await;
                Err(error)
            }
            Err(_) => {
                let _ = tokio::task::spawn_blocking(move || thread.join()).await;
                Err(ScheduledTickError::WorkerUnavailable)
            }
        }
    }

    async fn reconcile(
        &self,
        now: ScheduleNow,
        cap: u32,
    ) -> Result<MissedSummary, ScheduledTickError> {
        let (reply, result) = oneshot::channel();
        self.commands
            .send(StoreCommand::Reconcile { now, cap, reply })
            .map_err(|_| ScheduledTickError::WorkerUnavailable)?;
        result
            .await
            .map_err(|_| ScheduledTickError::WorkerUnavailable)?
    }

    async fn claim(
        &self,
        now: ScheduleNow,
    ) -> Result<Vec<crate::store::ScheduledJob>, ScheduledTickError> {
        let (reply, result) = oneshot::channel();
        self.commands
            .send(StoreCommand::Claim { now, reply })
            .map_err(|_| ScheduledTickError::WorkerUnavailable)?;
        result
            .await
            .map_err(|_| ScheduledTickError::WorkerUnavailable)?
    }

    async fn shutdown(&self) -> Result<(), ScheduledTickError> {
        let _guard = self.shutdown_lock.lock().await;
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }

        let (reply, result) = oneshot::channel();
        let sent = self
            .commands
            .send(StoreCommand::Shutdown(Some(reply)))
            .is_ok();
        let acknowledged = sent && result.await.is_ok();
        let thread = self
            .thread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let joined = if let Some(thread) = thread {
            tokio::task::spawn_blocking(move || thread.join())
                .await
                .is_ok_and(|result| result.is_ok())
        } else {
            true
        };
        if acknowledged && joined {
            Ok(())
        } else {
            Err(ScheduledTickError::WorkerUnavailable)
        }
    }
}

impl Drop for StoreWorker {
    fn drop(&mut self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let _ = self.commands.send(StoreCommand::Shutdown(None));
        }
    }
}

fn store_thread(
    home: PathBuf,
    mut commands: mpsc::UnboundedReceiver<StoreCommand>,
    ready: oneshot::Sender<Result<(), ScheduledTickError>>,
) {
    let mut store = match ScheduledJobStore::open_at(&home) {
        Ok(store) => store,
        Err(error) => {
            let _ = ready.send(Err(error.into()));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        return;
    }
    while let Some(command) = commands.blocking_recv() {
        match command {
            StoreCommand::Reconcile { now, cap, reply } => {
                let result = store
                    .reconcile_missed(now.local, now.utc, cap)
                    .map_err(Into::into);
                let _ = reply.send(result);
            }
            StoreCommand::Claim { now, reply } => {
                let result = store.claim_due(now.local, now.utc).map_err(Into::into);
                let _ = reply.send(result);
            }
            StoreCommand::Shutdown(reply) => {
                if let Some(reply) = reply {
                    let _ = reply.send(());
                }
                break;
            }
        }
    }
}

struct TickerInner {
    worker: Arc<StoreWorker>,
    clock: Arc<dyn ScheduleClock>,
    enqueuer: Arc<dyn JobEnqueuer>,
    gate: Arc<dyn ScheduledSideEffectGate>,
    config: ScheduleTickerConfig,
    cancel: CancelToken,
    wake: Notify,
    events: broadcast::Sender<ScheduleTickEvent>,
}

impl fmt::Debug for TickerInner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ScheduleTicker")
            .field("config", &self.config)
            .field("closed", &self.worker.closed.load(Ordering::Acquire))
            .finish()
    }
}

/// Owns one scheduled-job storage worker and provides deterministic single ticks.
pub struct ScheduleTicker {
    inner: Arc<TickerInner>,
}

impl fmt::Debug for ScheduleTicker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.inner, formatter)
    }
}

impl fmt::Display for ScheduleTicker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("schedule ticker")
    }
}

impl Serialize for ScheduleTicker {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("ScheduleTicker", 2)?;
        state.serialize_field("closed", &self.inner.worker.closed.load(Ordering::Acquire))?;
        state.serialize_field(
            "tick_interval_ms",
            &self.inner.config.tick_interval.as_millis(),
        )?;
        state.end()
    }
}

impl ScheduleTicker {
    /// Open the scheduled-job store on a dedicated thread with fail-closed approvals.
    pub async fn open_at(
        home: impl AsRef<Path>,
        clock: impl ScheduleClock,
        enqueuer: impl JobEnqueuer,
        config: ScheduleTickerConfig,
    ) -> Result<Self, ScheduledTickError> {
        Self::open_with_gate(home, clock, enqueuer, DenySideEffects, config).await
    }

    /// Open the scheduled-job store with an explicit side-effect approval gate.
    pub async fn open_with_gate(
        home: impl AsRef<Path>,
        clock: impl ScheduleClock,
        enqueuer: impl JobEnqueuer,
        gate: impl ScheduledSideEffectGate,
        config: ScheduleTickerConfig,
    ) -> Result<Self, ScheduledTickError> {
        let worker = StoreWorker::open(home.as_ref().to_path_buf()).await?;
        let (events, _) = broadcast::channel(128);
        Ok(Self {
            inner: Arc::new(TickerInner {
                worker,
                clock: Arc::new(clock),
                enqueuer: Arc::new(enqueuer),
                gate: Arc::new(gate),
                config,
                cancel: CancelToken::new(),
                wake: Notify::new(),
                events,
            }),
        })
    }

    /// Subscribe to redacted scheduling events.
    pub fn subscribe(&self) -> broadcast::Receiver<ScheduleTickEvent> {
        self.inner.events.subscribe()
    }

    /// Wake a running ticker so it checks schedules promptly.
    pub fn wake(&self) {
        self.inner.wake.notify_one();
    }

    /// Record startup misses only; this method never claims or enqueues work.
    pub async fn reconcile_startup(&self) -> Result<MissedSummary, ScheduledTickError> {
        self.ensure_open()?;
        let now = self.read_now()?;
        match self
            .inner
            .worker
            .reconcile(now, self.inner.config.missed_cap)
            .await
        {
            Ok(summary) => {
                emit_missed(&self.inner.events, &summary);
                Ok(summary)
            }
            Err(error) => {
                emit_error(&self.inner.events, error);
                Err(error)
            }
        }
    }

    /// Reconcile missed occurrences before claiming and enqueueing current due schedules.
    pub async fn tick_once(&self) -> Result<TickReport, ScheduledTickError> {
        self.tick_with_cancel(&self.inner.cancel).await
    }

    /// Start one background loop after startup-only missed-run reconciliation.
    pub async fn start(mut self) -> Result<ScheduledTickRunner, ScheduledTickError> {
        if let Err(error) = self.reconcile_startup().await {
            let _ = self.shutdown().await;
            return Err(error);
        }
        let inner = self.inner.clone();
        let task_inner = inner.clone();
        let task = tokio::spawn(async move { run_ticks(task_inner).await });
        Ok(ScheduledTickRunner {
            inner,
            task: Some(task),
        })
    }

    /// Stop this ticker and wait for its SQLite worker to close.
    pub async fn shutdown(&mut self) -> Result<(), ScheduledTickError> {
        self.inner.cancel.cancel();
        self.inner.wake.notify_one();
        self.inner.worker.shutdown().await
    }

    fn ensure_open(&self) -> Result<(), ScheduledTickError> {
        if self.inner.worker.closed.load(Ordering::Acquire) {
            Err(ScheduledTickError::Closed)
        } else {
            Ok(())
        }
    }

    fn read_now(&self) -> Result<ScheduleNow, ScheduledTickError> {
        self.inner.clock.now().map_err(|_| {
            emit_error(&self.inner.events, ScheduledTickError::ClockUnavailable);
            ScheduledTickError::ClockUnavailable
        })
    }

    async fn tick_with_cancel(
        &self,
        cancel: &CancelToken,
    ) -> Result<TickReport, ScheduledTickError> {
        self.ensure_open()?;
        if cancel.is_cancelled() {
            return Err(ScheduledTickError::Closed);
        }
        let now = self.read_now()?;
        let missed = match self
            .inner
            .worker
            .reconcile(now, self.inner.config.missed_cap)
            .await
        {
            Ok(summary) => summary,
            Err(error) => {
                emit_error(&self.inner.events, error);
                return Err(error);
            }
        };
        emit_missed(&self.inner.events, &missed);
        if cancel.is_cancelled() {
            return Err(ScheduledTickError::Closed);
        }
        let due = match self.inner.worker.claim(now).await {
            Ok(jobs) => jobs,
            Err(error) => {
                emit_error(&self.inner.events, error);
                return Err(error);
            }
        };
        let mut report = TickReport {
            missed,
            claimed: due.len(),
            ..TickReport::default()
        };

        for job in due {
            if cancel.is_cancelled() {
                report.cancelled.push(job.id);
                if job.has_side_effects {
                    let _ = self
                        .inner
                        .events
                        .send(ScheduleTickEvent::SideEffectCancelled {
                            id: job.id,
                            kind: job.kind,
                        });
                }
                continue;
            }
            if job.has_side_effects {
                let decision = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        report.cancelled.push(job.id);
                        let _ = self
                            .inner
                            .events
                            .send(ScheduleTickEvent::SideEffectCancelled {
                                id: job.id,
                                kind: job.kind,
                            });
                        continue;
                    }
                    decision = self.inner.gate.approve(job.id, job.kind, cancel.clone()) => decision,
                };
                match decision {
                    Ok(true) => {}
                    Ok(false) => {
                        report.side_effect_denied.push(job.id);
                        let _ = self.inner.events.send(ScheduleTickEvent::SideEffectDenied {
                            id: job.id,
                            kind: job.kind,
                        });
                        continue;
                    }
                    Err(_) => {
                        report.side_effect_gate_failed.push(job.id);
                        let _ = self
                            .inner
                            .events
                            .send(ScheduleTickEvent::SideEffectGateFailed {
                                id: job.id,
                                kind: job.kind,
                            });
                        continue;
                    }
                }
            }

            let enqueue_result = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    report.cancelled.push(job.id);
                    continue;
                }
                result = self.inner.enqueuer.enqueue_at(job.kind, job.id, now.utc) => result,
            };
            match enqueue_result {
                Ok(_) => {
                    report.enqueued.push(job.id);
                    let _ = self.inner.events.send(ScheduleTickEvent::Enqueued {
                        id: job.id,
                        kind: job.kind,
                    });
                }
                Err(error) => {
                    report.enqueue_failed.push((job.id, error));
                    let _ = self.inner.events.send(ScheduleTickEvent::EnqueueFailed {
                        id: job.id,
                        kind: job.kind,
                        error,
                    });
                }
            }
        }
        Ok(report)
    }
}

fn emit_missed(events: &broadcast::Sender<ScheduleTickEvent>, summary: &MissedSummary) {
    if summary.total_added > 0 {
        let _ = events.send(ScheduleTickEvent::Missed {
            summary: summary.clone(),
        });
    }
}

fn emit_error(events: &broadcast::Sender<ScheduleTickEvent>, error: ScheduledTickError) {
    let _ = events.send(ScheduleTickEvent::TickError { error });
}

async fn run_ticks(inner: Arc<TickerInner>) {
    let mut interval = tokio::time::interval(inner.config.tick_interval);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let ticker = ScheduleTicker { inner };
    loop {
        tokio::select! {
            biased;
            _ = ticker.inner.cancel.cancelled() => break,
            _ = ticker.inner.wake.notified() => {},
            _ = interval.tick() => {},
        }
        if ticker.inner.cancel.is_cancelled() {
            break;
        }
        if let Err(error) = ticker.tick_with_cancel(&ticker.inner.cancel).await
            && error == ScheduledTickError::Closed
        {
            break;
        }
    }
}

/// Owns the background periodic loop and coordinates its asynchronous shutdown.
pub struct ScheduledTickRunner {
    inner: Arc<TickerInner>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl fmt::Debug for ScheduledTickRunner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.inner, formatter)
    }
}

impl fmt::Display for ScheduledTickRunner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("scheduled tick runner")
    }
}

impl Serialize for ScheduledTickRunner {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("ScheduledTickRunner", 1)?;
        state.serialize_field("closed", &self.inner.worker.closed.load(Ordering::Acquire))?;
        state.end()
    }
}

impl ScheduledTickRunner {
    /// Subscribe to redacted scheduling events.
    pub fn subscribe(&self) -> broadcast::Receiver<ScheduleTickEvent> {
        self.inner.events.subscribe()
    }

    /// Notify the periodic task to check schedules immediately.
    pub fn wake(&self) {
        self.inner.wake.notify_one();
    }

    /// Cancel the loop, join it, and close the storage worker. Repeated calls are safe.
    pub async fn shutdown(&mut self) -> Result<(), ScheduledTickError> {
        self.inner.cancel.cancel();
        self.inner.wake.notify_one();
        if let Some(task) = self.task.take() {
            task.await
                .map_err(|_| ScheduledTickError::WorkerUnavailable)?;
        }
        self.inner.worker.shutdown().await
    }
}

impl Drop for ScheduledTickRunner {
    fn drop(&mut self) {
        self.inner.cancel.cancel();
        self.inner.wake.notify_one();
    }
}

#[cfg(test)]
mod tests;
