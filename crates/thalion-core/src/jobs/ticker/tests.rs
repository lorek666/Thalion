use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time};
use tokio::sync::{Notify, mpsc};
use ulid::Ulid;

use super::*;
use crate::{
    jobs::{JobExecution, JobHandler, JobRouter, JobRunOutcome},
    store::{NewScheduledJob, ScheduledJob},
};

struct Clock(Mutex<ScheduleNow>);

struct ObservableClock {
    now: Mutex<ScheduleNow>,
    reads: AtomicUsize,
    read_notify: Notify,
}

impl ObservableClock {
    fn set(&self, local: PrimitiveDateTime, utc: OffsetDateTime) {
        *self.now.lock().unwrap() = ScheduleNow { local, utc };
    }

    async fn wait_for_reads(&self, target: usize) {
        while self.reads.load(Ordering::SeqCst) < target {
            self.read_notify.notified().await;
        }
    }
}

impl ScheduleClock for ObservableClock {
    fn now(&self) -> Result<ScheduleNow, ScheduleClockError> {
        let value = *self.now.lock().unwrap();
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.read_notify.notify_one();
        Ok(value)
    }
}

impl Clock {
    fn set(&self, local: PrimitiveDateTime, utc: OffsetDateTime) {
        *self.0.lock().unwrap() = ScheduleNow { local, utc };
    }
}

impl ScheduleClock for Clock {
    fn now(&self) -> Result<ScheduleNow, ScheduleClockError> {
        Ok(*self.0.lock().unwrap())
    }
}

#[derive(Default)]
struct Recorder {
    calls: Mutex<Vec<(JobKind, Ulid, OffsetDateTime)>>,
    failures_remaining: AtomicUsize,
}

#[async_trait]
impl JobEnqueuer for Recorder {
    async fn enqueue_at(
        &self,
        kind: JobKind,
        target: Ulid,
        created_at: OffsetDateTime,
    ) -> Result<Ulid, JobError> {
        self.calls.lock().unwrap().push((kind, target, created_at));
        if self
            .failures_remaining
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                remaining.checked_sub(1)
            })
            .is_ok()
        {
            return Err(JobError::Unavailable);
        }
        Ok(Ulid::generate())
    }
}

struct Approve;

#[async_trait]
impl ScheduledSideEffectGate for Approve {
    async fn approve(
        &self,
        _id: Ulid,
        _kind: JobKind,
        _cancel: CancelToken,
    ) -> Result<bool, SideEffectGateError> {
        Ok(true)
    }
}

struct BlockingGate(Notify);

#[async_trait]
impl ScheduledSideEffectGate for BlockingGate {
    async fn approve(
        &self,
        _id: Ulid,
        _kind: JobKind,
        _cancel: CancelToken,
    ) -> Result<bool, SideEffectGateError> {
        self.0.notify_one();
        std::future::pending().await
    }
}

struct StartedJob(mpsc::UnboundedSender<(JobKind, Ulid)>);

#[async_trait]
impl JobHandler for StartedJob {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        let _ = self.0.send((execution.kind(), execution.target()));
        JobRunOutcome::Succeeded
    }
}

fn local(day: u8, hour: u8, minute: u8) -> PrimitiveDateTime {
    PrimitiveDateTime::new(
        Date::from_calendar_date(2026, Month::December, day).unwrap(),
        Time::from_hms(hour, minute, 0).unwrap(),
    )
}

fn local_date(year: i32, month: Month, day: u8, hour: u8, minute: u8) -> PrimitiveDateTime {
    PrimitiveDateTime::new(
        Date::from_calendar_date(year, month, day).unwrap(),
        Time::from_hms(hour, minute, 0).unwrap(),
    )
}

fn utc(minute: u8) -> OffsetDateTime {
    Date::from_calendar_date(2026, Month::December, 20)
        .unwrap()
        .with_time(Time::from_hms(0, minute, 0).unwrap())
        .assume_utc()
}

fn fixture() -> (tempfile::TempDir, PathBuf, Arc<Clock>) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().to_path_buf();
    let clock = Arc::new(Clock(Mutex::new(ScheduleNow {
        local: local(20, 10, 0),
        utc: utc(0),
    })));
    (home, path, clock)
}

fn create_job(
    home: &std::path::Path,
    name: &str,
    cron: &str,
    now: PrimitiveDateTime,
    effects: bool,
) -> Ulid {
    let mut store = ScheduledJobStore::open_at(home).unwrap();
    store
        .create(
            NewScheduledJob {
                name: name.to_owned(),
                cron_expr: cron.to_owned(),
                kind: JobKind::Scheduled,
                enabled: true,
                has_side_effects: effects,
            },
            now,
            utc(0),
        )
        .unwrap()
        .id
}

