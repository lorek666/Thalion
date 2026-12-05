//! The execution-facing contract: what a tool may touch and what it returns.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    /// Refused by the permission service.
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
#[derive(Clone)]
pub struct ReadLedger {
    _private: (),
}

/// Per-task cancellation signal, built on `tokio::sync::watch`.
#[derive(Clone)]
pub struct CancelToken {
    _private: (),
}
