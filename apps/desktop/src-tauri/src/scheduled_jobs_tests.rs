use std::time::Duration;

use super::{ScheduledJobsHost, parse_now};

fn wall_time(date: time::Date, hour: u8, minute: u8) -> String {
    format!(
        "{:04}-{:02}-{:02}T{hour:02}:{minute:02}",
        date.year(),
        date.month() as u8,
        date.day()
    )
}

#[test]
fn browser_local_clock_requires_a_canonical_wall_time_and_current_utc() {
    let now = time::OffsetDateTime::now_utc();
    let now_ms = now.unix_timestamp_nanos() / 1_000_000;
    let now_ms = i64::try_from(now_ms).unwrap();
    let valid = wall_time(now.date(), 10, 15);
    assert!(parse_now(&valid, now_ms).is_ok());
    assert!(parse_now(&valid.replace('T', " "), now_ms).is_err());
    assert!(parse_now(&format!("{}-13-22T10:15", now.year()), now_ms).is_err());
    assert!(parse_now(&format!("{valid}:00"), now_ms).is_err());
    assert!(parse_now(&valid, now_ms - 86_400_000).is_err());
    assert!(parse_now("2000-01-01T00:00", now_ms).is_err());
}

#[tokio::test]
async fn reading_schedules_records_missed_runs_without_claiming_or_replaying() {
    let home = tempfile::tempdir().unwrap();
    let host = ScheduledJobsHost::new(home.path().to_owned());
    let now = time::OffsetDateTime::now_utc();
    let now_ms = i64::try_from(now.unix_timestamp_nanos() / 1_000_000).unwrap();
    let start = wall_time(now.date(), 8, 0);
    let after_due = wall_time(now.date(), 10, 0);
    let repeated = wall_time(now.date(), 10, 1);
    let next_day_due = wall_time(now.date().next_day().unwrap(), 9, 0);
    let created = host
        .create(
            "Morning review".to_owned(),
            "0 9 * * *".to_owned(),
            &start,
            now_ms,
        )
        .await
        .unwrap();

    let read = host.list(&after_due, now_ms).await.unwrap();
    assert_eq!(read.jobs.len(), 1);
    assert_eq!(read.jobs[0].id, created.id);
    assert_eq!(read.jobs[0].missed_count, 1);
    assert_eq!(
        read.jobs[0].next_run_at.as_deref(),
        Some(next_day_due.as_str())
    );
    assert_eq!(read.jobs[0].kind, "scheduled");
    assert!(read.jobs[0].has_side_effects);

    let repeated = host.list(&repeated, now_ms).await.unwrap();
    assert_eq!(repeated.jobs[0].missed_count, 1);
    assert_eq!(
        repeated.jobs[0].next_run_at.as_deref(),
        Some(next_day_due.as_str())
    );
}

#[tokio::test]
async fn exact_due_minute_is_left_for_the_tick_runner_and_not_reported_as_missed() {
    let home = tempfile::tempdir().unwrap();
    let host = ScheduledJobsHost::new(home.path().to_owned());
    let now = time::OffsetDateTime::now_utc();
    let now_ms = i64::try_from(now.unix_timestamp_nanos() / 1_000_000).unwrap();
    let start = wall_time(now.date(), 8, 0);
    let exact_due = wall_time(now.date(), 9, 0);
    let after_due = wall_time(now.date(), 9, 1);
    let next_day_due = wall_time(now.date().next_day().unwrap(), 9, 0);
    let created = host
        .create("Daily".to_owned(), "0 9 * * *".to_owned(), &start, now_ms)
        .await
        .unwrap();

    let boundary = host.list(&exact_due, now_ms).await.unwrap();
    assert_eq!(boundary.jobs[0].id, created.id);
    assert_eq!(boundary.jobs[0].missed_count, 0);
    assert_eq!(
        boundary.jobs[0].next_run_at.as_deref(),
        Some(exact_due.as_str())
    );

    let delayed = host.list(&after_due, now_ms).await.unwrap();
    assert_eq!(delayed.jobs[0].missed_count, 1);
    assert_eq!(
        delayed.jobs[0].next_run_at.as_deref(),
        Some(next_day_due.as_str())
    );
}

#[tokio::test]
async fn schedule_mutations_use_fixed_error_codes_and_strict_ids() {
    let home = tempfile::tempdir().unwrap();
    let host = ScheduledJobsHost::new(home.path().to_owned());
    let now = time::OffsetDateTime::now_utc();
    let now_ms = i64::try_from(now.unix_timestamp_nanos() / 1_000_000).unwrap();
    let local_now = wall_time(now.date(), 10, 15);
    assert!(matches!(
        host.create("bad".to_owned(), "not cron".to_owned(), &local_now, now_ms)
            .await,
        Err("invalid_cron")
    ));
    let created = host
        .create(
            "Daily".to_owned(),
            "0 9 * * *".to_owned(),
            &local_now,
            now_ms,
        )
        .await
        .unwrap();
    assert!(
        host.set_enabled("not-an-ulid", false, &local_now, now_ms)
            .await
            .is_err()
    );
    assert!(
        host.set_enabled(&created.id, false, &local_now, now_ms)
            .await
            .unwrap()
    );
    assert_eq!(
        host.list(&local_now, now_ms).await.unwrap().jobs[0].next_run_at,
        None
    );
    assert!(host.delete(&created.id).await.unwrap());
    assert!(host.list(&local_now, now_ms).await.unwrap().jobs.is_empty());
}

#[tokio::test]
async fn acknowledgement_clears_only_the_selected_missed_counter() {
    let home = tempfile::tempdir().unwrap();
    let host = ScheduledJobsHost::new(home.path().to_owned());
    let now = time::OffsetDateTime::now_utc();
    let now_ms = i64::try_from(now.unix_timestamp_nanos() / 1_000_000).unwrap();
    let start = wall_time(now.date(), 8, 0);
    let after_due = wall_time(now.date(), 10, 0);
    let repeated = wall_time(now.date(), 10, 1);
    let created = host
        .create("Daily".to_owned(), "0 9 * * *".to_owned(), &start, now_ms)
        .await
        .unwrap();
    assert_eq!(
        host.list(&after_due, now_ms).await.unwrap().jobs[0].missed_count,
        1
    );
    assert!(host.acknowledge_missed(&created.id, now_ms).await.unwrap());
    assert_eq!(
        host.list(&repeated, now_ms).await.unwrap().jobs[0].missed_count,
        0
    );
    let started = std::time::Instant::now();
    assert!(
        !host
            .acknowledge_missed("01ARZ3NDEKTSV4RRFFQ69G5FAW", now_ms)
            .await
            .unwrap()
    );
    assert!(started.elapsed() < Duration::from_secs(1));
}
