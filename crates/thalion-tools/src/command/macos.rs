use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use nix::errno::Errno;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde_json::Value;
use thalion_core::permission::is_sensitive_path;
use thalion_core::tool::{
    CancelToken, Effect, EffectState, Intent, ToolCtx, ToolErrorCode, ToolResult,
};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::registry::{approved_path, invocation_identity};

const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin";
const SYSTEM_PATHS: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/System",
    "/Library",
    "/private/etc",
    "/opt/homebrew",
    "/usr/local",
];
// The mounted namespaces below /System are not part of the system tree.
const SYSTEM_MOUNTS: &str = "/System/Volumes";
const OUTPUT_LIMIT: usize = 1024 * 1024;
const UNAVAILABLE: Failure = (
    ToolErrorCode::SandboxUnavailable,
    "Seatbelt could not start the command.",
);
const UNKNOWN: Failure = (
    ToolErrorCode::IoError,
    "Command supervision was interrupted. Its effects are unknown.",
);
type Failure = (ToolErrorCode, &'static str);

fn in_system_tree(path: &Path) -> bool {
    !path.starts_with(SYSTEM_MOUNTS)
        && SYSTEM_PATHS.iter().any(|root| path.starts_with(root))
        && !is_sensitive_path(path)
}

pub(crate) fn resolve_program(program: &str, workspace: &Path) -> Option<String> {
    let executable = |candidate: &Path| {
        if is_sensitive_path(candidate) {
            return None;
        }
        let path = fs::canonicalize(candidate).ok()?;
        if (in_system_tree(&path) || (path.starts_with(workspace) && !is_sensitive_path(&path)))
            && executable_file(&path)
        {
            path.into_os_string().into_string().ok()
        } else {
            None
        }
    };
    if Path::new(program).is_absolute() {
        executable(Path::new(program))
    } else if !program.is_empty() && !program.contains('/') {
        PATH.split(':')
            .find_map(|root| executable(&Path::new(root).join(program)))
    } else {
        None
    }
}

fn executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

pub(super) async fn run(
    launcher: &Path,
    runtime: &Path,
    args: Value,
    ctx: &ToolCtx,
) -> Result<ToolResult, Failure> {
    let denied = (
        ToolErrorCode::PermissionDenied,
        "The command does not have an approved workspace.",
    );
    let (tool_call_id, approval_digest) = invocation_identity().ok_or(denied)?;
    let cwd = approved_path(0).ok_or(denied)?;
    let workspace = &ctx.workspace;
    let installation = launcher
        .parent()
        .filter(|parent| parent.is_absolute())
        .ok_or(UNAVAILABLE)?;
    let launcher = fs::canonicalize(installation)
        .map_err(|_| UNAVAILABLE)?
        .join(launcher.file_name().ok_or(UNAVAILABLE)?);
    if ctx.cancel.is_cancelled() {
        return Err((ToolErrorCode::Cancelled, "Command was cancelled."));
    }
    if fs::canonicalize(&launcher).as_ref().ok() != Some(&launcher)
        || !executable_file(&launcher)
        || launcher.starts_with(workspace)
        || workspace == Path::new("/")
    {
        return Err(UNAVAILABLE);
    }
    let pinned = ctx.workspace_dir.dir_metadata().map_err(|_| denied)?;
    let actual = fs::metadata(workspace).map_err(|_| denied)?;
    use cap_std::fs::MetadataExt as _;
    if pinned.dev() != actual.dev() || pinned.ino() != actual.ino() || !cwd.starts_with(workspace) {
        return Err(denied);
    }
    let actual_cwd = fs::canonicalize(&cwd).map_err(|_| {
        (
            ToolErrorCode::NotFound,
            "The working directory was not found.",
        )
    })?;
    if actual_cwd != cwd || !cwd.is_dir() {
        return Err(denied);
    }
    let argv: Vec<String> = serde_json::from_value(args["argv"].clone()).map_err(|_| denied)?;
    let program = argv
        .first()
        .filter(|program| resolve_program(program, workspace).as_ref() == Some(program))
        .ok_or(UNAVAILABLE)?;
    let mut temporary = TaskDirectory::new(runtime, workspace, &ctx.task_id)?;
    let profile = profile(workspace, &temporary.path, &launcher)?;
    let mut command = sandbox_command(&profile);
    command
        .arg(&launcher)
        .arg(&cwd)
        .arg(program)
        .args(&argv[1..])
        .current_dir(cwd)
        .env("HOME", &temporary.path)
        .env("TMPDIR", &temporary.path);
    let timeout = Duration::from_secs(args["timeout_s"].as_u64().unwrap_or(60));
    ctx.checkpoints
        .log_intent(
            &ctx.task_id,
            &Intent {
                tool: super::NAME.to_owned(),
                tool_call_id: tool_call_id.clone(),
                approval_digest,
                targets: Vec::new(),
            },
        )
        .map_err(|_| (ToolErrorCode::IoError, "Could not record command intent."))?;
    let result = supervise(command, timeout, &ctx.cancel).await;
    let state = if matches!(result, Err((ToolErrorCode::SandboxUnavailable, _))) {
        EffectState::NoneApplied
    } else {
        EffectState::Unknown
    };
    ctx.checkpoints
        .log_effect(
            &ctx.task_id,
            &Effect {
                tool_call_id,
                state,
                targets: Vec::new(),
            },
        )
        .map_err(|_| UNKNOWN)?;
    temporary.cleanup().map_err(|_| {
        (
            ToolErrorCode::IoError,
            "Could not remove the private command directory. Do not repeat the command.",
        )
    })?;
    result.map(|content| ToolResult {
        content,
        is_error: false,
        error_code: None,
        artifact_id: None,
    })
}

struct TaskDirectory {
    path: PathBuf,
    cleaned: bool,
}

impl TaskDirectory {
    fn new(runtime: &Path, workspace: &Path, task: &str) -> Result<Self, Failure> {
        let failed = (
            ToolErrorCode::SandboxUnavailable,
            "Could not prepare an isolated command directory.",
        );
        if !runtime.is_absolute() {
            return Err(failed);
        }
        fs::create_dir_all(runtime).map_err(|_| failed)?;
        let runtime = fs::canonicalize(runtime).map_err(|_| failed)?;
        if runtime.starts_with(workspace) || runtime == Path::new("/") {
            return Err(failed);
        }
        // Encode non-ID task names without letting them add path components.
        let task =
            if !task.is_empty() && task.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                task.to_owned()
            } else {
                thalion_core::tool::sha256_hex(task.as_bytes())
            };
        let parent = runtime.join("sandbox");
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&parent) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(failed),
        }
        if fs::canonicalize(&parent).map_err(|_| failed)? != parent || !parent.is_dir() {
            return Err(failed);
        }
        let path = parent.join(task);
        builder.create(&path).map_err(|_| failed)?;
        Ok(Self {
            path,
            cleaned: false,
        })
    }

    fn cleanup(&mut self) -> io::Result<()> {
        self.remove_private_tree()?;
        self.cleaned = true;
        Ok(())
    }

    fn remove_private_tree(&self) -> io::Result<()> {
        match fs::remove_dir_all(&self.path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {}
            Err(error) => return Err(error),
        }
        // A command may leave unreadable directories. Restore access only on
        // directories inside the private tree, including the task root itself.
        use cap_fs_ext::DirExt;
        use cap_std::fs::{Dir, Permissions, PermissionsExt as _};
        let parent = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let task = self.path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let parent = Dir::open_ambient_dir(parent, cap_std::ambient_authority())?;
        let open_private = |dir: &Dir, name: &std::ffi::OsStr| -> io::Result<Dir> {
            dir.set_symlink_permissions(name, Permissions::from_mode(0o700))?;
            dir.open_dir_nofollow(name)
        };
        let mut pending = vec![open_private(&parent, task)?];
        while let Some(directory) = pending.pop() {
            for entry in directory.entries()? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    pending.push(open_private(&directory, &entry.file_name())?);
                }
            }
        }
        parent.remove_dir_all(task)
    }
}

