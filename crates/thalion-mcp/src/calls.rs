use std::{path::Path, sync::Arc, time::Duration};

use async_trait::async_trait;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use serde_json::Value;
use thalion_core::{
    telemetry::redact,
    tool::{AccessKind, AccessRequest, CancelToken, Tool, ToolCtx, ToolErrorCode, ToolResult},
};
use thalion_tools::ToolRegistry;
use tokio::{
    sync::{Semaphore, mpsc, oneshot, watch},
    time::{Instant, timeout_at},
};

use crate::connected::DirectoryConnection;

pub(crate) const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Success(String),
    RemoteError(String),
    Failure(ToolErrorCode),
}

pub(super) struct Call {
    parameters: CallToolRequestParams,
    cancel: CancelToken,
    deadline: Instant,
    workspace: std::path::PathBuf,
    reply: oneshot::Sender<Outcome>,
}

#[derive(Clone)]
pub(super) struct CallPort {
    requests: mpsc::Sender<Call>,
    cleaned: watch::Receiver<Option<bool>>,
    active: Arc<Semaphore>,
    timeout: Duration,
}

pub(super) fn channel(
    call_timeout: Duration,
) -> (CallPort, mpsc::Receiver<Call>, watch::Sender<Option<bool>>) {
    let (requests, receiver) = mpsc::channel(1);
    let (done, cleaned) = watch::channel(None);
    (
        CallPort {
            requests,
            cleaned,
            active: Arc::new(Semaphore::new(1)),
            timeout: call_timeout,
        },
        receiver,
        done,
    )
}

impl CallPort {
    pub(super) fn retire(&self) {
        self.active.close();
    }

    async fn invoke(
        &self,
        parameters: CallToolRequestParams,
        cancel: &CancelToken,
        workspace: &Path,
    ) -> Outcome {
        let deadline = Instant::now() + self.timeout;
        let _reservation = tokio::select! {
            biased;
            () = cancel.cancelled() => return Outcome::Failure(ToolErrorCode::Cancelled),
            result = timeout_at(deadline, self.active.clone().acquire_owned()) => match result {
                Ok(Ok(reservation)) => reservation,
                Ok(Err(_)) => return Outcome::Failure(ToolErrorCode::IoError),
                Err(_) => return Outcome::Failure(ToolErrorCode::Timeout),
            },
        };
        if cancel.is_cancelled() {
            return Outcome::Failure(ToolErrorCode::Cancelled);
        }
        if Instant::now() >= deadline {
            return Outcome::Failure(ToolErrorCode::Timeout);
        }
        let (reply, result) = oneshot::channel();
        if Instant::now() >= deadline {
            return Outcome::Failure(ToolErrorCode::Timeout);
        }
        if self
            .requests
            .try_send(Call {
                parameters,
                cancel: cancel.clone(),
                deadline,
                workspace: workspace.to_path_buf(),
                reply,
            })
            .is_err()
        {
            return Outcome::Failure(ToolErrorCode::IoError);
        }
        match result.await {
            reported @ (Ok(Outcome::Failure(ToolErrorCode::Cancelled | ToolErrorCode::Timeout))
            | Err(_)) => {
                let cleaned = self
                    .cleaned
                    .clone()
                    .wait_for(Option::is_some)
                    .await
                    .is_ok_and(|clean| *clean == Some(true));
                if cleaned {
                    reported.unwrap_or(Outcome::Failure(ToolErrorCode::IoError))
                } else {
                    Outcome::Failure(ToolErrorCode::IoError)
                }
            }
            Ok(reported) => reported,
        }
    }
}

pub(super) async fn serve(
    connection: &DirectoryConnection,
    requests: &mut mpsc::Receiver<Call>,
) -> bool {
    serve_inner(connection, requests, None).await
}

pub(super) async fn serve_until_retired(
    connection: &DirectoryConnection,
    requests: &mut mpsc::Receiver<Call>,
    retiring: watch::Receiver<bool>,
) -> bool {
    serve_inner(connection, requests, Some(retiring)).await
}

