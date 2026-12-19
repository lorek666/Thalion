//! Persistent user-defined schedules, separate from executable job payloads.

use std::{fmt, path::Path};

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use time::{Duration, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset, format_description};
use ulid::Ulid;

use crate::{jobs::CronSchedule, store::JobKind};

use super::{ProfileConnection, jobs::JOB_QUEUE_BUSY_TIMEOUT};

/// Maximum number of user-defined schedules stored in one profile.
pub const MAX_SCHEDULED_JOBS: usize = 100;

const LOCAL_MINUTE_FORMAT: &str = "[year]-[month]-[day]T[hour]:[minute]";
// Fixed-width fractions keep SQLite text ordering chronological within one second.
const UTC_NANOSECOND_FORMAT: &str = "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:9][offset_hour sign:mandatory]:[offset_minute]";

/// Errors from opening, validating, or updating scheduled-job records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScheduledJobError {
    /// The profile could not be opened or updated.
    #[error("scheduled job store unavailable")]
    Unavailable,
    /// A schedule name did not meet the input limits.
    #[error("invalid scheduled job name")]
    InvalidName,
    /// A cron expression was not valid.
    #[error("invalid scheduled job expression")]
    InvalidCron,
    /// The profile already contains the maximum number of schedules.
    #[error("scheduled job limit reached")]
    LimitReached,
    /// A persisted schedule was malformed or inconsistent.
    #[error("scheduled job data is invalid")]
    CorruptData,
    /// A schedule has no representable next run in the supported date range.
    #[error("scheduled job time is out of range")]
    TimeOutOfRange,
}

/// Input used to create one scheduled job.
pub struct NewScheduledJob {
    /// User-facing label; leading and trailing whitespace is removed.
    pub name: String,
    /// Five-field cron expression.
    pub cron_expr: String,
    /// Registered job type to run when the schedule is claimed.
    pub kind: JobKind,
    /// Whether the schedule is active.
    pub enabled: bool,
    /// Whether running the job may have side effects requiring permission.
    pub has_side_effects: bool,
}

/// One persisted schedule definition.
#[derive(Clone, PartialEq, Eq)]
pub struct ScheduledJob {
    /// Stable schedule identifier.
    pub id: Ulid,
    /// User-facing label. It is intentionally omitted from `Debug` output.
    pub name: String,
    /// Canonical five-field cron expression.
    pub cron_expr: String,
    /// Registered job type to run when due.
    pub kind: JobKind,
    /// Whether the schedule is active.
    pub enabled: bool,
    /// Whether a due execution may cause side effects.
    pub has_side_effects: bool,
    /// Local wall-clock minute of the last claimed run.
    pub last_run_at: Option<PrimitiveDateTime>,
    /// Local wall-clock minute of the next run.
    pub next_run_at: Option<PrimitiveDateTime>,
    /// Number of missed occurrences not yet acknowledged by the user.
    pub missed_count: u32,
    /// Record creation time in UTC.
    pub created_at: OffsetDateTime,
    /// Last record update time in UTC.
    pub updated_at: OffsetDateTime,
}

impl fmt::Debug for ScheduledJob {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ScheduledJob")
            .field("id", &self.id)
            .field("cron_expr", &self.cron_expr)
            .field("kind", &self.kind)
            .field("enabled", &self.enabled)
            .field("has_side_effects", &self.has_side_effects)
            .field("last_run_at", &self.last_run_at)
            .field("next_run_at", &self.next_run_at)
            .field("missed_count", &self.missed_count)
            .finish()
    }
}

/// One schedule updated while recording missed occurrences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissedSchedule {
    /// Schedule identifier.
    pub id: Ulid,
    /// Newly recorded missed occurrences, capped by the call's limit.
    pub added: u32,
    /// Whether more missed occurrences existed beyond the per-schedule cap.
    pub capped: bool,
    /// Total unacknowledged missed occurrences after this update.
    pub total: u32,
}

/// Result of one transaction that reconciles all due schedules.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MissedSummary {
    /// Per-schedule updates in stable creation order.
    pub schedules: Vec<MissedSchedule>,
    /// Number of missed occurrences added across all schedules.
    pub total_added: u64,
}

/// SQLite access for a profile's schedule definitions.
pub struct ScheduledJobStore {
    conn: ProfileConnection,
}