async fn open_ticker(
    home: &std::path::Path,
    clock: Arc<Clock>,
    enqueuer: Arc<Recorder>,
    interval: Duration,
    cap: u32,
) -> Result<ScheduleTicker, ScheduledTickError> {
    ScheduleTicker::open_at(
        home,
        clock,
        enqueuer,
        ScheduleTickerConfig::new(interval, cap)?,
    )
    .await
}

async fn stored_job(home: PathBuf, id: Ulid) -> ScheduledJob {
    tokio::task::spawn_blocking(move || {
        ScheduledJobStore::open_at(&home)
            .unwrap()
            .get(id)
            .unwrap()
            .unwrap()
    })
    .await
    .unwrap()
}

#[test]
fn zero_tick_interval_and_missed_cap_are_rejected() {
    assert_eq!(
        ScheduleTickerConfig::new(Duration::ZERO, 1),
        Err(ScheduledTickError::InvalidConfig)
    );
    assert_eq!(
        ScheduleTickerConfig::new(Duration::from_secs(1), 0),
        Err(ScheduledTickError::InvalidConfig)
    );
}

#[tokio::test]
async fn startup_reconciles_missed_occurrences_without_enqueuing() {
    let (_temp, home, clock) = fixture();
    let id = create_job(
        &home,
        "schedule-private-marker",
        "* * * * *",
        local(20, 10, 0),
        false,
    );
    clock.set(local(20, 10, 4), utc(4));
    let enqueuer = Arc::new(Recorder::default());
    let mut ticker = open_ticker(&home, clock, enqueuer.clone(), Duration::from_secs(60), 50)
        .await
        .unwrap();

    let summary = ticker.reconcile_startup().await.unwrap();
    assert_eq!(summary.total_added, 4);
    assert_eq!(stored_job(home.clone(), id).await.missed_count, 4);
    assert!(enqueuer.calls.lock().unwrap().is_empty());
    ticker.shutdown().await.unwrap();
}

#[tokio::test]
async fn exact_minute_enqueues_once_and_completes_through_job_router() {
    let (_temp, home, clock) = fixture();
    let target = create_job(
        &home,
        "daily private marker",
        "0 12 * * *",
        local(20, 11, 59),
        false,
    );
    clock.set(local(20, 12, 0), utc(1));
    let (started, mut received) = mpsc::unbounded_channel();
    let router = JobRouter::builder()
        .route(JobKind::Scheduled, StartedJob(started))
        .unwrap()
        .build()
        .unwrap();
    let runner = Arc::new(JobRunner::open_at(&home, router).unwrap());
    let mut runner_events = runner.subscribe();
    let ticker = ScheduleTicker::open_at(
        &home,
        clock,
        runner.clone(),
        ScheduleTickerConfig::new(Duration::from_secs(60), 50).unwrap(),
    )
    .await
    .unwrap();
    let mut store = ScheduledJobStore::open_at(&home).unwrap();
    store
        .set_enabled(target, false, local(20, 12, 0), utc(1))
        .unwrap();
    store
        .set_enabled(target, true, local(20, 11, 59), utc(1))
        .unwrap();
    drop(store);

    let mut ticker = ticker;
    let first = ticker.tick_once().await.unwrap();
    let second = ticker.tick_once().await.unwrap();
    assert_eq!(first.missed.total_added, 0);
    assert_eq!(first.enqueued, vec![target]);
    assert!(second.enqueued.is_empty());
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), received.recv())
            .await
            .unwrap(),
        Some((JobKind::Scheduled, target))
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let event = runner_events.recv().await.unwrap();
            if event.kind == JobKind::Scheduled
                && event.status == crate::store::JobStatus::Succeeded
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    ticker.shutdown().await.unwrap();
    drop(ticker);
    let mut runner = Arc::try_unwrap(runner)
        .map_err(|_| std::io::Error::other("job runner remains shared"))
        .unwrap();
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn background_wake_triggers_a_due_rule_before_the_long_interval() {
    let (_temp, home, _clock) = fixture();
    let id = create_job(&home, "wake test", "1 10 * * *", local(20, 10, 0), false);
    let enqueuer = Arc::new(Recorder::default());
    let clock = Arc::new(ObservableClock {
        now: Mutex::new(ScheduleNow {
            local: local(20, 10, 0),
            utc: utc(0),
        }),
        reads: AtomicUsize::new(0),
        read_notify: Notify::new(),
    });
    let ticker = ScheduleTicker::open_at(
        &home,
        clock.clone(),
        enqueuer.clone(),
        ScheduleTickerConfig::new(Duration::from_secs(3_600), 50).unwrap(),
    )
    .await
    .unwrap();
    let mut events = ticker.subscribe();
    let mut runner = ticker.start().await.unwrap();
    clock.wait_for_reads(2).await;
    clock.set(local(20, 10, 1), utc(1));
    runner.wake();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .unwrap(),
        ScheduleTickEvent::Enqueued { id: event_id, kind: JobKind::Scheduled } if event_id == id
    ));
    assert_eq!(enqueuer.calls.lock().unwrap().len(), 1);
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn forward_clock_jump_records_missed_minutes_without_replay() {
    let (_temp, home, clock) = fixture();
    let id = create_job(
        &home,
        "private title",
        "* * * * *",
        local(20, 11, 59),
        false,
    );
    clock.set(local(20, 12, 5), utc(5));
    let enqueuer = Arc::new(Recorder::default());
    let mut ticker = open_ticker(&home, clock, enqueuer.clone(), Duration::from_secs(60), 50)
        .await
        .unwrap();
    let report = ticker.tick_once().await.unwrap();
    assert_eq!(report.missed.total_added, 6);
    assert_eq!(stored_job(home.clone(), id).await.missed_count, 6);
    assert!(report.enqueued.is_empty());
    assert!(enqueuer.calls.lock().unwrap().is_empty());
    ticker.shutdown().await.unwrap();
}

