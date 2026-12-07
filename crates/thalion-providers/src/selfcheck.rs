use futures::StreamExt;
use serde_json::json;
use thalion_core::provider::{
    CapabilitySource, ChatRequest, ModelCapabilities, ModelInfo, Provider, SelfCheckItem,
    SelfCheckKind, SelfCheckReport, StreamEvent, ToolSpec, Usage,
};
use thalion_core::session::{Message, Part, Role};

const LONG_CONTEXT_TARGET_TOKENS: u32 = 32_000;
pub(crate) const LONG_CONTEXT_MARKER: &str = "THALION-LONG-CONTEXT-MARKER-7F3A";
pub(crate) const TOOLS_MARKER: &str = "thalion-tools-ok";
pub(crate) const TOOLS_PROBE_SYSTEM_PREFIX: &str = "You are a tool-call compatibility probe.";
pub(crate) const STREAMING_PROBE_SYSTEM: &str = "Reply with two short lines.";
pub(crate) const LONG_CONTEXT_PROBE_SYSTEM: &str = "Follow the user's final instruction exactly.";
pub(crate) const CACHE_PROBE_KEY: &str = "thalion-self-check-cache";
const CACHE_PREFIX_LINE_COUNT: usize = 96;
const LONG_CONTEXT_REPEATS: usize = 1_600;

/// Run the provider-neutral compatibility probes and write the measured
/// capabilities through the caller's provider-specific capability store.
pub(crate) async fn run(
    provider: &dyn Provider,
    model: &str,
    baseline: ModelCapabilities,
    record: impl FnOnce(&str, ModelCapabilities),
) -> SelfCheckReport {
    let items = vec![
        self_check_item(SelfCheckKind::Tools, check_tools(provider, model).await),
        self_check_item(
            SelfCheckKind::Streaming,
            check_streaming(provider, model).await,
        ),
        self_check_item(
            SelfCheckKind::LongContext,
            check_long_context(provider, model).await,
        ),
        self_check_item(
            SelfCheckKind::PromptCache,
            check_prompt_cache(provider, model).await,
        ),
    ];

    let capabilities = apply_results(baseline, &items);
    record(model, capabilities);

    SelfCheckReport { items }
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

async fn check_tools(provider: &dyn Provider, model: &str) -> bool {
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
        cache_key: None,
    };

    let Ok(mut events) = provider.stream(request).await else {
        return false;
    };
    let mut found_call = false;
    let mut completed = false;
    while let Some(event) = events.next().await {
        match event {
            Ok(StreamEvent::ToolCall(call))
                if call.name == "echo"
                    && call.args.get("text").and_then(serde_json::Value::as_str)
                        == Some(TOOLS_MARKER) =>
            {
                found_call = true;
            }
            Ok(StreamEvent::Done(_)) => completed = true,
            Err(_) => return false,
            _ => {}
        }
    }
    found_call && completed
}

async fn check_streaming(provider: &dyn Provider, model: &str) -> bool {
    let request = ChatRequest {
        model: model.to_owned(),
        system: STREAMING_PROBE_SYSTEM.to_owned(),
        messages: vec![user_message("Count from one to five.".to_owned())],
        tools: Vec::new(),
        max_output: 32,
        cache_key: None,
    };

    let Ok(mut events) = provider.stream(request).await else {
        return false;
    };
    let mut deltas = 0;
    let mut completed = false;
    while let Some(event) = events.next().await {
        match event {
            Ok(StreamEvent::TextDelta(_)) => deltas += 1,
            Ok(StreamEvent::Done(_)) => completed = true,
            Err(_) => return false,
            _ => {}
        }
    }
    deltas >= 2 && completed
}

async fn check_long_context(provider: &dyn Provider, model: &str) -> bool {
    let request = ChatRequest {
        model: model.to_owned(),
        system: LONG_CONTEXT_PROBE_SYSTEM.to_owned(),
        messages: vec![user_message(format!(
            "{}\n\nThe verification marker is {LONG_CONTEXT_MARKER}. Reply with exactly that marker and nothing else.",
            long_context_filler()
        ))],
        tools: Vec::new(),
        max_output: 32,
        cache_key: None,
    };

    let Ok(mut events) = provider.stream(request).await else {
        return false;
    };
    let mut text = String::new();
    let mut completed = false;
    while let Some(event) = events.next().await {
        match event {
            Ok(StreamEvent::TextDelta(delta)) => text.push_str(&delta),
            Ok(StreamEvent::Done(_)) => completed = true,
            Err(_) => return false,
            _ => {}
        }
    }
    text.trim() == LONG_CONTEXT_MARKER && completed
}

async fn check_prompt_cache(provider: &dyn Provider, model: &str) -> bool {
    let prefix = cache_prefix();
    if sample_usage(provider, model, &prefix).await.is_none() {
        return false;
    }
    sample_usage(provider, model, &prefix)
        .await
        .is_some_and(|usage| usage.cached_input.is_some_and(|cached| cached > 0))
}

async fn sample_usage(provider: &dyn Provider, model: &str, prefix: &str) -> Option<Usage> {
    let request = ChatRequest {
        model: model.to_owned(),
        system: prefix.to_owned(),
        messages: vec![user_message("Reply with OK.".to_owned())],
        tools: Vec::new(),
        max_output: 8,
        cache_key: Some(CACHE_PROBE_KEY.to_owned()),
    };
    let mut events = provider.stream(request).await.ok()?;
    let mut usage = None;
    let mut completed = false;
    while let Some(event) = events.next().await {
        match event {
            Ok(StreamEvent::Usage(reported)) => usage = Some(reported),
            Ok(StreamEvent::Done(_)) => completed = true,
            Err(_) => return None,
            _ => {}
        }
    }
    completed.then_some(usage).flatten()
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
