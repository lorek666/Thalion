use super::{OUTPUT_LIMIT, ProcessGroup, UNKNOWN, profile, sandbox_command, supervise};
use std::{fs, io, time::Duration};
use thalion_core::tool::{CancelToken, ToolErrorCode};

#[test]
fn generated_profile_has_only_the_root_data_exception() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let generated = profile(&root, &root.join("task"), "/bin/bash".as_ref())
        .map_err(|(_, message)| io::Error::other(message))?;
    let root_rules: Vec<_> = generated
        .lines()
        .filter(|line| line.contains("\"/\""))
        .collect();
    assert_eq!(root_rules, ["(allow file-read-data (literal \"/\"))"]);
    assert!(generated.contains("(deny default)"));
    Ok(())
}

#[tokio::test]
async fn invalid_profile_cannot_start_the_launcher() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let marker = fixture.path().join("ran");
    let mut command = sandbox_command("(version 1) (invalid-form)");
    command.arg("/usr/bin/touch").arg(&marker);
    let result = supervise(command, Duration::from_secs(5), &CancelToken::new()).await;
    assert_eq!(
        result.err().map(|failure| failure.0),
        Some(ToolErrorCode::SandboxUnavailable)
    );
    assert!(!marker.exists());
    Ok(())
}

#[tokio::test]
async fn interrupted_start_confirmation_reaps_descendants_and_does_not_retry() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let rules = profile(&root, &root, "/bin/bash".as_ref())
        .map_err(|(_, message)| io::Error::other(message))?;
    let mut command = sandbox_command(&rules);
    // Stand in for the trusted launcher. The controlled child inherits stdout,
    // uses no control descriptor and survives TERM unless the group is killed.
    command.current_dir(&root).args([
        "/bin/bash", "-c",
        "printf 'READY\\n' >&2; (trap '' TERM; printf x >> executions; sleep 3; touch late) 2>&1 & while [ ! -f executions ]; do sleep 0.01; done; exit 1",
    ]);
    let result = supervise(command, Duration::from_secs(10), &CancelToken::new()).await;
    let (code, message) = result
        .err()
        .ok_or_else(|| io::Error::other("expected interrupted startup"))?;
    assert_eq!(code, ToolErrorCode::IoError);
    assert!(message.contains("effects are unknown"));
    assert_eq!(fs::read(root.join("executions"))?, b"x");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!root.join("late").exists());
    Ok(())
}

#[tokio::test]
async fn confirmed_exit_reaps_background_output_writers_before_draining() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let rules = profile(&root, &root, "/bin/bash".as_ref())
        .map_err(|(_, message)| io::Error::other(message))?;
    let mut command = sandbox_command(&rules);
    command.current_dir(&root).args([
        "/bin/bash", "-c",
        "printf 'READY\\nSTARTED\\n' >&2; (sleep 3; touch late) 2>&1 & printf done; printf 'EXIT 7\\n' >&2; exit 7",
    ]);
    let result = supervise(command, Duration::from_secs(2), &CancelToken::new()).await;
    assert_eq!(result, Ok("exit_code: 7\ndone".to_owned()));
    tokio::time::sleep(Duration::from_millis(3200)).await;
    assert!(!root.join("late").exists());
    Ok(())
}

#[tokio::test]
async fn a_live_member_prevents_acknowledging_a_denied_group_signal() -> io::Result<()> {
    let mut child = tokio::process::Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let mut group = ProcessGroup::new(&child).map_err(|(_, message)| io::Error::other(message))?;
    let result = group
        .check_signal_result(Err(nix::errno::Errno::EPERM))
        .await;
    group
        .signal(nix::sys::signal::Signal::SIGKILL)
        .await
        .map_err(|(_, message)| io::Error::other(message))?;
    child.wait().await?;
    group.armed = false;
    assert_eq!(result, Err(UNKNOWN));
    Ok(())
}

#[tokio::test]
async fn combined_output_keeps_at_most_one_mib_and_drains_the_rest() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let rules = profile(&root, &root, "/bin/bash".as_ref())
        .map_err(|(_, message)| io::Error::other(message))?;
    let mut command = sandbox_command(&rules);
    command.current_dir(root).args([
        "/bin/bash", "-c",
        "printf 'READY\\nSTARTED\\n' >&2; (printf out; printf err >&2; /usr/bin/head -c 1100000 /dev/zero) 2>&1; printf 'EXIT 65\\n' >&2",
    ]);
    let result = supervise(command, Duration::from_secs(5), &CancelToken::new())
        .await
        .map_err(|(_, message)| io::Error::other(message))?;
    let output = result
        .strip_prefix("exit_code: 65\noutput_truncated: true\n")
        .ok_or_else(|| io::Error::other("missing exit code or truncation marker"))?;
    assert_eq!(output.len(), OUTPUT_LIMIT);
    assert!(output.starts_with("outerr"));
    assert!(output.as_bytes()[6..].iter().all(|byte| *byte == 0));
    Ok(())
}
