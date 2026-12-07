use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use thalion_core::permission::{
    CallOrigin, Decision, DenyReason, PermissionService, Risk, approval_digest,
};
use thalion_core::provider::ToolCall;
use thalion_core::tool::{
    ResultKind, Tool, ToolCtx, ToolErrorCode, ToolResult, new_tool_id, sha256_hex,
};

use crate::schema::{validate_arguments, validate_schema_definition};

mod agent;

struct ApprovedInvocation {
    call_id: String,
    digest: String,
    paths: Vec<PathBuf>,
}

// Keep the approval with the executing future, including across awaits.
tokio::task_local! { static INVOCATION: ApprovedInvocation; }

pub(crate) fn approved_path(index: usize) -> Option<PathBuf> {
    INVOCATION
        .try_with(|call| call.paths.get(index).cloned())
        .ok()
        .flatten()
}

pub(crate) fn invocation_identity() -> Option<(String, String)> {
    INVOCATION
        .try_with(|call| (call.call_id.clone(), call.digest.clone()))
        .ok()
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub schema: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvocationStatus {
    Completed(ToolResult),
    NeedsApproval {
        summary_key: String,
        risk: Risk,
        approval_digest: String,
        argv: Option<Vec<String>>,
    },
    Denied(DenyReason),
}

struct RegisteredTool {
    tool: Arc<dyn Tool>,
    execution: Execution,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Execution {
    Async,
    BlockingFile,
    ArtifactReader,
}

#[derive(Default)]
pub(crate) struct ArtifactStore {
    artifacts: Mutex<HashMap<String, StoredArtifact>>,
}

struct StoredArtifact {
    session_id: String,
    bytes: Vec<u8>,
}

#[derive(Debug)]
pub(crate) enum ArtifactReadError {
    NotFound,
    InvalidOffset { next_valid_offset: usize },
    LimitTooSmall { required: usize },
}

impl ArtifactStore {
    fn store(&self, session_id: &str, content: &str) -> String {
        let id = new_tool_id();
        self.artifacts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                id.clone(),
                StoredArtifact {
                    session_id: session_id.to_owned(),
                    bytes: content.as_bytes().to_vec(),
                },
            );
        id
    }

    pub(crate) fn read(
        &self,
        session_id: &str,
        id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<u8>, ArtifactReadError> {
        let artifacts = self
            .artifacts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let artifact = artifacts
            .get(id)
            .filter(|artifact| artifact.session_id == session_id)
            .ok_or(ArtifactReadError::NotFound)?;
        if offset > artifact.bytes.len() {
            return Err(ArtifactReadError::NotFound);
        }
        let content =
            std::str::from_utf8(&artifact.bytes).map_err(|_| ArtifactReadError::NotFound)?;
        if !content.is_char_boundary(offset) {
            let next_valid_offset = (offset.saturating_add(1)..=artifact.bytes.len())
                .find(|index| content.is_char_boundary(*index))
                .unwrap_or(artifact.bytes.len());
            return Err(ArtifactReadError::InvalidOffset { next_valid_offset });
        }
        if offset == artifact.bytes.len() {
            return Ok(Vec::new());
        }
        let requested_end = offset.saturating_add(limit).min(artifact.bytes.len());
        let end = (offset..=requested_end)
            .rev()
            .find(|index| content.is_char_boundary(*index))
            .unwrap_or(offset);
        if end == offset {
            let next_end = (offset.saturating_add(1)..=artifact.bytes.len())
                .find(|index| content.is_char_boundary(*index))
                .unwrap_or(artifact.bytes.len());
            return Err(ArtifactReadError::LimitTooSmall {
                required: next_end.saturating_sub(offset),
            });
        }
        Ok(artifact.bytes[offset..end].to_vec())
    }

    fn has_artifact(&self, session_id: &str) -> bool {
        self.artifacts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .any(|artifact| artifact.session_id == session_id)
    }
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, RegisteredTool>,
    artifacts: Arc<ArtifactStore>,
    run_lock: Arc<tokio::sync::Mutex<()>>,
}

impl ToolRegistry {
    /// Create an empty registry with a session-scoped artifact store.
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn artifacts(&self) -> Arc<ArtifactStore> {
        Arc::clone(&self.artifacts)
    }

    /// Validate and register one tool under its stable name.
    pub fn register(&mut self, tool: Arc<dyn Tool>) -> Result<(), String> {
        self.register_tool(tool, Execution::Async)
    }

    pub(crate) fn register_file(&mut self, tool: Arc<dyn Tool>) -> Result<(), String> {
        self.register_tool(tool, Execution::BlockingFile)
    }

    pub(crate) fn register_artifact_reader(&mut self, tool: Arc<dyn Tool>) -> Result<(), String> {
        self.register_tool(tool, Execution::ArtifactReader)
    }

    fn register_tool(&mut self, tool: Arc<dyn Tool>, execution: Execution) -> Result<(), String> {
        let name = tool.name().to_owned();
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(format!("tool name {name:?} must use snake_case"));
        }
        validate_schema_definition(&tool.schema())?;
        if self.tools.contains_key(&name) {
            return Err(format!("tool {name} is already registered"));
        }
        self.tools.insert(name, RegisteredTool { tool, execution });
        Ok(())
    }

    /// Return registered schemas in stable name order for one session.
    pub fn schemas(&self, session_id: &str) -> Vec<ToolDefinition> {
        let has_artifact = self.artifacts.has_artifact(session_id);
        self.tools
            .iter()
            .filter(|(_, registered)| {
                registered.execution != Execution::ArtifactReader || has_artifact
            })
            .map(|(name, registered)| ToolDefinition {
                name: name.clone(),
                schema: registered.tool.schema(),
            })
            .collect()
    }

    /// Validate, authorize and execute a tool call through the shared permission service.
    pub async fn invoke(
        &self,
        call: ToolCall,
        ctx: &ToolCtx,
        permissions: &dyn PermissionService,
    ) -> InvocationStatus {
        self.invoke_inner(call, ctx, permissions, &mut |_, _| {})
            .await
            .0
    }

    pub(crate) async fn invoke_inner(
        &self,
        call: ToolCall,
        ctx: &ToolCtx,
        permissions: &dyn PermissionService,
        allowed: &mut (dyn FnMut(&str, thalion_core::tool::AccessKind) + Send),
    ) -> (InvocationStatus, ResultKind, u64, Vec<PathBuf>) {
        let unstarted = |status| (status, ResultKind::Inline, 0, Vec::new());
        let cancelled = || {
            unstarted(InvocationStatus::Completed(error_result(
                ToolErrorCode::Cancelled,
                "cancelled".into(),
            )))
        };
        let run_guard = tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => return cancelled(),
            guard = self.run_lock.clone().lock_owned() => guard,
        };
        let Some(registered) = self.tools.get(&call.name) else {
            return unstarted(InvocationStatus::Completed(error_result(
                ToolErrorCode::InvalidArguments,
                "unknown tool".into(),
            )));
        };
        let schema = registered.tool.schema();
        if let Err(error) = validate_arguments(&schema, &call.args) {
            return unstarted(InvocationStatus::Completed(error_result(
                ToolErrorCode::InvalidArguments,
                error,
            )));
        }

        let mut access = registered.tool.access(&call.args);
        #[cfg(target_os = "macos")]
        let (call, resolution) = prepare_command(call, &mut access, &ctx.workspace);
        let schema_digest = sha256_hex(schema.to_string().as_bytes());
        let origin = CallOrigin {
            session_id: &ctx.session_id,
            task_id: &ctx.task_id,
            workspace: &ctx.workspace,
        };
        let decision = permissions.decide_with_paths(&origin, &call, &schema_digest, &mut access);
        #[cfg(target_os = "macos")]
        if !matches!(decision, Decision::Deny(_))
            && let Err(result) = resolution
        {
            return unstarted(InvocationStatus::Completed(result));
        }
        match decision {
            Decision::Deny(reason) => unstarted(InvocationStatus::Denied(reason)),
            Decision::AskUser {
                summary_key,
                risk,
                approval_digest,
            } => (
                InvocationStatus::NeedsApproval {
                    summary_key,
                    risk,
                    approval_digest,
                    argv: access.argv,
                },
                ResultKind::Inline,
                0,
                access.paths,
            ),
            Decision::Allow => {
                if ctx.cancel.is_cancelled() {
                    return cancelled();
                }
                let digest = approval_digest(&call.name, &schema_digest, &call.args, &access.paths);
                allowed(&digest, access.kind);
                if ctx.cancel.is_cancelled() {
                    return cancelled();
                }
                let invocation = ApprovedInvocation {
                    call_id: call.id,
                    digest,
                    paths: access.paths,
                };
                let (_guard, result) = if registered.execution == Execution::BlockingFile {
                    // Keep the fixed approval and registry lock with the filesystem work.
                    // The agent can signal cancellation while the worker is in a syscall.
                    let runtime = tokio::runtime::Handle::current();
                    let tool = registered.tool.clone();
                    let ctx = ctx.clone();
                    tokio::task::spawn_blocking(move || {
                        let result = runtime
                            .block_on(INVOCATION.scope(invocation, tool.run(call.args, &ctx)));
                        (Some(run_guard), result)
                    })
                    .await
                    .unwrap_or_else(|_| {
                        (
                            None,
                            error_result(
                                ToolErrorCode::IoError,
                                "file worker did not complete".into(),
                            ),
                        )
                    })
                } else {
                    let result = INVOCATION
                        .scope(invocation, registered.tool.run(call.args, ctx))
                        .await;
                    (Some(run_guard), result)
                };
                let bytes = result.content.len() as u64;
                let artifact_reader = registered.execution == Execution::ArtifactReader;
                let kind = match bytes {
                    _ if artifact_reader => ResultKind::Inline,
                    0..2_048 => ResultKind::Inline,
                    2_048..=65_536 => ResultKind::Trimmed,
                    _ => ResultKind::Artifact,
                };
                let result = if artifact_reader {
                    result
                } else {
                    grade_result(&ctx.session_id, result, &self.artifacts)
                };
                (InvocationStatus::Completed(result), kind, bytes, Vec::new())
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn grade_content(
    session_id: &str,
    content: &str,
    artifacts: &ArtifactStore,
) -> ToolResult {
    grade_result(session_id, plain_result(content), artifacts)
}

#[cfg(test)]
fn plain_result(content: &str) -> ToolResult {
    ToolResult {
        content: content.to_owned(),
        is_error: false,
        error_code: None,
        artifact_id: None,
    }
}

fn grade_result(session_id: &str, mut result: ToolResult, artifacts: &ArtifactStore) -> ToolResult {
    let bytes = result.content.as_bytes();
    if bytes.len() < 2_048 {
        return result;
    }
    if bytes.len() > 65_536 {
        let len = bytes.len();
        let artifact_id = artifacts.store(session_id, &result.content);
        result.content = format!(
            "Result contained {len} bytes and was stored as artifact {artifact_id}. Use read_artifact with an offset and limit to read it."
        );
        result.artifact_id = Some(artifact_id);
        return result;
    }

    let (head, tail, omitted) = head_and_tail(&result.content, 1_024);
    result.content = format!("{head}\n\n{omitted} bytes omitted\n\n{tail}");
    result
}

fn head_and_tail(content: &str, bytes_each: usize) -> (&str, &str, usize) {
    let bytes = content.as_bytes();
    let mut head_end = bytes_each.min(bytes.len());
    while !content.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = bytes.len().saturating_sub(bytes_each);
    while tail_start < bytes.len() && !content.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    (
        &content[..head_end],
        &content[tail_start..],
        tail_start - head_end,
    )
}

pub(crate) fn error_result(code: ToolErrorCode, message: String) -> ToolResult {
    ToolResult {
        content: message,
        is_error: true,
        error_code: Some(code),
        artifact_id: None,
    }
}

#[cfg(target_os = "macos")]
fn prepare_command(
    mut call: ToolCall,
    access: &mut thalion_core::tool::AccessRequest,
    workspace: &std::path::Path,
) -> (ToolCall, Result<(), ToolResult>) {
    if call.name != crate::command::NAME {
        return (call, Ok(()));
    }
    let Some(argv) = access.argv.as_mut() else {
        return (
            call,
            Err(error_result(
                ToolErrorCode::InvalidArguments,
                "A command needs argv.".into(),
            )),
        );
    };
    if argv.iter().any(|arg| arg.contains('\0')) {
        return (
            call,
            Err(error_result(
                ToolErrorCode::InvalidArguments,
                "An argv element contains NUL.".into(),
            )),
        );
    }
    let Some(program) = argv.first_mut().and_then(|program| {
        crate::command::resolve_program(program, workspace).map(|resolved| (program, resolved))
    }) else {
        return (
            call,
            Err(error_result(
                ToolErrorCode::NotFound,
                "No executable was found in the permitted directories.".into(),
            )),
        );
    };
    *program.0 = program.1;
    // Bind approval and the executed call to the same resolved argv.
    call.args["argv"] = serde_json::json!(argv);
    (call, Ok(()))
}
