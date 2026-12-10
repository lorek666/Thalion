use futures::StreamExt;
use serde_json::json;

use thalion_core::context::budget::{BudgetState, ContextThresholds, TokenEstimator};
use thalion_core::context::compactor::{
    BackgroundTask, CompactionError, CompactionGuard, CompactionRequest, CompactionStatus,
    Compactor,
};
use thalion_core::provider::{
    CapabilitySource, ChatRequest, ModelCapabilities, ProviderError, StopReason, StreamEvent,
    ToolCall, ToolSpec,
};
use thalion_core::session::{Message, Part, Role};
use thalion_providers::mock::{MockProvider, Reply};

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

fn tool_result(tool_call_id: &str, content: &str, is_error: bool) -> Message {
    Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: tool_call_id.to_owned(),
            content: content.to_owned(),
            is_error,
        }],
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

fn summary_reply(text: &str) -> Reply {
    Reply::Stream(vec![
        Ok(StreamEvent::TextDelta(text.to_owned())),
        Ok(StreamEvent::Done(StopReason::EndTurn)),
    ])
}

fn turns(count: usize) -> Vec<Message> {
    (0..count)
        .flat_map(|index| {
            [
                user(&format!("request {index}")),
                assistant(&format!("answer {index}")),
            ]
        })
        .collect()
}

fn continuation(request: &ChatRequest, messages: Vec<Message>) -> ChatRequest {
    ChatRequest {
        messages,
        ..request.clone()
    }
}

async fn collect_text(
    provider: &dyn thalion_core::provider::Provider,
    request: ChatRequest,
) -> String {
    let mut stream = provider
        .stream(request)
        .await
        .expect("the continuation request should start");
    let mut text = String::new();
    while let Some(item) = stream.next().await {
        match item.expect("the continuation stream should succeed") {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::Done(_) => break,
            _ => {}
        }
    }
    text
}

#[tokio::test]
async fn summary_request_is_tool_free_and_keeps_only_the_compacted_prefix() {
    let messages = turns(4);
    let request = chat(messages);
    let tasks = [BackgroundTask::new("job-1", "reindex", "40%")];
    let provider = MockProvider::new([summary_reply(FIXED_SUMMARY)]);
    let compactor = Compactor::new(&provider);

    let result = compactor
        .compact(CompactionRequest::new(&request, &tasks))
        .await
        .expect("compaction should succeed");
    let summary_request = &provider.requests()[0];
    assert!(summary_request.tools.is_empty());
    assert!(summary_request.cache_key.is_none());
    assert_eq!(summary_request.max_output, 2_000);
    assert!(summary_request.system.contains("Do not think"));
    assert_eq!(summary_request.messages.len(), 3);
    assert_eq!(&summary_request.messages[..2], &request.messages[..2]);
    let instruction = summary_request.messages.last().unwrap();
    assert!(matches!(
        &instruction.parts[0],
        Part::Text(text) if text.contains("job-1") && text.contains("40%")
    ));

    assert_eq!(result.compacted_messages, 2);
    assert_eq!(result.summary.objective, "Ship the weekly report.");
    assert!(result.summary_tokens <= 2_000);
}

#[tokio::test]
async fn the_latest_three_user_turns_and_provider_state_stay_verbatim() {
    let provider_state = json!({
        "functionCall": {"name": "read_file", "args": {"path": "notes/key.txt"}},
        "thoughtSignature": "signature-abc"
    });
    let messages = vec![
        user("old request 0"),
        assistant("old answer 0"),
        user("recent request 1"),
        Message {
            role: Role::Assistant,
            parts: vec![
                Part::Text("reading".to_owned()),
                Part::ToolCall(ToolCall {
                    id: "call-1".to_owned(),
                    name: "read_file".to_owned(),
                    args: json!({"path": "notes/key.txt"}),
                    provider_state: Some(provider_state.clone()),
                }),
            ],
            interrupted: false,
        },
        tool_result("call-1", "file contents", false),
        assistant("recent answer 1"),
        user("recent request 2"),
        assistant("recent answer 2"),
        user("recent request 3"),
        assistant("recent answer 3"),
    ];
    let request = chat(messages.clone());
    let provider = MockProvider::new([summary_reply(FIXED_SUMMARY)]);
    let compactor = Compactor::new(&provider);

    let result = compactor
        .compact(CompactionRequest::new(&request, &[]))
        .await
        .expect("compaction should succeed");
    assert_eq!(result.messages.len(), 1 + messages.len() - 2);
    assert_eq!(&result.messages[1..], &messages[2..]);
    let retained_call = result.messages[2]
        .parts
        .iter()
        .find_map(|part| match part {
            Part::ToolCall(call) => Some(call),
            _ => None,
        })
        .expect("the retained assistant message keeps its tool call");
    assert_eq!(retained_call.provider_state, Some(provider_state));
}

