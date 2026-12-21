use std::io;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use thalion_core::permission::DefaultPermissionService;
#[cfg(target_os = "macos")]
use thalion_core::permission::{CallOrigin, PermissionService, UserAnswer};
use thalion_core::provider::ToolCall;
use thalion_core::tool::{
    CancelToken, CheckpointError, CheckpointOp, CheckpointStore, Effect, Intent, ReadLedger,
    ToolCtx, new_tool_id,
};
use thalion_tools::{InvocationStatus, ToolRegistry, register_command_tool, register_file_tools};

#[cfg(target_os = "macos")]
// Keep test-only sandbox launches from racing each other's launcher control frames.
static MACOS_COMMAND_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Journal;

impl CheckpointStore for Journal {
    fn checkpoint(&self, _: &str, _: &Path, _: CheckpointOp) -> Result<String, CheckpointError> {
        Err(io::Error::other("a command cannot promise a restore point").into())
    }

    fn log_intent(&self, _: &str, intent: &Intent) -> Result<(), CheckpointError> {
        assert_eq!(intent.tool, "run_command");
        assert!(!intent.approval_digest.is_empty());
        Ok(())
    }

    fn log_effect(&self, _: &str, _: &Effect) -> Result<(), CheckpointError> {
        Ok(())
    }

    fn undo_task(&self, _: &str) -> Result<thalion_core::tool::UndoReport, CheckpointError> {
        Err(io::Error::other("command undo is outside this tool").into())
    }

    fn undo_file(
        &self,
        _: &str,
        _: &Path,
    ) -> Result<thalion_core::tool::UndoReport, CheckpointError> {
        Err(io::Error::other("command undo is outside this tool").into())
    }
}

struct Fixture {
    registry: ToolRegistry,
    permissions: DefaultPermissionService,
    ctx: ToolCtx,
    _workspace: tempfile::TempDir,
    home: tempfile::TempDir,
}

impl Fixture {
    fn new() -> io::Result<Self> {
        Self::with_application(Path::new(env!("CARGO_BIN_EXE_thalion")))
    }

    fn with_application(application: &Path) -> io::Result<Self> {
        let workspace = tempfile::tempdir()?;
        let path = thalion_core::permission::normalize_path(workspace.path(), workspace.path())
            .ok_or_else(|| io::Error::other("could not normalize the fixture workspace"))?;
        let home = tempfile::tempdir()?;
        let ctx = ToolCtx {
            session_id: new_tool_id(),
            task_id: new_tool_id(),
            workspace: path.clone(),
            workspace_dir: ToolCtx::open_workspace(&path)?,
            cancel: CancelToken::new(),
            ledger: Arc::new(ReadLedger::default()),
            checkpoints: Arc::new(Journal),
        };
        let mut registry = ToolRegistry::new();
        register_file_tools(&mut registry).map_err(io::Error::other)?;
        register_command_tool(&mut registry, application, home.path()).map_err(io::Error::other)?;
        Ok(Self {
            registry,
            permissions: DefaultPermissionService::new(),
            ctx,
            _workspace: workspace,
            home,
        })
    }

    async fn invoke(&self, call: ToolCall) -> InvocationStatus {
        self.registry
            .invoke(call, &self.ctx, &self.permissions)
            .await
    }

    #[cfg(target_os = "macos")]
    async fn run(&self, call: ToolCall) -> io::Result<thalion_core::tool::ToolResult> {
        let _run_lock = MACOS_COMMAND_TEST_LOCK.lock().await;
        let (_, approval_digest, argv) = needs_approval(self.invoke(call.clone()).await)?;
        assert!(Path::new(&argv[0]).is_absolute());
        let raw: Vec<String> = serde_json::from_value(call.args["argv"].clone())?;
        assert_eq!(argv[1..], raw[1..]);
        self.answer(&call, &approval_digest, UserAnswer::Approved);
        completed(self.invoke(call).await)
    }

    #[cfg(target_os = "macos")]
    fn answer(&self, call: &ToolCall, digest: &str, answer: UserAnswer) {
        self.permissions.record_answer(
            &CallOrigin {
                session_id: &self.ctx.session_id,
                task_id: &self.ctx.task_id,
                workspace: &self.ctx.workspace,
            },
            &call.id,
            digest,
            answer,
        );
    }
}