#[tokio::test]
async fn missed_reconciliation_crosses_a_calendar_year() {
    let (_temp, home, clock) = fixture();
    let start = local_date(2026, Month::December, 30, 23, 59);
    let id = create_job(&home, "year boundary", "0 0 * * *", start, false);
    let now = local_date(2027, Month::January, 2, 0, 0);
    clock.set(now, utc(5));
    let mut ticker = open_ticker(
        &home,
        clock,
        Arc::new(Recorder::default()),
        Duration::from_secs(60),
        50,
    )
    .await
    .unwrap();
    let report = ticker.tick_once().await.unwrap();
    assert_eq!(report.missed.total_added, 3);
    assert!(report.enqueued.is_empty());
    assert_eq!(stored_job(home.clone(), id).await.missed_count, 3);
    ticker.shutdown().await.unwrap();
}

#[tokio::test]
async fn side_effect_gate_denies_by_default_and_explicit_approval_enqueues() {
    let (_temp, home, clock) = fixture();
    let id = create_job(
        &home,
        "private side effect title",
        "* * * * *",
        local(20, 9, 59),
        true,
    );
    clock.set(local(20, 10, 0), utc(0));
    let enqueuer = Arc::new(Recorder::default());
    let mut denied_ticker = open_ticker(
        &home,
        clock.clone(),
        enqueuer.clone(),
        Duration::from_secs(60),
        50,
    )
    .await
    .unwrap();
    let mut events = denied_ticker.subscribe();
    let denied = denied_ticker.tick_once().await.unwrap();
    assert_eq!(denied.side_effect_denied, vec![id]);
    assert!(enqueuer.calls.lock().unwrap().is_empty());
    assert!(matches!(
        events.recv().await.unwrap(),
        ScheduleTickEvent::SideEffectDenied { id: event_id, .. } if event_id == id
    ));
    denied_ticker.shutdown().await.unwrap();

    let mut store = ScheduledJobStore::open_at(&home).unwrap();
    store
        .set_enabled(id, true, local(20, 9, 59), utc(0))
        .unwrap();
    drop(store);
    let ticker = ScheduleTicker::open_with_gate(
        &home,
        clock,
        enqueuer.clone(),
        Approve,
        ScheduleTickerConfig::new(Duration::from_secs(60), 50).unwrap(),
    )
    .await
    .unwrap();
    let mut ticker = ticker;
    assert_eq!(ticker.tick_once().await.unwrap().enqueued, vec![id]);
    assert_eq!(enqueuer.calls.lock().unwrap().len(), 1);
    ticker.shutdown().await.unwrap();
}

#[tokio::test]
async fn disabled_schedules_are_not_reconciled_or_enqueued() {
    let (_temp, home, clock) = fixture();
    let id = create_job(&home, "disabled", "* * * * *", local(20, 9, 59), false);
    let mut store = ScheduledJobStore::open_at(&home).unwrap();
    store
        .set_enabled(id, false, local(20, 9, 59), utc(0))
        .unwrap();
    drop(store);
    clock.set(local(20, 10, 10), utc(10));
    let enqueuer = Arc::new(Recorder::default());
    let mut ticker = open_ticker(&home, clock, enqueuer.clone(), Duration::from_secs(60), 50)
        .await
        .unwrap();
    let report = ticker.tick_once().await.unwrap();
    assert_eq!(report.missed.total_added, 0);
    assert!(report.enqueued.is_empty());
    assert_eq!(stored_job(home.clone(), id).await.missed_count, 0);
    assert!(enqueuer.calls.lock().unwrap().is_empty());
    ticker.shutdown().await.unwrap();
}

