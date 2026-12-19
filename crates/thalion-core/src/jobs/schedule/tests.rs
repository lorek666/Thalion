use std::time::{Duration, Instant};

use time::{Date, Month, PrimitiveDateTime, Time};

use super::{CronError, CronSchedule};

fn dt(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> PrimitiveDateTime {
    PrimitiveDateTime::new(
        Date::from_calendar_date(year, Month::try_from(month).unwrap(), day).unwrap(),
        Time::from_hms(hour, minute, second).unwrap(),
    )
}

#[test]
fn parses_five_field_cron_syntax_and_normalizes_spacing() {
    let schedule = CronSchedule::parse("  */15   9-17/2  1,15  2,4  1-5  ").unwrap();
    assert_eq!(schedule.as_str(), "*/15 9-17/2 1,15 2,4 1-5");
    assert!(schedule.matches(dt(2024, 2, 15, 9, 30, 45)));
    assert!(!schedule.matches(dt(2024, 2, 15, 10, 30, 0)));
    assert!(!schedule.matches(dt(2024, 2, 15, 9, 31, 0)));
}

#[test]
fn accepts_single_values_ranges_lists_and_both_sunday_numbers() {
    assert!(CronSchedule::parse("5 4 1 1 0").is_ok());
    assert!(CronSchedule::parse("5 4 1 1 7").is_ok());
    assert!(CronSchedule::parse("5-10 1-3 1-31 1-12 0-7").is_ok());
    assert!(CronSchedule::parse("*/5 */2 */3 */4 */2").is_ok());
    let large_step = CronSchedule::parse("*/65536 * * * *").unwrap();
    assert!(large_step.matches(dt(2024, 1, 1, 0, 0, 0)));
    assert!(!large_step.matches(dt(2024, 1, 1, 0, 1, 0)));

    let sunday_zero = CronSchedule::parse("0 0 * * 0").unwrap();
    let sunday_seven = CronSchedule::parse("0 0 * * 7").unwrap();
    assert!(sunday_zero.matches(dt(2024, 2, 4, 0, 0, 0)));
    assert!(sunday_seven.matches(dt(2024, 2, 4, 0, 0, 0)));
}

#[test]
fn rejects_invalid_or_impossible_expressions_without_echoing_input() {
    let invalid = [
        "",
        "* * * *",
        "* * * * * *",
        "60 * * * *",
        "* 24 * * *",
        "* * 0 * *",
        "* * * 13 *",
        "* * * * 8",
        "* * 8-2 * *",
        "*/0 * * * *",
        "5/15 * * * *",
        "1,,2 * * * *",
        "* * * * *\n",
        "* * * * 周",
        "0 0 30 2 *",
        "0 0 31 4 *",
    ];
    for expression in invalid {
        let error = CronSchedule::parse(expression).unwrap_err();
        assert_eq!(error, CronError::InvalidExpression, "{expression:?}");
        if !expression.is_empty() {
            assert!(!error.to_string().contains(expression));
        }
    }
    assert_eq!(
        CronSchedule::parse(&"1".repeat(129)).unwrap_err(),
        CronError::ExpressionTooLong
    );
    assert!(CronSchedule::parse("0 0 29 2 *").is_ok());
    assert!(CronSchedule::parse("0 0 31 4 1").is_ok());
}

#[test]
fn mixed_wildcard_lists_remain_restricted_for_vixie_union() {
    let mixed_dom = CronSchedule::parse("0 0 1,* * 5").unwrap();
    assert!(mixed_dom.matches(dt(2024, 1, 2, 0, 0, 0)));

    let mixed_dow = CronSchedule::parse("0 0 1 * 1,*/2").unwrap();
    assert!(mixed_dow.matches(dt(2024, 1, 1, 0, 0, 0)));
}

#[test]
fn applies_vixie_union_only_when_both_day_fields_are_restricted() {
    let union = CronSchedule::parse("0 0 13 * 5").unwrap();
    assert!(union.matches(dt(2024, 1, 13, 0, 0, 0)));
    assert!(union.matches(dt(2024, 1, 5, 0, 0, 0)));
    assert!(!union.matches(dt(2024, 1, 9, 0, 0, 0)));

    let dom_only = CronSchedule::parse("0 0 13 * *").unwrap();
    let dow_only = CronSchedule::parse("0 0 * * 5").unwrap();
    assert!(dom_only.matches(dt(2024, 1, 13, 0, 0, 0)));
    assert!(!dom_only.matches(dt(2024, 1, 5, 0, 0, 0)));
    assert!(dow_only.matches(dt(2024, 1, 5, 0, 0, 0)));
    assert!(!dow_only.matches(dt(2024, 1, 13, 0, 0, 0)));
}

#[test]
fn next_after_jumps_across_days_months_and_years_at_minute_precision() {
    let every_day = CronSchedule::parse("0 0 * * *").unwrap();
    assert_eq!(
        every_day.next_after(dt(2024, 1, 31, 23, 59, 0)),
        Some(dt(2024, 2, 1, 0, 0, 0))
    );
    assert_eq!(
        every_day.next_after(dt(2024, 12, 31, 23, 59, 30)),
        Some(dt(2025, 1, 1, 0, 0, 0))
    );

    let minute_one = CronSchedule::parse("1 * * * *").unwrap();
    assert_eq!(
        minute_one.next_after(dt(2024, 1, 1, 12, 0, 30)),
        Some(dt(2024, 1, 1, 12, 1, 0))
    );
    assert_eq!(
        minute_one.next_after(dt(2024, 1, 1, 12, 1, 0)),
        Some(dt(2024, 1, 1, 13, 1, 0))
    );
}

#[test]
fn next_after_handles_leap_days_across_a_non_leap_century() {
    let leap_day = CronSchedule::parse("0 0 29 2 *").unwrap();
    assert_eq!(
        leap_day.next_after(dt(2023, 3, 1, 0, 0, 0)),
        Some(dt(2024, 2, 29, 0, 0, 0))
    );
    assert_eq!(
        leap_day.next_after(dt(2096, 2, 29, 0, 0, 0)),
        Some(dt(2104, 2, 29, 0, 0, 0))
    );
}

#[test]
fn count_missed_observes_exclusive_start_inclusive_end_and_cap_lookahead() {
    let every_minute = CronSchedule::parse("* * * * *").unwrap();
    let after = dt(2024, 1, 1, 12, 0, 0);
    let until = dt(2024, 1, 1, 12, 3, 0);
    assert_eq!(
        every_minute.count_missed(after, until, 3),
        super::super::MissedRuns {
            count: 3,
            capped: false
        }
    );
    assert_eq!(
        every_minute.count_missed(after, until, 2),
        super::super::MissedRuns {
            count: 2,
            capped: true
        }
    );
    assert_eq!(
        every_minute.count_missed(after, after, 2),
        super::super::MissedRuns {
            count: 0,
            capped: false
        }
    );
    assert_eq!(
        every_minute.count_missed(until, after, 0),
        super::super::MissedRuns {
            count: 0,
            capped: false
        }
    );
    assert_eq!(
        every_minute.count_missed(after, until, 0),
        super::super::MissedRuns {
            count: 0,
            capped: true
        }
    );
}

#[test]
fn ten_year_count_respects_cap_without_minute_scanning() {
    let every_minute = CronSchedule::parse("* * * * *").unwrap();
    let start = dt(2020, 1, 1, 0, 0, 0);
    let end = dt(2030, 1, 1, 0, 0, 0);
    let started = Instant::now();
    let missed = every_minute.count_missed(start, end, 1_000);
    assert_eq!(missed.count, 1_000);
    assert!(missed.capped);
    assert!(started.elapsed() < Duration::from_millis(500));
}