fn command(argv: &[&str]) -> ToolCall {
    ToolCall {
        id: new_tool_id(),
        name: "run_command".into(),
        args: json!({"argv": argv}),
        provider_state: None,
    }
}

#[cfg(target_os = "macos")]
fn completed(status: InvocationStatus) -> io::Result<thalion_core::tool::ToolResult> {
    match status {
        InvocationStatus::Completed(result) => Ok(result),
        other => Err(io::Error::other(format!(
            "expected tool result, got {other:?}"
        ))),
    }
}

#[cfg(target_os = "macos")]
fn needs_approval(
    status: InvocationStatus,
) -> io::Result<(thalion_core::permission::Risk, String, Vec<String>)> {
    match status {
        InvocationStatus::NeedsApproval {
            risk,
            approval_digest,
            argv: Some(argv),
            ..
        } => Ok((risk, approval_digest, argv)),
        other => Err(io::Error::other(format!(
            "expected command approval with argv, got {other:?}"
        ))),
    }
}

#[cfg(target_os = "macos")]
fn as_path(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other("test path is not UTF-8"))
}

#[cfg(target_os = "macos")]
#[path = "run_command/redaction.rs"]
mod redaction;

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn unsupported_platform_denies_even_when_program_does_not_exist() -> io::Result<()> {
    let fixture = Fixture::new()?;
    assert_eq!(
        fixture
            .invoke(command(&["nonexistent-thalion-test-program"]))
            .await,
        InvocationStatus::Denied(thalion_core::permission::DenyReason::SandboxUnavailable)
    );
    assert_eq!(fixture.ctx.workspace.read_dir()?.count(), 0);
    assert_eq!(fixture.home.path().read_dir()?.count(), 0);
    Ok(())
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::{fs, net::TcpListener, os::unix::fs::PermissionsExt, time::Duration};
    use thalion_core::{
        permission::{DenyReason, Risk},
        tool::ToolErrorCode,
    };

    #[tokio::test]
    async fn refusal_leaves_the_workspace_untouched() -> io::Result<()> {
        let fixture = Fixture::new()?;
        let call = command(&["touch", "should-not-exist"]);
        let (_, approval_digest, argv) = needs_approval(fixture.invoke(call.clone()).await)?;
        assert_eq!(argv, ["/usr/bin/touch", "should-not-exist"]);
        assert!(!fixture.ctx.workspace.join("should-not-exist").exists());
        fixture.answer(&call, &approval_digest, UserAnswer::Refused);
        assert_eq!(
            fixture.invoke(call).await,
            InvocationStatus::Denied(DenyReason::UserDenied)
        );
        assert!(!fixture.ctx.workspace.join("should-not-exist").exists());
        Ok(())
    }

    #[tokio::test]
    async fn shipped_launcher_runs_in_approved_cwd_and_preserves_literal_arguments()
    -> io::Result<()> {
        let fixture = Fixture::new()?;
        let folder = fixture.ctx.workspace.join("source");
        fs::create_dir(&folder)?;
        fs::write(folder.join("source.txt"), "first\nsecond\n")?;
        let mut call = command(&["wc", "-l", "source.txt"]);
        call.args["cwd"] = json!("source");
        let result = fixture.run(call).await?;
        assert!(result.content.starts_with("exit_code: 0\n"), "{result:?}");
        assert_eq!(result.content.split_whitespace().last(), Some("source.txt"));
        assert!(
            result
                .content
                .lines()
                .last()
                .map(str::split_whitespace)
                .and_then(|mut fields| fields.next())
                == Some("2")
        );

        let args = [";", "$(touch marker)", "*", ">", "", "中\n文"];
        let mut argv = vec!["printf", "[%s]"];
        argv.extend(args);
        let result = fixture.run(command(&argv)).await?;
        assert!(!result.is_error, "{result:?}");
        assert!(
            result
                .content
                .ends_with("[;][$(touch marker)][*][>][][中\n文]")
        );
        assert!(!fixture.ctx.workspace.join("marker").exists());
        Ok(())
    }

    #[tokio::test]
    async fn root_startup_exception_does_not_authorize_an_outside_subtree() -> io::Result<()> {
        let fixture = Fixture::new()?;
        let outside = tempfile::tempdir()?;
        let child = outside.path().join("fixture-private.txt");
        fs::write(&child, "FAKE-OUTSIDE-CONTENT")?;
        let absolute_dir = as_path(outside.path())?;
        let absolute_file = as_path(&child)?;
        for (argv, marker) in [
            (vec!["ls", "-1", absolute_dir], "fixture-private.txt"),
            (vec!["cat", absolute_file], "FAKE-OUTSIDE-CONTENT"),
        ] {
            let result = fixture.run(command(&argv)).await?;
            assert!(
                !result.is_error && !result.content.starts_with("exit_code: 0\n"),
                "{result:?}"
            );
            assert!(!result.content.lines().skip(1).any(|line| line == marker));
        }
        let result = fixture
            .run(command(&[
                "sh",
                "-c",
                r#"printf modified > "$1""#,
                "test",
                absolute_file,
            ]))
            .await?;
        assert!(
            !result.is_error && !result.content.starts_with("exit_code: 0\n"),
            "{result:?}"
        );
        assert_eq!(fs::read(&child)?, b"FAKE-OUTSIDE-CONTENT");
        let binary = outside.path().join("fixture-program");
        fs::write(&binary, "#!/bin/sh\nprintf ran > should-not-exist\n")?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let result = completed(fixture.invoke(command(&[as_path(&binary)?])).await)?;
        assert_eq!(result.error_code, Some(ToolErrorCode::NotFound));
        assert!(!fixture.ctx.workspace.join("should-not-exist").exists());
        Ok(())
    }

    #[tokio::test]
    async fn sandbox_restricts_child_file_access_and_loopback() -> io::Result<()> {
        let fixture = Fixture::new()?;
        let outside = tempfile::tempdir()?;
        let ssh = outside.path().join(".ssh");
        fs::create_dir(&ssh)?;
        fs::write(ssh.join("fixture"), "FAKE-SSH-MARKER")?;
        fs::write(
            fixture.ctx.workspace.join(".ENV.fixture"),
            "FAKE-ENV-MARKER",
        )?;
        let outside_marker = outside.path().join("marker");
        let call = command(&[
            "sh",
            "-c",
            "touch \"$1\"; cat \"$2\" .ENV.fixture",
            "test",
            as_path(&outside_marker)?,
            as_path(&ssh.join("fixture"))?,
        ]);
        let (risk, approval_digest, _) = needs_approval(fixture.invoke(call.clone()).await)?;
        assert_eq!(risk, Risk::Dangerous);
        fixture.answer(&call, &approval_digest, UserAnswer::Approved);
        let result = completed(fixture.invoke(call).await)?;
        assert!(!result.is_error, "{result:?}");
        assert!(result.content.starts_with("exit_code: 1\n"), "{result:?}");
        assert!(!result.content.contains("FAKE-SSH-MARKER"));
        assert!(!result.content.contains("FAKE-ENV-MARKER"));
        assert!(!outside_marker.exists());

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let mut call = command(&[
            "nc",
            "-z",
            "-w",
            "1",
            "127.0.0.1",
            &address.port().to_string(),
        ]);
        call.args["timeout_s"] = json!(3);
        let result = fixture.run(call).await?;
        assert!(!result.is_error, "{result:?}");
        assert!(result.content.starts_with("exit_code: 1\n"), "{result:?}");
        listener.set_nonblocking(true)?;
        assert_eq!(
            listener.accept().err().map(|error| error.kind()),
            Some(io::ErrorKind::WouldBlock)
        );
        Ok(())
    }

    #[tokio::test]
    async fn sandbox_diagnostic_text_does_not_override_normal_exit_codes() -> io::Result<()> {
        let fixture = Fixture::new()?;
        for (code, profile) in [
            (65, "(version 1) (invalid-form)"),
            (71, "(version 1) (deny default)"),
        ] {
            let diagnostic = std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", profile, "/nonexistent-thalion-test-command"])
                .env_clear()
                .output()?;
            assert!(!diagnostic.status.success());
            assert!(!diagnostic.stderr.is_empty());
            let diagnostic = std::str::from_utf8(&diagnostic.stderr).map_err(io::Error::other)?;
            let result = fixture
                .run(command(&[
                    "/bin/bash",
                    "-c",
                    r#"printf '%s' "$1" >&2; exit "$2""#,
                    "test",
                    diagnostic,
                    &code.to_string(),
                ]))
                .await?;
            assert!(!result.is_error, "{result:?}");
            assert!(!result.content.contains("/nonexistent-thalion-test-command"));
            if diagnostic.contains("/nonexistent-thalion-test-command") {
                assert!(result.content.contains("execvp() of '<outside>'"));
            }
            assert_eq!(
                result.content,
                format!(
                    "exit_code: {code}\n{}",
                    diagnostic.replace("/nonexistent-thalion-test-command", "<outside>")
                )
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn resolved_executable_with_missing_interpreter_reports_sandbox_unavailable()
    -> io::Result<()> {
        let fixture = Fixture::new()?;
        let target = fixture.ctx.workspace.join("broken");
        fs::write(&target, "#!/nonexistent-thalion-test-interpreter\n")?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700))?;
        let result = fixture.run(command(&[as_path(&target)?])).await?;
        assert_eq!(
            result.error_code,
            Some(ToolErrorCode::SandboxUnavailable),
            "{result:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn missing_shipped_launcher_fails_closed() -> io::Result<()> {
        let installation = tempfile::tempdir()?;
        let fixture = Fixture::with_application(&installation.path().join("thalion"))?;
        let result = fixture.run(command(&["touch", "launched"])).await?;
        assert_eq!(result.error_code, Some(ToolErrorCode::SandboxUnavailable));
        assert!(!fixture.ctx.workspace.join("launched").exists());
        assert_eq!(fixture.home.path().read_dir()?.count(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn a_changed_program_resolution_needs_a_fresh_approval() -> io::Result<()> {
        let fixture = Fixture::new()?;
        let path = fixture.ctx.workspace.join("tool");
        for name in ["original", "changed"] {
            let target = fixture.ctx.workspace.join(name);
            fs::write(&target, format!("#!/bin/sh\nprintf ran > {name}-ran\n"))?;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o700))?;
        }
        std::os::unix::fs::symlink("original", &path)?;
        let call = command(&[as_path(&path)?]);
        let (_, original_digest, original_argv) =
            needs_approval(fixture.invoke(call.clone()).await)?;
        assert_eq!(
            original_argv,
            [as_path(&fixture.ctx.workspace.join("original"))?]
        );
        fixture.answer(&call, &original_digest, UserAnswer::Approved);
        fs::remove_file(&path)?;
        std::os::unix::fs::symlink("changed", &path)?;
        let (_, changed_digest, changed_argv) = needs_approval(fixture.invoke(call).await)?;
        assert_eq!(
            changed_argv,
            [as_path(&fixture.ctx.workspace.join("changed"))?]
        );
        assert_ne!(original_digest, changed_digest);
        assert!(!fixture.ctx.workspace.join("original-ran").exists());
        assert!(!fixture.ctx.workspace.join("changed-ran").exists());
        Ok(())
    }

    #[tokio::test]
    async fn private_task_home_is_cleaned_even_with_locked_directories() -> io::Result<()> {
        let fixture = Fixture::new()?;
        let outside = fixture.ctx.workspace.join("preserved");
        fs::write(&outside, b"unchanged")?;
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o400))?;
        let result = fixture.run(command(&[
            "/bin/bash", "-c",
            r#"mkdir "$HOME/locked" && touch "$HOME/locked/data" && ln -s "$PWD/preserved" "$HOME/locked/link" && chmod 000 "$HOME/locked""#,
        ])).await?;
        assert_eq!(result.content, "exit_code: 0\n");
        assert!(
            !fixture
                .home
                .path()
                .join("sandbox")
                .join(&fixture.ctx.task_id)
                .exists()
        );
        assert_eq!(fs::read(&outside)?, b"unchanged");
        assert_eq!(fs::metadata(&outside)?.permissions().mode() & 0o777, 0o400);
        assert_eq!(
            fixture.run(command(&["/usr/bin/true"])).await?.content,
            "exit_code: 0\n"
        );
        Ok(())
    }

    #[tokio::test]
    async fn command_only_inherits_the_allowed_environment() -> io::Result<()> {
        const MARKER: &str = "THALION_COMMAND_TEST_FAKE_KEY";
        // Set the marker in a separate test process, avoiding changes to the shared test environment.
        if std::env::var_os(MARKER).is_none() {
            let output = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "macos::command_only_inherits_the_allowed_environment",
                ])
                .env(MARKER, "sk-FAKE-command-test")
                .output()?;
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }
        let fixture = Fixture::new()?;
        let result = fixture.run(command(&["env"])).await?;
        let mut variables: std::collections::BTreeMap<_, _> = result
            .content
            .strip_prefix("exit_code: 0\n")
            .ok_or_else(|| io::Error::other("env did not complete"))?
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect();
        let mut expected_names = vec!["HOME", "PATH", "TERM", "TMPDIR"];
        for name in ["LANG", "LC_ALL"] {
            if std::env::var(name).is_ok() {
                expected_names.push(name);
            }
        }
        expected_names.sort_unstable();
        assert_eq!(
            variables.keys().copied().collect::<Vec<_>>(),
            expected_names
        );
        assert!(variables.values().all(|value| *value == "[REDACTED]"));
        assert!(!variables.contains_key(MARKER));

        let sandbox_root = fixture.home.path().canonicalize()?.join("sandbox");
        let task_home = sandbox_root.join(&fixture.ctx.task_id);
        assert!(!task_home.exists());
        let expected_home = task_home
            .to_str()
            .ok_or_else(|| io::Error::other("isolated HOME is not UTF-8"))?;
        let expected_lang = std::env::var("LANG").unwrap_or_default();
        let expected_lc_all = std::env::var("LC_ALL").unwrap_or_default();
        let checks = r#"[[ "$PATH" == "$1" && "$TERM" == "dumb" && "$HOME" == "$2" && "$TMPDIR" == "$HOME" && "${LANG-}" == "$3" && "${LC_ALL-}" == "$4" && "${THALION_COMMAND_TEST_FAKE_KEY+x}" == "" ]] && printf 'environment-allowlist-ok\n'"#;
        let checked = fixture
            .run(command(&[
                "/bin/bash",
                "-c",
                checks,
                "test",
                "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin",
                expected_home,
                &expected_lang,
                &expected_lc_all,
            ]))
            .await?;
        assert_eq!(checked.content, "exit_code: 0\nenvironment-allowlist-ok\n");
        for name in expected_names {
            assert_eq!(variables.remove(name), Some("[REDACTED]"));
        }
        assert!(variables.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn timeout_and_cancellation_reap_the_whole_process_group() -> io::Result<()> {
        for (cancel, expected) in [
            (false, ToolErrorCode::Timeout),
            (true, ToolErrorCode::Cancelled),
        ] {
            let fixture = Fixture::new()?;
            let mut call = command(&[
                "sh",
                "-c",
                "trap '' TERM; (sleep 4; touch late) & printf ready > alive; wait",
            ]);
            call.args["timeout_s"] = json!(if cancel { 10 } else { 1 });
            let interrupt = async {
                if cancel {
                    let ready = fixture.ctx.workspace.join("alive");
                    tokio::time::timeout(Duration::from_secs(3), async {
                        while !ready.exists() {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    })
                    .await
                    .map_err(io::Error::other)?;
                    fixture.ctx.cancel.cancel();
                }
                Ok::<_, io::Error>(())
            };
            let (result, interrupted) = tokio::join!(fixture.run(call), interrupt);
            interrupted?;
            let result = result?;
            assert_eq!(result.error_code, Some(expected), "{result:?}");
            assert!(fixture.ctx.workspace.join("alive").is_file());
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(
                !fixture.ctx.workspace.join("late").exists(),
                "a descendant survived"
            );
        }
        Ok(())
    }
}
