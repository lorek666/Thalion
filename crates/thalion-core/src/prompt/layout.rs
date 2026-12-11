//! Fixed prompt section order and cache-prefix checks.
//!
//! The layout is a canonical model of the sections a provider request is built
//! from. Provider-specific request bodies still use [`ChatRequest`]; the
//! helpers here keep the stable prefix honest without adding fields to it.

use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::provider::{ChatRequest, ToolSpec};
use crate::session::Message;

/// THALION.md / AGENTS.md project memory is capped at this many bytes.
pub const MAX_PROJECT_MEMORY_BYTES: usize = 4 * 1024;

/// Read the workspace instruction file that participates in the stable prompt prefix.
/// `THALION.md` takes precedence over `AGENTS.md`, and malformed or missing files are ignored.
pub fn load_project_memory(workspace: &Path) -> String {
    for name in ["THALION.md", "AGENTS.md"] {
        let path = workspace.join(name);
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        return truncate_utf8(text, MAX_PROJECT_MEMORY_BYTES);
    }
    String::new()
}

/// Anthropic accepts at most four cache breakpoints.
pub const MAX_CACHE_BREAKPOINTS: usize = 4;

/// The fixed order of prompt sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionKind {
    System,
    Tools,
    ProjectMemory,
    History,
    CurrentTurn,
    DynamicEnvironment,
}

