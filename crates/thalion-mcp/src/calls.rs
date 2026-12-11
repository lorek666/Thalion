use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use serde_json::Value;
use thalion_core::tool::{
    AccessKind, AccessRequest, CancelToken, Tool, ToolCtx, ToolErrorCode, ToolResult,
};
use thalion_tools::ToolRegistry;
use tokio::{
    sync::{Semaphore, mpsc, oneshot, watch},
    time::timeout,
};

use crate::connected::DirectoryConnection;

pub(crate) const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(60);

type Outcome = Result<String, ToolErrorCode>;

pub(super) struct Call {
    parameters: CallToolRequestParams,
    cancel: CancelToken,
    reply: oneshot::Sender<Outcome>,
}

#[derive(Clone)]
pub(super) struct CallPort {
    requests: mpsc::Sender<Call>,
    cleaned: watch::Receiver<Option<bool>>,
    active: Arc<Semaphore>,
}

pub(super) fn channel() -> (CallPort, mpsc::Receiver<Call>, watch::Sender<Option<bool>>) {
    let (requests, receiver) = mpsc::channel(1);
    let (done, cleaned) = watch::channel(None);
    (
        CallPort {
            requests,
            cleaned,
            active: Arc::new(Semaphore::new(1)),
        },
        receiver,
        done,
    )
}

impl CallPort {
    async fn invoke(&self, parameters: CallToolRequestParams, cancel: &CancelToken) -> Outcome {
        let _reservation = self
            .active
            .try_acquire()
            .map_err(|_| ToolErrorCode::IoError)?;
        if cancel.is_cancelled() {
            return Err(ToolErrorCode::Cancelled);
        }
        let (reply, result) = oneshot::channel();
        self.requests
            .try_send(Call {
                parameters,
                cancel: cancel.clone(),
                reply,
            })
            .map_err(|_| ToolErrorCode::IoError)?;
        match result.await {
            reported @ (Ok(Err(ToolErrorCode::Cancelled | ToolErrorCode::Timeout)) | Err(_)) => {
                let cleaned = self
                    .cleaned
                    .clone()
                    .wait_for(Option::is_some)
                    .await
                    .is_ok_and(|clean| *clean == Some(true));
                if cleaned {
                    reported.unwrap_or(Err(ToolErrorCode::IoError))
                } else {
                    Err(ToolErrorCode::IoError)
                }
            }
            Ok(reported) => reported,
        }
    }
}

pub(super) async fn serve(
    connection: &DirectoryConnection,
    requests: &mut mpsc::Receiver<Call>,
    deadline: Duration,
) -> bool {
    while let Some(mut call) = requests.recv().await {
        let outcome = tokio::select! {
            biased;
            () = call.reply.closed() => return true,
            () = call.cancel.cancelled() => Err(ToolErrorCode::Cancelled),
            result = timeout(deadline, connection.call(call.parameters)) => match result {
                Ok(Some(result)) => project_result(result),
                Ok(None) => Err(ToolErrorCode::IoError),
                Err(_) => Err(ToolErrorCode::Timeout),
            },
        };
        let close = matches!(
            outcome,
            Err(ToolErrorCode::Cancelled | ToolErrorCode::Timeout)
        );
        let interrupted = matches!(outcome, Err(ToolErrorCode::Cancelled));
        let _ = call.reply.send(outcome);
        if close {
            return interrupted;
        }
    }
    false
}

fn project_result(result: CallToolResult) -> Outcome {
    if result.is_error == Some(true) {
        return Err(ToolErrorCode::IoError);
    }
    let mut blocks = result.content.iter().filter_map(|block| block.as_text());
    let first = blocks.next().ok_or(ToolErrorCode::IoError)?;
    let mut text = first.text.clone();
    for block in blocks {
        text.push('\n');
        text.push_str(&block.text);
    }
    Ok(text)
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
                    )
                    .await
            }
            _ => Err(ToolErrorCode::InvalidArguments),
        };
        let (content, error_code) = match outcome {
            Ok(text) => (text, None),
            Err(code) => (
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
}