impl ScheduledJobStore {
    /// Open the scheduled-job table in an absolute profile directory.
    pub fn open_at(home: &Path) -> Result<Self, ScheduledJobError> {
        if !home.is_absolute() {
            return Err(ScheduledJobError::Unavailable);
        }
        let conn = ProfileConnection::open_with_timeout(home, JOB_QUEUE_BUSY_TIMEOUT)
            .map_err(|_| ScheduledJobError::Unavailable)?;
        Ok(Self { conn })
    }

    /// Validate and persist a schedule, calculating its first run when enabled.
    pub fn create(
        &mut self,
        input: NewScheduledJob,
        now_local: PrimitiveDateTime,
        now_utc: OffsetDateTime,
    ) -> Result<ScheduledJob, ScheduledJobError> {
        let name = validate_name(&input.name)?;
        let schedule =
            CronSchedule::parse(&input.cron_expr).map_err(|_| ScheduledJobError::InvalidCron)?;
        let cron_expr = schedule.as_str().to_owned();
        let now_local = minute_precision(now_local)?;
        let next_run_at = if input.enabled {
            Some(
                schedule
                    .next_after(now_local)
                    .ok_or(ScheduledJobError::TimeOutOfRange)?,
            )
        } else {
            None
        };
        let now_utc = now_utc.to_offset(UtcOffset::UTC);
        let created_at = format_utc(now_utc)?;
        let next_text = next_run_at.map(format_local).transpose()?;
        let id = Ulid::generate();
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ScheduledJobError::Unavailable)?;
        let count: i64 = transaction
            .query_row("SELECT COUNT(*) FROM scheduled_jobs", [], |row| row.get(0))
            .map_err(|_| ScheduledJobError::Unavailable)?;
        if count >= MAX_SCHEDULED_JOBS as i64 {
            return Err(ScheduledJobError::LimitReached);
        }
        transaction
            .execute(
                "INSERT INTO scheduled_jobs
                 (id, name, cron_expr, kind, enabled, has_side_effects, next_run_at,
                  missed_count, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?8)",
                params![
                    id.to_string(),
                    name,
                    cron_expr,
                    kind_label(input.kind),
                    input.enabled,
                    input.has_side_effects,
                    next_text,
                    created_at,
                ],
            )
            .map_err(|_| ScheduledJobError::Unavailable)?;
        transaction
            .commit()
            .map_err(|_| ScheduledJobError::Unavailable)?;

