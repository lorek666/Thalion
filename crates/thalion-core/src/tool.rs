//! The execution-facing contract: what a tool may touch and what it returns.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use cap_std::fs::Dir;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use ulid::Ulid;

/// A built-in or MCP tool. The name is snake_case; an MCP tool carries its
/// server as a prefix.
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    /// The schema shown to the model, built from the allowed keywords only.
    fn schema(&self) -> Value;
    /// The resources this call would touch, with every path normalized.
    fn access(&self, args: &Value) -> AccessRequest;
    /// Run the call. Only reached after the permission service allowed it.
    async fn run(&self, args: Value, ctx: &ToolCtx) -> ToolResult;
}

/// What a call does to the resources it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessKind {
    Read,
    Write,
    Delete,
    Execute,
    Network,
}

/// The resources one tool call would touch, declared before any permission check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessRequest {
    pub kind: AccessKind,
    /// Absolute and normalized. `move_files` lists every source and destination.
    pub paths: Vec<PathBuf>,
    /// `run_command` only: the program and its arguments. Never a shell command line.
    pub argv: Option<Vec<String>>,
}

/// Identity and services a tool call runs with. Nothing here comes from the
/// model's arguments, so the model cannot forge any of it.
#[derive(Clone)]
pub struct ToolCtx {
    pub session_id: String,
    pub task_id: String,
    /// The workspace root, normalized.
    pub workspace: PathBuf,
    /// An open handle to the normalized workspace root, retained across approval.
    pub workspace_dir: Arc<Dir>,
    /// Set when the user hits the emergency stop.
    pub cancel: CancelToken,
    /// What the task has read, for conflict detection.
    pub ledger: Arc<ReadLedger>,
    /// Restore points, so that changes can be undone without Git.
    pub checkpoints: Arc<dyn CheckpointStore>,
}

/// What a tool hands back. `content` is sized by the context rules before it
/// enters the history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    pub content: String,
    pub is_error: bool,
    pub error_code: Option<ToolErrorCode>,
    /// Set when the content was stored as an artifact the model can read back.
    pub artifact_id: Option<String>,
}

/// Why a tool call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolErrorCode {
    /// The arguments do not match the schema.
    InvalidArguments,
    NotFound,
    /// Refused by the permission service or filesystem boundary.
    PermissionDenied,
    /// The file changed since it was read, or the target already exists.
    Conflict,
    NoMatch,
    AmbiguousMatch,
    BinaryFile,
    TooLarge,
    Timeout,
    Cancelled,
    SandboxUnavailable,
    IoError,
}

/// How a tool result was sized before it entered the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultKind {
    Inline,
    Trimmed,
    Artifact,
}

/// How much of an intended change took effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectState {
    /// Certainly nothing changed.
    NoneApplied,
    /// Certainly everything changed.
    Applied,
    /// Some of it changed; `targets` says which.
    Partial,
    /// Cannot be told. Never applied again automatically.
    Unknown,
}

/// One file a change touched, with its hash before and after. A hash is
/// missing when the file did not exist at that moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectTarget {
    pub path: PathBuf,
    pub before_sha256: Option<String>,
    pub after_sha256: Option<String>,
}

/// What a tool call is about to change. Written to the journal before anything changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    pub tool: String,
    pub tool_call_id: String,
    pub approval_digest: String,
    /// Each target with its hash before the change.
    pub targets: Vec<EffectTarget>,
}

/// What a tool call changed. Written to the journal after the call finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effect {
    pub tool_call_id: String,
    pub state: EffectState,
    /// Each target with its hash after the change.
    pub targets: Vec<EffectTarget>,
}

/// What a restore point remembers, and so what undoing it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointOp {
    /// The file did not exist before; undo deletes it.
    Create,
    /// The file is about to change; a copy is kept.
    Modify,
    /// The file is about to move; its old path is kept.
    Move,
    /// The file is about to be deleted; a copy is kept.
    Delete,
}

/// Restore points and the change journal of each task, kept under
/// `THALION_HOME/checkpoints/<task_id>/`.
pub trait CheckpointStore: Send + Sync {
    /// Take a restore point for one file before the task changes it, and
    /// return the checkpoint id.
    fn checkpoint(
        &self,
        task_id: &str,
        path: &Path,
        op: CheckpointOp,
    ) -> Result<String, CheckpointError>;
    /// Record what a call is about to change, and flush it to disk before
    /// anything changes.
    fn log_intent(&self, task_id: &str, intent: &Intent) -> Result<(), CheckpointError>;
    /// Record what the same call changed once it finished.
    fn log_effect(&self, task_id: &str, effect: &Effect) -> Result<(), CheckpointError>;
    /// Undo every change the task made.
    fn undo_task(&self, task_id: &str) -> Result<UndoReport, CheckpointError>;
    /// Undo the changes the task made to one file.
    fn undo_file(&self, task_id: &str, path: &Path) -> Result<UndoReport, CheckpointError>;
}

/// What an undo did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoReport {
    pub files_restored: u32,
    /// Files left alone because they changed again after the task. The user decides about them.
    pub conflicts: Vec<PathBuf>,
}

/// Why taking a restore point, journaling or undoing failed.
#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error("checkpoint storage failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("nothing is recorded for task {task_id}")]
    UnknownTask { task_id: String },
}

