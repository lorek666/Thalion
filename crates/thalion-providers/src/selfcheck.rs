use futures::StreamExt;
use serde_json::json;
use thalion_core::provider::{
    CapabilitySource, ChatRequest, ModelCapabilities, ModelInfo, Provider, ProviderError,
    SelfCheckItem, SelfCheckKind, SelfCheckReport, StreamEvent, ToolSpec, Usage,
};
use thalion_core::session::{Message, Part, Role};
use thalion_core::store::SelfCheckRecord;
use time::OffsetDateTime;

const LONG_CONTEXT_TARGET_TOKENS: u32 = 32_000;
pub(crate) const LONG_CONTEXT_MARKER: &str = "THALION-LONG-CONTEXT-MARKER-7F3A";
pub(crate) const TOOLS_MARKER: &str = "thalion-tools-ok";
pub(crate) const TOOLS_PROBE_SYSTEM_PREFIX: &str = "You are a tool-call compatibility probe.";
pub(crate) const STREAMING_PROBE_SYSTEM: &str = "Reply with two short lines.";
pub(crate) const LONG_CONTEXT_PROBE_SYSTEM: &str = "Follow the user's final instruction exactly.";
pub(crate) const CACHE_PROBE_KEY: &str = "thalion-self-check-cache";
const CACHE_PREFIX_LINE_COUNT: usize = 96;
const LONG_CONTEXT_REPEATS: usize = 1_600;

#[derive(Clone, Copy)]
enum ProbeMode {
    Interactive,
    #[cfg(any(test, feature = "manual-smoke"))]
    Manual,
}

impl ProbeMode {
    fn finish<T: Default>(self, complete: bool, value: T) -> Result<T, ProviderError> {
        match (complete, self) {
            (true, _) => Ok(value),
            (false, Self::Interactive) => Ok(T::default()),
            #[cfg(any(test, feature = "manual-smoke"))]
            (false, Self::Manual) => Err(ProviderError::Network("Incomplete probe stream".into())),
        }
    }
}

/// Run the four probes. A transport/auth failure is not a compatibility result
/// that can safely disable a feature for seven days.
pub(crate) async fn measure(
    provider: &dyn Provider,
    model: &str,
) -> (SelfCheckReport, Option<[bool; 4]>) {
    let outcomes = [
        conclusive(check_tools(provider, model, ProbeMode::Interactive).await),
        conclusive(check_streaming(provider, model, ProbeMode::Interactive).await),
        conclusive(check_long_context(provider, model, ProbeMode::Interactive).await),
        conclusive(check_prompt_cache(provider, model, ProbeMode::Interactive).await),
    ];
    let passed = outcomes.map(|item| item.unwrap_or(false));
    let settled = outcomes.iter().all(Option::is_some);
    (report_from_flags(passed), settled.then_some(passed))
}

#[cfg(any(test, feature = "manual-smoke"))]
pub(crate) async fn manual_flags(
    provider: &dyn Provider,
    model: &str,
) -> Result<[bool; 4], ProviderError> {
    let capability = |result| match result {
        Err(ProviderError::Unsupported(_)) => Ok(false),
        other => other,
    };
    Ok([
        capability(check_tools(provider, model, ProbeMode::Manual).await)?,
        capability(check_streaming(provider, model, ProbeMode::Manual).await)?,
        match check_long_context(provider, model, ProbeMode::Manual).await {
            Err(ProviderError::ContextOverflow) => false,
            other => capability(other)?,
        },
        capability(check_prompt_cache(provider, model, ProbeMode::Manual).await)?,
    ])
}

fn conclusive(result: Result<bool, ProviderError>) -> Option<bool> {
    match result {
        Ok(passed) => Some(passed),
        Err(
            ProviderError::Unsupported(_)
            | ProviderError::ContextOverflow
            | ProviderError::Http(400 | 422 | 501, _),
        ) => Some(false),
        Err(_) => None,
    }
}

pub(crate) fn report_from_flags(
    [tools, streaming, long_context, prompt_cache]: [bool; 4],
) -> SelfCheckReport {
    SelfCheckReport {
        items: vec![
            self_check_item(SelfCheckKind::Tools, tools),
            self_check_item(SelfCheckKind::Streaming, streaming),
            self_check_item(SelfCheckKind::LongContext, long_context),
            self_check_item(SelfCheckKind::PromptCache, prompt_cache),
        ],
    }
}