/// One section of a [`PromptLayout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptSection<'a> {
    System(&'a str),
    Tools(&'a [ToolSpec]),
    ProjectMemory(&'a str),
    History(&'a [Message]),
    CurrentTurn(&'a [Message]),
    DynamicEnvironment(&'a str),
}

impl PromptSection<'_> {
    /// The section's place in the fixed order.
    pub fn kind(&self) -> SectionKind {
        match self {
            Self::System(_) => SectionKind::System,
            Self::Tools(_) => SectionKind::Tools,
            Self::ProjectMemory(_) => SectionKind::ProjectMemory,
            Self::History(_) => SectionKind::History,
            Self::CurrentTurn(_) => SectionKind::CurrentTurn,
            Self::DynamicEnvironment(_) => SectionKind::DynamicEnvironment,
        }
    }

    /// A deterministic byte representation, used by layout tests.
    pub fn stable_bytes(&self) -> Vec<u8> {
        match self {
            Self::System(text) => text.as_bytes().to_vec(),
            Self::Tools(tools) => canonical_tools(tools),
            Self::ProjectMemory(text) => text.as_bytes().to_vec(),
            Self::History(messages) | Self::CurrentTurn(messages) => canonical_messages(messages),
            Self::DynamicEnvironment(text) => text.as_bytes().to_vec(),
        }
    }
}

/// The ordered pieces of one request, before a provider serializes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptLayout {
    pub system: String,
    /// Sorted by name when the layout is built.
    pub tools: Vec<ToolSpec>,
    /// Capped at [`MAX_PROJECT_MEMORY_BYTES`] when the layout is built.
    pub project_memory: String,
    pub history: Vec<Message>,
    pub current_turn: Vec<Message>,
    pub dynamic_environment: String,
}

impl PromptLayout {
    /// Build a layout and normalize the stable sections.
    pub fn new(
        system: impl Into<String>,
        tools: Vec<ToolSpec>,
        project_memory: impl Into<String>,
        history: Vec<Message>,
        current_turn: Vec<Message>,
        dynamic_environment: impl Into<String>,
    ) -> Self {
        let mut tools = tools;
        sort_tools(&mut tools);
        Self {
            system: system.into(),
            tools,
            project_memory: truncate_utf8(project_memory.into(), MAX_PROJECT_MEMORY_BYTES),
            history,
            current_turn,
            dynamic_environment: dynamic_environment.into(),
        }
    }

    /// All six sections in the contract order.
    pub fn sections(&self) -> [PromptSection<'_>; 6] {
        [
            PromptSection::System(&self.system),
            PromptSection::Tools(&self.tools),
            PromptSection::ProjectMemory(&self.project_memory),
            PromptSection::History(&self.history),
            PromptSection::CurrentTurn(&self.current_turn),
            PromptSection::DynamicEnvironment(&self.dynamic_environment),
        ]
    }

    /// The section kinds in the contract order.
    pub fn section_kinds(&self) -> [SectionKind; 6] {
        [
            SectionKind::System,
            SectionKind::Tools,
            SectionKind::ProjectMemory,
            SectionKind::History,
            SectionKind::CurrentTurn,
            SectionKind::DynamicEnvironment,
        ]
    }

    /// The cacheable prefix: system, tools, project memory, and history.
    pub fn prefix_bytes(&self) -> Vec<u8> {
        let mut output = Vec::new();
        append_field(&mut output, b"system", self.system.as_bytes());
        append_field(&mut output, b"tools", &canonical_tools(&self.tools));
        append_field(
            &mut output,
            b"project_memory",
            self.project_memory.as_bytes(),
        );
        for message in &self.history {
            append_field(&mut output, b"history", &canonical_message(message));
        }
        output
    }

    /// Whether `next` still starts with this layout's cacheable prefix.
    pub fn prefix_is_prefix_of(&self, next: &Self) -> bool {
        next.prefix_bytes().starts_with(&self.prefix_bytes())
    }
}

/// Return why `next` no longer extends `previous`'s system/tools/history
/// prefix, or `None` when the prefix is byte-stable.
pub fn cache_prefix_mismatch(previous: &ChatRequest, next: &ChatRequest) -> Option<String> {
    if previous.system.as_bytes() != next.system.as_bytes() {
        return Some("system bytes changed".to_owned());
    }
    if canonical_tools(&previous.tools) != canonical_tools(&next.tools) {
        return Some("tool bytes changed".to_owned());
    }
    if next.messages.len() < previous.messages.len() {
        return Some(format!(
            "history shrank from {} to {} messages",
            previous.messages.len(),
            next.messages.len()
        ));
    }
    for (index, message) in previous.messages.iter().enumerate() {
        let Some(next_message) = next.messages.get(index) else {
            return Some(format!("history message {index} is missing"));
        };
        if canonical_message(message) != canonical_message(next_message) {
            return Some(format!("history message {index} changed"));
        }
    }
    None
}

/// Assert that a provider request keeps the system, tools and existing history
/// prefix byte-identical to the previous request.
pub fn assert_cache_prefix_stable(previous: &ChatRequest, next: &ChatRequest) {
    let mismatch = cache_prefix_mismatch(previous, next);
    assert!(
        mismatch.is_none(),
        "cache prefix changed: {}",
        mismatch.as_deref().unwrap_or("unknown mismatch")
    );
}

fn sort_tools(tools: &mut [ToolSpec]) {
    tools.sort_by(|left, right| left.name.cmp(&right.name));
}

fn canonical_tools(tools: &[ToolSpec]) -> Vec<u8> {
    let mut sorted = tools.to_vec();
    sort_tools(&mut sorted);
    serde_json::to_vec(&sorted).unwrap_or_default()
}

fn canonical_messages(messages: &[Message]) -> Vec<u8> {
    serde_json::to_vec(messages).unwrap_or_default()
}

fn canonical_message(message: &Message) -> Vec<u8> {
    serde_json::to_vec(message).unwrap_or_default()
}

fn append_field(output: &mut Vec<u8>, tag: &[u8], value: &[u8]) {
    output.extend_from_slice(&u64::try_from(tag.len()).unwrap_or(u64::MAX).to_be_bytes());
    output.extend_from_slice(tag);
    output.extend_from_slice(&u64::try_from(value.len()).unwrap_or(u64::MAX).to_be_bytes());
    output.extend_from_slice(value);
}

fn truncate_utf8(mut value: String, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    value
}

#[cfg(test)]
mod tests;
