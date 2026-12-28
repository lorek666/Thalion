use std::path::PathBuf;

use serde::Serialize;
use tauri::State;
use thalion_core::store::{
    JobKind, NewScheduledJob, ScheduledJob, ScheduledJobError, ScheduledJobStore,
};
use time::{OffsetDateTime, PrimitiveDateTime, format_description};

type ScheduleResult<T> = Result<T, &'static str>;

const MISSED_CAP: u32 = 10_000;
const CLOCK_SKEW_NANOS: i128 = 5 * 60 * 1_000_000_000;
const LOCAL_ZONE_BOUND_NANOS: u128 = 24 * 60 * 60 * 1_000_000_000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScheduledJobView {
    id: String,
    name: String,
    cron_expr: String,
    kind: &'static str,
    enabled: bool,
    has_side_effects: bool,
    next_run_at: Option<String>,
    missed_count: u32,
}

#[derive(Serialize)]
pub(crate) struct ScheduledJobsView {
    jobs: Vec<ScheduledJobView>,
}

#[derive(Clone)]
pub(crate) struct ScheduledJobsHost {
    home: PathBuf,
}

impl ScheduledJobsHost {
    pub(crate) fn new(home: PathBuf) -> Self {
        Self { home }
    }

    async fn blocking<T: Send + 'static>(
        &self,
        operation: impl FnOnce(PathBuf) -> ScheduleResult<T> + Send + 'static,
    ) -> ScheduleResult<T> {
        if !self.home.is_absolute() {
            return Err("unavailable");
        }
        let home = self.home.clone();
        tauri::async_runtime::spawn_blocking(move || operation(home))
            .await
            .map_err(|_| "unavailable")?
    }

    pub(crate) async fn list(
        &self,
        local_now: &str,
        utc_now_ms: i64,
    ) -> ScheduleResult<ScheduledJobsView> {
        let (local, utc) = parse_now(local_now, utc_now_ms)?;
        self.blocking(move |home| {
            let mut store = ScheduledJobStore::open_at(&home).map_err(store_error)?;
            store
                .reconcile_missed(local, utc, MISSED_CAP)
                .map_err(store_error)?;
            let jobs = store.list().map_err(store_error)?;
            let jobs = jobs
                .iter()
                .map(project)
                .collect::<ScheduleResult<Vec<_>>>()?;
            Ok(ScheduledJobsView { jobs })
        })
        .await
    }

    pub(crate) async fn create(
        &self,
        name: String,
        cron_expr: String,
        local_now: &str,
        utc_now_ms: i64,
    ) -> ScheduleResult<ScheduledJobView> {
        let (local, utc) = parse_now(local_now, utc_now_ms)?;
        self.blocking(move |home| {
            let mut store = ScheduledJobStore::open_at(&home).map_err(store_error)?;
            let job = store
                .create(
                    NewScheduledJob {
                        name,
                        cron_expr,
                        kind: JobKind::Scheduled,
                        enabled: true,
                        has_side_effects: true,
                    },
                    local,
                    utc,
                )
                .map_err(store_error)?;
            project(&job)
        })
        .await
    }

    pub(crate) async fn set_enabled(
        &self,
        id: &str,
        enabled: bool,
        local_now: &str,
        utc_now_ms: i64,
    ) -> ScheduleResult<bool> {
        validate_id(id)?;
        let id = id.to_owned();
        let (local, utc) = parse_now(local_now, utc_now_ms)?;
        self.blocking(move |home| {
            let mut store = ScheduledJobStore::open_at(&home).map_err(store_error)?;
            let parsed_id = id.parse().map_err(|_| "invalid_id")?;
            store
                .set_enabled(parsed_id, enabled, local, utc)
                .map_err(store_error)
        })
        .await
    }

    pub(crate) async fn delete(&self, id: &str) -> ScheduleResult<bool> {
        validate_id(id)?;
        let id = id.to_owned();
        self.blocking(move |home| {
            let mut store = ScheduledJobStore::open_at(&home).map_err(store_error)?;
            let parsed_id = id.parse().map_err(|_| "invalid_id")?;
            store.delete(parsed_id).map_err(store_error)
        })
        .await
    }

    pub(crate) async fn acknowledge_missed(
        &self,
        id: &str,
        utc_now_ms: i64,
    ) -> ScheduleResult<bool> {
        validate_id(id)?;
        let id = id.to_owned();
        let utc = parse_utc_now(utc_now_ms)?;
        self.blocking(move |home| {
            let mut store = ScheduledJobStore::open_at(&home).map_err(store_error)?;
            let parsed_id = id.parse().map_err(|_| "invalid_id")?;
            store
                .acknowledge_missed(parsed_id, utc)
                .map_err(store_error)
        })
        .await
    }
}