pub(crate) fn unavailable_report() -> SelfCheckReport {
    report_from_flags([false; 4])
}

pub(crate) fn cached_report(record: SelfCheckRecord) -> SelfCheckReport {
    report_from_flags([
        record.tools,
        record.streaming,
        record.long_context,
        record.prompt_cache,
    ])
}

pub(crate) fn record_at(
    [tools, streaming, long_context, prompt_cache]: [bool; 4],
    checked_at: OffsetDateTime,
) -> SelfCheckRecord {
    SelfCheckRecord {
        checked_at,
        tools,
        streaming,
        long_context,
        prompt_cache,
    }
}

#[cfg(test)]
async fn run(
    provider: &dyn Provider,
    model: &str,
    baseline: ModelCapabilities,
    record: impl FnOnce(&str, ModelCapabilities),
) -> SelfCheckReport {
    let (report, _) = measure(provider, model).await;
    let capabilities = apply_results(baseline, &report.items);
    record(model, capabilities);
    report
}

pub(crate) fn apply_results(
    mut capabilities: ModelCapabilities,
    items: &[SelfCheckItem],
) -> ModelCapabilities {
    for item in items {
        match item.kind {
            SelfCheckKind::Tools => capabilities.tools = item.passed,
            SelfCheckKind::Streaming => capabilities.streaming = item.passed,
            SelfCheckKind::LongContext => {
                if !item.passed {
                    capabilities.context_window =
                        capabilities.context_window.min(LONG_CONTEXT_TARGET_TOKENS);
                }
            }
            SelfCheckKind::PromptCache => capabilities.prompt_cache = item.passed,
        }
    }
    capabilities.source = CapabilitySource::SelfCheck;
    capabilities
}

async fn check_tools(
    provider: &dyn Provider,
    model: &str,
    mode: ProbeMode,
) -> Result<bool, ProviderError> {
    let request = ChatRequest {
        model: model.to_owned(),
        system: format!(
            "You are a tool-call compatibility probe. Call the echo tool with text exactly `{TOOLS_MARKER}`."
        ),
        messages: vec![user_message(format!(
            "Call echo with text exactly `{TOOLS_MARKER}`."
        ))],
        tools: vec![ToolSpec {
            name: "echo".to_owned(),
            description: "Return the supplied text unchanged.".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"],
                "additionalProperties": false
            }),
        }],
        max_output: 128,
        dynamic_environment: String::new(),
        cache_key: None,
    };

    let mut events = provider.stream(request).await?;
    let mut found_call = false;
    let mut completed = false;
    while let Some(event) = events.next().await {
        match event? {
            StreamEvent::ToolCall(call)
                if call.name == "echo"
                    && call.args.get("text").and_then(serde_json::Value::as_str)
                        == Some(TOOLS_MARKER) =>
            {
                found_call = true;
            }
            StreamEvent::Done(_) => completed = true,
            _ => {}
        }
    }
    mode.finish(completed, found_call)
}

async fn check_streaming(
    provider: &dyn Provider,
    model: &str,
    mode: ProbeMode,
) -> Result<bool, ProviderError> {
    let request = ChatRequest {
        model: model.to_owned(),
        system: STREAMING_PROBE_SYSTEM.to_owned(),
        messages: vec![user_message("Count from one to five.".to_owned())],
        tools: Vec::new(),
        max_output: 32,
        dynamic_environment: String::new(),
        cache_key: None,
    };

    let mut events = provider.stream(request).await?;
    let mut deltas = 0;
    let mut completed = false;
    while let Some(event) = events.next().await {
        match event? {
            StreamEvent::TextDelta(_) => deltas += 1,
            StreamEvent::Done(_) => completed = true,
            _ => {}
        }
    }
    mode.finish(completed, deltas >= 2)
}

