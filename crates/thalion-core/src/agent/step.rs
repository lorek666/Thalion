//! A model response and its ordered, permission-gated tool batch.
use super::*;
use crate::permission::CallOrigin;
use crate::provider::ToolSpec;
use crate::tool::ReadLedger;
use model::ModelObservation;
use std::sync::Arc;

const MCP_SERVER_ERROR_PREFIX: &str = "mcp_server_error:";
const ARTIFACT_STORAGE_FAILURE: &str = "Tool result could not be stored as an artifact.";

#[derive(Default)]
pub(super) struct RunState {
    repeat: Repeat,
    pub(super) reference_only: bool,
    pub(super) selected: Vec<String>,
    pending_reads: Arc<ReadLedger>,
}

pub(super) struct Step {
    calls: Vec<ToolCall>,
    model: ModelObservation,
    tool_names: Vec<String>,
    stop: Option<Stop>,
    number: u32,
}

fn has_untrusted_mcp_response(call: &ToolCall, result: &ToolResult) -> bool {
    call.name.contains("__")
        && (!result.is_error
            || result.content.starts_with(MCP_SERVER_ERROR_PREFIX)
            || (result.error_code == Some(ToolErrorCode::IoError)
                && (result.artifact_id.is_some() || result.content == ARTIFACT_STORAGE_FAILURE)))
}

impl Agent<'_> {
    pub(super) async fn model_step(
        &self,
        history: &mut SessionHistory,
        frame: &Frame<'_>,
        context: &mut ContextRun<'_>,
        accounting: &mut Accounting<'_>,
        specs: &[ToolSpec],
    ) -> Result<Step, Stop> {
        let Frame {
            ctx,
            task: request,
            events,
            ..
        } = *frame;
        let interrupt = Interrupt {
            cancel: &ctx.cancel,
            deadline: frame.deadline,
        };
        let mut retried = false;
        loop {
            let (chat, estimated_input) =
                context.prepare(history, frame, accounting, specs).await?;
            if let Some(stop) = interrupt.current() {
                return Err(stop);
            }
            let (steps, model_turn) = accounting.foreground()?;
            let mut response = Response::default();
            let tool_names: Vec<_> = chat.tools.iter().map(|spec| spec.name.clone()).collect();
            let foreground_cancel = ctx.cancel.child();
            let foreground_interrupt = Interrupt {
                cancel: &foreground_cancel,
                deadline: interrupt.deadline,
            };
            let (meter, mut result, ended) = context
                .alongside(history, frame, accounting, &foreground_cancel, async {
                    let meter = ModelMeter::new(
                        self.provider,
                        &request.model,
                        ctx,
                        model_turn,
                        estimated_input,
                    );
                    let result = model::complete(
                        self.provider,
                        chat,
                        &foreground_interrupt,
                        events,
                        &mut response,
                    )
                    .instrument(meter.span.clone())
                    .await;
                    (meter, result, ModelEnd::now())
                })
                .await?;
            if matches!(result, Err(Stop::Cancelled))
                && accounting.tokens >= request.limits.max_tokens
                && interrupt.current().is_none()
            {
                result = Err(Stop::Tokens);
            }
            let overflow = matches!(result, Err(Stop::Error(ProviderErrorKind::ContextOverflow)))
                && response.parts.is_empty()
                && response.usage.is_none();
            if result.is_ok()
                && let Some(usage) = &response.usage
            {
                context.calibrate(history, &request.model, estimated_input, usage);
            }
            let output = if response
                .usage
                .as_ref()
                .is_some_and(|u| u.total.is_some() || u.output.is_some())
            {
                0
            } else {
                response.estimate_output()
            };
            let model = meter.finish(
                history,
                events,
                &result,
                response.usage.take().unwrap_or_default(),
                ended,
                output,
            );
            accounting.observe(model.tokens);
            context.stop_pending(history, frame, accounting).await;
            if overflow && !retried {
                let reserved_step = accounting.steps;
                accounting.steps = accounting.steps.saturating_sub(1);
                if accounting.check().is_ok() {
                    match context.recover(history, frame, accounting, specs).await {
                        Ok(true) => {
                            retried = true;
                            continue;
                        }
                        Ok(false) => {}
                        Err(stop) => {
                            accounting.steps = reserved_step;
                            return Err(stop);
                        }
                    }
                }
                accounting.steps = reserved_step;
            }
            let stop = result
                .as_ref()
                .err()
                .copied()
                .or_else(|| interrupt.current())
                .or(matches!(result, Ok(StopReason::MaxTokens)).then_some(Stop::Truncated))
                .or((accounting.tokens >= request.limits.max_tokens).then_some(Stop::Tokens));
            let mut step = Step {
                calls: response.calls(),
                model,
                tool_names,
                stop,
                number: steps,
            };
            step.record(history, frame, response, result)?;
            return Ok(step);
        }
    }
}

