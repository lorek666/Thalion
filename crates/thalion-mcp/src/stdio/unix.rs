use std::{
    io,
    os::unix::process::CommandExt,
    process::{Child, ChildStdin, ChildStdout, Command},
};

use nix::{
    errno::Errno,
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
#[cfg(target_os = "macos")]
use nix::{
    libc::timespec,
    sys::event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue},
};

use super::wait_for_cleanup;

#[cfg(target_os = "macos")]
const NO_WAIT: timespec = timespec {
    tv_sec: 0,
    tv_nsec: 0,
};

pub(super) struct ChildGroup {
    leader: Child,
    group: Pid,
    #[cfg(target_os = "macos")]
    exit_watch: Option<Kqueue>,
}

impl ChildGroup {
    pub(super) fn spawn(mut command: Command) -> io::Result<Self> {
        let leader = command.process_group(0).spawn()?;
        let pid = i32::try_from(leader.id()).map_err(io::Error::other)?;
        Ok(Self {
            leader,
            group: Pid::from_raw(pid),
            #[cfg(target_os = "macos")]
            exit_watch: None,
        })
    }

    pub(super) fn take_pipes(&mut self) -> io::Result<(ChildStdout, ChildStdin)> {
        let stdout = self
            .leader
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing MCP stdout"))?;
        let stdin = self
            .leader
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing MCP stdin"))?;
        Ok((stdout, stdin))
    }

    pub(super) fn terminate(&mut self) -> io::Result<()> {
        wait_for_cleanup(|| {
            match killpg(self.group, Signal::SIGKILL) {
                Ok(()) | Err(Errno::ESRCH) => {}
                Err(Errno::EPERM) if cfg!(target_os = "macos") => {}
                Err(Errno::EINTR) => return Ok(false),
                Err(error) => return Err(error.into()),
            }
            if group_has_live_members(self.group.as_raw())? {
                return Ok(false);
            }
            Ok(self.leader.try_wait()?.is_some())
        })
    }

    #[cfg(target_os = "macos")]
    pub(super) fn watch_exit(&mut self) -> io::Result<()> {
        self.exit_watch = watch_exit(self.group.as_raw())?;
        Ok(())
    }

    /// Observe process exit before reaping, while the leader still pins its group ID.
    #[cfg(target_os = "macos")]
    pub(super) fn exited(&self) -> io::Result<bool> {
        let Some(queue) = &self.exit_watch else {
            return Ok(true);
        };
        let mut events = [KEvent::new(
            0,
            EventFilter::EVFILT_PROC,
            EvFlags::empty(),
            FilterFlag::empty(),
            0,
            0,
        )];
        match queue.kevent(&[], &mut events, Some(NO_WAIT)) {
            Ok(1) if events[0].flags().contains(EvFlags::EV_ERROR) => {
                Err(io::Error::other("cannot monitor MCP leader"))
            }
            Ok(count) => Ok(count != 0),
            Err(Errno::EINTR) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn exited(&self) -> io::Result<bool> {
        use nix::sys::wait::{Id, WaitPidFlag, WaitStatus, waitid};
        let flags = WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT;
        match waitid(Id::Pid(self.group), flags) {
            Ok(WaitStatus::StillAlive) | Err(Errno::EINTR) => Ok(false),
            Ok(_) => Ok(true),
            Err(error) => Err(error.into()),
        }
    }
}

#[cfg(target_os = "macos")]
fn watch_exit(pid: i32) -> io::Result<Option<Kqueue>> {
    let queue = Kqueue::new()?;
    let watch = KEvent::new(
        usize::try_from(pid).map_err(io::Error::other)?,
        EventFilter::EVFILT_PROC,
        EvFlags::EV_ADD | EvFlags::EV_ONESHOT,
        FilterFlag::NOTE_EXIT,
        0,
        0,
    );
    match queue.kevent(&[watch], &mut [], Some(NO_WAIT)) {
        Ok(_) => Ok(Some(queue)),
        Err(Errno::ESRCH) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "macos")]
fn group_has_live_members(group: i32) -> io::Result<bool> {
    use std::process::Stdio;

    let view = Command::new("/bin/ps")
        .args(["-axo", "pgid=,state="])
        .env_clear()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !view.status.success() {
        return Err(io::Error::other("cannot inspect MCP process group"));
    }
    let rows = String::from_utf8(view.stdout).map_err(io::Error::other)?;
    Ok(rows.lines().any(|line| {
        let mut fields = line.split_whitespace();
        fields.next().and_then(|pid| pid.parse().ok()) == Some(group)
            && fields.next().is_some_and(|state| !state.starts_with('Z'))
    }))
}

#[cfg(not(target_os = "macos"))]
fn group_has_live_members(group: i32) -> io::Result<bool> {
    use std::fs;

    for process in fs::read_dir("/proc")? {
        let process = process?;
        if process
            .file_name()
            .to_str()
            .and_then(|pid| pid.parse::<u32>().ok())
            .is_none()
        {
            continue;
        }
        let stat = match fs::read(process.path().join("stat")) {
            Ok(stat) => stat,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) if error.raw_os_error() == Some(Errno::ESRCH as i32) => continue,
            Err(error) => return Err(error),
        };
        let stat = String::from_utf8_lossy(&stat);
        let Some((_, fields)) = stat.rsplit_once(')') else {
            return Err(io::Error::other("cannot read MCP process group membership"));
        };
        let mut fields = fields.split_whitespace();
        let state = fields
            .next()
            .ok_or_else(|| io::Error::other("missing process state"))?;
        let process_group: i32 = fields
            .nth(1)
            .and_then(|number| number.parse().ok())
            .ok_or_else(|| io::Error::other("missing process group"))?;
        if process_group == group && !matches!(state, "Z" | "X") {
            return Ok(true);
        }
    }
    Ok(false)
}