#[tokio::test]
async fn enqueue_failure_is_reported_without_blocking_other_jobs() {
    let (_temp, home, clock) = fixture();
    let first = create_job(&home, "first", "* * * * *", local(20, 9, 59), false);
    let second = {
        let mut store = ScheduledJobStore::open_at(&home).unwrap();
        store
            .create(
                NewScheduledJob {
                    name: "second".into(),
                    cron_expr: "* * * * *".into(),
                    kind: JobKind::Scheduled,
                    enabled: true,
                    has_side_effects: false,
                },
                local(20, 9, 59),
                utc(1),
            )
            .unwrap()
            .id
    };
    clock.set(local(20, 10, 0), utc(0));
    let enqueuer = Arc::new(Recorder::default());
    enqueuer.failures_remaining.store(1, Ordering::SeqCst);
    let mut ticker = open_ticker(&home, clock, enqueuer.clone(), Duration::from_secs(60), 50)
        .await
        .unwrap();
    let report = ticker.tick_once().await.unwrap();
    assert_eq!(report.enqueue_failed, vec![(first, JobError::Unavailable)]);
    assert_eq!(report.enqueued, vec![second]);
    assert_eq!(enqueuer.calls.lock().unwrap().len(), 2);
    ticker.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_cancels_a_pending_approval_and_repeats_cleanly() {
    let (_temp, home, clock) = fixture();
    create_job(
        &home,
        "private side effect",
        "* * * * *",
        local(20, 9, 59),
        true,
    );
    clock.set(local(20, 10, 0), utc(0));
    let gate = Arc::new(BlockingGate(Notify::new()));
    let ticker = ScheduleTicker::open_with_gate(
        &home,
        clock,
        Arc::new(Recorder::default()),
        gate.clone(),
        ScheduleTickerConfig::new(Duration::from_secs(60), 50).unwrap(),
    )
    .await
    .unwrap();
    let mut events = ticker.subscribe();
    let mut runner = ticker.start().await.unwrap();
    gate.0.notified().await;
    tokio::time::timeout(Duration::from_secs(1), runner.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        events.recv().await.unwrap(),
        ScheduleTickEvent::SideEffectCancelled { .. }
    ));
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn ticker_debug_display_and_serialization_redact_names_and_paths() {
    let (_temp, home, clock) = fixture();
    create_job(
        &home,
        "private-name-marker",
        "* * * * *",
        local(20, 9, 59),
        false,
    );
    clock.set(local(20, 10, 0), utc(0));
    let mut ticker = open_ticker(
        &home,
        clock,
        Arc::new(Recorder::default()),
        Duration::from_secs(60),
        50,
    )
    .await
    .unwrap();
    let mut events = ticker.subscribe();
    let report = ticker.tick_once().await.unwrap();
    let event = events.recv().await.unwrap();
    let rendered = format!(
        "{ticker:?}{ticker}{report:?}{report}{event:?}{event}{:?}{:?}{:?}",
        ScheduledTickError::StoreUnavailable,
        serde_json::to_string(&report).unwrap(),
        serde_json::to_string(&event).unwrap(),
    );
    assert!(!rendered.contains("private-name-marker"));
    assert!(!rendered.contains(home.to_str().unwrap()));
    assert!(!rendered.contains("sqlite"));
    assert!(
        serde_json::to_string(&ScheduledTickError::StoreUnavailable)
            .unwrap()
            .contains("store_unavailable")
    );
    ticker.shutdown().await.unwrap();
}

#[tokio::test]
async fn open_ticker_allows_external_store_mutations() {
    let (_temp, home, clock) = fixture();
    let mut ticker = open_ticker(
        &home,
        clock,
        Arc::new(Recorder::default()),
        Duration::from_secs(60),
        50,
    )
    .await
    .unwrap();
    let path = home.clone();
    let external = tokio::task::spawn_blocking(move || {
        let mut other = ScheduledJobStore::open_at(&path).unwrap();
        let job = other
            .create(
                NewScheduledJob {
                    name: "external store operation".into(),
                    cron_expr: "0 0 * * *".into(),
                    kind: JobKind::Scheduled,
                    enabled: false,
                    has_side_effects: false,
                },
                local(20, 10, 0),
                utc(0),
            )
            .unwrap();
        assert!(other.acknowledge_missed(job.id, utc(1)).unwrap());
        job.id
    });
    let (created, tick) = tokio::join!(external, ticker.tick_once());
    let created = created.unwrap();
    assert!(tick.unwrap().enqueued.is_empty());
    assert_eq!(stored_job(home.clone(), created).await.missed_count, 0);
    ticker.shutdown().await.unwrap();
}