        Ok(ScheduledJob {
            id,
            name,
            cron_expr,
            kind: input.kind,
            enabled: input.enabled,
            has_side_effects: input.has_side_effects,
            last_run_at: None,
            next_run_at,
            missed_count: 0,
            created_at: now_utc,
            updated_at: now_utc,
        })
    }

    /// Return all schedules ordered by creation timestamp and identifier.
    pub fn list(&self) -> Result<Vec<ScheduledJob>, ScheduledJobError> {
        read_all(&self.conn)
    }

    /// Load one schedule by its stable identifier.
    pub fn get(&self, id: Ulid) -> Result<Option<ScheduledJob>, ScheduledJobError> {
        let raw = self
            .conn
            .query_row(
                "SELECT id, name, cron_expr, kind, enabled, has_side_effects, last_run_at,
                        next_run_at, missed_count, created_at, updated_at
                 FROM scheduled_jobs WHERE id = ?1",
                [id.to_string()],
                raw_from_row,
            )
            .optional()
            .map_err(|_| ScheduledJobError::Unavailable)?;
        raw.map(parse_raw).transpose()
    }

    /// Enable or disable one schedule. Re-enabling starts from `now_local` without backfill.
    pub fn set_enabled(
        &mut self,
        id: Ulid,
        enabled: bool,
        now_local: PrimitiveDateTime,
        now_utc: OffsetDateTime,
    ) -> Result<bool, ScheduledJobError> {
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ScheduledJobError::Unavailable)?;
        let raw = transaction
            .query_row(
                "SELECT id, name, cron_expr, kind, enabled, has_side_effects, last_run_at,
                        next_run_at, missed_count, created_at, updated_at
                 FROM scheduled_jobs WHERE id = ?1",
                [id.to_string()],
                raw_from_row,
            )
            .optional()
            .map_err(|_| ScheduledJobError::Unavailable)?;
        let Some(job) = raw.map(parse_raw).transpose()? else {
            transaction
                .commit()
                .map_err(|_| ScheduledJobError::Unavailable)?;
            return Ok(false);
        };

        let now_local = minute_precision(now_local)?;
        let next_run_at = if enabled {
            let schedule = parse_stored_schedule(&job.cron_expr)?;
            Some(
                schedule
                    .next_after(now_local)
                    .ok_or(ScheduledJobError::TimeOutOfRange)?,
            )
        } else {
            None
        };
        let now_utc = now_utc.to_offset(UtcOffset::UTC);
        transaction
            .execute(
                "UPDATE scheduled_jobs SET enabled = ?1, next_run_at = ?2, updated_at = ?3
                 WHERE id = ?4",
                params![
                    enabled,
                    next_run_at.map(format_local).transpose()?,
                    format_utc(now_utc)?,
                    id.to_string(),
                ],
            )
            .map_err(|_| ScheduledJobError::Unavailable)?;
        transaction
            .commit()
            .map_err(|_| ScheduledJobError::Unavailable)?;
        Ok(true)
    }

    /// Delete one schedule definition.
    pub fn delete(&mut self, id: Ulid) -> Result<bool, ScheduledJobError> {
        let count = self
            .conn
            .execute("DELETE FROM scheduled_jobs WHERE id = ?1", [id.to_string()])
            .map_err(|_| ScheduledJobError::Unavailable)?;
        Ok(count == 1)
    }

    /// Record overdue occurrences without enqueuing or replaying any scheduled work.
    pub fn reconcile_missed(
        &mut self,
        now_local: PrimitiveDateTime,
        now_utc: OffsetDateTime,
        cap: u32,
    ) -> Result<MissedSummary, ScheduledJobError> {
        let now_local = minute_precision(now_local)?;
        if cap == 0 {
            return Ok(MissedSummary::default());
        }
        let now_utc = now_utc.to_offset(UtcOffset::UTC);
        let now_utc_text = format_utc(now_utc)?;
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ScheduledJobError::Unavailable)?;
        let jobs = read_all(&transaction)?;
        let mut updates = Vec::new();
        for job in jobs {
            if !job.enabled {
                continue;
            }
            let next_run_at = job.next_run_at.ok_or(ScheduledJobError::CorruptData)?;
            if next_run_at >= now_local {
                continue;
            }
            let schedule = parse_stored_schedule(&job.cron_expr)?;
            let after_exclusive = next_run_at
                .checked_add(Duration::minutes(-1))
                .ok_or(ScheduledJobError::CorruptData)?;
            let missed = schedule.count_missed(after_exclusive, now_local, cap);
            let total = job.missed_count.saturating_add(missed.count);
            let next = schedule
                .next_after(now_local)
                .ok_or(ScheduledJobError::TimeOutOfRange)?;
            updates.push((
                MissedSchedule {
                    id: job.id,
                    added: missed.count,
                    capped: missed.capped,
                    total,
                },
                next,
            ));
        }

        let mut summary = MissedSummary::default();
        for (missed, next) in updates {
            transaction
                .execute(
                    "UPDATE scheduled_jobs
                     SET missed_count = ?1, next_run_at = ?2, updated_at = ?3
                     WHERE id = ?4",
                    params![
                        missed.total,
                        format_local(next)?,
                        now_utc_text,
                        missed.id.to_string(),
                    ],
                )
                .map_err(|_| ScheduledJobError::Unavailable)?;
            summary.total_added = summary.total_added.saturating_add(u64::from(missed.added));
            summary.schedules.push(missed);
        }
        transaction
            .commit()
            .map_err(|_| ScheduledJobError::Unavailable)?;
        Ok(summary)
    }

    /// Claim each due schedule at most once, advancing its next occurrence without replay.
    ///
    /// A wake-up path that may have skipped scheduled minutes must call
    /// [`Self::reconcile_missed`] first so missed occurrences are recorded before
    /// the current due occurrence is claimed.
    pub fn claim_due(
        &mut self,
        now_local: PrimitiveDateTime,
        now_utc: OffsetDateTime,
    ) -> Result<Vec<ScheduledJob>, ScheduledJobError> {
        let now_local = minute_precision(now_local)?;
        let now_utc = now_utc.to_offset(UtcOffset::UTC);
        let now_utc_text = format_utc(now_utc)?;
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ScheduledJobError::Unavailable)?;
        let jobs = read_all(&transaction)?;
        let mut due = Vec::new();
        for mut job in jobs {
            if !job.enabled {
                continue;
            }
            let next_run_at = job.next_run_at.ok_or(ScheduledJobError::CorruptData)?;
            if next_run_at > now_local {
                continue;
            }
            let schedule = parse_stored_schedule(&job.cron_expr)?;
            let next = schedule
                .next_after(now_local)
                .ok_or(ScheduledJobError::TimeOutOfRange)?;
            transaction
                .execute(
                    "UPDATE scheduled_jobs
                     SET last_run_at = ?1, next_run_at = ?2, updated_at = ?3
                     WHERE id = ?4",
                    params![
                        format_local(now_local)?,
                        format_local(next)?,
                        now_utc_text,
                        job.id.to_string(),
                    ],
                )
                .map_err(|_| ScheduledJobError::Unavailable)?;
            job.last_run_at = Some(now_local);
            job.next_run_at = Some(next);
            job.updated_at = now_utc;
            due.push(job);
        }
        transaction
            .commit()
            .map_err(|_| ScheduledJobError::Unavailable)?;
        Ok(due)
    }

    /// Clear the missed-occurrence count after the user acknowledges it.
    pub fn acknowledge_missed(
        &mut self,
        id: Ulid,
        now_utc: OffsetDateTime,
    ) -> Result<bool, ScheduledJobError> {
        let count = self
            .conn
            .execute(
                "UPDATE scheduled_jobs SET missed_count = 0, updated_at = ?1 WHERE id = ?2",
                params![
                    format_utc(now_utc.to_offset(UtcOffset::UTC))?,
                    id.to_string()
                ],
            )
            .map_err(|_| ScheduledJobError::Unavailable)?;
        Ok(count == 1)
    }
}