/// What the task has read so far: path, hash, modification time and length.
/// Used to refuse writes to files that changed since they were read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSnapshot {
    pub sha256: String,
    pub mtime_unix_nanos: u128,
    pub len: u64,
}

impl FileSnapshot {
    /// Build a content snapshot using metadata from the file that was read.
    pub fn from_bytes(bytes: &[u8], modified: Option<SystemTime>) -> Self {
        let sha256 = sha256_hex(bytes);
        let mut snapshot = Self {
            sha256,
            mtime_unix_nanos: 0,
            len: bytes.len() as u64,
        };
        snapshot.set_modified(modified);
        snapshot
    }

    /// Set the filesystem modification time represented by this snapshot.
    pub fn set_modified(&mut self, modified: Option<SystemTime>) {
        self.mtime_unix_nanos = modified
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .unwrap_or_default()
            .as_nanos();
    }
}

#[derive(Default)]
struct ReadLedgerState {
    entries: std::collections::HashMap<(String, PathBuf), FileSnapshot>,
    invocations: Vec<(String, (String, String))>,
}

/// Per-task snapshots of files that have been read.
#[derive(Default)]
pub struct ReadLedger {
    state: Mutex<ReadLedgerState>,
}

impl ReadLedger {
    /// Attach permission-bound metadata for the duration of a registered tool call.
    pub fn begin_invocation(
        &self,
        tool_call_id: impl Into<String>,
        approval_digest: impl Into<String>,
    ) -> impl Drop + '_ {
        let scope_id = new_tool_id();
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .invocations
            .push((
                scope_id.clone(),
                (tool_call_id.into(), approval_digest.into()),
            ));
        InvocationScope {
            ledger: self,
            scope_id,
        }
    }

    /// Return metadata for the currently running registered tool call.
    pub fn current_invocation(&self) -> Option<(String, String)> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .invocations
            .last()
            .map(|(_, invocation)| invocation.clone())
    }

    /// Record the version of a file observed by a read operation.
    pub fn record(
        &self,
        task_id: &str,
        path: &Path,
        bytes: &[u8],
        modified: Option<SystemTime>,
    ) -> FileSnapshot {
        let snapshot = FileSnapshot::from_bytes(bytes, modified);
        self.insert_snapshot(task_id, path, snapshot.clone());
        snapshot
    }

    /// Hash a file stream while letting the caller inspect each chunk.
    pub fn record_stream<R, F>(
        &self,
        task_id: &str,
        path: &Path,
        reader: R,
        modified: Option<SystemTime>,
        inspect_chunk: F,
    ) -> io::Result<FileSnapshot>
    where
        R: Read,
        F: FnMut(&[u8]),
    {
        let snapshot = snapshot_reader(reader, modified, inspect_chunk)?;
        self.insert_snapshot(task_id, path, snapshot.clone());
        Ok(snapshot)
    }

    /// Record a previously computed snapshot after a successful move or write.
    pub fn record_snapshot(&self, task_id: &str, path: &Path, snapshot: FileSnapshot) {
        self.insert_snapshot(task_id, path, snapshot);
    }

    fn insert_snapshot(&self, task_id: &str, path: &Path, snapshot: FileSnapshot) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .insert((task_id.to_owned(), path.to_path_buf()), snapshot);
    }

    /// Return the snapshot recorded for a task and normalized path.
    pub fn get(&self, task_id: &str, path: &Path) -> Option<FileSnapshot> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .get(&(task_id.to_owned(), path.to_path_buf()))
            .cloned()
    }

    /// Remove the read snapshot for a path after it has been moved away.
    pub fn remove(&self, task_id: &str, path: &Path) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .remove(&(task_id.to_owned(), path.to_path_buf()));
    }
}

/// Hash a reader in fixed-size chunks without keeping the full content in memory.
pub fn snapshot_reader<R, F>(
    mut reader: R,
    modified: Option<SystemTime>,
    mut inspect_chunk: F,
) -> io::Result<FileSnapshot>
where
    R: Read,
    F: FnMut(&[u8]),
{
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut len = 0u64;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        inspect_chunk(&buffer[..read]);
        len = len.saturating_add(read as u64);
    }
    let sha256 = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mtime_unix_nanos = modified
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .unwrap_or_default()
        .as_nanos();
    Ok(FileSnapshot {
        sha256,
        mtime_unix_nanos,
        len,
    })
}

/// Clears one active invocation record when its tool call leaves scope.
pub struct InvocationScope<'a> {
    ledger: &'a ReadLedger,
    scope_id: String,
}

impl Drop for InvocationScope<'_> {
    fn drop(&mut self) {
        self.ledger
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .invocations
            .retain(|(scope_id, _)| scope_id != &self.scope_id);
    }
}

/// Per-task cancellation signal, built on `tokio::sync::watch`.
#[derive(Clone)]
pub struct CancelToken {
    sender: watch::Sender<bool>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    /// Create a cancellation signal in the active state.
    pub fn new() -> Self {
        let (sender, _receiver) = watch::channel(false);
        Self { sender }
    }

    /// Signal cancellation to this token and all of its clones.
    pub fn cancel(&self) {
        self.sender.send_replace(true);
    }

    /// Check whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        *self.sender.borrow()
    }
}

/// Generate an opaque identifier for per-session artifacts and temporary files.
pub fn new_tool_id() -> String {
    Ulid::generate().to_string()
}

/// Return the lowercase SHA-256 hex digest of a byte slice.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
