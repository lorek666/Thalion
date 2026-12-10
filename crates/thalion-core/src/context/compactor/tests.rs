use serde_json::json;
use time::OffsetDateTime;
use ulid::Ulid;

use super::*;
use crate::event::{Event, EventMeta, TaskFinished};
use crate::provider::{CapabilitySource, ChatRequest, ModelCapabilities, ToolSpec};
use crate::session::{Message, Part, Role, TaskOutcome};

const FIXED_SUMMARY: &str = "## Objective\nShip the weekly report.\n\n## Completed\nRead the source notes.\n\n## Changed files\nnotes/key.txt\n\n## Remaining work\nRun the failed command again after fixing it.\n\n## Key decisions\nThe user refused `rm -rf old`; do not retry it.\n\n## Running background tasks\n- job-1: reindex | 40%";

fn user(value: &str) -> Message {
    Message {
        role: Role::User,
        parts: vec![Part::Text(value.to_owned())],
        interrupted: false,
    }
}

fn assistant(value: &str) -> Message {
    Message {
        role: Role::Assistant,
        parts: vec![Part::Text(value.to_owned())],
        interrupted: false,
    }
}

fn tool_spec() -> ToolSpec {
    ToolSpec {
        name: "read_file".to_owned(),
        description: "Read a file.".to_owned(),
        schema: json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"],
            "additionalProperties": false
        }),
    }
}

fn chat(messages: Vec<Message>) -> ChatRequest {
    ChatRequest {
        model: "fixture".to_owned(),
        system: "fixture system".to_owned(),
        messages,
        tools: vec![tool_spec()],
        max_output: 400,
        dynamic_environment: String::new(),
        cache_key: Some("session-1".to_owned()),
    }
}

fn capabilities(context_window: u32, max_output: u32) -> ModelCapabilities {
    ModelCapabilities {
        context_window,
        max_output,
        tools: true,
        streaming: true,
        thinking: false,
        image_input: false,
        pdf_input: false,
        prompt_cache: false,
        price_step: None,
        source: CapabilitySource::Builtin,
    }
}

fn meta() -> EventMeta {
    EventMeta {
        v: 1,
        id: Ulid::generate(),
        session_id: "session-1".to_owned(),
        task_id: Some("task-1".to_owned()),
        ts: OffsetDateTime::now_utc(),
        seq: 1,
    }
}

#[test]
fn the_fixed_summary_parses_and_renders_every_section() {
    let summary = CompactionSummary::parse(FIXED_SUMMARY).expect("the fixed sample parses");
    assert_eq!(summary.objective, "Ship the weekly report.");
    assert_eq!(summary.changed_files, "notes/key.txt");
    assert_eq!(
        summary.remaining_work,
        "Run the failed command again after fixing it."
    );
    assert!(
        summary.key_decisions.contains("rm -rf old"),
        "{}",
        summary.key_decisions
    );
    assert_eq!(summary.background_tasks, "- job-1: reindex | 40%");
    assert_eq!(
        CompactionSummary::parse(&summary.render()).expect("render round-trips"),
        summary
    );

    let missing = "## Objective\nonly one section";
    assert!(matches!(
        CompactionSummary::parse(missing),
        Err(CompactionError::InvalidSummary(_))
    ));
    let out_of_order = "## Completed\nfirst\n\n## Objective\nsecond";
    assert!(matches!(
        CompactionSummary::parse(out_of_order),
        Err(CompactionError::InvalidSummary(_))
    ));
    let missing_objective = "## Completed\none\n\n## Changed files\npath\n\n## Remaining work\nmore\n\n## Key decisions\nnone\n\n## Running background tasks\nnone";
    assert!(matches!(
        CompactionSummary::parse(missing_objective),
        Err(CompactionError::InvalidSummary(_))
    ));
}

#[test]
fn oversized_summaries_are_bounded_without_losing_sections() {
    let huge = CompactionSummary::parse(&format!(
        "## Objective\n{}\n\n## Completed\n{}\n\n## Changed files\nnotes/key.txt\n\n## Remaining work\ncontinue\n\n## Key decisions\nnone\n\n## Running background tasks\nnone",
        "x".repeat(20_000),
        "y".repeat(20_000)
    ))
    .expect("a long fixed summary parses");
    let bounded = bound_summary(huge, &TokenEstimator::new()).expect("the summary can shrink");
    let rendered = bounded.render();
    assert!(TokenEstimator::new().count_text(&rendered) <= SUMMARY_MAX_TOKENS);
    assert!(bounded.objective.starts_with('x'));
    assert!(bounded.completed.starts_with('y'));
    assert_eq!(
        CompactionSummary::parse(&rendered).expect("all headings survive"),
        bounded
    );
}

