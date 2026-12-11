use std::collections::HashMap;

use serde_json::json;

use super::{MAX_PROJECT_MEMORY_BYTES, PromptLayout, SectionKind, cache_prefix_mismatch};
use crate::provider::{ChatRequest, ToolSpec};
use crate::session::{Message, Part, Role};
use std::fs;

fn message(text: &str) -> Message {
    Message {
        role: Role::User,
        parts: vec![Part::Text(text.to_owned())],
        interrupted: false,
    }
}

fn tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        description: format!("{name} description"),
        schema: json!({"type": "object", "properties": {}}),
    }
}

fn layout_with(system: &str, tools: Vec<ToolSpec>, history: Vec<Message>) -> PromptLayout {
    PromptLayout::new(
        system,
        tools,
        "",
        history,
        vec![message("current question")],
        "time=2026-12-08T00:00:00Z; workspace=/workspace",
    )
}

#[test]
fn sections_follow_the_contract_order() {
    let layout = layout_with(
        "static system",
        vec![tool("echo")],
        vec![message("history")],
    );
    assert_eq!(
        layout.section_kinds(),
        [
            SectionKind::System,
            SectionKind::Tools,
            SectionKind::ProjectMemory,
            SectionKind::History,
            SectionKind::CurrentTurn,
            SectionKind::DynamicEnvironment,
        ]
    );
    assert!(matches!(
        layout.sections()[0],
        super::PromptSection::System("static system")
    ));
}

#[test]
fn dynamic_environment_is_not_in_the_system() {
    let first = PromptLayout::new(
        "static system",
        Vec::new(),
        "",
        vec![message("history")],
        vec![message("current one")],
        "time=10:00; workspace=/workspace",
    );
    let second = PromptLayout::new(
        "static system",
        Vec::new(),
        "",
        vec![message("history")],
        vec![message("current two")],
        "time=10:01; workspace=/workspace",
    );
    assert_eq!(first.system.as_bytes(), second.system.as_bytes());
    assert_eq!(first.sections()[0].stable_bytes(), b"static system");
    assert_eq!(second.sections()[0].stable_bytes(), b"static system");
    assert_eq!(
        first.sections()[5].stable_bytes(),
        b"time=10:00; workspace=/workspace"
    );
    assert_ne!(
        first.sections()[5].stable_bytes(),
        second.sections()[5].stable_bytes()
    );
}

#[test]
fn tools_are_sorted_by_name_regardless_of_input_order() {
    let tools = [
        tool("mcp_server_b__read"),
        tool("local"),
        tool("mcp_server_a__read"),
    ];
    let first: Vec<ToolSpec> = tools.to_vec();
    let second: Vec<ToolSpec> = tools.iter().rev().cloned().collect();
    let first_layout = layout_with("", first, Vec::new());
    let second_layout = layout_with("", second, Vec::new());
    let names: Vec<&str> = first_layout
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["local", "mcp_server_a__read", "mcp_server_b__read"]
    );
    assert_eq!(
        first_layout.sections()[1].stable_bytes(),
        second_layout.sections()[1].stable_bytes()
    );

    let mut hash_map = HashMap::new();
    hash_map.insert("z", tool("z"));
    hash_map.insert("a", tool("a"));
    let from_map: Vec<ToolSpec> = hash_map.into_values().collect();
    let layout = layout_with("", from_map, Vec::new());
    assert_eq!(
        layout
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "z"]
    );
}

#[test]
fn project_memory_is_capped_at_four_kib_and_char_boundaries() {
    let ascii = PromptLayout::new(
        "",
        Vec::new(),
        "a".repeat(MAX_PROJECT_MEMORY_BYTES + 100),
        Vec::new(),
        Vec::new(),
        "",
    );
    assert_eq!(ascii.project_memory.len(), MAX_PROJECT_MEMORY_BYTES);

    let unicode = PromptLayout::new(
        "",
        Vec::new(),
        "你".repeat(2_000),
        Vec::new(),
        Vec::new(),
        "",
    );
    assert!(unicode.project_memory.len() <= MAX_PROJECT_MEMORY_BYTES);
    assert!(
        unicode
            .project_memory
            .is_char_boundary(unicode.project_memory.len())
    );
}

