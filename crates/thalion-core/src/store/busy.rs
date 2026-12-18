use std::time::{Duration, Instant};

use rusqlite::Connection;

pub(super) fn install(conn: &mut Connection, timeout: Duration) -> rusqlite::Result<()> {
    conn.busy_handler(Some(retry_with_budget(
        timeout,
        Instant::now,
        std::thread::sleep,
    )))
}

#[cfg(test)]
pub(super) fn install_with(
    conn: &mut Connection,
    timeout: Duration,
    now: impl FnMut() -> Instant + Send + 'static,
    sleep: impl FnMut(Duration) + Send + 'static,
) -> rusqlite::Result<()> {
    conn.busy_handler(Some(retry_with_budget(timeout, now, sleep)))
}

fn retry_with_budget(
    timeout: Duration,
    mut now: impl FnMut() -> Instant + Send + 'static,
    mut sleep: impl FnMut(Duration) + Send + 'static,
) -> impl FnMut(i32) -> bool + Send + 'static {
    let mut started = None;
    move |count| {
        if count == 0 {
            started = Some(now());
        }
        let started_at = match started {
            Some(started_at) => started_at,
            None => {
                let started_at = now();
                started = Some(started_at);
                started_at
            }
        };
        // Count scheduler delays as well as requested sleep; do not accumulate late wakeups.
        let remaining = timeout.saturating_sub(now().saturating_duration_since(started_at));
        if remaining.is_zero() {
            return false;
        }
        let delay = remaining.min(Duration::from_millis(10));
        sleep(delay);
        now().saturating_duration_since(started_at) < timeout
    }
}

#[cfg(test)]
mod tests {
    use super::retry_with_budget;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn delayed_wakeups_count_towards_the_lock_wait_budget() {
        let base = Instant::now();
        let elapsed = Arc::new(Mutex::new(Duration::ZERO));
        let clock = elapsed.clone();
        let sleeper = elapsed.clone();
        let mut retry = retry_with_budget(
            Duration::from_millis(250),
            move || base + *clock.lock().unwrap(),
            move |delay| {
                *sleeper.lock().unwrap() += delay + Duration::from_millis(100);
            },
        );
        let mut count = 0;
        while retry(count) {
            count += 1;
        }
        let elapsed = *elapsed.lock().unwrap();
        assert!(elapsed < Duration::from_millis(900), "elapsed: {elapsed:?}");
        assert!(elapsed < Duration::from_secs(1), "elapsed: {elapsed:?}");
        assert_eq!(count, 2);
    }

    #[test]
    fn an_expired_budget_stops_sleeping_and_a_new_lock_gets_a_fresh_budget() {
        let base = Instant::now();
        let elapsed = Arc::new(Mutex::new(Duration::ZERO));
        let clock = elapsed.clone();
        let sleeper = elapsed.clone();
        let mut retry = retry_with_budget(
            Duration::from_millis(250),
            move || base + *clock.lock().unwrap(),
            move |delay| *sleeper.lock().unwrap() += delay,
        );
        assert!(retry(0));
        assert_eq!(*elapsed.lock().unwrap(), Duration::from_millis(10));
        *elapsed.lock().unwrap() = Duration::from_millis(250);
        assert!(!retry(1));
        assert_eq!(*elapsed.lock().unwrap(), Duration::from_millis(250));
        assert!(retry(0));
        assert_eq!(*elapsed.lock().unwrap(), Duration::from_millis(260));
    }

    #[test]
    fn zero_budget_never_sleeps() {
        let base = Instant::now();
        let slept = Arc::new(Mutex::new(Duration::ZERO));
        let sleeper = slept.clone();
        let mut retry = retry_with_budget(
            Duration::ZERO,
            move || base,
            move |delay| *sleeper.lock().unwrap() += delay,
        );
        assert!(!retry(0));
        assert_eq!(*slept.lock().unwrap(), Duration::ZERO);
    }
}
