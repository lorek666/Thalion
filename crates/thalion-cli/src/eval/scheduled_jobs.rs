//! Offline Eval for scheduled-job persistence and local-time boundaries.

use std::{fs, path::Path};

use anyhow::{Context, ensure};
use serde_json::json;
use thalion_core::{
    event::TaskFinished,
    jobs::CronSchedule,
    store::{JobKind, MAX_SCHEDULED_JOBS, NewScheduledJob, ScheduledJobError, ScheduledJobStore},
};

pub(super) const ID: &str = "z20-scheduled-jobs-store";
const PRIVATE_NAME: &str = "private schedule label";

fn input(name: &str, cron_expr: &str) -> NewScheduledJob {
    NewScheduledJob {
        name: name.to_owned(),
        cron_expr: cron_expr.to_owned(),
        kind: JobKind::Scheduled,
        enabled: true,
        has_side_effects: false,
    }
}

pub(super) fn run(runtime: &Path, output: &Path, finished: &TaskFinished) -> anyhow::Result<()> {
    let profile = runtime.join("scheduled-jobs");
    fs::create_dir_all(&profile).context("scheduled-job profile could not be created")?;
    let mut store = ScheduledJobStore::open_at(&profile)
        .context("scheduled-job profile could not be opened")?;
    let now_utc = finished.meta.ts;
    let local_date = now_utc.date();
    let at_10_00 = local_date
        .with_hms(10, 0, 0)
        .context("fixed local test time is invalid")?;
    let at_10_04 = local_date
        .with_hms(10, 4, 0)
        .context("fixed local boundary time is invalid")?;
    let at_10_05 = local_date
        .with_hms(10, 5, 0)
        .context("fixed due time is invalid")?;
    let at_10_06 = local_date
        .with_hms(10, 6, 0)
        .context("fixed next-run time is invalid")?;
    let at_10_10 = local_date
        .with_hms(10, 10, 0)
        .context("fixed advanced time is invalid")?;

    let cron = CronSchedule::parse("*/5 * * * *")?;
    let cron_matches = cron.matches(at_10_05);
    let cron_next = cron
        .next_after(at_10_00)
        .context("five-minute cron did not produce a next run")?;
    ensure!(cron.as_str() == "*/5 * * * *" && cron_matches && cron_next == at_10_05);

    let boundary = store.create(input("boundary-five", "*/5 * * * *"), at_10_00, now_utc)?;
    let stored_local_next = boundary.next_run_at == Some(at_10_05);
    ensure!(stored_local_next);
    let before_due = store.claim_due(at_10_04, now_utc)?.len();
    let claimed = store.claim_due(at_10_05, now_utc)?;
    let same_minute_again = store.claim_due(at_10_05, now_utc)?.len();
    ensure!(claimed.len() == 1 && claimed[0].id == boundary.id);
    ensure!(claimed[0].last_run_at == Some(at_10_05));
    ensure!(claimed[0].next_run_at == Some(at_10_10));
    ensure!(before_due == 0 && same_minute_again == 0);

    let missed_job = store.create(input("missed-every-minute", "* * * * *"), at_10_00, now_utc)?;
    let missed_summary = store.reconcile_missed(at_10_05, now_utc, 100)?;
    let missed = missed_summary
        .schedules
        .iter()
        .find(|item| item.id == missed_job.id)
        .context("missed-run reconciliation omitted the scheduled job")?;
    let claimed_at_reconcile_time = store.claim_due(at_10_05, now_utc)?.len();
    let missed_job_after = store
        .get(missed_job.id)?
        .context("missed scheduled job was not persisted")?;
    ensure!(missed.added == 5 && missed.total == 5);
    ensure!(missed_job_after.next_run_at == Some(at_10_06));
    ensure!(claimed_at_reconcile_time == 0);

    let private = store.create(input(PRIVATE_NAME, "0 0 * * *"), at_10_00, now_utc)?;
    let private_debug = format!("{private:?}");
    let debug_redacted = !private_debug.contains(PRIVATE_NAME);
    ensure!(debug_redacted);
    let trimmed = store.create(
        input("  trimmed schedule  ", "0 0 * * *"),
        at_10_00,
        now_utc,
    )?;
    ensure!(trimmed.name == "trimmed schedule");

    let mut invalid_name = |name: &str| {
        matches!(
            store.create(input(name, "0 0 * * *"), at_10_00, now_utc),
            Err(ScheduledJobError::InvalidName)
        )
    };
    let empty_name = invalid_name("   ");
    let control_name = invalid_name("line\nbreak");
    let long_name = invalid_name(&"界".repeat(121));
    drop(invalid_name);
    let invalid_cron = matches!(
        store.create(input("invalid cron", "5/15 * * * *"), at_10_00, now_utc),
        Err(ScheduledJobError::InvalidCron)
    );
    ensure!(empty_name && control_name && long_name && invalid_cron);

    for index in 0..(MAX_SCHEDULED_JOBS - 4) {
        store.create(
            input(&format!("capacity-{index:03}"), "0 0 * * *"),
            at_10_00,
            now_utc,
        )?;
    }
    let rows = store.list()?;
    let capacity_stored = rows.len();
    let overflow = matches!(
        store.create(input("one too many", "0 0 * * *"), at_10_00, now_utc),
        Err(ScheduledJobError::LimitReached)
    );
    ensure!(capacity_stored == MAX_SCHEDULED_JOBS && overflow);

    fs::write(
        output.join("scheduled-jobs.json"),
        serde_json::to_vec_pretty(&json!({
            "schema_version": 8,
            "clock": {
                "input_hour": 10,
                "input_minute": 0,
                "has_utc_offset": false
            },
            "cron": {
                "canonical": cron.as_str(),
                "matches_10_05": cron_matches,
                "next_after_minutes": 5
            },
            "claim_boundary": {
                "before_due": before_due,
                "at_due": claimed.len(),
                "same_minute_again": same_minute_again,
                "last_run_minute": 5,
                "next_run_minute": 10
            },
            "missed_runs": {
                "added": missed.added,
                "total": missed.total,
                "next_run_minute": 6,
                "claimed_at_reconcile_time": claimed_at_reconcile_time
            },
            "validation": {
                "trimmed_name": trimmed.name == "trimmed schedule",
                "empty_name": if empty_name { "invalid_name" } else { "accepted" },
                "control_name": if control_name { "invalid_name" } else { "accepted" },
                "long_name": if long_name { "invalid_name" } else { "accepted" },
                "invalid_cron": if invalid_cron { "invalid_cron" } else { "accepted" }
            },
            "capacity": {
                "stored": capacity_stored,
                "overflow": if overflow { "limit_reached" } else { "accepted" }
            },
            "debug_redacted": debug_redacted,
            "database": "runtime/scheduled-jobs/thalion.db"
        }))?,
    )?;
    Ok(())
}
