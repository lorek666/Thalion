//! Sequential task execution over a provider and an authorized tool dispatcher.

use std::time::Duration;

use tokio::time::Instant;

use crate::event::{
    AssistantMessage, ErrorEvent, Event, LimitReached, SessionStarted, TaskFinished, UsageRecorded,
    UserMessage,
};
use crate::permission::{PermissionService, approval_digest};
use crate::provider::{ChatRequest, Provider, ProviderErrorKind, StopReason, ToolCall};
use crate::session::{LimitKind, Message, Part, Role, TaskEndKind, TaskOutcome};
use crate::tool::{ToolCtx, ToolErrorCode, ToolResult, new_tool_id};

pub use history::{SessionHistory, ToolEventSink};
use model::{Interrupt, Response};
pub use signal::CtrlC;
pub use tools::{ApprovalRequest, Approver, Dispatch, ToolDispatcher};

mod history;
mod model;
mod signal;
mod tools;

/// Limits supplied by the application for one task.
pub struct TaskLimits {
    pub max_steps: u32,
    pub max_duration: Duration,
    pub max_tokens: u64,
}

/// Fixed model settings and the new user message for one task.
pub struct TaskRequest {
    pub model: String,
    pub system: String,
    pub user_message: String,
    pub max_output: u32,
    pub limits: TaskLimits,
    /// Include raw proposal arguments only in local, synthetic Eval fixtures.
    pub include_eval_args: bool,
}

/// Executes a task using the same permission service for approvals and dispatch.
pub struct Agent<'a> {
    provider: &'a dyn Provider,
    dispatcher: &'a dyn ToolDispatcher,
    permission: &'a dyn PermissionService,
    approver: &'a dyn Approver,
}

impl<'a> Agent<'a> {
    /// Bind the application services used by subsequent tasks.
    pub fn new(
        provider: &'a dyn Provider,
        dispatcher: &'a dyn ToolDispatcher,
        permission: &'a dyn PermissionService,
        approver: &'a dyn Approver,
    ) -> Self {
        Self {
            provider,
            dispatcher,
            permission,
            approver,
        }
    }

    /// Run a task and append its messages and events. The observer receives events
    /// and live deltas in order, including from tool workers. Keep it short and
    /// deliver cancellation through the task token so running tools can clean up.
    /// Use a fresh task ID and token for each task in this session.
    pub async fn run_task(
        &self,
        history: &mut SessionHistory,
        request: TaskRequest,
        ctx: &ToolCtx,
        observe: impl FnMut(&Event) + Send + 'static,
    ) -> TaskFinished {
        let start = Instant::now();
        let interrupt = Interrupt {
            cancel: &ctx.cancel,
            deadline: start.checked_add(request.limits.max_duration),
        };
        let events = history.sink(ctx, observe);
        if !history.has_events() {
            events.emit(|meta| {
                Event::SessionStarted(SessionStarted {
                    workspace: ctx.workspace.clone(),
                    provider: self.provider.id().to_owned(),
                    model: request.model.clone(),
                    meta,
                })
            });
        }
        events.emit(|meta| {
            Event::UserMessage(UserMessage {
                message_id: new_tool_id(),
                chars: request.user_message.chars().count() as u64,
                meta,
            })
        });
        history.messages.push(Message {
            role: Role::User,
            parts: vec![Part::Text(request.user_message.clone())],
            interrupted: false,
        });
        let mut steps = 0;
        let mut tokens = 0u64;
        let mut repeat = Repeat::default();
        let end = 'task: loop {
            if let Some(stop) = interrupt.current() {
                break stop;
            }
            if steps >= request.limits.max_steps {
                break Stop::Steps;
            }
            if tokens >= request.limits.max_tokens {
                break Stop::Tokens;
            }
            steps += 1;
            let mut response = Response::default();
            let mut specs = self.dispatcher.specs(&ctx.session_id);
            specs.sort_by(|left, right| left.name.cmp(&right.name));
            let result = model::complete(
                self.provider,
                ChatRequest {
                    model: request.model.clone(),
                    system: request.system.clone(),
                    messages: history.messages.clone(),
                    tools: specs,
                    max_output: request.max_output,
                    cache_key: Some(ctx.session_id.clone()),
                },
                &interrupt,
                &events,
                &mut response,
            )
            .await;
            if let Some(usage) = response.usage.take() {
                tokens = tokens.saturating_add(
                    usage
                        .total
                        .unwrap_or_else(|| usage.input.saturating_add(usage.output)),
                );
                events.emit(|meta| {
                    Event::UsageRecorded(UsageRecorded {
                        step: steps,
                        provider: self.provider.id().to_owned(),
                        model: request.model.clone(),
                        usage,
                        estimated_input: None,
                        meta,
                    })
                });
            }
            let calls = response.calls();
            let has_visible_text = response
                .parts
                .iter()
                .any(|part| matches!(part, Part::Text(text) if !text.trim().is_empty()));
            let interrupted =
                result.is_err() || matches!(result, Ok(StopReason::MaxTokens)) && calls.is_empty();
            if !response.parts.is_empty() {
                let chars = response
                    .parts
                    .iter()
                    .map(|part| match part {
                        Part::Text(text) => text.chars().count() as u64,
                        _ => 0,
                    })
                    .sum();
                history.messages.push(Message {
                    role: Role::Assistant,
                    parts: response.parts,
                    interrupted,
                });
                events.emit(|meta| {
                    Event::AssistantMessage(AssistantMessage {
                        message_id: new_tool_id(),
                        step: steps,
                        chars,
                        has_tool_calls: !calls.is_empty(),
                        interrupted,
                        meta,
                    })
                });
            }
            let mut stop = result
                .as_ref()
                .err()
                .copied()
                .or_else(|| interrupt.current())
                .or((tokens >= request.limits.max_tokens).then_some(Stop::Tokens));
            if stop.is_none()
                && matches!(result, Ok(StopReason::ContentFilter | StopReason::Other(_)))
            {
                stop = Some(Stop::Error(ProviderErrorKind::Unsupported));
            }
            for call in &calls {
                tools::announce(&events, call, steps, request.include_eval_args);
                stop = stop.or_else(|| interrupt.current());
                if stop.is_none() && repeat.hit(call) {
                    stop = Some(Stop::Repeated);
                }
                let result = match stop {
                    Some(stop) => stop.skipped_tool(),
                    None => {
                        tools::execute(
                            self.dispatcher,
                            self.permission,
                            self.approver,
                            call,
                            ctx,
                            &interrupt,
                            &events,
                        )
                        .await
                    }
                };
                history.messages.push(tool_message(call, result));
            }
            if let Some(stop) = stop.or_else(|| interrupt.current()) {
                break 'task stop;
            }
            if calls.is_empty() {
                break match result {
                    Ok(StopReason::MaxTokens) => Stop::Truncated,
                    Ok(StopReason::EndTurn) if has_visible_text => Stop::Completed,
                    _ => Stop::Error(ProviderErrorKind::Unsupported),
                };
            }
        };
        let elapsed = millis(start.elapsed());
        let (outcome, kind) = end.record(&events, &request.limits, steps, tokens, elapsed);
        if let Some(TaskEndKind::Limit(limit)) = kind {
            // Make the controller's stop reason available to the next model turn
            // without spending another request after the task has reached its limit.
            let notice = serde_json::json!({"thalion.limit_reached": limit}).to_string();
            history.messages.push(Message {
                role: Role::Assistant,
                parts: vec![Part::Text(notice)],
                interrupted: false,
            });
        }
        let Event::TaskFinished(finish) = events.emit(|meta| {
            Event::TaskFinished(TaskFinished {
                outcome,
                kind,
                steps,
                duration_ms: elapsed,
                meta,
            })
        }) else {
            unreachable!("the finish event was constructed above")
        };
        finish
    }
}