impl Drop for TaskDirectory {
    fn drop(&mut self) {
        if !self.cleaned {
            let _ = self.remove_private_tree();
        }
    }
}

fn profile(workspace: &Path, temporary: &Path, launcher: &Path) -> Result<String, Failure> {
    let mut rules = String::from(concat!(
        "(version 1)\n(deny default)\n",
        "(allow file-read-data (literal \"/\"))\n",
        "(allow process-fork)\n",
        "(allow sysctl-read (sysctl-name \"hw.pagesize\" \"hw.pagesize_compat\"))\n",
        "(allow file-read* (literal \"/dev/null\" \"/dev/zero\" \"/dev/random\" \"/dev/urandom\" \"/dev/tty\"))\n",
        "(allow file-write* (literal \"/dev/null\"))\n",
    ));
    for configured in SYSTEM_PATHS {
        match fs::canonicalize(configured) {
            Ok(path) if in_system_tree(&path) => add_rule(
                &mut rules,
                "allow file-read* process-exec",
                "subpath",
                &path,
            )?,
            Ok(_) => return Err(UNAVAILABLE),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(UNAVAILABLE),
        }
    }
    for path in [workspace, temporary] {
        add_rule(
            &mut rules,
            "allow file-read* file-write* process-exec",
            "subpath",
            path,
        )?;
    }
    add_rule(
        &mut rules,
        "allow file-read-data file-read-metadata process-exec",
        "literal",
        launcher,
    )?;
    rules.push_str(concat!(
        "(deny file-read* file-write* process-exec (subpath \"/System/Volumes\"))\n",
        "(deny file-read* file-write* process-exec (regex #\"(^|/)([.][eE][nN][vV][^/]*|[.][sS][sS][hH]|[kK][eE][yY][cC][hH][aA][iI][nN][sS]|[^/]*[.]([pP][eE][mM]|[kK][eE][yY]|[kK][eE][yY][cC][hH][aA][iI][nN](-[dD][bB])?))(/|$)\"))\n",
        "(deny network*)\n",
    ));
    Ok(rules)
}