impl Step {
    /// Record each accepted response once and ensure rejected calls are never replayed.
    fn record(
        &mut self,
        history: &mut SessionHistory,
        frame: &Frame<'_>,
        mut response: Response,
        result: Result<StopReason, Stop>,
    ) -> Result<(), Stop> {
        let truncated = matches!(result, Ok(StopReason::MaxTokens));
        let refused_summary_call = frame.reference_only && !self.calls.is_empty();
        if truncated || refused_summary_call {
            self.calls.clear();
            response.parts.retain(|p| !matches!(p, Part::ToolCall(_)));
        }
        let has_visible_text = response
            .parts
            .iter()
            .any(|part| matches!(part, Part::Text(text) if !text.trim().is_empty()));
        let interrupted = result.is_err() || truncated || refused_summary_call;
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
                    interrupted,
                },
                frame.reference_only,
            );
            frame.events.emit(|meta| {
                Event::AssistantMessage(AssistantMessage {
                    message_id: new_tool_id(),
                    step: self.number,
                    chars,
                    has_tool_calls: !self.calls.is_empty(),
                    interrupted,
                    meta,
                })
            });
        }
        if refused_summary_call
            || matches!(result, Ok(StopReason::ContentFilter | StopReason::Other(_)))
        {
            self.stop = self
                .stop
                .or(Some(Stop::Error(ProviderErrorKind::Unsupported)));
        }
        if self.calls.is_empty() {
            return Err(self.stop.unwrap_or(match result {
                Ok(StopReason::EndTurn) if has_visible_text => Stop::Completed,
                _ => Stop::Error(ProviderErrorKind::Unsupported),
            }));
        }
        Ok(())
    }

    pub(super) async fn dispatch(
        &self,
        agent: &Agent<'_>,
        frame: &Frame<'_>,
        state: &mut RunState,
        history: &mut SessionHistory,
    ) -> Option<Stop> {
        let interrupt = Interrupt {
            cancel: &frame.ctx.cancel,
            deadline: frame.deadline,
        };
        let mut stop = self.stop;
        // A read and an edit proposed together cannot authorize one another.
        let visible_reads = history
            .messages_for_request(frame.task_start, false)
            .visible_read_results;
        state
            .pending_reads
            .retain_visible_results(&frame.ctx.task_id, &visible_reads);
        state.pending_reads.publish_to(&frame.ctx.ledger);
        frame
            .ctx
            .ledger
            .retain_visible_results(&frame.ctx.task_id, &visible_reads);
        state.pending_reads = Arc::new(frame.ctx.ledger.staging());
        let width = if self
            .calls
            .iter()
            .all(|call| agent.dispatcher.parallel_read(call))
        {
            4
        } else {
            1
        };
        for batch in self.calls.chunks(width) {
            let mut contexts = Vec::with_capacity(batch.len());
            let mut read_ledgers = Vec::with_capacity(batch.len());
            for call in batch {
                let read_ledger =
                    (call.name == "read_file").then(|| Arc::new(state.pending_reads.staging()));
                contexts.push(if let Some(ledger) = &read_ledger {
                    ToolCtx {
                        ledger: Arc::clone(ledger),
                        ..frame.ctx.clone()
                    }
                } else {
                    frame.ctx.clone()
                });
                read_ledgers.push(read_ledger);
            }
            let mut tasks = Vec::new();
            for (call, ctx) in batch.iter().zip(&contexts) {
                tools::announce(
                    frame.events,
                    call,
                    self.number,
                    frame.task.include_eval_args,
                );
                stop = stop.or_else(|| interrupt.current());
                if stop.is_none() && state.repeat.hit(call) {
                    stop = Some(Stop::Repeated);
                }
                tasks.push(self.invoke(agent, frame, call, ctx, state.reference_only, stop));
            }
            let results = futures::future::join_all(tasks).await;
            for ((call, (result, trace)), read_ledger) in
                batch.iter().zip(results).zip(read_ledgers)
            {
                if call.name == SEARCH
                    && !result.is_error
                    && let Some(query) = call.args["query"].as_str()
                {
                    state.selected.retain(|item| item != query);
                    state.selected.insert(0, query.to_owned());
                    state.selected.truncate(5);
                }
                if has_untrusted_mcp_response(call, &result) {
                    history.mark_service_result(frame.task_start);
                    agent.permission.mark_untrusted_service_data(&CallOrigin {
                        session_id: &frame.ctx.session_id,
                        task_id: &frame.ctx.task_id,
                        workspace: &frame.ctx.workspace,
                    });
                }
                let public = is_public_reference_tool(&call.name);
                state.reference_only |= public;
                history.telemetry.spans.push(trace);
                let artifact_id = result.artifact_id.clone();
                let read_result_id =
                    (call.name == "read_file" && !result.is_error).then(crate::tool::new_tool_id);
                history.push_tool_observation(
                    tool_message(call, result),
                    artifact_id,
                    public,
                    read_result_id.clone(),
                );
                if let (Some(ledger), Some(result_id)) = (read_ledger, read_result_id) {
                    ledger.rekey_result(&call.id, &result_id);
                    ledger.publish_to(&state.pending_reads);
                }
            }
        }
        stop.or_else(|| interrupt.current())
    }

    async fn invoke(
        &self,
        agent: &Agent<'_>,
        frame: &Frame<'_>,
        call: &ToolCall,
        ctx: &ToolCtx,
        reference_only: bool,
        stop: Option<Stop>,
    ) -> (ToolResult, TraceSpan) {
        let interrupt = Interrupt {
            cancel: &ctx.cancel,
            deadline: frame.deadline,
        };
        let tool_span = tracing::info_span!(
            parent: &self.model.span,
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
        } else if stop.is_none()
            && self.tool_names.iter().any(|name| name == SEARCH)
            && !self.tool_names.contains(&call.name)
        {
            tools::failure(
                ToolErrorCode::InvalidArguments,
                "Use tool_search before requesting a hidden tool.",
            )
        } else {
            async {
                match stop {
                    Some(stop) => stop.skipped_tool(),
                    None => {
                        tools::execute(
                            agent.dispatcher,
                            agent.permission,
                            agent.approver,
                            call,
                            ctx,
                            &interrupt,
                            frame.events,
                        )
                        .await
                    }
                }
            }
            .instrument(tool_span.clone())
            .await
        };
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
        let trace = TraceSpan {
            id: Ulid::generate(),
            parent_id: Some(self.model.id),
            start: tool_start_ts,
            end: tool_end_ts,
            status: tool_status,
            error_kind: tool_error_kind,
            kind: TraceKind::Tool {
                name: self
                    .tool_names
                    .binary_search(&call.name)
                    .ok()
                    .filter(|_| {
                        call.name.len() <= 96
                            && call.name.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
                            })
                    })
                    .map(|index| self.tool_names[index].clone()),
            },
        };
        (result, trace)
    }
}

