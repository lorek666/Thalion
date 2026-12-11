use std::{
    collections::BTreeMap,
    ffi::OsString,
    io,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tokio::{
    io::{Join, join},
    process::{ChildStdin, ChildStdout},
};

#[cfg(unix)]
#[path = "stdio/unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "stdio/windows.rs"]
mod platform;

const CLEANUP_LIMIT: Duration = Duration::from_secs(2);
const CLEANUP_POLL: Duration = Duration::from_millis(10);

/// A locally configured and already authorized MCP service launch.
#[derive(Clone)]
pub struct StdioLaunch {
    /// Absolute executable path chosen by the host.
    pub executable: PathBuf,
    /// Arguments passed directly to the executable.
    pub args: Vec<OsString>,
    /// Absolute working directory chosen by the host.
    pub directory: PathBuf,
    /// Explicit environment; the application's environment is cleared first.
    pub environment: BTreeMap<OsString, OsString>,
}

/// The asynchronous stdio transport, without process ownership.
pub type StdioPipes = Join<ChildStdout, ChildStdin>;

/// Owns a single process group or Job Object.
#[must_use]
pub struct StdioProcess(Option<platform::ChildGroup>);

impl StdioLaunch {
    /// Start one service in an isolated process group or Job Object. Use from
    /// a Tokio runtime with IO enabled. The host retains the process owner.
    pub fn start(&self) -> io::Result<(StdioProcess, StdioPipes)> {
        let mut process = self.spawn()?;
        let pipes = process.take_pipes()?;
        Ok((process, pipes))
    }

    pub(crate) fn spawn(&self) -> io::Result<StdioProcess> {
        if !self.executable.is_absolute() || !self.directory.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "absolute MCP launch paths required",
            ));
        }
        let mut command = Command::new(&self.executable);
        command
            .args(&self.args)
            .current_dir(&self.directory)
            .env_clear()
            .envs(&self.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        Ok(StdioProcess(Some(platform::ChildGroup::spawn(command)?)))
    }
}

impl StdioProcess {
    pub(crate) fn take_pipes(&mut self) -> io::Result<StdioPipes> {
        let child = self
            .0
            .as_mut()
            .ok_or_else(|| io::Error::other("missing MCP process"))?;
        let (stdout, stdin) = child.take_pipes()?;
        Ok(join(
            ChildStdout::from_std(stdout)?,
            ChildStdin::from_std(stdin)?,
        ))
    }

    /// Terminate the service and wait for cleanup before handing ownership back.
    /// This can block briefly and belongs on the service's worker thread.
    pub fn stop(mut self) -> io::Result<()> {
        self.cleanup()
    }

    fn cleanup(&mut self) -> io::Result<()> {
        if let Some(child) = &mut self.0 {
            child.terminate()?;
            self.0 = None;
        }
        Ok(())
    }

    pub(crate) async fn wait_for_exit(&mut self) -> io::Result<()> {
        let child = self
            .0
            .as_mut()
            .ok_or_else(|| io::Error::other("missing MCP process"))?;
        #[cfg(target_os = "macos")]
        child.watch_exit()?;
        while !child.exited()? {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(())
    }
}

impl Drop for StdioProcess {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

fn wait_for_cleanup(mut stopped: impl FnMut() -> io::Result<bool>) -> io::Result<()> {
    let deadline = Instant::now() + CLEANUP_LIMIT;
    while !stopped()? {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "MCP process cleanup timed out",
            ));
        }
        thread::sleep(CLEANUP_POLL);
    }
    Ok(())
}
