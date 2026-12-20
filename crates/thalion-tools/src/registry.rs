use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use thalion_core::context::tool_output::{ArtifactStore, GradedToolResult, grade_tool_result};
use thalion_core::permission::{
    CallOrigin, Decision, DenyReason, PermissionService, Risk, approval_digest,
};
use thalion_core::provider::ToolCall;
use thalion_core::tool::{ResultKind, Tool, ToolCtx, ToolErrorCode, ToolResult, sha256_hex};

use crate::schema::{validate_arguments, validate_schema_definition};

mod agent;
mod search;

struct ApprovedInvocation {
    call_id: String,
    digest: String,
    paths: Vec<PathBuf>,
    network_destination: Option<String>,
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

pub(crate) fn approved_https_destination() -> Option<String> {
    INVOCATION
        .try_with(|call| call.network_destination.clone())
        .ok()
        .flatten()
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
        network_destination: Option<String>,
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
    PublicHttps,
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, RegisteredTool>,
    artifacts: Arc<ArtifactStore>,
    run_lock: Arc<tokio::sync::RwLock<()>>,
}

impl ToolRegistry {
    /// Create an empty registry with a temporary artifact store.
    ///
    /// Production callers use [`ToolRegistry::at`] with `THALION_HOME`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an empty registry whose artifacts live below `home/artifacts`.
    pub fn at(home: impl AsRef<std::path::Path>) -> Self {
        Self {
            tools: BTreeMap::new(),
            artifacts: Arc::new(ArtifactStore::at(home)),
            run_lock: Arc::new(tokio::sync::RwLock::new(())),
        }
    }

    pub(crate) fn artifacts(&self) -> Arc<ArtifactStore> {
        Arc::clone(&self.artifacts)
    }

    /// Validate and register one tool under its stable name.
    pub fn register(&mut self, tool: Arc<dyn Tool>) -> Result<(), String> {
        self.register_tool(tool, Execution::Async)
    }

    /// Remove a tool registered under its exact name.
    ///
    /// `SEARCH` is a virtual tool and is not stored in this registry.
    pub fn remove(&mut self, name: &str) -> bool {
        if name == thalion_core::context::catalog::SEARCH {
            return false;
        }
        self.tools.remove(name).is_some()
    }

    /// Return whether an exact registered tool name is present.
    pub fn contains(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    pub(crate) fn register_file(&mut self, tool: Arc<dyn Tool>) -> Result<(), String> {
        self.register_tool(tool, Execution::BlockingFile)
    }

    pub(crate) fn register_public_https(&mut self, tool: Arc<dyn Tool>) -> Result<(), String> {
        self.register_tool(tool, Execution::PublicHttps)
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
        if name == thalion_core::context::catalog::SEARCH || self.tools.contains_key(&name) {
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

    fn parallel_read(&self, call: &ToolCall) -> bool {
        self.tools.get(&call.name).is_some_and(|registered| {
            matches!(
                registered.execution,
                Execution::BlockingFile | Execution::ArtifactReader
            ) && matches!(
                call.name.as_str(),
                "list_dir" | "read_file" | "read_artifact"
            )
        })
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
            guard = async {
                if self.parallel_read(&call) {
                    (Some(self.run_lock.clone().read_owned().await), None)
                }else{
                    (None, Some(self.run_lock.clone().write_owned().await))
                }
            } => guard,
        };
        let search = self.local_search(&call.name, &ctx.session_id);
        let Some(registered) = search.as_ref().or_else(|| self.tools.get(&call.name)) else {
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

        let network_destination = if registered.execution == Execution::PublicHttps {
            match crate::http::approval_destination(&call.args, &ctx.workspace) {
                Ok(destination) => Some(destination),
                Err(error) => return unstarted(InvocationStatus::Completed(error)),
            }
        } else {
            None
        };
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
                    network_destination,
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
                let tool_call_id = call.id.clone();
                let staging = (call.name == "read_file"
                    && registered.execution == Execution::BlockingFile)
                    .then(|| Arc::new(ctx.ledger.staging()));
                let organizer = !self.tools.contains_key("read_artifact")
                    && matches!(call.name.as_str(), "list_dir" | "move_files");

                let artifact_source_id = (registered.execution == Execution::ArtifactReader)
                    .then(|| {
                        call.args
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .flatten();
                let invocation = ApprovedInvocation {
                    call_id: call.id,
                    digest,
                    paths: access.paths,
                    network_destination,
                };
                let (_guard, result) = if matches!(
                    registered.execution,
                    Execution::BlockingFile | Execution::ArtifactReader
                ) {
                    // Keep the fixed approval and registry lock with the filesystem work.
                    // The agent can signal cancellation while the worker is in a syscall.
                    let runtime = tokio::runtime::Handle::current();
                    let tool = registered.tool.clone();
                    let mut ctx = ctx.clone();
                    if let Some(read) = &staging {
                        ctx.ledger = Arc::clone(read);
                    }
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
                let artifact_reader = registered.execution == Execution::ArtifactReader;
                let graded = if artifact_reader {
                    let mut result = result;
                    if !result.is_error {
                        result.artifact_id = artifact_source_id;
                    }
                    GradedToolResult {
                        bytes: result.content.len() as u64,
                        result,
                        kind: ResultKind::Inline,
                    }
                } else if registered.execution == Execution::PublicHttps || organizer {
                    GradedToolResult {
                        bytes: result.content.len() as u64,
                        result,
                        kind: ResultKind::Inline,
                    }
                } else {
                    match grade_tool_result(
                        &ctx.session_id,
                        &tool_call_id,
                        result,
                        &self.artifacts,
                        &ctx.workspace,
                    ) {
                        Ok(graded) => graded,
                        Err(_) => {
                            let failed = error_result(
                                ToolErrorCode::IoError,
                                "Tool result could not be stored as an artifact.".into(),
                            );
                            let bytes = failed.content.len() as u64;
                            return (
                                InvocationStatus::Completed(failed),
                                ResultKind::Inline,
                                bytes,
                                Vec::new(),
                            );
                        }
                    }
                };
                if let Some(read) = staging
                    && !graded.result.is_error
                {
                    read.publish_result_to(&ctx.ledger, &tool_call_id);
                }
                (
                    InvocationStatus::Completed(graded.result),
                    graded.kind,
                    graded.bytes,
                    Vec::new(),
                )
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
    grade_tool_result(
        session_id,
        &thalion_core::tool::new_tool_id(),
        plain_result(content),
        artifacts,
        &std::env::temp_dir(),
    )
    .expect("test artifact store should accept the result")
    .result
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