struct RawScheduledJob {
    id: String,
    name: String,
    cron_expr: String,
    kind: String,
    enabled: i64,
    has_side_effects: i64,
    last_run_at: Option<String>,
    next_run_at: Option<String>,
    missed_count: i64,
    created_at: String,
    updated_at: String,
}

fn raw_from_row(row: &Row<'_>) -> rusqlite::Result<RawScheduledJob> {
    Ok(RawScheduledJob {
        id: row.get(0)?,
        name: row.get(1)?,
        cron_expr: row.get(2)?,
        kind: row.get(3)?,
        enabled: row.get(4)?,
        has_side_effects: row.get(5)?,
        last_run_at: row.get(6)?,
        next_run_at: row.get(7)?,
        missed_count: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

fn read_all(connection: &Connection) -> Result<Vec<ScheduledJob>, ScheduledJobError> {
    let mut statement = connection
        .prepare(
            "SELECT id, name, cron_expr, kind, enabled, has_side_effects, last_run_at,
                    next_run_at, missed_count, created_at, updated_at
             FROM scheduled_jobs ORDER BY created_at, id",
        )
        .map_err(|_| ScheduledJobError::Unavailable)?;
    let rows = statement
        .query_map([], raw_from_row)
        .map_err(|_| ScheduledJobError::Unavailable)?;
    let rows: Vec<_> = rows
        .collect::<rusqlite::Result<_>>()
        .map_err(|_| ScheduledJobError::Unavailable)?;
    rows.into_iter().map(parse_raw).collect()
}

fn parse_raw(raw: RawScheduledJob) -> Result<ScheduledJob, ScheduledJobError> {
    let id = Ulid::from_string(&raw.id).map_err(|_| ScheduledJobError::CorruptData)?;
    let name = validate_name(&raw.name).map_err(|_| ScheduledJobError::CorruptData)?;
    if name != raw.name {
        return Err(ScheduledJobError::CorruptData);
    }
    let schedule = parse_stored_schedule(&raw.cron_expr)?;
    let kind = parse_kind(&raw.kind).ok_or(ScheduledJobError::CorruptData)?;
    let enabled = parse_boolean(raw.enabled)?;
    let has_side_effects = parse_boolean(raw.has_side_effects)?;
    let last_run_at = raw.last_run_at.map(parse_local).transpose()?;
    let next_run_at = raw.next_run_at.map(parse_local).transpose()?;
    if enabled != next_run_at.is_some() || next_run_at.is_some_and(|next| !schedule.matches(next)) {
        return Err(ScheduledJobError::CorruptData);
    }
    let missed_count =
        u32::try_from(raw.missed_count).map_err(|_| ScheduledJobError::CorruptData)?;
    Ok(ScheduledJob {
        id,
        name,
        cron_expr: raw.cron_expr,
        kind,
        enabled,
        has_side_effects,
        last_run_at,
        next_run_at,
        missed_count,
        created_at: parse_utc(&raw.created_at)?,
        updated_at: parse_utc(&raw.updated_at)?,
    })
}

fn validate_name(name: &str) -> Result<String, ScheduledJobError> {
    if name.chars().any(char::is_control) {
        return Err(ScheduledJobError::InvalidName);
    }
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 120 {
        return Err(ScheduledJobError::InvalidName);
    }
    Ok(trimmed.to_owned())
}

fn parse_stored_schedule(expression: &str) -> Result<CronSchedule, ScheduledJobError> {
    let schedule = CronSchedule::parse(expression).map_err(|_| ScheduledJobError::CorruptData)?;
    if schedule.as_str() != expression {
        return Err(ScheduledJobError::CorruptData);
    }
    Ok(schedule)
}

fn parse_boolean(value: i64) -> Result<bool, ScheduledJobError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(ScheduledJobError::CorruptData),
    }
}

fn kind_label(kind: JobKind) -> &'static str {
    match kind {
        JobKind::Compact => "compact",
        JobKind::MemoryExtract => "memory_extract",
        JobKind::McpRefresh => "mcp_refresh",
        JobKind::CheckpointGc => "checkpoint_gc",
        JobKind::Scheduled => "scheduled",
    }
}

