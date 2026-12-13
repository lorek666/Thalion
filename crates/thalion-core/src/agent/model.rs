use std::time::Duration;

use futures::StreamExt;
use time::OffsetDateTime;
use tokio::time::Instant;
use tracing::Span;
use ulid::Ulid;

use crate::context::budget::TokenEstimator;
use crate::event::{AssistantDelta, Event, UsageRecorded};
use crate::provider::{
    CacheInputAccounting, ChatRequest, Provider, ProviderError, StopReason, StreamEvent, ToolCall,
    Usage,
};
use crate::session::Part;
use crate::telemetry::{TraceKind, TraceSpan, redact};
use crate::tool::{CancelToken, ToolCtx, new_tool_id};

use super::{SessionHistory, Stop, ToolEventSink, budgeted_tokens, millis, model_trace_status};

pub(super) struct Interrupt<'a> {
    pub cancel: &'a CancelToken,
    pub deadline: Option<Instant>,
}

impl Interrupt<'_> {
    pub fn current(&self) -> Option<Stop> {
        if self.cancel.is_cancelled() {
            Some(Stop::Cancelled)
        } else if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            Some(Stop::Duration)
        } else {
            None
        }
    }

    pub async fn wait<T>(&self, future: impl Future<Output = T>) -> Result<T, Stop> {
        if let Some(stop) = self.current() {
            return Err(stop);
        }
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(Stop::Cancelled),
            () = deadline(self.deadline) => Err(Stop::Duration),
            value = future => Ok(value),
        }
    }
}

async fn deadline(instant: Option<Instant>) {
    match instant {
        Some(instant) => tokio::time::sleep_until(instant).await,
        None => std::future::pending().await,
    }
}

#[derive(Default)]
pub(super) struct Response {
    pub parts: Vec<Part>,
    pub usage: Option<Usage>,
}

impl Response {
    pub(super) fn estimate_output(&self) -> u64 {
        let estimator = TokenEstimator::new();
        self.parts
            .iter()
            .map(|part| match part {
                Part::Text(text) => estimator.count_text(text),
                Part::ToolCall(call) => estimator
                    .count_text(&call.name)
                    .saturating_add(estimator.count_json(&call.args)),
                _ => 0,
            })
            .fold(0, u64::saturating_add)
    }

    fn push_text(&mut self, text: &str) {
        if let Some(Part::Text(run)) = self.parts.last_mut() {
            run.push_str(text);
        } else {
            self.parts.push(Part::Text(text.to_owned()));
        }
    }

    pub fn calls(&self) -> Vec<ToolCall> {
        self.parts
            .iter()
            .filter_map(|part| match part {
                Part::ToolCall(call) => Some(call.clone()),
                _ => None,
            })
            .collect()
    }
}

pub(super) async fn complete(
    provider: &dyn Provider,
    request: ChatRequest,
    interrupt: &Interrupt<'_>,
    events: &ToolEventSink,
    response: &mut Response,
) -> Result<StopReason, Stop> {
    let mut delays = [1, 2, 4].into_iter().map(Duration::from_secs);
    loop {
        let mut started = false;
        let error = match interrupt.wait(provider.stream(request.clone())).await? {
            Err(error) => error,
            Ok(mut stream) => loop {
                match interrupt.wait(stream.next()).await? {
                    Some(Ok(event)) => {
                        started = true;
                        match event {
                            StreamEvent::TextDelta(text) => {
                                response.push_text(&text);
                                events.emit(|meta| {
                                    Event::AssistantDelta(AssistantDelta { text, meta })
                                });
                            }
                            StreamEvent::ToolCall(mut call) => {
                                if call.id.is_empty() {
                                    call.id = new_tool_id();
                                }
                                response.parts.push(Part::ToolCall(call));
                            }
                            StreamEvent::Usage(usage) => merge_usage(&mut response.usage, usage),
                            StreamEvent::Done(reason) => return Ok(reason),
                        }
                    }
                    Some(Err(error)) => break error,
                    None => {
                        break ProviderError::Network("stream ended without a stop reason".into());
                    }
                }
            },
        };
        if started {
            return Err(Stop::Error(error.category()));
        }
        let Some(delay) = delays
            .next()
            .and_then(|fallback| retry_delay(&error, fallback))
        else {
            return Err(Stop::Error(error.category()));
        };
        interrupt.wait(tokio::time::sleep(delay)).await?;
    }
}

