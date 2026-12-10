//! Opt-in checks for a manually selected test account. Results contain no provider text.

use futures::StreamExt;
use serde::Serialize;
use thalion_core::provider::{ChatRequest, Provider, ProviderErrorKind, StopReason, StreamEvent};
use thalion_core::session::{Message, Part, Role};

use crate::registry::CapabilityStore;

mod job;
pub use job::run_job;

#[cfg(test)]
mod tests;

/// Measured capabilities and the result of the synthetic text task.
#[derive(Debug, Serialize)]
pub struct Receipt {
    tools: bool,
    streaming: bool,
    long_context: bool,
    prompt_cache: bool,
    text_task: bool,
}

/// Only the failed stage and a provider-neutral category may leave the job.
#[derive(Debug, Serialize)]
#[serde(tag = "stage", content = "code", rename_all = "snake_case")]
pub enum Failure {
    Context,
    Configuration,
    Connection(ProviderErrorKind),
    ModelUnavailable,
    Probe(ProviderErrorKind),
    Text(ProviderErrorKind),
    UnexpectedAnswer,
    Deadline,
}

pub(crate) async fn verify(
    provider: &dyn Provider,
    model: &str,
    measurements: &CapabilityStore,
) -> Result<Receipt, Failure> {
    let models = provider
        .list_models()
        .await
        .map_err(|err| Failure::Connection(err.category()))?;
    if !models.iter().any(|entry| entry.id == model) {
        return Err(Failure::ModelUnavailable);
    }
    let flags = crate::selfcheck::manual_flags(provider, model)
        .await
        .map_err(|err| Failure::Probe(err.category()))?;
    let measured = crate::selfcheck::apply_results(
        provider.capabilities(model),
        &crate::selfcheck::report_from_flags(flags).items,
    );
    measurements.record_self_check(model, measured);
    let [tools, streaming, long_context, prompt_cache] = flags;
    let request = ChatRequest {
        model: model.into(),
        system: "Answer the count using only one decimal digit.".into(),
        messages: vec![Message {
            role: Role::User,
            parts: vec![Part::Text(
                "How many labels are in this list: amber, birch, cedar?".into(),
            )],
            interrupted: false,
        }],
        tools: vec![],
        max_output: 16,
        dynamic_environment: String::new(),
        cache_key: None,
    };
    let mut events = provider
        .stream(request)
        .await
        .map_err(|err| Failure::Text(err.category()))?;
    let mut answer = String::new();
    let mut finished = false;
    while let Some(event) = events.next().await {
        match event.map_err(|err| Failure::Text(err.category()))? {
            StreamEvent::TextDelta(delta) if !finished && delta.len() <= 32 - answer.len() => {
                answer.push_str(&delta);
            }
            StreamEvent::Done(StopReason::EndTurn) if !finished => finished = true,
            StreamEvent::Usage(_) => {}
            _ => return Err(Failure::UnexpectedAnswer),
        }
    }
    if !finished || answer.trim() != "3" {
        return Err(Failure::UnexpectedAnswer);
    }
    Ok(Receipt {
        tools,
        streaming,
        long_context,
        prompt_cache,
        text_task: true,
    })
}