async fn check_long_context(
    provider: &dyn Provider,
    model: &str,
    mode: ProbeMode,
) -> Result<bool, ProviderError> {
    let request = ChatRequest {
        model: model.to_owned(),
        system: LONG_CONTEXT_PROBE_SYSTEM.to_owned(),
        messages: vec![user_message(format!(
            "{}\n\nThe verification marker is {LONG_CONTEXT_MARKER}. Reply with exactly that marker and nothing else.",
            long_context_filler()
        ))],
        tools: Vec::new(),
        max_output: 32,
        dynamic_environment: String::new(),
        cache_key: None,
    };

    let mut events = provider.stream(request).await?;
    let mut text = String::new();
    let mut completed = false;
    while let Some(event) = events.next().await {
        match event? {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::Done(_) => completed = true,
            _ => {}
        }
    }
    mode.finish(completed, text.trim() == LONG_CONTEXT_MARKER)
}

async fn check_prompt_cache(
    provider: &dyn Provider,
    model: &str,
    mode: ProbeMode,
) -> Result<bool, ProviderError> {
    let prefix = cache_prefix();
    if sample_usage(provider, model, &prefix, mode)
        .await?
        .is_none()
    {
        return Ok(false);
    }
    Ok(sample_usage(provider, model, &prefix, mode)
        .await?
        .is_some_and(|usage| usage.cached_input.is_some_and(|cached| cached > 0)))
}

async fn sample_usage(
    provider: &dyn Provider,
    model: &str,
    prefix: &str,
    mode: ProbeMode,
) -> Result<Option<Usage>, ProviderError> {
    let request = ChatRequest {
        model: model.to_owned(),
        system: prefix.to_owned(),
        messages: vec![user_message("Reply with OK.".to_owned())],
        tools: Vec::new(),
        max_output: 8,
        dynamic_environment: String::new(),
        cache_key: Some(CACHE_PROBE_KEY.to_owned()),
    };
    let mut events = provider.stream(request).await?;
    let mut usage = None;
    let mut completed = false;
    while let Some(event) = events.next().await {
        match event? {
            StreamEvent::Usage(reported) => usage = Some(reported),
            StreamEvent::Done(_) => completed = true,
            _ => {}
        }
    }
    mode.finish(completed, usage)
}

fn user_message(text: String) -> Message {
    Message {
        role: Role::User,
        parts: vec![Part::Text(text)],
        interrupted: false,
    }
}

fn self_check_item(kind: SelfCheckKind, passed: bool) -> SelfCheckItem {
    let name = match kind {
        SelfCheckKind::Tools => "tools",
        SelfCheckKind::Streaming => "streaming",
        SelfCheckKind::LongContext => "long_context",
        SelfCheckKind::PromptCache => "prompt_cache",
    };
    let outcome = if passed { "passed" } else { "failed" };
    SelfCheckItem {
        kind,
        passed,
        detail_key: format!("providers.self_check.{name}.{outcome}"),
    }
}

fn cache_prefix() -> String {
    let mut prefix = String::new();
    for index in 0..CACHE_PREFIX_LINE_COUNT {
        prefix.push_str(&format!(
            "Thalion prompt cache prefix block {index}: stable content for cache detection.\n"
        ));
    }
    prefix
}

fn long_context_filler() -> String {
    const UNIT: &str = "The quick brown fox jumps over the lazy dog while the calm river flows past the old stone bridge. ";
    let mut filler = String::with_capacity(UNIT.len() * LONG_CONTEXT_REPEATS);
    for _ in 0..LONG_CONTEXT_REPEATS {
        filler.push_str(UNIT);
    }
    filler
}

pub(crate) fn sort_models_by_mainstream_priority(models: &mut [ModelInfo]) {
    models.sort_by(|left, right| {
        model_rank(&left.id)
            .cmp(&model_rank(&right.id))
            .then_with(|| left.id.cmp(&right.id))
    });
}

fn model_rank(id: &str) -> (u8, String) {
    let lower = id.to_ascii_lowercase();
    let rank = if lower.starts_with("gpt-")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.starts_with("chatgpt")
    {
        0
    } else if lower.starts_with("claude-")
        || lower.starts_with("gemini-")
        || lower.starts_with("grok-")
        || lower.starts_with("deepseek-")
        || lower.starts_with("qwen")
        || lower.starts_with("llama")
        || lower.starts_with("mistral")
        || lower.starts_with("command")
    {
        1
    } else {
        2
    };
    (rank, lower)
}

#[cfg(test)]
mod tests;