fn tool_message(call: &ToolCall, result: ToolResult) -> Message {
    let content = if let Some(code) = result.error_code {
        let code = serde_json::to_value(code).unwrap_or_default();
        format!(
            "{}: {}",
            code.as_str().unwrap_or("tool_error"),
            result.content
        )
    } else {
        result.content
    };
    Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: call.id.clone(),
            content,
            is_error: result.is_error,
        }],
        interrupted: false,
    }
}

#[derive(Default)]
struct Repeat {
    fingerprint: String,
    consecutives: u64,
}

impl Repeat {
    fn hit(&mut self, call: &ToolCall) -> bool {
        let fingerprint = approval_digest(&call.name, "", &call.args, &[]);
        if self.fingerprint == fingerprint {
            self.consecutives += 1;
        } else {
            self.fingerprint = fingerprint;
            self.consecutives = 1;
        }
        self.consecutives >= 3
    }
}

#[derive(Clone, Copy)]
enum Stop {
    Completed,
    Cancelled,
    Truncated,
    Steps,
    Duration,
    Tokens,
    Repeated,
    Error(ProviderErrorKind),
}

impl Stop {
    fn skipped_tool(self) -> ToolResult {
        match self {
            Self::Cancelled => tools::cancelled(),
            Self::Duration => tools::failure(ToolErrorCode::Timeout, "task duration limit reached"),
            Self::Tokens | Self::Repeated | Self::Steps => tools::failure(
                ToolErrorCode::Cancelled,
                "task limit reached before tool execution",
            ),
            _ => tools::failure(
                ToolErrorCode::Cancelled,
                "model response did not finish normally",
            ),
        }
    }

    fn record(
        self,
        events: &ToolEventSink,
        limits: &TaskLimits,
        steps: u32,
        tokens: u64,
        elapsed: u64,
    ) -> (TaskOutcome, Option<TaskEndKind>) {
        let limit = match self {
            Self::Completed => return (TaskOutcome::Completed, None),
            Self::Cancelled => return (TaskOutcome::Cancelled, None),
            Self::Truncated => return (TaskOutcome::Truncated, None),
            Self::Error(kind) => {
                let code = serde_json::to_value(kind).unwrap_or_default();
                events.emit(|meta| {
                    Event::Error(ErrorEvent {
                        kind,
                        message_key: format!(
                            "provider.error.{}",
                            code.as_str().unwrap_or("unknown")
                        ),
                        meta,
                    })
                });
                return (TaskOutcome::Error, Some(TaskEndKind::Error(kind)));
            }
            Self::Steps => (LimitKind::Steps, steps.into(), limits.max_steps.into()),
            Self::Duration => (LimitKind::Duration, elapsed, millis(limits.max_duration)),
            Self::Tokens => (LimitKind::Tokens, tokens, limits.max_tokens),
            Self::Repeated => (LimitKind::RepeatedCalls, 3, 3),
        };
        events.emit(|meta| {
            Event::LimitReached(LimitReached {
                kind: limit.0,
                value: limit.1,
                limit: limit.2,
                meta,
            })
        });
        (TaskOutcome::LimitReached, Some(TaskEndKind::Limit(limit.0)))
    }
}

pub(super) fn millis(duration: Duration) -> u64 {
    duration.as_millis().try_into().unwrap_or(u64::MAX)
}
