//! Sequential task execution over a provider and an authorized tool dispatcher.

use std::time::Duration;

use time::OffsetDateTime;
use tokio::time::Instant;
use tracing::Instrument;
use ulid::Ulid;

use crate::context::budget::TokenEstimator;
use crate::event::{
    AssistantMessage, ErrorEvent, Event, LimitReached, SessionStarted, TaskFinished, UsageRecorded,
    UserMessage,
};
use crate::permission::{PermissionService, approval_digest};
use crate::provider::{ChatRequest, Provider, ProviderErrorKind, StopReason, ToolCall};
use crate::session::{LimitKind, Message, Part, Role, TaskEndKind, TaskOutcome};
use crate::telemetry::{TraceKind, TraceSpan, TraceStatus};
use crate::tool::{ToolCtx, ToolErrorCode, ToolResult, is_public_reference_tool, new_tool_id};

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
        let task_start = history.messages.len();
        history.telemetry = Default::default();
        let interrupt = Interrupt {
            cancel: &ctx.cancel,
            deadline: start.checked_add(request.limits.max_duration),
        };
        let events = history.sink(ctx, observe);
        if !history.has_events() {
            events.emit(|meta| {
                Event::SessionStarted(SessionStarted {
                    workspace: ctx.workspace.clone(),
                    provider: crate::telemetry::redact(self.provider.id(), &ctx.workspace),
                    model: crate::telemetry::redact(&request.model, &ctx.workspace),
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
        let mut reference_only = false;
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
            let mut specs = if reference_only {
                Vec::new()
            } else {
                self.dispatcher.specs(&ctx.session_id)
            };
            specs.sort_by(|left, right| left.name.cmp(&right.name));
            let tool_names: Vec<_> = specs.iter().map(|spec| spec.name.clone()).collect();
            let model_span = tracing::info_span!(
                "model_call",
                provider = %crate::telemetry::redact(self.provider.id(), &ctx.workspace),
                model = %crate::telemetry::redact(&request.model, &ctx.workspace),
                status = tracing::field::Empty,
                error_kind = tracing::field::Empty,
                duration_ms = tracing::field::Empty,
                input_tokens = tracing::field::Empty,
                output_tokens = tracing::field::Empty,
                total_tokens = tracing::field::Empty,
                cache_hit = tracing::field::Empty,
            );
            let chat = ChatRequest {
                model: request.model.clone(),
                system: request.system.clone(),
                messages: history.messages_for_request(task_start),
                tools: specs,
                max_output: request.max_output,
                cache_key: Some(ctx.session_id.clone()),
            };
            let estimated_input = TokenEstimator::new().estimate(&chat).input();
            let model_start_ts = OffsetDateTime::now_utc();
            let model_started = Instant::now();
            let result = model::complete(self.provider, chat, &interrupt, &events, &mut response)
                .instrument(model_span.clone())
                .await;
            let model_end_ts = OffsetDateTime::now_utc().max(model_start_ts);
            let (model_status, model_error_kind) = model_trace_status(&result);
            let model_duration = millis(model_started.elapsed());
            model_span.record("status", model_status.as_str());
            model_span.record("error_kind", model_error_kind.unwrap_or("none"));
            model_span.record("duration_ms", model_duration);
            tracing::debug!(
                target: "thalion::telemetry",
                operation = "model_call_finished",
                status = %model_status.as_str(),
                error_kind = %model_error_kind.unwrap_or("none"),
                duration_ms = model_duration,
            );
            let usage = response.usage.take().unwrap_or_default();
            if let Some(input) = usage.input {
                model_span.record("input_tokens", input);
            }
            if let Some(output) = usage.output {
                model_span.record("output_tokens", output);
            }
            if let Some(total) = budgeted_tokens(&usage) {
                model_span.record("total_tokens", total);
                tokens = tokens.saturating_add(total);
            }
            if let Some(cached_input) = usage.cached_input {
                model_span.record("cache_hit", cached_input > 0);
            }
            let usage_event = events.emit(|meta| {
                Event::UsageRecorded(UsageRecorded {
                    step: steps,
                    provider: crate::telemetry::redact(self.provider.id(), &ctx.workspace),
                    model: crate::telemetry::redact(&request.model, &ctx.workspace),
                    usage: usage.clone(),
                    estimated_input: Some(estimated_input),
                    meta,
                })
            });
            let model_id = usage_event.meta().id;
            if let Event::UsageRecorded(record) = usage_event {
                history.telemetry.usage.push(record);
            }
            history.telemetry.spans.push(TraceSpan {
                id: model_id,
                parent_id: None,
                start: model_start_ts,
                end: model_end_ts,
                status: model_status,
                error_kind: model_error_kind,
                kind: TraceKind::Model {
                    usage,
                    cache_accounting: self.provider.cache_input_accounting(),
                },
            });
            let mut calls = response.calls();
            let refused_summary_call = reference_only && !calls.is_empty();
            if refused_summary_call {
                // A provider can emit calls even when no schemas were sent.
                // Do not dispatch or retain those calls in future requests.
                calls.clear();
                response
                    .parts
                    .retain(|part| !matches!(part, Part::ToolCall(_)));
            }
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
                history.push_observation(
                    Message {
                        role: Role::Assistant,
                        parts: response.parts,
                        interrupted: interrupted || refused_summary_call,
                    },
                    reference_only,
                );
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
            if refused_summary_call {
                stop = stop.or(Some(Stop::Error(ProviderErrorKind::Unsupported)));
            }
            for call in &calls {
                tools::announce(&events, call, steps, request.include_eval_args);
                stop = stop.or_else(|| interrupt.current());
                if stop.is_none() && repeat.hit(call) {
                    stop = Some(Stop::Repeated);
                }
                let tool_span = tracing::info_span!(
                    parent: &model_span,
                    "tool_call",
                    tool = %crate::telemetry::redact(&call.name, &ctx.workspace),
                    status = tracing::field::Empty,
                    error_kind = tracing::field::Empty,
                    duration_ms = tracing::field::Empty,
                );
                let tool_start_ts = OffsetDateTime::now_utc();
                let tool_started = Instant::now();
                let result = if reference_only {
                    tools::failure(
                        ToolErrorCode::PermissionDenied,
                        "A public reference read cannot authorize further tools.",
                    )
                } else {
                    async {
                        match stop {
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
                        }
                    }
                    .instrument(tool_span.clone())
                    .await
                };
                // The remainder of this task may summarize the response, but
                // remote text never authorizes another tool, even if proposed.
                if is_public_reference_tool(&call.name) {
                    reference_only = true;
                }
                let tool_end_ts = OffsetDateTime::now_utc().max(tool_start_ts);
                let tool_status = match result.error_code {
                    Some(ToolErrorCode::Cancelled) => TraceStatus::Cancelled,
                    _ if result.is_error => TraceStatus::Error,
                    _ => TraceStatus::Success,
                };
                let tool_error_kind = result.error_code.map(tool_error_kind_name);
                let tool_duration = millis(tool_started.elapsed());
                tool_span.record("status", tool_status.as_str());
                tool_span.record("error_kind", tool_error_kind.unwrap_or("none"));
                tool_span.record("duration_ms", tool_duration);
                tracing::debug!(
                    target: "thalion::telemetry",
                    operation = "tool_call_finished",
                    status = %tool_status.as_str(),
                    error_kind = %tool_error_kind.unwrap_or("none"),
                    duration_ms = tool_duration,
                );
                history.telemetry.spans.push(TraceSpan {
                    id: Ulid::generate(),
                    parent_id: Some(model_id),
                    start: tool_start_ts,
                    end: tool_end_ts,
                    status: tool_status,
                    error_kind: tool_error_kind,
                    kind: TraceKind::Tool {
                        name: tool_names
                            .binary_search(&call.name)
                            .ok()
                            .filter(|_| {
                                call.name.len() <= 96
                                    && call.name.bytes().all(|byte| {
                                        byte.is_ascii_alphanumeric()
                                            || matches!(byte, b'_' | b'-' | b'.')
                                    })
                            })
                            .map(|index| tool_names[index].clone()),
                    },
                });
                history.push_observation(
                    tool_message(call, result),
                    is_public_reference_tool(&call.name),
                );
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

fn budgeted_tokens(usage: &crate::provider::Usage) -> Option<u64> {
    usage.total.or_else(|| {
        usage
            .input
            .zip(usage.output)
            .map(|(input, output)| input.saturating_add(output))
    })
}

fn model_trace_status(result: &Result<StopReason, Stop>) -> (TraceStatus, Option<&'static str>) {
    match result {
        Ok(_) => (TraceStatus::Success, None),
        Err(Stop::Cancelled) => (TraceStatus::Cancelled, Some("cancelled")),
        Err(Stop::Duration) => (TraceStatus::Error, Some("timeout")),
        Err(Stop::Error(kind)) => (TraceStatus::Error, Some(provider_error_kind_name(*kind))),
        Err(_) => (TraceStatus::Error, Some("agent_error")),
    }
}

fn provider_error_kind_name(kind: ProviderErrorKind) -> &'static str {
    match kind {
        ProviderErrorKind::BadUrl => "bad_url",
        ProviderErrorKind::InvalidKey => "invalid_key",
        ProviderErrorKind::InsufficientBalance => "insufficient_balance",
        ProviderErrorKind::RateLimited => "rate_limited",
        ProviderErrorKind::Timeout => "timeout",
        ProviderErrorKind::ContextOverflow => "context_overflow",
        ProviderErrorKind::Unsupported => "unsupported",
        ProviderErrorKind::Http => "http",
        ProviderErrorKind::Network => "network",
    }
}

fn tool_error_kind_name(kind: ToolErrorCode) -> &'static str {
    match kind {
        ToolErrorCode::InvalidArguments => "invalid_arguments",
        ToolErrorCode::NotFound => "not_found",
        ToolErrorCode::PermissionDenied => "permission_denied",
        ToolErrorCode::Conflict => "conflict",
        ToolErrorCode::NoMatch => "no_match",
        ToolErrorCode::AmbiguousMatch => "ambiguous_match",
        ToolErrorCode::BinaryFile => "binary_file",
        ToolErrorCode::TooLarge => "too_large",
        ToolErrorCode::Timeout => "timeout",
        ToolErrorCode::Cancelled => "cancelled",
        ToolErrorCode::SandboxUnavailable => "sandbox_unavailable",
        ToolErrorCode::IoError => "io_error",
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
