//! Trusted entry point run by Seatbelt. Stderr is reserved for launch status.

use std::process::ExitCode;

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    supervise().unwrap_or(ExitCode::FAILURE)
}

#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn supervise() -> std::io::Result<ExitCode> {
    use nix::errno::Errno;
    use nix::sys::wait::{WaitStatus, waitpid};
    use std::io::{self, Write};
    use std::path::Path;

    let mut control = io::stderr().lock();
    control.write_all(b"READY\n")?;
    let mut args = std::env::args_os().skip(1);
    // The kernel holds the selected cwd after chdir. Verify the actual
    // directory inside Seatbelt before handing it to the target.
    let cwd_matches = args.next().is_some_and(|approved| {
        std::env::current_dir().is_ok_and(|actual| actual.as_os_str() == approved)
    });
    if !cwd_matches {
        control.write_all(b"FAILED\n")?;
        return Ok(ExitCode::FAILURE);
    }
    let Some(program) = args
        .next()
        .filter(|program| Path::new(program).is_absolute())
    else {
        control.write_all(b"FAILED\n")?;
        return Ok(ExitCode::FAILURE);
    };
    let child = match spawn_target(Path::new(&program), args) {
        Ok(child) => child,
        Err(_) => {
            control.write_all(b"FAILED\n")?;
            return Ok(ExitCode::FAILURE);
        }
    };
    control.write_all(b"STARTED\n")?;
    let code = loop {
        match waitpid(child, None) {
            Ok(WaitStatus::Exited(_, code)) => break code,
            Ok(WaitStatus::Signaled(_, signal, _)) => break 128 + signal as i32,
            Ok(_) | Err(Errno::EINTR) => continue,
            Err(error) => return Err(error.into()),
        }
    };
    writeln!(control, "EXIT {code}")?;
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

#[cfg(target_os = "macos")]
fn spawn_target(
    program: &std::path::Path,
    args: impl Iterator<Item = std::ffi::OsString>,
) -> std::io::Result<nix::unistd::Pid> {
    use nix::spawn::{PosixSpawnAttr, PosixSpawnFileActions, PosixSpawnFlags, posix_spawn};
    use nix::sys::signal::{SigSet, Signal};
    use std::ffi::CString;
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let mut argv = vec![CString::new(program.as_os_str().as_bytes())?];
    for arg in args {
        argv.push(CString::new(arg.as_bytes())?);
    }
    let mut envp = Vec::new();
    for (mut name, value) in std::env::vars_os() {
        name.push("=");
        name.push(value);
        envp.push(CString::new(name.as_bytes())?);
    }
    let null = std::fs::File::open("/dev/null")?;
    let mut actions = PosixSpawnFileActions::init()?;
    actions.add_dup2(null.as_raw_fd(), io::stdin().as_raw_fd())?;
    actions.add_dup2(io::stdout().as_raw_fd(), io::stderr().as_raw_fd())?;
    // Match Command's child disposition when a reader closes its output pipe.
    let mut defaults = SigSet::empty();
    defaults.add(Signal::SIGPIPE);
    let mut attributes = PosixSpawnAttr::init()?;
    attributes.set_sigdefault(&defaults)?;
    attributes.set_flags(PosixSpawnFlags::POSIX_SPAWN_SETSIGDEF)?;
    // Darwin's posix_spawnp falls back to a shell on ENOEXEC, even for absolute paths.
    Ok(posix_spawn(program, &actions, &attributes, &argv, &envp)?)
}
