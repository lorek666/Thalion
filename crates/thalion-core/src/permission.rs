//! The one place that decides whether a proposed tool call may run.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::provider::ToolCall;
use crate::tool::{AccessKind, AccessRequest};

/// What the permission service says about one proposed tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// The user must confirm. The answer is bound to this call ID and digest.
    AskUser {
        summary_key: String,
        risk: Risk,
        approval_digest: String,
    },
    Deny(DenyReason),
}

/// The `decision` recorded with a call: allowed, asked about, or refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecisionKind {
    Allow,
    AskUser,
    Deny,
}

/// How much harm the call could do. Dangerous calls are confirmed one by one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Risk {
    Normal,
    Dangerous,
}

/// Why a call was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenyReason {
    OutsideWorkspace,
    SensitivePath,
    UserDenied,
    SandboxUnavailable,
}

/// What the user answered to an `AskUser` decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserAnswer {
    Approved,
    /// Approved, and later calls with the same tool and the same paths need not
    /// ask again in this session. Never valid for commands and dangerous calls.
    ApprovedForSession,
    Refused,
}

/// Where a proposed call comes from. A refusal is remembered for the task, a
/// grant lasts for the session, and paths are checked against the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallOrigin<'a> {
    pub session_id: &'a str,
    pub task_id: &'a str,
    /// The workspace root, normalized.
    pub workspace: &'a Path,
}

/// In-memory implementation of the workspace permission policy.
pub struct DefaultPermissionService {
    sandbox_available: bool,
    state: Mutex<PermissionState>,
}