fn retry_delay(error: &ProviderError, fallback: Duration) -> Option<Duration> {
    let (error, evidence, delay) = match error {
        ProviderError::Retryable {
            source,
            retry_after,
        } => (source.as_ref(), true, retry_after.unwrap_or(fallback)),
        error => (error, false, fallback),
    };
    let retry = match error {
        ProviderError::Http(504 | 524, _) => false,
        ProviderError::RateLimited | ProviderError::Http(500..=599, _) => true,
        ProviderError::Timeout | ProviderError::Network(_) => evidence,
        _ => false,
    };
    (retry && delay <= Duration::from_secs(30)).then_some(delay)
}

/// A provider may split a single observation into several usage updates.
/// Missing fields do not erase previously reported numbers, including zero.
pub(super) fn merge_usage(target: &mut Option<Usage>, update: Usage) {
    *target = Some(match target.take() {
        Some(previous) => Usage {
            input: update.input.or(previous.input),
            cached_input: update.cached_input.or(previous.cached_input),
            cache_write_input: update.cache_write_input.or(previous.cache_write_input),
            output: update.output.or(previous.output),
            reasoning_output: update.reasoning_output.or(previous.reasoning_output),
            total: update.total.or(previous.total),
        },
        None => update,
    });
}

/// Provider counts remain unchanged in storage. This is a resource budget, not a price.
fn charge(
    u: &Usage,
    basis: CacheInputAccounting,
    estimated_input: u64,
    estimated_output: u64,
) -> u64 {
    let read = u.cached_input.unwrap_or_default();
    let write = u.cache_write_input.unwrap_or_default();
    let output = u.output.unwrap_or(estimated_output);
    let input = u.input.unwrap_or(estimated_input);
    let total = u.total.unwrap_or_else(|| input.saturating_add(output));
    match basis {
        CacheInputAccounting::Inclusive
            if read <= input
                && write <= input - read
                && total >= read.saturating_add(u.output.unwrap_or_default()) =>
        {
            total.saturating_sub(read).saturating_add(read.div_ceil(10))
        }
        CacheInputAccounting::Uncached if u.input.is_some() && u.total.is_none() => input
            .saturating_add(write)
            .saturating_add(read.div_ceil(10))
            .saturating_add(output),
        CacheInputAccounting::Uncached
            if total
                >= input
                    .saturating_add(read)
                    .saturating_add(write)
                    .saturating_add(u.output.unwrap_or_default())
                && total != u64::MAX =>
        {
            total.saturating_sub(read).saturating_add(read.div_ceil(10))
        }
        _ => total,
    }
}

/// Reconstruct the context length only when the cache basis is meaningful.
pub(super) fn actual_input(u: &Usage, basis: CacheInputAccounting) -> Option<u64> {
    let input = u.input?;
    match basis {
        CacheInputAccounting::Uncached => input
            .checked_add(u.cached_input?)?
            .checked_add(u.cache_write_input?),
        CacheInputAccounting::Unknown
            if u.cached_input.is_some() || u.cache_write_input.is_some() =>
        {
            None
        }
        _ => Some(input),
    }
}

pub(super) struct ModelMeter {
    pub(super) span: Span,
    started_at: OffsetDateTime,
    started: Instant,
    step: u32,
    input: u64,
    provider: String,
    model: String,
    cache_accounting: CacheInputAccounting,
}

pub(super) struct ModelEnd {
    wall: OffsetDateTime,
    monotonic: Instant,
}

impl ModelEnd {
    pub(super) fn now() -> Self {
        Self {
            wall: OffsetDateTime::now_utc(),
            monotonic: Instant::now(),
        }
    }
}

pub(super) struct ModelObservation {
    pub(super) id: Ulid,
    pub(super) tokens: u64,
    pub(super) span: Span,
}

