use std::path::PathBuf;

use async_trait::async_trait;

use crate::event::{Event, PermissionDecided, ToolProposed, project_provider_state};
use crate::permission::{
    CallOrigin, DecisionKind, DenyReason, PermissionService, Risk, UserAnswer,
};
use crate::provider::{ToolCall, ToolSpec};
use crate::tool::{ToolCtx, ToolErrorCode, ToolResult, is_public_reference_tool};

use super::{ToolEventSink, model::Interrupt};

/// User confirmation tied to a particular invocation and approval digest.
#[derive(Debug, Clone)]
pub struct ApprovalRequest {
    pub tool_call_id: String,
    pub tool: String,
    pub summary_key: String,
    pub risk: Risk,
    pub approval_digest: String,
    pub paths: Vec<PathBuf>,
    pub argv: Option<Vec<String>>,
    /// Canonical credential-free destination of a public HTTPS read.
    pub network_destination: Option<String>,
}

/// A UI or headless policy that answers approval requests.
#[async_trait]
pub trait Approver: Send + Sync {
    async fn approve(&self, request: &ApprovalRequest) -> UserAnswer;
}

/// Outcome of one attempt to dispatch a registered tool.
#[derive(Debug)]
pub enum Dispatch {
    Complete(ToolResult),
    Denied(DenyReason),
    Approval(ApprovalRequest),
}

/// A tool catalog and dispatcher that uses the supplied permission service.
/// Once a tool has started it must observe `ctx.cancel` and run its cleanup.
#[async_trait]
pub trait ToolDispatcher: Send + Sync {
    /// Only the host can opt a local, non-interactive read into batching.
    fn parallel_read(&self, _call: &ToolCall) -> bool {
        false
    }

    fn specs(&self, session_id: &str) -> Vec<ToolSpec>;

    async fn dispatch(
        &self,
        call: ToolCall,
        ctx: &ToolCtx,
        permissions: &dyn PermissionService,
        events: &ToolEventSink,
    ) -> Dispatch;
}

pub(super) fn announce(events: &ToolEventSink, call: &ToolCall, step: u32, eval: bool) {
    events.emit(|meta| {
        let event_args = if eval && !is_public_reference_tool(&call.name) {
            call.args.clone()
        } else {
            serde_json::Value::Null
        };
        let provider_state = call
            .provider_state
            .as_ref()
            .and_then(project_provider_state);
        Event::ToolProposed(ToolProposed {
            tool_call_id: call.id.clone(),
            tool: call.name.clone(),
            step,
            args: event_args,
            provider_state,
            meta,
        })
    });
}

pub(super) async fn execute(
    dispatcher: &dyn ToolDispatcher,
    permission: &dyn PermissionService,
    approver: &dyn Approver,
    call: &ToolCall,
    ctx: &ToolCtx,
    interrupt: &Interrupt<'_>,
    events: &ToolEventSink,
) -> ToolResult {
    let execution = ctx.cancel.child();
    let run_ctx = ToolCtx {
        cancel: execution.clone(),
        ..ctx.clone()
    };
    let origin = CallOrigin {
        session_id: &ctx.session_id,
        task_id: &ctx.task_id,
        workspace: &ctx.workspace,
    };
    loop {
        let status = {
            let pending = dispatcher.dispatch(call.clone(), &run_ctx, permission, events);
            tokio::pin!(pending);
            match interrupt.wait(&mut pending).await {
                Ok(status) => status,
                Err(_) => {
                    // Running tools need to reap subprocesses and finish their journal.
                    execution.cancel();
                    return match pending.await {
                        Dispatch::Complete(result) => result,
                        _ => cancelled(),
                    };
                }
            }
        };
        match status {
            Dispatch::Complete(result) => return result,
            Dispatch::Denied(reason) => return denied(reason),
            Dispatch::Approval(request) => {
                events.emit(|meta| {
                    Event::PermissionDecided(PermissionDecided {
                        tool_call_id: call.id.clone(),
                        decision: DecisionKind::AskUser,
                        risk: Some(request.risk),
                        reason: None,
                        approval_digest: Some(request.approval_digest.clone()),
                        meta,
                    })
                });
                let answer = match interrupt.wait(approver.approve(&request)).await {
                    Ok(answer) => answer,
                    Err(_) => return cancelled(),
                };
                permission.record_answer(&origin, &call.id, &request.approval_digest, answer);
                if answer == UserAnswer::Refused {
                    events.emit(|meta| {
                        Event::PermissionDecided(PermissionDecided {
                            tool_call_id: call.id.clone(),
                            decision: DecisionKind::Deny,
                            risk: None,
                            reason: Some(DenyReason::UserDenied),
                            approval_digest: Some(request.approval_digest),
                            meta,
                        })
                    });
                    return denied(DenyReason::UserDenied);
                }
            }
        }
    }
}

fn denied(reason: DenyReason) -> ToolResult {
    let (code, detail) = match reason {
        DenyReason::OutsideWorkspace => (ToolErrorCode::PermissionDenied, "outside_workspace"),
        DenyReason::SensitivePath => (ToolErrorCode::PermissionDenied, "sensitive_path"),
        DenyReason::UserDenied => (ToolErrorCode::PermissionDenied, "user_denied"),
        DenyReason::SandboxUnavailable => {
            (ToolErrorCode::SandboxUnavailable, "sandbox_unavailable")
        }
    };
    failure(code, detail)
}

pub(super) fn failure(code: ToolErrorCode, detail: &str) -> ToolResult {
    ToolResult {
        content: detail.to_owned(),
        is_error: true,
        error_code: Some(code),
        artifact_id: None,
    }
}

pub(super) fn cancelled() -> ToolResult {
    failure(ToolErrorCode::Cancelled, "cancelled")
}

#[cfg(test)]
mod tests;
