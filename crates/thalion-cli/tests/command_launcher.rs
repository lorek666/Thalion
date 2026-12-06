#![cfg(target_os = "macos")]

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn launcher() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_thalion")).with_file_name("thalion-command-launcher")
}

fn run_launcher(program: &str, args: &[&str]) -> io::Result<Output> {
    Command::new(launcher())
        .arg(std::env::current_dir()?)
        .arg(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
}

#[test]
fn command_output_cannot_write_launch_status() -> io::Result<()> {
    for code in [65, 71] {
        let output = run_launcher(
            "/bin/sh",
            &[
                "-c",
                "printf '%s' 'stdout'; printf 'sandbox-exec: test diagnostic\\nFAILED\\n' >&2; exit \"$1\"",
                "test",
                &code.to_string(),
            ],
        )?;
        assert_eq!(output.status.code(), Some(code));
        assert_eq!(
            output.stderr,
            format!("READY\nSTARTED\nEXIT {code}\n").as_bytes()
        );
        assert_eq!(
            output.stdout,
            b"stdoutsandbox-exec: test diagnostic\nFAILED\n"
        );
    }
    Ok(())
}

#[test]
fn launcher_reports_failure_to_start_target_without_started_confirmation() -> io::Result<()> {
    let output = run_launcher("/nonexistent-thalion-test-command", &[])?;
    assert!(!output.status.success());
    assert_eq!(output.stderr, b"READY\nFAILED\n");
    assert!(output.stdout.is_empty());
    Ok(())
}

#[test]
fn launcher_rejects_an_executable_with_an_unrecognized_format() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let fixture = tempfile::tempdir()?;
    let target = fixture.path().canonicalize()?.join("empty");
    std::fs::File::create(&target)?;
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700))?;
    let output = Command::new(launcher())
        .arg(std::env::current_dir()?)
        .arg(&target)
        .stdin(Stdio::null())
        .output()?;
    assert_eq!(output.stderr, b"READY\nFAILED\n");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    Ok(())
}

#[test]
fn target_keeps_default_sigpipe_when_its_output_pipe_closes() -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let output = Command::new(launcher())
        .arg(std::env::current_dir()?)
        .arg("/usr/bin/yes")
        .stdin(Stdio::null())
        .stdout(writer)
        .output()?;
    assert_eq!(output.status.code(), Some(141));
    assert_eq!(output.stderr, b"READY\nSTARTED\nEXIT 141\n");
    Ok(())
}

#[test]
fn launcher_does_not_start_the_target_when_actual_cwd_differs() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let wrong_cwd = fixture.path().join("different");
    std::fs::create_dir(&wrong_cwd)?;
    let output = Command::new(launcher())
        .arg(fixture.path().canonicalize()?)
        .args(["/usr/bin/touch", "ran"])
        .current_dir(&wrong_cwd)
        .stdin(Stdio::null())
        .output()?;
    assert!(!output.status.success());
    assert_eq!(output.stderr, b"READY\nFAILED\n");
    assert!(!wrong_cwd.join("ran").exists());
    Ok(())
}
