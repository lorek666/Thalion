use std::path::Path;

use rusqlite::params;
use time::{
    Date, Month, OffsetDateTime, PrimitiveDateTime, Time, format_description::well_known::Rfc3339,
};
use ulid::Ulid;

use crate::store::{JobKind, NewScheduledJob, ScheduledJobError, ScheduledJobStore};

use super::MAX_SCHEDULED_JOBS;

fn local(hour: u8, minute: u8) -> PrimitiveDateTime {
    PrimitiveDateTime::new(
        Date::from_calendar_date(2026, Month::December, 18).unwrap(),
        Time::from_hms(hour, minute, 0).unwrap(),
    )
}

fn utc(minute: u8) -> OffsetDateTime {
    OffsetDateTime::parse(&format!("2026-12-18T04:{minute:02}:00Z"), &Rfc3339).unwrap()
}

fn input(name: &str, cron_expr: &str) -> NewScheduledJob {
    NewScheduledJob {
        name: name.to_owned(),
        cron_expr: cron_expr.to_owned(),
        kind: JobKind::Scheduled,
        enabled: true,
        has_side_effects: false,
    }
}

fn open() -> (tempfile::TempDir, ScheduledJobStore) {
    let home = tempfile::tempdir().unwrap();
    let store = ScheduledJobStore::open_at(home.path()).unwrap();
    (home, store)
}