#[test]
fn summary_bounding_preserves_the_caller_provided_background_tasks() {
    let background_tasks = (0..120)
        .map(|index| format!("job-{index:03}: indexing, completed {index} files"))
        .collect::<Vec<_>>()
        .join("\n");
    let minimum = CompactionSummary {
        objective: String::new(),
        completed: String::new(),
        changed_files: String::new(),
        remaining_work: String::new(),
        key_decisions: String::new(),
        background_tasks: background_tasks.clone(),
    };
    assert!(TokenEstimator::new().count_text(&minimum.render()) <= SUMMARY_MAX_TOKENS);
    let mut summary = CompactionSummary {
        objective: "objective details ".repeat(2_000),
        completed: "completed details ".repeat(2_000),
        changed_files: "changed files ".repeat(2_000),
        remaining_work: "remaining details ".repeat(2_000),
        key_decisions: "decisions ".repeat(2_000),
        background_tasks: background_tasks.clone(),
    };

    summary = bound_summary(summary, &TokenEstimator::new()).expect("the task list fits");

    assert_eq!(summary.background_tasks, background_tasks);
    assert!(TokenEstimator::new().count_text(&summary.render()) <= SUMMARY_MAX_TOKENS);
}

#[test]
fn retained_start_keeps_exactly_the_last_three_user_messages() {
    let messages = vec![
        user("turn 1"),
        assistant("answer 1"),
        user("turn 2"),
        assistant("answer 2"),
        user("turn 3"),
        assistant("answer 3"),
        user("turn 4"),
        assistant("answer 4"),
        user("turn 5"),
        assistant("answer 5"),
    ];
    assert_eq!(retained_start(&messages), Some(4));

    assert_eq!(
        retained_start(&[user("one"), assistant("one"), user("two")]),
        None
    );
}

#[test]
fn the_summary_request_is_tool_free_limited_and_carries_system_context() {
    let tasks = [BackgroundTask::new("job-1", "reindex", "40%")];
    let request = chat(vec![user("old")]);
    let summary_request = summary_request(&request, &request.messages, &tasks);

    assert!(summary_request.tools.is_empty());
    assert!(summary_request.cache_key.is_none());
    assert_eq!(summary_request.max_output, SUMMARY_MAX_OUTPUT_TOKENS);
    assert!(summary_request.system.contains("fixture system"));
    assert!(summary_request.system.contains("Do not think"));
    assert!(summary_request.system.contains("## Objective"));
    let instruction = summary_request
        .messages
        .last()
        .expect("the summary instruction is last");
    assert!(matches!(
        &instruction.parts[0],
        Part::Text(text) if text.contains("job-1") && text.contains("40%")
    ));
}

#[test]
fn context_windows_account_only_prefill_plus_new_tokens() {
    let first = ContextWindow::new(123);
    let second = ContextWindow::new(123);
    assert_ne!(first.id, second.id);
    assert_eq!(first.prefill_input_tokens, 123);
    assert_eq!(first.consumed_input_tokens(0), 123);
    assert_eq!(first.consumed_input_tokens(7), 130);
    assert_eq!(
        ContextWindow {
            id: first.id.clone(),
            prefill_input_tokens: u64::MAX,
        }
        .consumed_input_tokens(1),
        u64::MAX
    );
}

#[test]
fn three_consecutive_over_threshold_compactions_exhaust() {
    let thresholds = ContextThresholds::from_capabilities(&capabilities(1_000, 100));
    let mut guard = CompactionGuard::default();
    assert_eq!(
        guard.observe(thresholds.compact_at + 1, &thresholds),
        CompactionStatus::StillOverThreshold
    );
    assert_eq!(
        guard.observe(thresholds.compact_at + 1, &thresholds),
        CompactionStatus::StillOverThreshold
    );
    assert_eq!(
        guard.observe(thresholds.compact_at + 1, &thresholds),
        CompactionStatus::Exhausted
    );
    assert_eq!(guard.consecutive(), MAX_CONSECUTIVE_COMPACTIONS);
    let kind = CompactionStatus::Exhausted
        .task_end_kind()
        .expect("exhaustion maps to a task end reason");
    assert_eq!(kind, TaskEndKind::Limit(LimitKind::CompactionExhausted));

    let finished = TaskFinished {
        outcome: TaskOutcome::LimitReached,
        kind: Some(kind),
        steps: 3,
        duration_ms: 1,
        meta: meta(),
    };
    let value = serde_json::to_value(finished).expect("task_finished serializes");
    assert_eq!(value["kind"], "compaction_exhausted");

    assert_eq!(
        guard.observe(thresholds.compact_at, &thresholds),
        CompactionStatus::Complete
    );
    assert_eq!(guard.consecutive(), 0);
}

#[test]
fn the_compacted_event_carries_only_window_metadata() {
    let summary = CompactionSummary::parse(FIXED_SUMMARY).expect("the fixed sample parses");
    let compaction = Compaction {
        window: ContextWindow::new(200),
        summary,
        messages: vec![user("compacted history")],
        before_tokens: 9_000,
        after_tokens: 2_000,
        summary_tokens: 200,
        compacted_messages: 8,
    };
    let event = compaction.event(meta());
    assert_eq!(event.kind(), "compacted");
    let Event::Compacted(compacted) = event else {
        unreachable!("the event was built as compacted");
    };
    assert_eq!(compacted.context_window_id, compaction.window.id);
    assert_eq!(compacted.before_tokens, 9_000);
    assert_eq!(compacted.after_tokens, 2_000);
    let value = serde_json::to_string(&compacted).expect("the event serializes");
    assert!(!value.contains("Ship the weekly report."));
    assert!(!value.contains("notes/key.txt"));
}
