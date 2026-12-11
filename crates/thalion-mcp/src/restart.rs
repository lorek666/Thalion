use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

const FIRST_DELAY: Duration = Duration::from_secs(1);
const MAX_DELAY: Duration = Duration::from_secs(60);
const CRASH_WINDOW: Duration = Duration::from_secs(300);
const CRASH_LIMIT: usize = 5;

/// Whether the supervisor may start this service at the given instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartStatus {
    /// No active child or current delay.
    Ready,
    /// An attempt started and has not been settled by the supervisor.
    Running,
    /// Remaining quiet time before another attempt is eligible.
    Waiting(Duration),
    /// A crash burst requires the user to enable a new supervisor.
    Unavailable,
    /// The supervisor has explicitly stopped this service.
    Closed,
}

enum State {
    Ready,
    Running {
        attempt: ProcessAttempt,
        since: Instant,
    },
    Waiting {
        since: Instant,
        delay: Duration,
    },
    Unavailable,
    Closed,
}

/// Identity of a single reservation, scoped to its originating supervisor.
#[derive(Clone)]
pub struct ProcessAttempt(Arc<()>);

/// Per-service retry policy using times from the supervisor's monotonic clock.
/// The supervisor retains process ownership and calls `crashed` only after reaping an attempt.
pub struct ProcessRestart {
    state: State,
    recent: VecDeque<Instant>,
    next_delay: Duration,
}

impl Default for ProcessRestart {
    fn default() -> Self {
        Self {
            state: State::Ready,
            recent: VecDeque::new(),
            next_delay: FIRST_DELAY,
        }
    }
}

impl ProcessRestart {
    /// Inspect the current status without reserving a process start.
    pub fn status(&self, now: Instant) -> RestartStatus {
        match self.state {
            State::Ready => RestartStatus::Ready,
            State::Running { .. } => RestartStatus::Running,
            State::Waiting { since, delay } => {
                let remaining = delay.saturating_sub(now.saturating_duration_since(since));
                if remaining.is_zero() {
                    RestartStatus::Ready
                } else {
                    RestartStatus::Waiting(remaining)
                }
            }
            State::Unavailable => RestartStatus::Unavailable,
            State::Closed => RestartStatus::Closed,
        }
    }

    /// Reserve the one active attempt if its delay has elapsed.
    pub fn try_start(&mut self, now: Instant) -> Option<ProcessAttempt> {
        if self.status(now) != RestartStatus::Ready {
            return None;
        }
        let attempt = ProcessAttempt(Arc::new(()));
        self.state = State::Running {
            attempt: attempt.clone(),
            since: now,
        };
        Some(attempt)
    }

    /// Record an unexpected end of the current attempt. A failed launch also
    /// settles its reservation. Other notifications leave the policy unchanged.
    pub fn crashed(&mut self, finished: &ProcessAttempt, now: Instant) -> bool {
        let State::Running { attempt, since } = &self.state else {
            return false;
        };
        if !Arc::ptr_eq(&attempt.0, &finished.0) {
            return false;
        }
        if now.saturating_duration_since(*since) >= CRASH_WINDOW {
            self.next_delay = FIRST_DELAY;
        }
        while self
            .recent
            .front()
            .is_some_and(|time| now.saturating_duration_since(*time) >= CRASH_WINDOW)
        {
            self.recent.pop_front();
        }
        self.recent.push_back(now);
        if self.recent.len() == CRASH_LIMIT {
            self.state = State::Unavailable;
            return true;
        }
        self.state = State::Waiting {
            since: now,
            delay: self.next_delay,
        };
        self.next_delay = (self.next_delay * 2).min(MAX_DELAY);
        true
    }

    pub(crate) fn interrupted(&mut self, finished: &ProcessAttempt, now: Instant) {
        if let State::Running { attempt, .. } = &self.state
            && Arc::ptr_eq(&attempt.0, &finished.0)
        {
            self.state = State::Waiting {
                since: now,
                delay: FIRST_DELAY,
            };
        }
    }

    /// Permanently stop attempts from this supervisor, including pending retries.
    pub fn close(&mut self) {
        self.state = State::Closed;
        self.recent.clear();
    }
}