#[test]
fn scheduled_jobs_crud_and_list_order_are_stable() {
    let (_home, mut store) = open();
    let first = store
        .create(input("first", "*/10 * * * *"), local(10, 0), utc(0))
        .unwrap();
    let second = store
        .create(input("second", "5 10 * * *"), local(10, 1), utc(0))
        .unwrap();

    let rows = store.list().unwrap();
    let mut expected_ids = vec![first.id, second.id];
    expected_ids.sort();
    assert_eq!(
        rows.iter().map(|job| job.id).collect::<Vec<_>>(),
        expected_ids
    );
    let stored_next: String = store
        .conn
        .query_row(
            "SELECT next_run_at FROM scheduled_jobs WHERE id = ?1",
            [first.id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored_next, "2026-12-18T10:10");
    assert_eq!(store.get(first.id).unwrap(), Some(first.clone()));
    assert_eq!(store.get(Ulid::generate()).unwrap(), None);
    assert!(store.delete(first.id).unwrap());
    assert!(!store.delete(first.id).unwrap());
    assert_eq!(store.list().unwrap(), vec![second]);
}

#[test]
fn list_orders_rfc3339_nanoseconds_chronologically() {
    let (_home, mut store) = open();
    let first_time = utc(0).replace_nanosecond(100_000_000).unwrap();
    let second_time = utc(0).replace_nanosecond(110_000_000).unwrap();
    let first = store
        .create(
            input("first nanosecond", "0 0 * * *"),
            local(10, 0),
            first_time,
        )
        .unwrap();
    let second = store
        .create(
            input("second nanosecond", "1 0 * * *"),
            local(10, 0),
            second_time,
        )
        .unwrap();

    let rows = store.list().unwrap();
    assert_eq!(
        rows.iter().map(|job| job.id).collect::<Vec<_>>(),
        vec![first.id, second.id]
    );
    assert_eq!(rows[0].created_at.nanosecond(), 100_000_000);
    assert_eq!(rows[1].created_at.nanosecond(), 110_000_000);
}

#[test]
fn name_validation_trims_and_rejects_empty_long_or_controlled_values() {
    let (_home, mut store) = open();
    let created = store
        .create(
            input("  monthly cleanup  ", "0 0 1 * *"),
            local(10, 0),
            utc(0),
        )
        .unwrap();
    assert_eq!(created.name, "monthly cleanup");

    for name in ["   ", "line\nbreak", "line-end\n", "null\0byte"] {
        assert_eq!(
            store
                .create(input(name, "0 0 * * *"), local(10, 0), utc(0))
                .unwrap_err(),
            ScheduledJobError::InvalidName
        );
    }
    assert_eq!(
        store
            .create(input(&"界".repeat(121), "0 0 * * *"), local(10, 0), utc(0))
            .unwrap_err(),
        ScheduledJobError::InvalidName
    );
    assert_eq!(
        store
            .create(input("valid name", "5/15 * * * *"), local(10, 0), utc(0))
            .unwrap_err(),
        ScheduledJobError::InvalidCron
    );
}

#[test]
fn debug_redacts_the_user_supplied_name() {
    let (_home, mut store) = open();
    let job = store
        .create(
            input("sensitive schedule title", "0 0 * * 1"),
            local(10, 0),
            utc(0),
        )
        .unwrap();
    let debug = format!("{job:?}");
    assert!(!debug.contains("sensitive schedule title"));
    assert!(debug.contains("cron_expr"));
    assert!(debug.contains("Scheduled"));
}

#[test]
fn scheduled_job_limit_is_enforced_at_one_hundred_records() {
    let (_home, mut store) = open();
    for index in 0..MAX_SCHEDULED_JOBS {
        store
            .create(
                input(&format!("schedule {index}"), "0 0 * * *"),
                local(10, 0),
                utc(0),
            )
            .unwrap();
    }
    assert_eq!(store.list().unwrap().len(), MAX_SCHEDULED_JOBS);
    assert_eq!(
        store
            .create(input("one too many", "0 0 * * *"), local(10, 0), utc(0))
            .unwrap_err(),
        ScheduledJobError::LimitReached
    );
}

#[test]
fn disabling_clears_next_run_and_reenabling_does_not_backfill_missed_runs() {
    let (_home, mut store) = open();
    let created = store
        .create(input("weekday", "* * * * *"), local(10, 0), utc(0))
        .unwrap();
    assert_eq!(created.next_run_at, Some(local(10, 1)));

    assert!(
        store
            .set_enabled(created.id, false, local(10, 5), utc(5))
            .unwrap()
    );
    let disabled = store.get(created.id).unwrap().unwrap();
    assert!(!disabled.enabled);
    assert_eq!(disabled.next_run_at, None);
    assert_eq!(disabled.missed_count, 0);

    assert!(
        store
            .set_enabled(created.id, true, local(10, 5), utc(6))
            .unwrap()
    );
    let enabled = store.get(created.id).unwrap().unwrap();
    assert_eq!(enabled.next_run_at, Some(local(10, 6)));
    assert_eq!(enabled.missed_count, 0);
}

#[test]
fn reconcile_leaves_the_due_boundary_for_claim_due() {
    let (_home, mut store) = open();
    let job = store
        .create(input("daily", "0 12 * * *"), local(11, 59), utc(0))
        .unwrap();
    assert_eq!(job.next_run_at, Some(local(12, 0)));

    let summary = store.reconcile_missed(local(12, 0), utc(1), 10).unwrap();
    assert!(summary.schedules.is_empty());
    assert_eq!(summary.total_added, 0);
    let updated = store.get(job.id).unwrap().unwrap();
    assert_eq!(updated.missed_count, 0);
    assert_eq!(updated.next_run_at, Some(local(12, 0)));

    let claimed = store.claim_due(local(12, 0), utc(2)).unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].id, job.id);
    assert_eq!(claimed[0].last_run_at, Some(local(12, 0)));

    assert!(store.acknowledge_missed(job.id, utc(3)).unwrap());
    assert_eq!(store.get(job.id).unwrap().unwrap().missed_count, 0);
}

#[test]
fn reconcile_with_zero_cap_leaves_missed_state_unchanged() {
    let (_home, mut store) = open();
    let job = store
        .create(input("minute task", "* * * * *"), local(10, 0), utc(0))
        .unwrap();

    let summary = store.reconcile_missed(local(10, 5), utc(5), 0).unwrap();
    assert!(summary.schedules.is_empty());
    assert_eq!(summary.total_added, 0);
    let updated = store.get(job.id).unwrap().unwrap();
    assert_eq!(updated.missed_count, 0);
    assert_eq!(updated.next_run_at, Some(local(10, 1)));
}

