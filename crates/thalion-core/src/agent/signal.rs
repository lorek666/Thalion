use std::io;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::tool::CancelToken;

/// Process-level Ctrl-C listener for a foreground task. Install inside the
/// application's Tokio runtime and keep the guard alive through task cleanup.
/// Tokio's process-level signal handling stays installed after the guard is dropped.
#[must_use]
pub struct CtrlC(JoinHandle<()>);

impl CtrlC {
    /// Install the native listener before the task begins. The first interrupt
    /// cancels the task, and a second within one second exits with status 130.
    pub fn install(cancel: CancelToken) -> io::Result<Self> {
        #[cfg(unix)]
        let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
        #[cfg(windows)]
        let mut signal = tokio::signal::windows::ctrl_c()?;
        #[cfg(any(unix, windows))]
        return Ok(Self(tokio::spawn(async move {
            let mut previous = None;
            while signal.recv().await.is_some() {
                let now = Instant::now();
                if is_second_interrupt(previous, now) {
                    std::process::exit(130);
                }
                previous = Some(now);
                cancel.cancel();
            }
        })));
        #[cfg(not(any(unix, windows)))]
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Ctrl-C listener unavailable",
        ))
    }
}

fn is_second_interrupt(previous: Option<Instant>, now: Instant) -> bool {
    previous.is_some_and(|previous| now.duration_since(previous) < Duration::from_secs(1))
}

impl Drop for CtrlC {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emergency_exit_requires_a_second_interrupt_within_one_second() {
        let now = Instant::now();
        assert!(!is_second_interrupt(None, now));
        assert!(is_second_interrupt(
            Some(now),
            now + Duration::from_millis(999)
        ));
        assert!(!is_second_interrupt(
            Some(now),
            now + Duration::from_secs(1)
        ));
    }
}