impl ModelMeter {
    pub(super) fn new(
        provider: &dyn Provider,
        model: &str,
        ctx: &ToolCtx,
        step: u32,
        input: u64,
    ) -> Self {
        let provider_label = redact(provider.id(), &ctx.workspace);
        let model = redact(model, &ctx.workspace);
        let span = tracing::info_span!(
            "model_call",
            provider = %provider_label,
            model = %model,
            status = tracing::field::Empty,
            error_kind = tracing::field::Empty,
            duration_ms = tracing::field::Empty,
            estimated_input_tokens = input,
            input_tokens = tracing::field::Empty,
            output_tokens = tracing::field::Empty,
            total_tokens = tracing::field::Empty,
            cache_hit = tracing::field::Empty,
        );
        Self {
            span,
            started_at: OffsetDateTime::now_utc(),
            started: Instant::now(),
            step,
            input,
            provider: provider_label,
            model,
            cache_accounting: provider.cache_input_accounting(),
        }
    }

    pub(super) fn finish(
        self,
        history: &mut SessionHistory,
        events: &ToolEventSink,
        result: &Result<StopReason, Stop>,
        usage: Usage,
        ended: ModelEnd,
        estimated_output: u64,
    ) -> ModelObservation {
        let ended_at = ended.wall.max(self.started_at);
        let (status, error_kind) = model_trace_status(result);
        self.span.record("status", status.as_str());
        self.span.record("error_kind", error_kind.unwrap_or("none"));
        let duration = millis(ended.monotonic.saturating_duration_since(self.started));
        self.span.record("duration_ms", duration);
        tracing::debug!(
            target: "thalion::telemetry",
            operation = "model_call_finished",
            status = %status.as_str(),
            error_kind = error_kind.unwrap_or("none"),
            duration_ms = duration,
        );
        if let Some(input) = usage.input {
            self.span.record("input_tokens", input);
        }
        if let Some(output) = usage.output {
            self.span.record("output_tokens", output);
        }
        let tokens = if result.is_err() && usage == Usage::default() && estimated_output == 0 {
            0
        } else {
            charge(&usage, self.cache_accounting, self.input, estimated_output)
        };
        if let Some(total) = budgeted_tokens(&usage) {
            self.span.record("total_tokens", total);
        }
        if let Some(cached) = usage.cached_input {
            self.span.record("cache_hit", cached > 0);
        }
        let event = events.emit(|meta| {
            Event::UsageRecorded(UsageRecorded {
                step: self.step,
                provider: self.provider,
                model: self.model,
                usage: usage.clone(),
                estimated_input: Some(self.input),
                meta,
            })
        });
        let id = event.meta().id;
        if let Event::UsageRecorded(record) = event {
            history.telemetry.usage.push(record);
        }
        history.telemetry.spans.push(TraceSpan {
            id,
            parent_id: None,
            start: self.started_at,
            end: ended_at,
            status,
            error_kind,
            kind: TraceKind::Model {
                usage,
                cache_accounting: self.cache_accounting,
            },
        });
        ModelObservation {
            id,
            tokens,
            span: self.span,
        }
    }
}

#[cfg(test)]
mod metering_tests {
    use super::*;
    #[test]
    fn cached_reads_are_discounted_once_and_writes_count_in_full() {
        let mut u = Usage {
            input: Some(1000),
            cached_input: Some(800),
            cache_write_input: Some(50),
            output: Some(40),
            total: Some(1040),
            ..Usage::default()
        };
        assert_eq!(charge(&u, CacheInputAccounting::Inclusive, 900, 90), 320);
        assert_eq!(charge(&u, CacheInputAccounting::Unknown, 900, 90), 1040);
        u.input = Some(150);
        assert_eq!(charge(&u, CacheInputAccounting::Uncached, 900, 90), 320);
        u.total = None;
        assert_eq!(charge(&u, CacheInputAccounting::Uncached, 900, 90), 320);
        assert_eq!(
            charge(&Usage::default(), CacheInputAccounting::Unknown, 900, 90),
            990
        );
    }
}
