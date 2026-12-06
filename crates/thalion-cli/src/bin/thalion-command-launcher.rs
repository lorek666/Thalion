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
    use std::io::{self, Write};
    use std::os::fd::AsFd;
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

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
    let result = io::stdout()
        .as_fd()
        .try_clone_to_owned()
        .and_then(|output| {
            Command::new(program)
                .args(args)
                .stdin(Stdio::null())
                .stderr(Stdio::from(output))
                .spawn()
        });
    let mut child = match result {
        Ok(child) => child,
        Err(_) => {
            control.write_all(b"FAILED\n")?;
            return Ok(ExitCode::FAILURE);
        }
    };
    control.write_all(b"STARTED\n")?;
    let status = child.wait()?;
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    writeln!(control, "EXIT {code}")?;
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}