#[test]
fn reconcile_reports_cap_and_saturates_the_persisted_count() {
    let (_home, mut store) = open();
    let job = store
        .create(input("minute task", "* * * * *"), local(10, 0), utc(0))
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE scheduled_jobs SET missed_count = ?1 WHERE id = ?2",
            params![i64::from(u32::MAX - 1), job.id.to_string()],
        )
        .unwrap();
    let summary = store.reconcile_missed(local(10, 5), utc(5), 2).unwrap();
    assert_eq!(summary.schedules.len(), 1);
    assert_eq!(summary.schedules[0].id, job.id);
    assert_eq!(summary.schedules[0].added, 2);
    assert!(summary.schedules[0].capped);
    assert_eq!(summary.schedules[0].total, u32::MAX);
    assert_eq!(summary.total_added, 2);
    assert_eq!(store.get(job.id).unwrap().unwrap().missed_count, u32::MAX);
}

#[test]
fn claim_due_advances_once_and_preserves_side_effect_metadata() {
    let (_home, mut store) = open();
    let mut new_job = input("external task", "* * * * *");
    new_job.kind = JobKind::CheckpointGc;
    new_job.has_side_effects = true;
    let job = store.create(new_job, local(11, 59), utc(0)).unwrap();

    let claimed = store.claim_due(local(12, 5), utc(5)).unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].id, job.id);
    assert_eq!(claimed[0].kind, JobKind::CheckpointGc);
    assert!(claimed[0].has_side_effects);
    assert_eq!(claimed[0].last_run_at, Some(local(12, 5)));
    assert_eq!(claimed[0].next_run_at, Some(local(12, 6)));
    assert!(store.claim_due(local(12, 5), utc(6)).unwrap().is_empty());
    let queued: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(queued, 0);
}

#[test]
fn corrupted_schedule_timestamp_and_identifier_fail_closed() {
    let (_home, mut store) = open();
    let job = store
        .create(input("corruptible", "* * * * *"), local(10, 0), utc(0))
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE scheduled_jobs SET cron_expr = 'not a cron' WHERE id = ?1",
            [job.id.to_string()],
        )
        .unwrap();
    assert_eq!(store.list().unwrap_err(), ScheduledJobError::CorruptData);
    assert_eq!(
        store.claim_due(local(11, 0), utc(1)).unwrap_err(),
        ScheduledJobError::CorruptData
    );

    store
        .conn
        .execute(
            "UPDATE scheduled_jobs SET cron_expr = '* * * * *', next_run_at = 'broken' WHERE id = ?1",
            [job.id.to_string()],
        )
        .unwrap();
    assert_eq!(store.list().unwrap_err(), ScheduledJobError::CorruptData);
    assert_eq!(
        store
            .reconcile_missed(local(11, 0), utc(2), 10)
            .unwrap_err(),
        ScheduledJobError::CorruptData
    );

    store
        .conn
        .execute(
            "UPDATE scheduled_jobs SET id = 'not-ulid' WHERE id = ?1",
            [job.id.to_string()],
        )
        .unwrap();
    assert_eq!(store.list().unwrap_err(), ScheduledJobError::CorruptData);
}

#[test]
fn scheduled_jobs_persist_when_the_profile_store_is_reopened() {
    let (home, mut store) = open();
    let saved = store
        .create(input("persistent", "0 9 * * 1-5"), local(10, 0), utc(0))
        .unwrap();
    drop(store);

    let reopened = ScheduledJobStore::open_at(home.path()).unwrap();
    assert_eq!(reopened.get(saved.id).unwrap(), Some(saved));
}

#[test]
fn scheduled_job_store_rejects_relative_profile_paths() {
    assert!(matches!(
        ScheduledJobStore::open_at(Path::new("relative-profile")),
        Err(ScheduledJobError::Unavailable)
    ));
}