#[derive(Default)]
struct PermissionState {
    pending: HashMap<ApprovalKey, PendingApproval>,
    approved: HashMap<ApprovalKey, PendingApproval>,
    denied: HashSet<CallKey>,
    session_approvals: Vec<SessionGrant>,
    untrusted_service_tasks: HashSet<TaskKey>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TaskKey {
    session_id: String,
    task_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CallKey {
    session_id: String,
    task_id: String,
    approval_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ApprovalKey {
    session_id: String,
    task_id: String,
    tool_call_id: String,
    approval_digest: String,
}

#[derive(Clone)]
struct PendingApproval {
    session_id: String,
    tool: String,
    paths: Vec<PathBuf>,
    kind: AccessKind,
    risk: Risk,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SessionGrant {
    session_id: String,
    tool: String,
    kind: AccessKind,
    paths: Vec<PathBuf>,
}

impl DefaultPermissionService {
    /// Create a permission service using the current platform's sandbox support.
    pub fn new() -> Self {
        Self {
            sandbox_available: sandbox_exec_available(),
            state: Mutex::default(),
        }
    }

    #[cfg(test)]
    fn with_sandbox_available(sandbox_available: bool) -> Self {
        Self {
            sandbox_available,
            state: Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, PermissionState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Default for DefaultPermissionService {
    fn default() -> Self {
        Self::new()
    }
}

impl PermissionService for DefaultPermissionService {
    fn decide(
        &self,
        origin: &CallOrigin<'_>,
        call: &ToolCall,
        schema_sha256: &str,
        req: &AccessRequest,
    ) -> Decision {
        self.decide_with_paths(origin, call, schema_sha256, &mut req.clone())
    }

    fn decide_with_paths(
        &self,
        origin: &CallOrigin<'_>,
        call: &ToolCall,
        schema_sha256: &str,
        req: &mut AccessRequest,
    ) -> Decision {
        if let Err(reason) = resolve_request_paths(origin, req) {
            return Decision::Deny(reason);
        }
        let digest = approval_digest(&call.name, schema_sha256, &call.args, &req.paths);
        let key = CallKey {
            session_id: origin.session_id.to_owned(),
            task_id: origin.task_id.to_owned(),
            approval_digest: digest.clone(),
        };
        let approval_key = ApprovalKey {
            session_id: origin.session_id.to_owned(),
            task_id: origin.task_id.to_owned(),
            tool_call_id: call.id.clone(),
            approval_digest: digest.clone(),
        };

        let mut state = self.state();
        state.pending.retain(|pending_key, _| {
            pending_key.session_id != key.session_id
                || pending_key.task_id != key.task_id
                || pending_key.tool_call_id != call.id
                || pending_key.approval_digest == digest
        });
        state.approved.retain(|approved_key, _| {
            approved_key.session_id != key.session_id
                || approved_key.task_id != key.task_id
                || approved_key.tool_call_id != call.id
                || approved_key.approval_digest == digest
        });
        if state.denied.contains(&key) {
            return Decision::Deny(DenyReason::UserDenied);
        }
        if req.kind == AccessKind::Execute && !self.sandbox_available {
            return Decision::Deny(DenyReason::SandboxUnavailable);
        }

        let risk = if matches!(req.kind, AccessKind::Execute | AccessKind::Network)
            && req.argv.as_deref().is_some_and(is_dangerous_command)
        {
            Risk::Dangerous
        } else {
            Risk::Normal
        };

        let task_key = TaskKey {
            session_id: origin.session_id.to_owned(),
            task_id: origin.task_id.to_owned(),
        };
        let untrusted_service_data = state.untrusted_service_tasks.contains(&task_key);
        let requires_confirmation = untrusted_service_data
            && matches!(
                req.kind,
                AccessKind::Write | AccessKind::Delete | AccessKind::Execute
            );

        let approval_matches_call = state
            .approved
            .get(&approval_key)
            .is_some_and(|approval| approval.kind == req.kind);
        if approval_matches_call {
            state.approved.remove(&approval_key);
            return Decision::Allow;
        }
        if state.approved.contains_key(&approval_key) {
            state.approved.remove(&approval_key);
        }
        if risk == Risk::Dangerous || requires_confirmation {
            return ask_user(
                &mut state,
                &approval_key,
                call,
                req.kind,
                &req.paths,
                risk,
                digest,
            );
        }

        let session_grant = SessionGrant {
            session_id: origin.session_id.to_owned(),
            tool: call.name.clone(),
            kind: req.kind,
            paths: req.paths.clone(),
        };
        if state.session_approvals.contains(&session_grant) {
            return Decision::Allow;
        }
        if req.kind == AccessKind::Read {
            return Decision::Allow;
        }

        ask_user(
            &mut state,
            &approval_key,
            call,
            req.kind,
            &req.paths,
            risk,
            digest,
        )
    }

    fn record_answer(
        &self,
        origin: &CallOrigin<'_>,
        tool_call_id: &str,
        approval_digest: &str,
        answer: UserAnswer,
    ) {
        let key = ApprovalKey {
            session_id: origin.session_id.to_owned(),
            task_id: origin.task_id.to_owned(),
            tool_call_id: tool_call_id.to_owned(),
            approval_digest: approval_digest.to_owned(),
        };
        let mut state = self.state();
        let Some(pending) = state.pending.remove(&key) else {
            return;
        };
        if pending.session_id != origin.session_id {
            return;
        }

        match answer {
            UserAnswer::Approved => {
                state.approved.insert(key, pending);
            }
            UserAnswer::ApprovedForSession => {
                state.approved.insert(key, pending.clone());
                let mcp_data_in_task = state.untrusted_service_tasks.contains(&TaskKey {
                    session_id: origin.session_id.to_owned(),
                    task_id: origin.task_id.to_owned(),
                });
                if pending.risk == Risk::Normal
                    && !mcp_data_in_task
                    && !matches!(pending.kind, AccessKind::Execute | AccessKind::Network)
                {
                    let grant = SessionGrant {
                        session_id: pending.session_id,
                        tool: pending.tool,
                        kind: pending.kind,
                        paths: pending.paths,
                    };
                    if !state.session_approvals.contains(&grant) {
                        state.session_approvals.push(grant);
                    }
                }
            }
            UserAnswer::Refused => {
                state.pending.retain(|pending_key, _| {
                    pending_key.session_id != key.session_id
                        || pending_key.task_id != key.task_id
                        || pending_key.approval_digest != key.approval_digest
                });
                state.approved.retain(|approved_key, _| {
                    approved_key.session_id != key.session_id
                        || approved_key.task_id != key.task_id
                        || approved_key.approval_digest != key.approval_digest
                });
                state.denied.insert(CallKey {
                    session_id: key.session_id,
                    task_id: key.task_id,
                    approval_digest: key.approval_digest,
                });
            }
        }
    }

    fn mark_untrusted_service_data(&self, origin: &CallOrigin<'_>) {
        self.state().untrusted_service_tasks.insert(TaskKey {
            session_id: origin.session_id.to_owned(),
            task_id: origin.task_id.to_owned(),
        });
    }

    fn clear_untrusted_service_data(&self, origin: &CallOrigin<'_>) {
        self.state().untrusted_service_tasks.remove(&TaskKey {
            session_id: origin.session_id.to_owned(),
            task_id: origin.task_id.to_owned(),
        });
    }
}

fn resolve_request_paths(
    origin: &CallOrigin<'_>,
    req: &mut AccessRequest,
) -> Result<(), DenyReason> {
    let workspace =
        canonicalize_path(origin.workspace).map_err(|_| DenyReason::OutsideWorkspace)?;
    for path in &mut req.paths {
        let resolved = normalize_path(path, &workspace).ok_or(DenyReason::OutsideWorkspace)?;
        if !resolved.starts_with(&workspace) {
            return Err(DenyReason::OutsideWorkspace);
        }
        if is_sensitive_path(path) || is_sensitive_path(&resolved) {
            return Err(DenyReason::SensitivePath);
        }
        *path = resolved;
    }
    Ok(())
}

fn ask_user(
    state: &mut PermissionState,
    key: &ApprovalKey,
    call: &ToolCall,
    kind: AccessKind,
    paths: &[PathBuf],
    risk: Risk,
    digest: String,
) -> Decision {
    state.pending.insert(
        key.clone(),
        PendingApproval {
            session_id: key.session_id.clone(),
            tool: call.name.clone(),
            paths: paths.to_vec(),
            kind,
            risk,
        },
    );
    Decision::AskUser {
        summary_key: "permission.confirm".to_owned(),
        risk,
        approval_digest: digest,
    }
}

/// Normalize a workspace-relative or absolute path, resolving existing symlinks.
pub fn normalize_path(path: &Path, workspace: &Path) -> Option<PathBuf> {
    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace.join(path)
    };
    let mut normalized = PathBuf::new();

    for component in candidate.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(name) => {
                normalized.push(name);
                match fs::symlink_metadata(&normalized) {
                    Ok(_) => normalized = canonicalize_path(&normalized).ok()?,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
        }
    }

    Some(normalized)
}

fn canonicalize_path(path: &Path) -> std::io::Result<PathBuf> {
    #[cfg(windows)]
    {
        dunce::canonicalize(path)
    }
    #[cfg(not(windows))]
    {
        fs::canonicalize(path)
    }
}

/// Check whether any path component matches the protected-file rules.
pub fn is_sensitive_path(path: &Path) -> bool {
    path.components().any(|component| {
        let Component::Normal(name) = component else {
            return false;
        };
        is_sensitive_name(name)
    })
}

fn is_sensitive_name(name: &OsStr) -> bool {
    #[cfg(unix)]
    let units: Vec<u32> = {
        use std::os::unix::ffi::OsStrExt;

        name.as_bytes()
            .iter()
            .map(|byte| u32::from(*byte))
            .collect()
    };
    #[cfg(windows)]
    let units: Vec<u32> = {
        use std::os::windows::ffi::OsStrExt;

        name.encode_wide().map(u32::from).collect()
    };
    #[cfg(not(any(unix, windows)))]
    let units: Vec<u32> = name.to_string_lossy().chars().map(u32::from).collect();

    starts_with_ascii_case_insensitive(&units, b".env")
        || equals_ascii_case_insensitive(&units, b".ssh")
        || equals_ascii_case_insensitive(&units, b"id_rsa")
        || equals_ascii_case_insensitive(&units, b"id_dsa")
        || equals_ascii_case_insensitive(&units, b"id_ecdsa")
        || equals_ascii_case_insensitive(&units, b"id_ed25519")
        || equals_ascii_case_insensitive(&units, b"id_ecdsa_sk")
        || equals_ascii_case_insensitive(&units, b"id_ed25519_sk")
        || equals_ascii_case_insensitive(&units, b"identity")
        || ends_with_ascii_case_insensitive(&units, b".pem")
        || ends_with_ascii_case_insensitive(&units, b".key")
        || equals_ascii_case_insensitive(&units, b"keychains")
        || ends_with_ascii_case_insensitive(&units, b".keychain")
        || ends_with_ascii_case_insensitive(&units, b".keychain-db")
}

fn starts_with_ascii_case_insensitive(value: &[u32], prefix: &[u8]) -> bool {
    value.len() >= prefix.len()
        && value
            .iter()
            .zip(prefix)
            .all(|(unit, expected)| ascii_unit_matches(*unit, *expected))
}

fn ends_with_ascii_case_insensitive(value: &[u32], suffix: &[u8]) -> bool {
    value.len() >= suffix.len()
        && value[value.len() - suffix.len()..]
            .iter()
            .zip(suffix)
            .all(|(unit, expected)| ascii_unit_matches(*unit, *expected))
}

fn equals_ascii_case_insensitive(value: &[u32], expected: &[u8]) -> bool {
    value.len() == expected.len()
        && value
            .iter()
            .zip(expected)
            .all(|(unit, expected)| ascii_unit_matches(*unit, *expected))
}

fn ascii_unit_matches(unit: u32, expected: u8) -> bool {
    u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(&expected))
}

#[cfg(target_os = "macos")]
fn sandbox_exec_available() -> bool {
    is_executable_file(Path::new("/usr/bin/sandbox-exec"))
}

#[cfg(target_os = "macos")]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(target_os = "macos"))]
fn sandbox_exec_available() -> bool {
    false
}

fn is_dangerous_command<T: AsRef<str>>(argv: &[T]) -> bool {
    let argv: Vec<&str> = argv.iter().map(AsRef::as_ref).collect();
    let Some(program) = argv.first() else {
        return false;
    };
    let program = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase();
    let args = &argv[1..];

    if program == "env" {
        let mut command_index = 0;
        while let Some(argument) = args.get(command_index) {
            if matches!(*argument, "-S" | "--split-string") {
                return true;
            }
            if matches!(*argument, "-u" | "--unset" | "-C" | "--chdir") {
                command_index += 2;
            } else if *argument == "--" {
                command_index += 1;
                break;
            } else if argument.starts_with('-') || (!argument.is_empty() && argument.contains('='))
            {
                command_index += 1;
            } else {
                break;
            }
        }
        return args.get(command_index..).is_some_and(is_dangerous_command);
    }
    if matches!(program.as_str(), "command" | "nice" | "nohup" | "time") {
        let mut command_index = 0;
        while let Some(argument) = args.get(command_index) {
            if matches!(*argument, "-n" | "--adjustment") {
                command_index += 2;
            } else if *argument == "--" {
                command_index += 1;
                break;
            } else if argument.starts_with('-') {
                command_index += 1;
            } else {
                break;
            }
        }
        return args.get(command_index..).is_some_and(is_dangerous_command);
    }

    if program == "sudo" || program == "dd" || program.starts_with("mkfs") {
        return true;
    }
    if program == "rm"
        && args.iter().any(|argument| {
            *argument == "--recursive"
                || (argument.starts_with('-')
                    && argument
                        .chars()
                        .skip(1)
                        .any(|character| matches!(character, 'r' | 'R')))
        })
    {
        return true;
    }
    if program == "chmod"
        && args.iter().any(|argument| {
            *argument == "-R"
                || *argument == "-r"
                || argument.starts_with("--recursive")
                || (argument.starts_with('-')
                    && argument
                        .chars()
                        .skip(1)
                        .any(|character| matches!(character, 'r' | 'R')))
        })
    {
        return true;
    }

    let shell_or_interpreter = matches!(
        program.as_str(),
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "ksh"
            | "csh"
            | "tcsh"
            | "fish"
            | "python"
            | "python2"
            | "python3"
            | "node"
            | "perl"
            | "ruby"
            | "php"
            | "lua"
            | "pwsh"
            | "powershell"
            | "cmd"
            | "osascript"
    ) || program.starts_with("python");
    if shell_or_interpreter
        && args.iter().any(|argument| {
            let argument = argument.to_ascii_lowercase();
            matches!(
                argument.as_str(),
                "-c" | "-e"
                    | "--command"
                    | "-command"
                    | "--execute"
                    | "-encodedcommand"
                    | "-file"
                    | "/c"
                    | "/k"
            ) || (argument.starts_with('-')
                && argument
                    .chars()
                    .skip(1)
                    .any(|character| matches!(character, 'c' | 'e')))
        })
    {
        return true;
    }

    if argv.contains(&"|")
        && argv
            .iter()
            .any(|argument| *argument == "sh" || *argument == "bash")
        && argv.contains(&"curl")
    {
        return true;
    }

    if is_network_upload(&program, args) || mutates_system_configuration(&program, args) {
        return true;
    }

    false
}

fn is_network_upload(program: &str, args: &[&str]) -> bool {
    match program {
        "curl" => args.iter().any(|argument| {
            matches!(
                *argument,
                "-T" | "--upload-file"
                    | "-d"
                    | "--data"
                    | "--data-ascii"
                    | "--data-binary"
                    | "--data-raw"
                    | "--data-urlencode"
                    | "--json"
                    | "-F"
                    | "--form"
                    | "--form-string"
            ) || argument.starts_with("--upload-file=")
                || argument.starts_with("--data=")
                || argument.starts_with("--data-ascii=")
                || argument.starts_with("--data-binary=")
                || argument.starts_with("--data-raw=")
                || argument.starts_with("--data-urlencode=")
                || argument.starts_with("--json=")
                || argument.starts_with("--form=")
                || argument.starts_with("--form-string=")
                || argument.starts_with("-T")
                || (argument.starts_with("-d") && argument.len() > 2)
                || (argument.starts_with("-F") && argument.len() > 2)
        }),
        "wget" => args.iter().any(|argument| {
            *argument == "--post-data"
                || *argument == "--post-file"
                || *argument == "--body-data"
                || *argument == "--body-file"
                || argument.starts_with("--post-data=")
                || argument.starts_with("--post-file=")
                || argument.starts_with("--body-data=")
                || argument.starts_with("--body-file=")
        }),
        "scp" | "sftp" | "ftp" => true,
        "rsync" => args.iter().any(|argument| argument.contains(':')),
        "git" => args.first().is_some_and(|argument| *argument == "push"),
        _ => false,
    }
}

fn mutates_system_configuration(program: &str, args: &[&str]) -> bool {
    let command = args.first().copied().unwrap_or_default();
    let config_manager_mutation = match program {
        "defaults" => command == "write",
        "launchctl" => matches!(
            command,
            "load" | "unload" | "enable" | "disable" | "bootstrap"
        ),
        "networksetup" | "systemsetup" => args.iter().any(|argument| argument.starts_with("-set")),
        "scutil" => args.contains(&"--set"),
        "dscl" => args.iter().any(|argument| {
            matches!(
                *argument,
                "-create" | "-delete" | "-change" | "-append" | "-merge"
            )
        }),
        "systemctl" => matches!(command, "enable" | "disable" | "mask" | "unmask"),
        "reg" => matches!(command, "add" | "delete" | "import"),
        _ => false,
    };
    if config_manager_mutation {
        return true;
    }

    let writes_files = matches!(
        program,
        "chmod" | "chown" | "cp" | "install" | "mv" | "rm" | "sed" | "tee" | "touch"
    );
    writes_files
        && args.iter().any(|argument| {
            let argument = argument.to_ascii_lowercase();
            [
                "/etc/",
                "/private/etc/",
                "/system/",
                "/library/launchdaemons/",
                "/library/launchagents/",
                ".bashrc",
                ".bash_profile",
                ".zshrc",
                ".zprofile",
                ".profile",
                ".config/",
                "config.fish",
            ]
            .iter()
            .any(|indicator| argument.contains(indicator))
        })
}

/// Decides every tool call before it runs. Nothing may execute without it.
///
/// Decisions are taken in this order:
/// 1. Any path outside the workspace or on the sensitive list is refused.
/// 2. A call the user already refused in this task is refused again without asking.
/// 3. A dangerous call asks the user, every time.
/// 4. Reading an ordinary file inside the workspace is allowed.
/// 5. Everything else (write, delete, command, network) asks the user.
pub trait PermissionService: Send + Sync {
    /// Decide one proposed call. It is called again right before an approved
    /// call runs, with the paths resolved anew: when the digest no longer
    /// matches, the approval is void and the user is asked again. An approval
    /// is spent by the call it admits.
    fn decide(
        &self,
        origin: &CallOrigin<'_>,
        call: &ToolCall,
        schema_sha256: &str,
        req: &AccessRequest,
    ) -> Decision;
    /// Decide and retain the exact native paths used for that decision, in request order.
    /// Callers may execute only those paths after `Allow`. Implementations with their
    /// own path resolution must return the paths used to compute their approval digest.
    fn decide_with_paths(
        &self,
        origin: &CallOrigin<'_>,
        call: &ToolCall,
        schema_sha256: &str,
        req: &mut AccessRequest,
    ) -> Decision {
        if let Err(reason) = resolve_request_paths(origin, req) {
            return Decision::Deny(reason);
        }
        self.decide(origin, call, schema_sha256, req)
    }

    /// Remember the user's answer for the matching tool call and digest.
    fn record_answer(
        &self,
        origin: &CallOrigin<'_>,
        tool_call_id: &str,
        approval_digest: &str,
        answer: UserAnswer,
    );

    /// Mark a task after an MCP response body, including a server error, is
    /// returned to the model. Subsequent writes, deletes, and commands must
    /// be confirmed for each call.
    fn mark_untrusted_service_data(&self, origin: &CallOrigin<'_>);

    /// Clear task-local MCP provenance after the task has stopped dispatching tools.
    fn clear_untrusted_service_data(&self, origin: &CallOrigin<'_>);
}

/// Compute the SHA-256 digest for a call's content from canonical JSON holding
/// the tool name, schema digest, arguments with sorted keys, and normalized
/// paths encoded as tagged Unix bytes or Windows UTF-16 code units. The call ID
/// is kept separately by `PermissionService`, so equal calls share a digest
/// while an answer still belongs to its specific call ID.
pub fn approval_digest(tool: &str, schema_sha256: &str, args: &Value, paths: &[PathBuf]) -> String {
    let mut canonical = String::from("{\"args\":");
    write_sorted_json(args, &mut canonical);
    canonical.push_str(",\"paths\":[");
    for (index, path) in paths.iter().enumerate() {
        if index > 0 {
            canonical.push(',');
        }
        write_path(path, &mut canonical);
    }
    canonical.push_str("],\"schema_sha256\":");
    canonical.push_str(&json_string(schema_sha256));
    canonical.push_str(",\"tool\":");
    canonical.push_str(&json_string(tool));
    canonical.push('}');
    Sha256::digest(canonical)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Write `value` as compact JSON with every object key in sorted order.
fn write_sorted_json(value: &Value, out: &mut String) {
    match value {
        Value::Object(entries) => {
            let mut keys: Vec<&String> = entries.keys().collect();
            keys.sort_unstable();
            out.push('{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&json_string(key));
                out.push(':');
                write_sorted_json(&entries[*key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_sorted_json(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// `text` as a JSON string literal, escaped by serde_json itself.
fn json_string(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

#[cfg(unix)]
fn write_path(path: &Path, out: &mut String) {
    use std::os::unix::ffi::OsStrExt;

    let bytes = path.as_os_str().as_bytes();
    write_path_prefix("unix-bytes", bytes.len(), out);
    write_hex_bytes(bytes, out);
    out.push_str("\"}");
}

#[cfg(windows)]
fn write_path(path: &Path, out: &mut String) {
    use std::os::windows::ffi::OsStrExt;

    let code_units: Vec<u16> = path.as_os_str().encode_wide().collect();
    write_path_prefix("windows-utf16", code_units.len(), out);
    for code_unit in code_units {
        for byte in code_unit.to_be_bytes() {
            write_hex_byte(byte, out);
        }
    }
    out.push_str("\"}");
}

fn write_path_prefix(encoding: &str, length: usize, out: &mut String) {
    out.push_str("{\"encoding\":");
    out.push_str(&json_string(encoding));
    out.push_str(",\"length\":");
    out.push_str(&length.to_string());
    out.push_str(",\"value\":\"");
}

#[cfg(unix)]
fn write_hex_bytes(bytes: &[u8], out: &mut String) {
    for byte in bytes {
        write_hex_byte(*byte, out);
    }
}

fn write_hex_byte(byte: u8, out: &mut String) {
    write_hex_nibble(byte >> 4, out);
    write_hex_nibble(byte & 0x0f, out);
}

fn write_hex_nibble(nibble: u8, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(char::from(HEX[usize::from(nibble)]));
}

#[cfg(test)]
mod tests;