#[test]
fn project_memory_prefers_thalion_and_ignores_invalid_utf8() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("AGENTS.md"), "fallback").unwrap();
    assert_eq!(super::load_project_memory(root.path()), "fallback");
    fs::write(root.path().join("THALION.md"), "preferred").unwrap();
    assert_eq!(super::load_project_memory(root.path()), "preferred");
    fs::write(root.path().join("THALION.md"), [0xff, 0xfe]).unwrap();
    assert_eq!(super::load_project_memory(root.path()), "fallback");
}

#[test]
fn project_memory_is_bounded_before_it_enters_the_prefix() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("THALION.md"),
        "字".repeat(MAX_PROJECT_MEMORY_BYTES),
    )
    .unwrap();
    let loaded = super::load_project_memory(root.path());
    assert!(loaded.len() <= MAX_PROJECT_MEMORY_BYTES);
    assert!(loaded.is_char_boundary(loaded.len()));
}

#[test]
fn prefix_excludes_current_turn_and_dynamic_environment() {
    let first = PromptLayout::new(
        "system",
        vec![tool("echo")],
        "memory",
        vec![message("history")],
        vec![message("current one")],
        "time=1",
    );
    let second = PromptLayout::new(
        "system",
        vec![tool("echo")],
        "memory",
        vec![message("history")],
        vec![message("current two")],
        "time=2",
    );
    assert_eq!(first.prefix_bytes(), second.prefix_bytes());
}

#[test]
fn prefix_is_stable_when_history_grows() {
    let current = message("second");
    let before = PromptLayout::new(
        "system",
        vec![tool("echo")],
        "",
        vec![message("first")],
        vec![current.clone()],
        "",
    );
    let after = PromptLayout::new(
        "system",
        vec![tool("echo")],
        "",
        vec![message("first"), current],
        vec![message("third")],
        "",
    );
    assert!(before.prefix_is_prefix_of(&after));
}

#[test]
fn prefix_changes_when_existing_history_changes() {
    let before = layout_with("system", Vec::new(), vec![message("first")]);
    let after = layout_with("system", Vec::new(), vec![message("rewritten")]);
    assert!(!before.prefix_is_prefix_of(&after));
}

fn request() -> ChatRequest {
    ChatRequest {
        model: "gpt-5.4".to_owned(),
        system: "static system".to_owned(),
        messages: vec![message("first")],
        tools: vec![tool("mcp_server_b__read"), tool("local")],
        max_output: 1024,
        dynamic_environment: String::new(),
        cache_key: Some("session-1".to_owned()),
    }
}

#[test]
fn chat_prefix_helper_accepts_append_only_requests() {
    let previous = request();
    let mut next = previous.clone();
    next.messages.push(message("second"));
    assert_eq!(cache_prefix_mismatch(&previous, &next), None);
}

#[test]
fn chat_prefix_helper_rejects_system_tool_and_history_changes() {
    let previous = request();

    let mut changed_system = previous.clone();
    changed_system.system = "dynamic time".to_owned();
    assert!(cache_prefix_mismatch(&previous, &changed_system).is_some());

    let mut changed_tool = previous.clone();
    changed_tool.tools[0].schema = json!({"type": "object", "required": ["x"]});
    assert!(cache_prefix_mismatch(&previous, &changed_tool).is_some());

    let mut changed_history = previous.clone();
    changed_history.messages[0] = message("rewritten");
    changed_history.messages.push(message("second"));
    assert!(cache_prefix_mismatch(&previous, &changed_history).is_some());

    let mut reordered_tools = previous.clone();
    reordered_tools.tools.reverse();
    assert_eq!(cache_prefix_mismatch(&previous, &reordered_tools), None);
}

#[test]
fn a_compaction_miss_is_expected_once_then_the_prefix_is_stable() {
    let before = PromptLayout::new(
        "system",
        vec![tool("echo")],
        "",
        vec![message("original history")],
        vec![message("current")],
        "",
    );
    let compacted = PromptLayout::new(
        "system",
        vec![tool("echo")],
        "",
        vec![message("structured summary")],
        vec![message("continued turn")],
        "",
    );
    assert!(!before.prefix_is_prefix_of(&compacted));

    let next = PromptLayout::new(
        "system",
        vec![tool("echo")],
        "",
        vec![message("structured summary"), message("continued turn")],
        vec![message("next turn")],
        "",
    );
    assert!(compacted.prefix_is_prefix_of(&next));
}
