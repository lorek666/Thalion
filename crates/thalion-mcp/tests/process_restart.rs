use std::time::{Duration, Instant};

use thalion_mcp::{ProcessRestart, RestartStatus};

fn seconds(value: u64) -> Duration {
    Duration::from_secs(value)
}

#[test]
fn five_crashes_inside_five_minutes_trip_one_service() -> Result<(), &'static str> {
    let origin = Instant::now();
    let mut failing = ProcessRestart::default();
    let mut healthy = ProcessRestart::default();
    let unrelated = healthy.try_start(origin).ok_or("healthy reservation")?;
    assert!(!failing.crashed(&unrelated, origin));
    let mut now = origin;
    for delay in [1, 2, 4, 8] {
        let attempt = failing.try_start(now).ok_or("expected available retry")?;
        assert_eq!(failing.status(now), RestartStatus::Running);
        assert!(failing.try_start(now).is_none());
        assert!(!failing.crashed(&unrelated, now));
        assert!(failing.crashed(&attempt, now));
        assert!(!failing.crashed(&attempt, now));
        assert_eq!(failing.status(now), RestartStatus::Waiting(seconds(delay)));
        assert!(failing.try_start(now).is_none());
        now += seconds(delay);
    }
    let attempt = failing.try_start(now).ok_or("expected fifth attempt")?;
    assert!(failing.crashed(&attempt, now));
    assert_eq!(
        failing.status(now + seconds(600)),
        RestartStatus::Unavailable
    );
    assert!(failing.try_start(now + seconds(600)).is_none());
    assert_eq!(healthy.status(now), RestartStatus::Running);
    Ok(())
}

#[test]
fn older_crashes_age_out_and_backoff_is_capped() -> Result<(), &'static str> {
    let origin = Instant::now();
    let mut policy = ProcessRestart::default();
    for (index, delay) in [1, 2, 4, 8, 16, 32, 60, 60].into_iter().enumerate() {
        let started = origin + seconds(index as u64 * 100);
        let attempt = policy
            .try_start(started)
            .ok_or("earlier crashes should age out")?;
        let failed = started + seconds(10);
        assert!(policy.crashed(&attempt, failed));
        assert_eq!(
            policy.status(failed),
            RestartStatus::Waiting(seconds(delay))
        );
        assert_eq!(policy.status(failed + seconds(delay)), RestartStatus::Ready);
    }
    let now = origin + seconds(800);
    let attempt = policy
        .try_start(now)
        .ok_or("expected healthy reservation")?;
    assert!(policy.crashed(&attempt, now + seconds(300)));
    assert_eq!(
        policy.status(now + seconds(300)),
        RestartStatus::Waiting(seconds(1))
    );
    Ok(())
}

#[test]
fn closing_discards_pending_restarts_and_late_failures() -> Result<(), &'static str> {
    let start = Instant::now();
    for already_crashed in [false, true] {
        let mut policy = ProcessRestart::default();
        let attempt = policy
            .try_start(start)
            .ok_or("expected initial reservation")?;
        if already_crashed {
            assert!(policy.crashed(&attempt, start));
        }
        policy.close();
        policy.close();
        assert_eq!(policy.status(start), RestartStatus::Closed);
        assert!(!policy.crashed(&attempt, start));
        assert!(policy.try_start(start + seconds(600)).is_none());
    }
    let mut unused = ProcessRestart::default();
    unused.close();
    assert!(unused.try_start(start).is_none());
    Ok(())
}

#[test]
fn a_previous_child_cannot_settle_the_current_reservation() -> Result<(), &'static str> {
    let origin = Instant::now();
    let mut policy = ProcessRestart::default();
    let first = policy
        .try_start(origin)
        .ok_or("expected first reservation")?;
    assert!(policy.crashed(&first, origin));
    let now = origin + seconds(1);
    let second = policy
        .try_start(now)
        .ok_or("expected retry after one second")?;
    assert!(!policy.crashed(&first, now));
    assert_eq!(policy.status(now), RestartStatus::Running);
    assert!(policy.crashed(&second, now));
    assert_eq!(policy.status(now), RestartStatus::Waiting(seconds(2)));
    Ok(())
}