async fn serve_inner(
    connection: &DirectoryConnection,
    requests: &mut mpsc::Receiver<Call>,
    mut retiring: Option<watch::Receiver<bool>>,
) -> bool {
    // Retirement stops admission between calls; it never drops an in-flight call.
    // Hard close, cancellation and call deadlines retain their existing cleanup.
    while let Some(mut call) = tokio::select! {
        biased;
        () = async {
            match retiring.as_mut() {
                Some(retiring) => { drop(retiring.wait_for(|retired| *retired).await); },
                None => std::future::pending().await,
            }
        } => return false,
        call = requests.recv() => call,
    } {
        let outcome = tokio::select! {
            biased;
            () = call.reply.closed() => return true,
            () = call.cancel.cancelled() => Outcome::Failure(ToolErrorCode::Cancelled),
            result = timeout_at(call.deadline, async {
                if Instant::now() >= call.deadline {
                    Err(ToolErrorCode::Timeout)
                } else {
                    Ok(connection.call(call.parameters).await)
                }
            }) => match result {
                Ok(Ok(Some(result))) => project_result(result, &call.workspace),
                Ok(Ok(None)) => Outcome::Failure(ToolErrorCode::IoError),
                Ok(Err(code)) => Outcome::Failure(code),
                Err(_) => Outcome::Failure(ToolErrorCode::Timeout),
            },
        };
        let close = matches!(
            outcome,
            Outcome::Failure(ToolErrorCode::Cancelled | ToolErrorCode::Timeout)
        );
        let interrupted = matches!(outcome, Outcome::Failure(ToolErrorCode::Cancelled));
        let _ = call.reply.send(outcome);
        if close {
            return interrupted;
        }
    }
    false
}

fn project_result(result: CallToolResult, workspace: &Path) -> Outcome {
    let is_error = result.is_error == Some(true);
    let structured_content = result.structured_content;

    let mut text_blocks = Vec::new();
    let mut non_text_blocks = Vec::new();
    for block in result.content {
        match block {
            rmcp::model::ContentBlock::Text(content) => text_blocks.push(content.text),
            rmcp::model::ContentBlock::Image(_) => non_text_blocks.push("image content".to_owned()),
            rmcp::model::ContentBlock::Audio(_) => non_text_blocks.push("audio content".to_owned()),
            rmcp::model::ContentBlock::Resource(_) => {
                non_text_blocks.push("embedded resource".to_owned());
            }
            rmcp::model::ContentBlock::ResourceLink(_) => {
                non_text_blocks.push("resource link".to_owned());
            }
            _ => non_text_blocks.push("other non-text content".to_owned()),
        }
    }
    let mut sections = Vec::new();
    if !text_blocks.is_empty() {
        sections.push(text_blocks.join("\n"));
    } else if let Some(value) = structured_content {
        let serialized = serde_json::to_string(&value)
            .unwrap_or_else(|_| "Structured MCP data could not be serialized.".to_owned());
        sections.push(format!("Structured result (JSON): {serialized}"));
    }
    if !non_text_blocks.is_empty() {
        sections.push(format!(
            "MCP response also contains non-text content: {}. The content itself is not displayed.",
            non_text_blocks.join(", ")
        ));
    }

    let content = if sections.is_empty() && is_error {
        "MCP service returned an error without text details.".to_owned()
    } else if sections.is_empty() {
        "MCP service returned an empty successful response.".to_owned()
    } else {
        sections.join("\n")
    };
    if is_error {
        Outcome::RemoteError(redact(&content, workspace))
    } else {
        Outcome::Success(content)
    }
}

struct ServiceTool {
    label: String,
    remote_name: String,
    schema: Value,
    port: CallPort,
}

pub(super) fn register(
    registry: &mut ToolRegistry,
    label: String,
    remote_name: String,
    schema: Value,
    port: CallPort,
) -> Result<(), String> {
    registry.register(Arc::new(ServiceTool {
        label,
        remote_name,
        schema,
        port,
    }))
}

#[async_trait]
impl Tool for ServiceTool {
    fn name(&self) -> &str {
        &self.label
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    fn access(&self, _args: &Value) -> AccessRequest {
        AccessRequest {
            kind: AccessKind::Network,
            paths: Vec::new(),
            argv: None,
        }
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> ToolResult {
        let outcome = match args {
            Value::Object(arguments) => {
                self.port
                    .invoke(
                        CallToolRequestParams::new(self.remote_name.clone())
                            .with_arguments(arguments),
                        &ctx.cancel,
                        &ctx.workspace,
                    )
                    .await
            }
            _ => Outcome::Failure(ToolErrorCode::InvalidArguments),
        };
        tool_result_from_outcome(outcome)
    }
}

fn tool_result_from_outcome(outcome: Outcome) -> ToolResult {
    let (content, error_code) = match outcome {
        Outcome::Success(text) => (text, None),
        Outcome::RemoteError(detail) => (
            format!("mcp_server_error: {detail}"),
            Some(ToolErrorCode::IoError),
        ),
        Outcome::Failure(code) => (
            match code {
                ToolErrorCode::Cancelled => "mcp_call_cancelled",
                ToolErrorCode::Timeout => "mcp_call_timed_out",
                ToolErrorCode::InvalidArguments => "mcp_invalid_arguments",
                _ => "mcp_call_failed",
            }
            .to_owned(),
            Some(code),
        ),
    };
    ToolResult {
        content,
        is_error: error_code.is_some(),
        error_code,
        artifact_id: None,
    }
}

#[cfg(test)]
mod tests;