fn parse_kind(value: &str) -> Option<JobKind> {
    match value {
        "compact" => Some(JobKind::Compact),
        "memory_extract" => Some(JobKind::MemoryExtract),
        "mcp_refresh" => Some(JobKind::McpRefresh),
        "checkpoint_gc" => Some(JobKind::CheckpointGc),
        "scheduled" => Some(JobKind::Scheduled),
        _ => None,
    }
}

fn minute_precision(value: PrimitiveDateTime) -> Result<PrimitiveDateTime, ScheduledJobError> {
    let time = Time::from_hms(value.hour(), value.minute(), 0)
        .map_err(|_| ScheduledJobError::TimeOutOfRange)?;
    Ok(PrimitiveDateTime::new(value.date(), time))
}

fn format_local(value: PrimitiveDateTime) -> Result<String, ScheduledJobError> {
    let description = format_description::parse_borrowed::<1>(LOCAL_MINUTE_FORMAT)
        .map_err(|_| ScheduledJobError::Unavailable)?;
    value
        .format(description.as_slice())
        .map_err(|_| ScheduledJobError::TimeOutOfRange)
}

fn parse_local(value: String) -> Result<PrimitiveDateTime, ScheduledJobError> {
    let description = format_description::parse_borrowed::<1>(LOCAL_MINUTE_FORMAT)
        .map_err(|_| ScheduledJobError::Unavailable)?;
    let parsed = PrimitiveDateTime::parse(&value, description.as_slice())
        .map_err(|_| ScheduledJobError::CorruptData)?;
    if format_local(parsed)? != value {
        return Err(ScheduledJobError::CorruptData);
    }
    Ok(parsed)
}

fn format_utc(value: OffsetDateTime) -> Result<String, ScheduledJobError> {
    let description = format_description::parse_borrowed::<1>(UTC_NANOSECOND_FORMAT)
        .map_err(|_| ScheduledJobError::Unavailable)?;
    value
        .to_offset(UtcOffset::UTC)
        .format(description.as_slice())
        .map_err(|_| ScheduledJobError::TimeOutOfRange)
}

fn parse_utc(value: &str) -> Result<OffsetDateTime, ScheduledJobError> {
    let description = format_description::parse_borrowed::<1>(UTC_NANOSECOND_FORMAT)
        .map_err(|_| ScheduledJobError::Unavailable)?;
    let parsed = OffsetDateTime::parse(value, description.as_slice())
        .map_err(|_| ScheduledJobError::CorruptData)?;
    if parsed.offset() != UtcOffset::UTC || format_utc(parsed)? != value {
        return Err(ScheduledJobError::CorruptData);
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests;
