//! The execution-facing contract: what a tool may touch and what it returns.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use cap_std::fs::{Dir, Metadata};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use ulid::Ulid;

/// Stable name of the permission-gated public HTTPS reference reader.
pub const PUBLIC_HTTPS_TOOL: &str = "http_request";

/// Stable name of the plain-text public HTML reader.
pub const WEB_READ_TOOL: &str = "web_read";

/// Public reference results and their derived answers are not tool authority.
pub(crate) fn is_public_reference_tool(name: &str) -> bool {
    matches!(name, PUBLIC_HTTPS_TOOL | WEB_READ_TOOL)
}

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

impl ToolCtx {
    /// Open the workspace directory handle used to bind tool filesystem access.
    pub fn open_workspace(path: &Path) -> io::Result<Arc<Dir>> {
        Dir::open_ambient_dir(path, cap_std::ambient_authority()).map(Arc::new)
    }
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
    /// Bind the synced staging file to a pending write before it is published.
    /// A store without staging evidence must treat an interrupted publication conservatively.
    fn log_write_stage(
        &self,
        _task_id: &str,
        _tool_call_id: &str,
        _path: &Path,
        _file: &cap_std::fs::File,
    ) -> Result<(), CheckpointError> {
        Ok(())
    }
    /// Record what the same call changed once it finished.
    fn log_effect(&self, task_id: &str, effect: &Effect) -> Result<(), CheckpointError>;
    /// Record a move result with the directories this invocation created. Each
    /// observation comes from a no-follow directory handle opened immediately
    /// after creation. Missing metadata cannot establish ownership for undo.
    fn log_move_effect(
        &self,
        task_id: &str,
        effect: &Effect,
        _created_directories: &BTreeMap<PathBuf, Option<Metadata>>,
    ) -> Result<(), CheckpointError> {
        self.log_effect(task_id, effect)
    }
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

/// Per-task snapshots of files that have been read.
#[derive(Default)]
pub struct ReadLedger {
    entries: Mutex<std::collections::HashMap<(String, PathBuf), ReadEntry>>,
}

struct ReadEntry {
    snapshot: FileSnapshot,
    visible: Vec<Range<usize>>,
    text_len: usize,
}

impl ReadLedger {
    /// Merge contiguous byte ranges of the same normalized UTF-8 document only.
    pub fn record_page(
        &self,
        task_id: &str,
        path: &Path,
        snapshot: FileSnapshot,
        text_len: usize,
        range: Range<usize>,
    ) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (task_id.to_owned(), path.to_path_buf());
        let mut visible = entries
            .remove(&key)
            .filter(|old| old.snapshot == snapshot && old.text_len == text_len)
            .map(|old| old.visible)
            .unwrap_or_default();
        if range.start <= range.end && range.end <= text_len {
            visible.push(range);
            visible.sort_by_key(|part| part.start);
            visible.dedup_by(|next, prev| {
                if next.start > prev.end {
                    return false;
                }
                prev.end = prev.end.max(next.end);
                true
            });
        }
        entries.insert(
            key,
            ReadEntry {
                snapshot,
                visible,
                text_len,
            },
        );
    }

    /// Publish pages after they have been successfully delivered, never on failure.
    pub fn publish_to(&self, target: &Self) {
        let pages = std::mem::take(
            &mut *self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for ((task, path), entry) in pages {
            if entry.visible.is_empty() {
                target.record_snapshot(&task, &path, entry.snapshot);
                continue;
            }
            for range in entry.visible {
                target.record_page(&task, &path, entry.snapshot.clone(), entry.text_len, range);
            }
        }
    }

    /// Whether a single contiguous read covers this normalized edit target.
    pub fn covers(&self, task_id: &str, path: &Path, range: Range<usize>) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(task_id.to_owned(), path.to_path_buf()))
            .is_some_and(|entry| {
                entry
                    .visible
                    .iter()
                    .any(|part| part.start <= range.start && part.end >= range.end)
            })
    }

    /// Whether the union of pages leaves no unread gap.
    pub fn is_fully_read(&self, task_id: &str, path: &Path) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(task_id.to_owned(), path.to_path_buf()))
            .is_some_and(|entry| entry.visible.first() == Some(&(0..entry.text_len)))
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
        self.record_page(task_id, path, snapshot.clone(), bytes.len(), 0..bytes.len());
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
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                (task_id.to_owned(), path.to_path_buf()),
                ReadEntry {
                    snapshot,
                    visible: Vec::new(),
                    text_len: 0,
                },
            );
    }

    /// Return the snapshot recorded for a task and normalized path.
    pub fn get(&self, task_id: &str, path: &Path) -> Option<FileSnapshot> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(task_id.to_owned(), path.to_path_buf()))
            .map(|entry| entry.snapshot.clone())
    }

    /// Remove the read snapshot for a path after it has been moved away.
    pub fn remove(&self, task_id: &str, path: &Path) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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

/// Per-task cancellation signal, built on `tokio::sync::watch`.
#[derive(Clone)]
pub struct CancelToken {
    sender: watch::Sender<bool>,
    parent: Option<Arc<CancelToken>>,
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
        Self {
            sender,
            parent: None,
        }
    }

    /// An execution deadline can stop this child without cancelling the parent task.
    pub(crate) fn child(&self) -> Self {
        Self {
            parent: Some(Arc::new(self.clone())),
            ..Self::new()
        }
    }

    /// Signal cancellation to this token and all of its clones.
    pub fn cancel(&self) {
        self.sender.send_replace(true);
    }

    /// Wait until cancellation has been requested, including prior requests.
    pub async fn cancelled(&self) {
        let mut receiver = self.sender.subscribe();
        let local = receiver.wait_for(|cancelled| *cancelled);
        if let Some(parent) = &self.parent {
            tokio::select! { _ = local => {}, () = Box::pin(parent.cancelled()) => {} }
        } else {
            let _ = local.await;
        }
    }

    /// Check whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        *self.sender.borrow()
            || self
                .parent
                .as_ref()
                .is_some_and(|parent| parent.is_cancelled())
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

#[cfg(test)]
mod cancel_tests {
    use super::CancelToken;

    #[tokio::test]
    async fn local_deadline_cleanup_and_parent_cancellation_are_independent() {
        let task = CancelToken::new();
        task.child().cancel();
        assert!(!task.is_cancelled());
        let execution = task.child();
        task.cancel();
        assert!(execution.is_cancelled());
        execution.cancelled().await;
    }
}