fn add_rule(rules: &mut String, operation: &str, filter: &str, path: &Path) -> Result<(), Failure> {
    if path == Path::new("/") {
        return Err(UNAVAILABLE);
    }
    let path = path
        .to_str()
        .filter(|path| !path.chars().any(char::is_control))
        .ok_or(UNAVAILABLE)?;
    let quoted = serde_json::to_string(path).map_err(|_| UNAVAILABLE)?;
    rules.push_str(&format!("({operation} ({filter} {quoted}))\n"));
    Ok(())
}

fn sandbox_command(profile: &str) -> Command {
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command
        .arg("-p")
        .arg(profile)
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .env("PATH", PATH)
        .env("TERM", "dumb");
    for name in ["LANG", "LC_ALL"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

async fn supervise(
    mut command: Command,
    timeout: Duration,
    cancel: &CancelToken,
) -> Result<String, Failure> {
    if cancel.is_cancelled() {
        return Err((ToolErrorCode::Cancelled, "Command was cancelled."));
    }
    let deadline = tokio::time::Instant::now() + timeout;
    let mut child = command.spawn().map_err(|_| UNAVAILABLE)?;
    // Keep the leader unreaped until signals have been sent to its group.
    let mut group = ProcessGroup::new(&child)?;
    let control = child.stderr.take().ok_or(UNKNOWN)?;
    let output = child.stdout.take().ok_or(UNKNOWN)?;
    let status = read_status(control);
    let output = read_output(output);
    tokio::pin!(status, output);
    let mut drained = None;
    // An ordinary background process may still own stdout after the target exits.
    // Keep draining while it runs, but take the terminal decision from its launcher.
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Err((ToolErrorCode::Cancelled, "Command was cancelled.")),
        () = tokio::time::sleep_until(deadline) => Err((ToolErrorCode::Timeout, "Command timed out.")),
        result = async {
            tokio::select! {
                result = &mut status => result,
                result = &mut output => {
                    drained = Some(result?);
                    status.await
                }
            }
        } => result,
    };
    let term = if matches!(
        result,
        Err((
            ToolErrorCode::Cancelled | ToolErrorCode::Timeout | ToolErrorCode::IoError,
            _
        ))
    ) {
        let term = group.signal(Signal::SIGTERM).await.map(|_| ());
        tokio::time::sleep(Duration::from_secs(2)).await;
        term
    } else {
        Ok(())
    };
    group.kill_remaining().await?;
    tokio::time::timeout(CLEANUP_LIMIT, child.wait())
        .await
        .map_err(|_| UNKNOWN)?
        .map_err(|_| UNKNOWN)?;
    group.armed = false;
    term?;
    let exit_code = result?;
    let (output, truncated) = match drained {
        Some(completed) => completed,
        None => tokio::time::timeout(CLEANUP_LIMIT, output)
            .await
            .map_err(|_| UNKNOWN)??,
    };
    let output = decode_output(&output, truncated);
    let truncated = truncated || output.len() > OUTPUT_LIMIT;
    let mut keep = output.len().min(OUTPUT_LIMIT);
    while !output.is_char_boundary(keep) {
        keep -= 1;
    }
    let output = &output[..keep];
    let truncation = if truncated {
        "output_truncated: true\n"
    } else {
        ""
    };
    Ok(format!("exit_code: {exit_code}\n{truncation}{output}"))
}

struct ProcessGroup {
    id: Pid,
    armed: bool,
}

const CLEANUP_LIMIT: Duration = Duration::from_secs(2);

impl ProcessGroup {
    fn new(leader: &tokio::process::Child) -> Result<Self, Failure> {
        let id = leader
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .ok_or(UNKNOWN)?;
        Ok(Self {
            id: Pid::from_raw(id),
            armed: true,
        })
    }

    async fn kill_remaining(&self) -> Result<(), Failure> {
        // A fork already in progress can add a member just after group delivery.
        // Keep the leader unreaped until the kernel reports no signalable members.
        tokio::time::timeout(CLEANUP_LIMIT, async {
            while self.signal(Signal::SIGKILL).await? {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(())
        })
        .await
        .map_err(|_| UNKNOWN)?
    }

    /// Returns true if the kernel delivered the signal to a group member.
    async fn signal(&self, signal: Signal) -> Result<bool, Failure> {
        self.check_signal_result(killpg(self.id, signal)).await
    }

    async fn check_signal_result(&self, sent: nix::Result<()>) -> Result<bool, Failure> {
        match sent {
            Ok(()) => return Ok(true),
            Err(Errno::ESRCH) => return Ok(false),
            Err(Errno::EPERM) => {}
            Err(_) => return Err(UNKNOWN),
        }
        // Darwin can reject killpg when the only remaining group members are
        // zombies. The unreaped leader pins the group ID during this check.
        let list = tokio::time::timeout(
            CLEANUP_LIMIT,
            Command::new("/bin/ps")
                .args(["-g", &self.id.to_string(), "-o", "state="])
                .env_clear()
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| UNKNOWN)?
        .map_err(|_| UNKNOWN)?;
        let states = std::str::from_utf8(&list.stdout).map_err(|_| UNKNOWN)?;
        if list.status.success()
            && !states.trim().is_empty()
            && states
                .split_whitespace()
                .all(|state| state.starts_with('Z'))
        {
            Ok(false)
        } else {
            Err(UNKNOWN)
        }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if self.armed {
            let _ = killpg(self.id, Signal::SIGKILL);
        }
    }
}

async fn read_status(control: impl AsyncRead + Unpin) -> Result<i32, Failure> {
    const CONTROL_LIMIT: u64 = 4096;
    let mut frames = Vec::new();
    control
        .take(CONTROL_LIMIT)
        .read_to_end(&mut frames)
        .await
        .map_err(|_| UNKNOWN)?;
    if frames.len() as u64 == CONTROL_LIMIT {
        return Err(UNKNOWN);
    }
    let Some(status) = frames.strip_prefix(b"READY\n") else {
        // A complete channel without READY precedes the only target spawn.
        let possible_start = frames
            .split(|byte| *byte == b'\n')
            .any(|line| line == b"READY");
        return Err(if possible_start { UNKNOWN } else { UNAVAILABLE });
    };
    if status == b"FAILED\n" {
        return Err(UNAVAILABLE);
    }
    status
        .strip_prefix(b"STARTED\nEXIT ")
        .and_then(|code| code.strip_suffix(b"\n"))
        .and_then(|code| std::str::from_utf8(code).ok())
        .and_then(|code| code.parse::<u8>().ok())
        .map(i32::from)
        .ok_or(UNKNOWN)
}

async fn read_output(mut output: impl AsyncRead + Unpin) -> Result<(Vec<u8>, bool), Failure> {
    let mut bytes = Vec::new();
    let mut buffer = [0; 8192];
    let mut truncated = false;
    loop {
        let count = output.read(&mut buffer).await.map_err(|_| UNKNOWN)?;
        if count == 0 {
            return Ok((bytes, truncated));
        }
        let kept = count.min(OUTPUT_LIMIT - bytes.len());
        bytes.extend_from_slice(&buffer[..kept]);
        truncated |= kept < count;
    }
}

fn decode_output(bytes: &[u8], truncated: bool) -> std::borrow::Cow<'_, str> {
    if truncated
        && let Err(error) = std::str::from_utf8(bytes)
        && error.error_len().is_none()
    {
        return String::from_utf8_lossy(&bytes[..error.valid_up_to()]);
    }
    String::from_utf8_lossy(bytes)
}

#[cfg(test)]
#[path = "macos_tests.rs"]
mod tests;