#[tokio::test]
async fn fewer_than_three_user_turns_make_no_summary_request() {
    let request = chat(vec![user("one"), assistant("answer"), user("two")]);
    let provider = MockProvider::new([]);
    let compactor = Compactor::new(&provider);

    let error = compactor
        .compact(CompactionRequest::new(&request, &[]))
        .await
        .expect_err("all turns are protected");
    assert!(matches!(error, CompactionError::NothingToCompact));
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn running_background_tasks_are_kept_even_if_the_model_omits_them() {
    let summary_without_tasks = FIXED_SUMMARY.replace("- job-1: reindex | 40%", "(none)");
    let request = chat(turns(4));
    let tasks = [BackgroundTask::new("job-1", "reindex", "40%")];
    let provider = MockProvider::new([summary_reply(&summary_without_tasks)]);
    let compactor = Compactor::new(&provider);

    let result = compactor
        .compact(CompactionRequest::new(&request, &tasks))
        .await
        .expect("compaction should succeed");
    assert_eq!(
        result.summary.background_tasks,
        "- id: job-1 | kind: reindex | progress: 40%"
    );
}

#[tokio::test]
async fn an_unfittable_background_task_manifest_is_not_silently_truncated() {
    let request = chat(turns(4));
    let tasks = (0..500)
        .map(|index| {
            BackgroundTask::new(
                format!("job-{index:04}"),
                "index",
                format!("completed {index} of 1000 files"),
            )
        })
        .collect::<Vec<_>>();
    let manifest = tasks
        .iter()
        .map(|task| format!("{} {} {}", task.id, task.kind, task.progress))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(TokenEstimator::new().count_text(&manifest) > 2_000);

    let provider = MockProvider::new([summary_reply(FIXED_SUMMARY)]);
    let compactor = Compactor::new(&provider);
    let error = compactor
        .compact(CompactionRequest::new(&request, &tasks))
        .await
        .expect_err("an oversized mandatory task manifest must fail safely");

    assert!(matches!(error, CompactionError::InvalidSummary(_)));
    assert_eq!(request.messages, turns(4));
}

#[tokio::test]
async fn a_summary_failure_keeps_the_original_history_untouched() {
    let request = chat(turns(4));
    let original = request.messages.clone();
    let provider = MockProvider::new([Reply::Error(ProviderError::ContextOverflow)]);
    let compactor = Compactor::new(&provider);

    let error = compactor
        .compact(CompactionRequest::new(&request, &[]))
        .await
        .expect_err("the summary request fails");
    assert!(matches!(
        error,
        CompactionError::Provider(ProviderError::ContextOverflow)
    ));
    assert_eq!(request.messages, original);
}

#[tokio::test]
async fn a_fixed_sample_keeps_refusals_failures_and_paths() {
    let messages = vec![
        user("Please clean old/ but never delete notes/key.txt"),
        assistant("I will check first."),
        Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall(ToolCall {
                id: "denied".to_owned(),
                name: "run_command".to_owned(),
                args: json!({"argv": ["rm", "-rf", "old"]}),
                provider_state: None,
            })],
            interrupted: false,
        },
        tool_result("denied", "user_denied: the user refused rm -rf old", true),
        Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall(ToolCall {
                id: "failed".to_owned(),
                name: "run_command".to_owned(),
                args: json!({"argv": ["cargo", "test"]}),
                provider_state: None,
            })],
            interrupted: false,
        },
        tool_result("failed", "exit code 1: test failed in src/main.rs", true),
        user("continue with notes/key.txt"),
        assistant("working"),
        user("status?"),
        assistant("still working"),
        user("one more turn"),
        assistant("ready"),
    ];
    let request = chat(messages);
    let provider = MockProvider::new([summary_reply(FIXED_SUMMARY)]);
    let compactor = Compactor::new(&provider);

    let result = compactor
        .compact(CompactionRequest::new(&request, &[]))
        .await
        .expect("compaction should succeed");
    assert!(result.summary.key_decisions.contains("rm -rf old"));
    assert!(result.summary.changed_files.contains("notes/key.txt"));
    assert!(result.summary.remaining_work.contains("failed command"));

    let summary_request = &provider.requests()[0];
    let transcript = serde_json::to_string(&summary_request.messages).expect("serializes");
    assert!(transcript.contains("user_denied"));
    assert!(transcript.contains("exit code 1"));
    assert!(transcript.contains("notes/key.txt"));
}

#[tokio::test]
async fn a_fresh_window_does_not_immediately_retrigger_compaction() {
    let request = chat(turns(4));
    let provider = MockProvider::new([summary_reply(FIXED_SUMMARY)]);
    let compactor = Compactor::new(&provider);
    let result = compactor
        .compact(CompactionRequest::new(&request, &[]))
        .await
        .expect("compaction should succeed");

    let thresholds = ContextThresholds::from_capabilities(&capabilities(128_000, 4_000));
    assert!(result.after_tokens <= thresholds.compact_at);
    assert!(!matches!(
        thresholds.state_at(result.after_tokens),
        BudgetState::Compact | BudgetState::Blocked
    ));
    let mut guard = CompactionGuard::default();
    assert_eq!(
        guard.observe(result.after_tokens, &thresholds),
        CompactionStatus::Complete
    );

    let estimator = TokenEstimator::new();
    let after = estimator.estimate(&continuation(&request, result.messages.clone()));
    assert_eq!(result.window.prefill_input_tokens, after.input());
}

#[tokio::test]
async fn compaction_then_continuation_uses_the_same_history() {
    let request = chat(turns(4));
    let provider = MockProvider::new([summary_reply(FIXED_SUMMARY), summary_reply("continued")]);
    let compactor = Compactor::new(&provider);
    let result = compactor
        .compact(CompactionRequest::new(&request, &[]))
        .await
        .expect("compaction should succeed");
    let next_request = continuation(&request, result.messages.clone());
    assert_eq!(collect_text(&provider, next_request).await, "continued");
    let requests = provider.requests();
    assert_eq!(requests[1].messages, result.messages);
    assert_eq!(requests[1].tools, request.tools);
}