pub(crate) fn parse_now(
    local_now: &str,
    utc_now_ms: i64,
) -> ScheduleResult<(PrimitiveDateTime, OffsetDateTime)> {
    if local_now.len() != 16 || !local_now.is_ascii() {
        return Err("invalid_time");
    }
    let local_format =
        format_description::parse_borrowed::<3>("[year]-[month]-[day]T[hour]:[minute]")
            .map_err(|_| "invalid_time")?;
    let local = PrimitiveDateTime::parse(local_now, &local_format).map_err(|_| "invalid_time")?;
    let utc = parse_utc_now(utc_now_ms)?;
    if local
        .assume_utc()
        .unix_timestamp_nanos()
        .abs_diff(utc.unix_timestamp_nanos())
        > LOCAL_ZONE_BOUND_NANOS
    {
        return Err("invalid_time");
    }
    Ok((local, utc))
}

fn parse_utc_now(utc_now_ms: i64) -> ScheduleResult<OffsetDateTime> {
    let supplied = OffsetDateTime::from_unix_timestamp_nanos(i128::from(utc_now_ms) * 1_000_000)
        .map_err(|_| "invalid_time")?;
    let current = OffsetDateTime::now_utc();
    if supplied
        .unix_timestamp_nanos()
        .abs_diff(current.unix_timestamp_nanos())
        > CLOCK_SKEW_NANOS as u128
    {
        return Err("invalid_time");
    }
    Ok(supplied)
}

fn validate_id(id: &str) -> ScheduleResult<()> {
    if id.len() != 26
        || !id.is_ascii()
        || !matches!(id.as_bytes()[0], b'0'..=b'7')
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'A'..=b'H' | b'J'..=b'K' | b'M'..=b'N' | b'P'..=b'T' | b'V'..=b'Z'))
    {
        return Err("invalid_id");
    }
    Ok(())
}

fn project(job: &ScheduledJob) -> ScheduleResult<ScheduledJobView> {
    let kind = match job.kind {
        JobKind::Compact => "compact",
        JobKind::MemoryExtract => "memory_extract",
        JobKind::McpRefresh => "mcp_refresh",
        JobKind::CheckpointGc => "checkpoint_gc",
        JobKind::Scheduled => "scheduled",
    };
    let next_run_at = job
        .next_run_at
        .map(|value| {
            let format =
                format_description::parse_borrowed::<3>("[year]-[month]-[day]T[hour]:[minute]")
                    .map_err(|_| "unavailable")?;
            value.format(&format).map_err(|_| "unavailable")
        })
        .transpose()?;
    Ok(ScheduledJobView {
        id: job.id.to_string(),
        name: job.name.clone(),
        cron_expr: job.cron_expr.clone(),
        kind,
        enabled: job.enabled,
        has_side_effects: job.has_side_effects,
        next_run_at,
        missed_count: job.missed_count,
    })
}

#[cfg(test)]
#[path = "scheduled_jobs_tests.rs"]
mod tests;

fn store_error(error: ScheduledJobError) -> &'static str {
    match error {
        ScheduledJobError::InvalidName => "invalid_name",
        ScheduledJobError::InvalidCron => "invalid_cron",
        ScheduledJobError::LimitReached => "limit_reached",
        ScheduledJobError::TimeOutOfRange => "invalid_time",
        ScheduledJobError::Unavailable | ScheduledJobError::CorruptData => "unavailable",
    }
}

#[tauri::command]
pub(crate) async fn read_scheduled_jobs(
    host: State<'_, ScheduledJobsHost>,
    local_now: String,
    utc_now_ms: i64,
) -> ScheduleResult<ScheduledJobsView> {
    host.list(&local_now, utc_now_ms).await
}

#[tauri::command]
pub(crate) async fn create_scheduled_job(
    host: State<'_, ScheduledJobsHost>,
    name: String,
    cron_expr: String,
    local_now: String,
    utc_now_ms: i64,
) -> ScheduleResult<ScheduledJobView> {
    host.create(name, cron_expr, &local_now, utc_now_ms).await
}

#[tauri::command]
pub(crate) async fn set_scheduled_job_enabled(
    host: State<'_, ScheduledJobsHost>,
    id: String,
    enabled: bool,
    local_now: String,
    utc_now_ms: i64,
) -> ScheduleResult<bool> {
    host.set_enabled(&id, enabled, &local_now, utc_now_ms).await
}

#[tauri::command]
pub(crate) async fn delete_scheduled_job(
    host: State<'_, ScheduledJobsHost>,
    id: String,
) -> ScheduleResult<bool> {
    host.delete(&id).await
}

#[tauri::command]
pub(crate) async fn acknowledge_scheduled_job_missed(
    host: State<'_, ScheduledJobsHost>,
    id: String,
    utc_now_ms: i64,
) -> ScheduleResult<bool> {
    host.acknowledge_missed(&id, utc_now_ms).await
}