#[cfg(test)]
mod provenance_tests {
    use std::path::Path;

    use super::*;
    use crate::context::tool_output::{ArtifactStore, grade_tool_result};

    fn tool_call(name: &str) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            name: name.into(),
            args: serde_json::Value::Null,
            provider_state: None,
        }
    }

    fn tool_result(content: &str, is_error: bool) -> ToolResult {
        ToolResult {
            content: content.into(),
            is_error,
            error_code: is_error.then_some(ToolErrorCode::IoError),
            artifact_id: None,
        }
    }

    #[test]
    fn marks_successful_and_server_error_mcp_responses_but_not_local_failures() {
        assert!(has_untrusted_mcp_response(
            &tool_call("office__availability"),
            &tool_result("available", false),
        ));
        assert!(has_untrusted_mcp_response(
            &tool_call("office__availability"),
            &tool_result("mcp_server_error: invalid date", true),
        ));
        assert!(!has_untrusted_mcp_response(
            &tool_call("office__availability"),
            &tool_result("mcp_call_timed_out", true),
        ));
        assert!(has_untrusted_mcp_response(
            &tool_call("office__availability"),
            &tool_result(ARTIFACT_STORAGE_FAILURE, true),
        ));
        assert!(!has_untrusted_mcp_response(
            &tool_call("read_file"),
            &tool_result("mcp_server_error: invalid date", true),
        ));
    }

    #[test]
    fn long_mcp_server_error_remains_untrusted_after_artifact_grading() {
        let home = tempfile::tempdir().expect("artifact home should be created");
        let artifacts = ArtifactStore::at(home.path());
        let body = format!(
            "mcp_server_error: key sk-test-secret; file /etc/private.txt; {}",
            "x".repeat(16 * 1024)
        );
        let graded = grade_tool_result(
            "session-long-mcp-error",
            "call-long-mcp-error",
            tool_result(&body, true),
            &artifacts,
            Path::new("/workspace"),
        )
        .expect("long error should be stored as an artifact");

        assert!(graded.result.is_error);
        assert_eq!(graded.result.error_code, Some(ToolErrorCode::IoError));
        assert!(graded.result.artifact_id.is_some());
        assert!(!graded.result.content.starts_with("mcp_server_error:"));
        let artifact = artifacts
            .read(
                "session-long-mcp-error",
                graded
                    .result
                    .artifact_id
                    .as_deref()
                    .expect("artifact ID exists"),
                0,
                16 * 1024,
            )
            .expect("artifact should be readable");
        let artifact = String::from_utf8(artifact).expect("redacted artifact should be UTF-8");
        assert!(!artifact.contains("sk-test-secret"));
        assert!(!artifact.contains("/etc/private.txt"));
        assert!(has_untrusted_mcp_response(
            &tool_call("office__availability"),
            &graded.result,
        ));
    }
}
