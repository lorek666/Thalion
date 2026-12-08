use std::time::Duration;

use futures::StreamExt;
use tokio::time::Instant;

use crate::event::{AssistantDelta, Event};
use crate::provider::{
    ChatRequest, Provider, ProviderError, ProviderErrorKind, StopReason, StreamEvent, ToolCall,
    Usage,
};
use crate::session::Part;
use crate::tool::{CancelToken, new_tool_id};

use super::{Stop, ToolEventSink};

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
                            StreamEvent::Usage(usage) => {
                                response.usage = Some(match response.usage.take() {
                                    Some(previous) => Usage {
                                        input: usage.input.or(previous.input),
                                        cached_input: usage.cached_input.or(previous.cached_input),
                                        cache_write_input: usage
                                            .cache_write_input
                                            .or(previous.cache_write_input),
                                        output: usage.output.or(previous.output),
                                        reasoning_output: usage
                                            .reasoning_output
                                            .or(previous.reasoning_output),
                                        total: usage.total.or(previous.total),
                                    },
                                    None => usage,
                                });
                            }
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
            return Err(Stop::Error(error_kind(&error)));
        }
        let Some(delay) = delays
            .next()
            .and_then(|fallback| retry_delay(&error, fallback))
        else {
            return Err(Stop::Error(error_kind(&error)));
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

fn error_kind(error: &ProviderError) -> ProviderErrorKind {
    match error {
        ProviderError::BadUrl => ProviderErrorKind::BadUrl,
        ProviderError::InvalidKey => ProviderErrorKind::InvalidKey,
        ProviderError::InsufficientBalance => ProviderErrorKind::InsufficientBalance,
        ProviderError::RateLimited => ProviderErrorKind::RateLimited,
        ProviderError::Timeout => ProviderErrorKind::Timeout,
        ProviderError::ContextOverflow => ProviderErrorKind::ContextOverflow,
        ProviderError::Unsupported(_) => ProviderErrorKind::Unsupported,
        ProviderError::Http(..) => ProviderErrorKind::Http,
        ProviderError::Network(_) => ProviderErrorKind::Network,
        ProviderError::Retryable { source, .. } => error_kind(source),
    }
}
