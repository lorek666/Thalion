use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use thalion_core::permission::{
    CallOrigin, Decision, DenyReason, PermissionService, Risk, approval_digest,
};
use thalion_core::provider::ToolCall;
use thalion_core::tool::{Tool, ToolCtx, ToolErrorCode, ToolResult, new_tool_id, sha256_hex};

use crate::schema::{validate_arguments, validate_schema_definition};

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
    artifact_reader: bool,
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
    run_lock: tokio::sync::Mutex<()>,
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
        self.register_tool(tool, false)
    }

    pub(crate) fn register_artifact_reader(&mut self, tool: Arc<dyn Tool>) -> Result<(), String> {
        self.register_tool(tool, true)
    }

    fn register_tool(&mut self, tool: Arc<dyn Tool>, artifact_reader: bool) -> Result<(), String> {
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
        self.tools.insert(
            name,
            RegisteredTool {
                tool,
                artifact_reader,
            },
        );
        Ok(())
    }

    /// Return registered schemas in stable name order for one session.
    pub fn schemas(&self, session_id: &str) -> Vec<ToolDefinition> {
        let has_artifact = self.artifacts.has_artifact(session_id);
        self.tools
            .iter()
            .filter(|(_, registered)| !registered.artifact_reader || has_artifact)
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
        let _run_guard = self.run_lock.lock().await;
        let Some(registered) = self.tools.get(&call.name) else {
            return InvocationStatus::Completed(error_result(
                ToolErrorCode::InvalidArguments,
                format!("unknown tool {}", call.name),
            ));
        };
        let schema = registered.tool.schema();
        if let Err(error) = validate_arguments(&schema, &call.args) {
            return InvocationStatus::Completed(error_result(
                ToolErrorCode::InvalidArguments,
                error,
            ));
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
            return InvocationStatus::Completed(result);
        }
        match decision {
            Decision::Deny(reason) => InvocationStatus::Denied(reason),
            Decision::AskUser {
                summary_key,
                risk,
                approval_digest,
            } => InvocationStatus::NeedsApproval {
                summary_key,
                risk,
                approval_digest,
                argv: access.argv,
            },
            Decision::Allow => {
                let digest = approval_digest(&call.name, &schema_digest, &call.args, &access.paths);
                let invocation = ApprovedInvocation {
                    call_id: call.id,
                    digest,
                    paths: access.paths,
                };
                let result = INVOCATION
                    .scope(invocation, registered.tool.run(call.args, ctx))
                    .await;
                if registered.artifact_reader {
                    InvocationStatus::Completed(result)
                } else {
                    InvocationStatus::Completed(grade_result(
                        &ctx.session_id,
                        result,
                        &self.artifacts,
                    ))
                }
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
