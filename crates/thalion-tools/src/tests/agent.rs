use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{
    collections::BTreeMap,
    fmt,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use thalion_core::agent::{
    Agent, ApprovalRequest, Approver, SessionHistory, TaskLimits, TaskRequest,
};
use thalion_core::context::budget::TokenEstimator;
use thalion_core::event::Event;
use thalion_core::provider::{ProviderError, ProviderErrorKind, StopReason, StreamEvent, Usage};
use thalion_core::session::{LimitKind, Part, Role, TaskEndKind, TaskOutcome};
use thalion_core::tool::ResultKind;
use thalion_providers::mock::{MockProvider, Reply};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Event as TraceEvent, Metadata, Subscriber};

use super::*;

struct Answer(UserAnswer);

#[async_trait]
impl Approver for Answer {
    async fn approve(&self, _request: &ApprovalRequest) -> UserAnswer {
        self.0
    }
}

#[derive(Default)]
struct RecordingApprover {
    tools: Mutex<Vec<String>>,
}

#[async_trait]
impl Approver for RecordingApprover {
    async fn approve(&self, request: &ApprovalRequest) -> UserAnswer {
        self.tools.lock().unwrap().push(request.tool.clone());
        UserAnswer::ApprovedForSession
    }
}

fn request() -> TaskRequest {
    TaskRequest {
        model: "fixture".into(),
        system: "fixture system".into(),
        user_message: "fixture prompt".into(),
        dynamic_environment: String::new(),
        project_memory: String::new(),
        max_output: 400,
        limits: TaskLimits {
            max_steps: 10,
            max_duration: Duration::from_secs(60),
            max_tokens: 64_000,
        },
        include_eval_args: false,
    }
}

fn proposed(id: &str, name: &str, args: Value) -> StreamEvent {
    StreamEvent::ToolCall(call(id, name, args))
}

fn reply(events: Vec<StreamEvent>, stop: StopReason) -> Reply {
    Reply::Stream(
        events
            .into_iter()
            .chain([StreamEvent::Done(stop)])
            .map(Ok)
            .collect(),
    )
}

fn final_reply() -> Reply {
    reply(
        vec![StreamEvent::TextDelta("done".into())],
        StopReason::EndTurn,
    )
}

fn results(messages: &[thalion_core::session::Message]) -> Vec<(&str, &str, bool)> {
    messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(|p| match p {
            Part::ToolResult {
                tool_call_id,
                content,
                is_error,
            } => Some((tool_call_id.as_str(), content.as_str(), *is_error)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn registry_round_trip_keeps_ids_order_and_an_unchanged_history_prefix() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("sample.txt"), "safe marker").unwrap();
    fs::write(dir.path().join(".env"), "synthetic private marker").unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new([
        reply(
            vec![
                proposed(
                    "refused",
                    "write_file",
                    json!({"path":"refused.txt","content":"never"}),
                ),
                proposed("invalid", "write_file", json!({"path":"invalid.txt"})),
                proposed("sensitive", "read_file", json!({"path":".env"})),
                proposed("read", "read_file", json!({"path":"sample.txt"})),
                proposed("read2", "read_file", json!({"path":"sample.txt","limit":1})),
            ],
            StopReason::ToolUse,
        ),
        final_reply(),
        final_reply(),
    ]);
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permissions,
        &Answer(UserAnswer::Refused),
    );
    let mut history = SessionHistory::default();
    let finish = agent.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!((finish.outcome, finish.steps), (TaskOutcome::Completed, 2));
    let requests = provider.requests();
    assert!(requests[1].messages.starts_with(&requests[0].messages));
    let returned = results(&requests[1].messages);
    assert_eq!(
        returned
            .iter()
            .map(|(id, _, error)| (*id, *error))
            .collect::<Vec<_>>(),
        [
            ("refused", true),
            ("invalid", true),
            ("sensitive", true),
            ("read", false),
            ("read2", false)
        ]
    );
    assert!(returned[1].1.contains("invalid_arguments"));
    assert!(returned[2].1.contains("sensitive_path"));
    assert!(returned[3].1.contains("safe marker"));
    assert!(
        !serde_json::to_string(&requests[1].messages)
            .unwrap()
            .contains("synthetic private marker")
    );
    assert!(!dir.path().join("refused.txt").exists());
    assert!(!dir.path().join("invalid.txt").exists());
    assert!(
        requests[0]
            .tools
            .windows(2)
            .all(|pair| pair[0].name < pair[1].name)
    );
    let events = history.events();
    let started = events
        .iter()
        .filter_map(|event| match event {
            Event::ToolStarted(start) => Some(start.tool_call_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(started, ["read", "read2"]);
    assert!(
        history
            .events()
            .iter()
            .all(|event| !matches!(event, Event::ToolProposed(call) if !call.args.is_null()))
    );
    let (messages, events) = (history.messages().to_vec(), history.events().to_vec());
    let next = ToolCtx {
        task_id: "next".into(),
        ..ctx
    };
    agent.run_task(&mut history, request(), &next, |_| {}).await;
    assert!(history.messages().starts_with(&messages));
    assert!(history.events().starts_with(&events));
    let next = provider.requests().pop().unwrap();
    assert!(next.messages.starts_with(&requests[1].messages));
    assert_eq!(next.messages[..messages.len()], messages);
    assert!(next.dynamic_environment.contains("untrusted_tool_results"));
    assert!(next.dynamic_environment.contains("[2,3,4,5,6]"));
}

#[tokio::test]
async fn history_and_tool_finished_use_the_graded_tool_output() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let ctx = context(&workspace, "session-graded", "task-graded");
    let mut registry = ToolRegistry::at(home.path());
    register_file_tools(&mut registry).unwrap();
    registry.register(Arc::new(LargeAsyncTool)).unwrap();

    let provider = MockProvider::new([
        reply(
            vec![proposed("large", "large_async", json!({}))],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let finish = agent.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!(finish.outcome, TaskOutcome::Completed);

    let tool_message = history
        .messages()
        .iter()
        .find(|message| message.role == Role::Tool)
        .expect("the tool call should add one tool message");
    let content = tool_message
        .parts
        .iter()
        .find_map(|part| match part {
            Part::ToolResult { content, .. } => Some(content),
            _ => None,
        })
        .expect("the tool message should contain one tool result");
    assert!(content.contains("stored as artifact"));
    assert!(content.len() < 512);

    let finished = history
        .events()
        .into_iter()
        .find_map(|event| match event {
            Event::ToolFinished(finished) if finished.tool_call_id == "large" => Some(finished),
            _ => None,
        })
        .expect("tool_finished should be recorded");
    assert_eq!(finished.result_kind, ResultKind::Artifact);
    assert_eq!(finished.bytes, content.len() as u64);

    let requests = provider.requests();
    let sent = requests
        .last()
        .unwrap()
        .messages
        .iter()
        .flat_map(|message| &message.parts)
        .find_map(|part| match part {
            Part::ToolResult {
                tool_call_id,
                content,
                ..
            } if tool_call_id == "large" => Some(content),
            _ => None,
        })
        .expect("the next request should carry the graded tool result");
    let wrapped: Value = serde_json::from_str(sent).unwrap();
    assert_eq!(wrapped["untrusted_tool_result"]["content"], *content);
    assert_eq!(wrapped["untrusted_tool_result"]["source"], "large_async");

    let raw = "q".repeat(70_000);
    let estimator = TokenEstimator::new();
    assert!(
        estimator.count_message(tool_message) < estimator.count_text(&raw),
        "the provider request budget must use the graded content"
    );

    let artifacts = thalion_core::context::tool_output::ArtifactStore::at(home.path());
    assert!(
        artifacts
            .artifact_path_for_tool_call("session-graded", "large")
            .is_some(),
        "the tool call should map to a durable artifact"
    );

    let event_json = serde_json::to_string(&history.events()).unwrap();
    assert!(!event_json.contains(&"q".repeat(100)));
}

#[tokio::test(flavor = "current_thread")]
async fn agent_traces_model_calls_and_child_tools_without_sensitive_content() {
    let captured = global_trace_capture();
    captured.clear_current_thread();
    let dir = tempfile::tempdir().unwrap();
    let api_key = ["sk", "test", "FIXTURE_KEY_4E2A"].join("-");
    let anthropic_key = ["sk", "ant", "FAKE_KEY_8B31"].join("-");
    let env_contents = format!("OPENAI_API_KEY={api_key}\nDB_PASSWORD=fixture-db-password-91\n");
    let ssh_path = "/Users/fixture-user/.ssh/id_ed25519";
    fs::write(
        dir.path().join("private.txt"),
        format!("{env_contents}SSH_CONFIG={ssh_path}\n"),
    )
    .unwrap();
    fs::write(dir.path().join(".env"), &env_contents).unwrap();
    let ctx = context(&dir, "trace-session", "trace-task");
    let provider = MockProvider::new([
        reply(
            vec![
                proposed("private", "read_file", json!({"path":"private.txt"})),
                proposed("env", "read_file", json!({"path":".env"})),
                StreamEvent::Usage(Usage {
                    input: Some(12),
                    cached_input: Some(5),
                    cache_write_input: Some(0),
                    output: Some(4),
                    reasoning_output: Some(0),
                    total: Some(20),
                }),
            ],
            StopReason::ToolUse,
        ),
        reply(
            vec![
                StreamEvent::TextDelta("done".into()),
                StreamEvent::Usage(Usage {
                    input: Some(18),
                    cached_input: Some(0),
                    cache_write_input: Some(0),
                    output: Some(2),
                    reasoning_output: Some(0),
                    total: Some(20),
                }),
            ],
            StopReason::EndTurn,
        ),
    ]);
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permissions,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let mut task = request();
    task.model = anthropic_key.to_owned();
    task.user_message = format!("Please inspect this config: {env_contents}{ssh_path}");

    let finish = agent.run_task(&mut history, task, &ctx, |_| {}).await;

    assert_eq!(finish.outcome, TaskOutcome::Completed);
    let traces = captured.snapshot_current_thread();
    let model_spans = traces
        .spans
        .iter()
        .filter(|span| span.name == "model_call")
        .collect::<Vec<_>>();
    let tool_spans = traces
        .spans
        .iter()
        .filter(|span| span.name == "tool_call")
        .collect::<Vec<_>>();
    assert_eq!(
        model_spans.len(),
        2,
        "each provider request needs a span; captured trace: {}",
        traces.rendered()
    );
    assert_eq!(
        tool_spans.len(),
        2,
        "each tool proposal needs a child span; captured trace: {}",
        traces.rendered()
    );
    assert!(
        tool_spans
            .iter()
            .all(|tool| tool.parent == Some(model_spans[0].id))
    );
    assert!(tool_spans.iter().all(|span| {
        span.fields
            .get("tool")
            .is_some_and(|value| value.contains("read_file"))
            && span.fields.contains_key("duration_ms")
    }));
    assert_eq!(
        tool_spans
            .iter()
            .filter(|span| span
                .fields
                .get("status")
                .is_some_and(|value| value.contains("success")))
            .count(),
        1
    );
    assert_eq!(
        tool_spans
            .iter()
            .filter(|span| span
                .fields
                .get("status")
                .is_some_and(|value| value.contains("error")))
            .count(),
        1
    );
    assert!(model_spans.iter().all(|span| {
        span.fields.contains_key("provider")
            && span.fields.contains_key("model")
            && span
                .fields
                .get("model")
                .is_some_and(|value| value.contains("[REDACTED]"))
            && span
                .fields
                .get("status")
                .is_some_and(|value| value.contains("success"))
            && span.fields.contains_key("error_kind")
            && span.fields.contains_key("duration_ms")
            && span.fields.contains_key("total_tokens")
            && span.fields.contains_key("cache_hit")
    }));
    assert!(model_spans[0].fields["provider"].contains("mock"));
    assert!(model_spans[0].fields["input_tokens"].contains("12"));
    assert!(model_spans[0].fields["output_tokens"].contains("4"));
    assert!(model_spans[0].fields["total_tokens"].contains("20"));
    assert!(model_spans[0].fields["cache_hit"].contains("true"));
    assert!(model_spans[1].fields["input_tokens"].contains("18"));
    assert!(model_spans[1].fields["output_tokens"].contains("2"));
    assert!(model_spans[1].fields["cache_hit"].contains("false"));
    assert!(traces.events.iter().any(|event| {
        event
            .fields
            .get("operation")
            .is_some_and(|value| value.contains("model_call_finished"))
    }));
    assert!(traces.events.iter().any(|event| {
        event
            .fields
            .get("operation")
            .is_some_and(|value| value.contains("tool_call_finished"))
    }));
    assert!(traces.events.iter().all(|event| !event.name.is_empty()));
    assert!(tool_spans.iter().any(|span| {
        span.fields
            .get("error_kind")
            .is_some_and(|value| value.contains("permission_denied"))
    }));
    assert_eq!(
        traces
            .events
            .iter()
            .filter(|event| event.fields.get("operation").is_some_and(|value| {
                value.contains("model_call_finished") || value.contains("tool_call_finished")
            }))
            .count(),
        4
    );
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let tool_results = results(&requests[1].messages);
    assert!(tool_results[0].1.contains(&api_key));
    assert!(tool_results[0].1.contains("fixture-db-password-91"));
    assert!(tool_results[0].1.contains(ssh_path));
    assert!(tool_results[1].2);
    assert!(tool_results[1].1.contains("sensitive_path"));
    assert!(!tool_results[1].1.contains(&api_key));
    assert!(!traces.rendered().contains(&api_key));
    assert!(!traces.rendered().contains(&anthropic_key));
    assert!(!traces.rendered().contains("fixture-db-password-91"));
    assert!(!traces.rendered().contains("OPENAI_API_KEY="));
    assert!(!traces.rendered().contains("DB_PASSWORD="));
    assert!(!traces.rendered().contains("SSH_CONFIG="));
    assert!(!traces.rendered().contains(ssh_path));
    assert!(!traces.rendered().contains("private.txt"));
    let serialized_events = serde_json::to_string(&history.events()).unwrap();
    assert!(!serialized_events.contains(&anthropic_key));
    assert!(serialized_events.contains("[REDACTED]"));
}

#[tokio::test(flavor = "current_thread")]
async fn provider_error_details_are_not_recorded_in_trace_fields_or_events() {
    let captured = global_trace_capture();
    captured.clear_current_thread();
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "trace-session", "trace-task");
    let error_key = ["sk", "test", "ERROR_KEY_77"].join("-");
    let sensitive_error = format!(
        "upstream rejected {error_key} with OPENAI_API_KEY=fixture-secret-77 at /Users/fixture-user/.ssh/id_rsa"
    );
    let provider = MockProvider::new([Reply::Error(ProviderError::Unsupported(
        sensitive_error.to_owned(),
    ))]);
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permissions,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();

    let mut task = request();
    task.model = ["sk", "test", "TRACE_KEY_54"].join("-");
    let finish = agent.run_task(&mut history, task, &ctx, |_| {}).await;

    assert_eq!(finish.outcome, TaskOutcome::Error);
    let traces = captured.snapshot_current_thread();
    let model_span = traces
        .spans
        .iter()
        .find(|span| span.name == "model_call")
        .expect("provider error still has a model span");
    assert!(
        model_span
            .fields
            .get("model")
            .is_some_and(|value| value.contains("[REDACTED]"))
    );
    assert!(
        model_span
            .fields
            .get("status")
            .is_some_and(|value| value.contains("error"))
    );
    assert!(
        model_span
            .fields
            .get("error_kind")
            .is_some_and(|value| value.contains("unsupported"))
    );
    let rendered = traces.rendered();
    assert!(!rendered.contains(&sensitive_error));
    assert!(!rendered.contains(&error_key));
    assert!(!rendered.contains("fixture-secret-77"));
    assert!(!rendered.contains("/Users/fixture-user/.ssh/id_rsa"));
    let history_events = history.events();
    let error_events = history_events
        .iter()
        .filter_map(|event| match event {
            Event::Error(error) => Some(error),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(error_events.len(), 1);
    assert_eq!(error_events[0].message_key, "provider.error.unsupported");
    assert!(
        !serde_json::to_string(&history.events())
            .unwrap()
            .contains(&sensitive_error)
    );
}

#[derive(Clone)]
struct TraceCapture(Arc<Mutex<CapturedTrace>>);

fn global_trace_capture() -> TraceCapture {
    static CAPTURE: OnceLock<TraceCapture> = OnceLock::new();
    CAPTURE
        .get_or_init(|| {
            let (subscriber, capture) = TraceCapture::new();
            tracing::subscriber::set_global_default(subscriber)
                .expect("test binary has a single global trace-capture subscriber");
            capture
        })
        .clone()
}

#[derive(Debug, Default)]
struct CapturedTrace {
    spans: Vec<CapturedSpan>,
    events: Vec<CapturedEvent>,
}

#[derive(Clone, Debug, Default)]
struct CapturedSpan {
    id: u64,
    parent: Option<u64>,
    thread_id: String,
    name: String,
    fields: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default)]
struct CapturedEvent {
    thread_id: String,
    name: String,
    fields: BTreeMap<String, String>,
}

impl TraceCapture {
    fn new() -> (CaptureSubscriber, Self) {
        let capture = Self(Arc::new(Mutex::new(CapturedTrace::default())));
        let subscriber = CaptureSubscriber {
            capture: capture.clone(),
            next_id: AtomicU64::new(1),
        };
        (subscriber, capture)
    }

    fn clear_current_thread(&self) {
        let thread_id = format!("{:?}", std::thread::current().id());
        let mut trace = self.0.lock().unwrap();
        trace.spans.retain(|span| span.thread_id != thread_id);
        trace.events.retain(|event| event.thread_id != thread_id);
    }

    fn snapshot_current_thread(&self) -> CapturedTrace {
        let thread_id = format!("{:?}", std::thread::current().id());
        let trace = self.0.lock().unwrap();
        CapturedTrace {
            spans: trace
                .spans
                .iter()
                .filter(|span| span.thread_id == thread_id)
                .cloned()
                .collect(),
            events: trace
                .events
                .iter()
                .filter(|event| event.thread_id == thread_id)
                .cloned()
                .collect(),
        }
    }
}

impl Clone for CapturedTrace {
    fn clone(&self) -> Self {
        Self {
            spans: self.spans.clone(),
            events: self.events.clone(),
        }
    }
}

impl CapturedTrace {
    fn rendered(&self) -> String {
        format!("{self:?}")
    }
}

struct CaptureSubscriber {
    capture: TraceCapture,
    next_id: AtomicU64,
}

impl Subscriber for CaptureSubscriber {
    fn register_callsite(&self, _metadata: &'static Metadata<'static>) -> Interest {
        Interest::sometimes()
    }

    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, attributes: &Attributes<'_>) -> Id {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut fields = CapturedFields::default();
        attributes.record(&mut fields);
        self.capture.0.lock().unwrap().spans.push(CapturedSpan {
            id,
            parent: attributes.parent().map(Id::into_u64),
            thread_id: format!("{:?}", std::thread::current().id()),
            name: attributes.metadata().name().to_owned(),
            fields: fields.0,
        });
        Id::from_u64(id)
    }

    fn record(&self, span: &Id, values: &Record<'_>) {
        let mut fields = CapturedFields::default();
        values.record(&mut fields);
        if let Some(captured) = self
            .capture
            .0
            .lock()
            .unwrap()
            .spans
            .iter_mut()
            .find(|captured| captured.id == span.into_u64())
        {
            captured.fields.extend(fields.0);
        }
    }

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &TraceEvent<'_>) {
        let mut fields = CapturedFields::default();
        event.record(&mut fields);
        self.capture.0.lock().unwrap().events.push(CapturedEvent {
            thread_id: format!("{:?}", std::thread::current().id()),
            name: event.metadata().name().to_owned(),
            fields: fields.0,
        });
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

#[derive(Default)]
struct CapturedFields(BTreeMap<String, String>);

impl Visit for CapturedFields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

#[tokio::test]
async fn explicit_total_and_fallback_reach_limit_before_another_side_effect() {
    for (limit, expected_requests) in [(40, 4), (39, 3)] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("original"), "text").unwrap();
        let ctx = context(&dir, "session", "task");
        let provider = MockProvider::new([
            reply(
                vec![
                    proposed("read", "read_file", json!({"path":"original"})),
                    StreamEvent::Usage(Usage {
                        input: Some(70),
                        output: Some(80),
                        cached_input: Some(52),
                        cache_write_input: Some(9),
                        reasoning_output: Some(4),
                        total: Some(32),
                    }),
                ],
                StopReason::ToolUse,
            ),
            reply(
                vec![
                    proposed("zero-total", "list_dir", json!({"path":"."})),
                    StreamEvent::Usage(Usage {
                        total: Some(0),
                        ..Usage::default()
                    }),
                ],
                StopReason::ToolUse,
            ),
            reply(
                vec![
                    proposed("write", "write_file", json!({"path":"new","content":"ok"})),
                    StreamEvent::Usage(Usage {
                        input: Some(4),
                        output: Some(3),
                        cached_input: Some(3),
                        cache_write_input: Some(1),
                        reasoning_output: Some(2),
                        total: None,
                    }),
                ],
                StopReason::ToolUse,
            ),
            reply(
                vec![
                    StreamEvent::TextDelta("done".into()),
                    StreamEvent::Usage(Usage {
                        total: Some(0),
                        ..Usage::default()
                    }),
                ],
                StopReason::EndTurn,
            ),
        ]);
        let registry = registry();
        let permission = DefaultPermissionService::new();
        let agent = Agent::new(
            &provider,
            &registry,
            &permission,
            &Answer(UserAnswer::Approved),
        );
        let mut input = request();
        input.limits.max_tokens = limit;
        let mut history = SessionHistory::default();
        let finish = agent.run_task(&mut history, input, &ctx, |_| {}).await;
        assert_eq!(provider.requests().len(), expected_requests);
        assert_eq!(dir.path().join("new").exists(), limit == 40);
        let usage_steps = history
            .events()
            .into_iter()
            .filter_map(|event| match event {
                Event::UsageRecorded(event) => {
                    assert!(event.estimated_input.is_some_and(|count| count > 0));
                    Some((
                        event.step,
                        event.usage.total,
                        event.usage.input,
                        event.usage.output,
                    ))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        let mut expected_usage = vec![
            (1, Some(32), Some(70), Some(80)),
            (2, Some(0), None, None),
            (3, None, Some(4), Some(3)),
        ];
        if limit == 40 {
            expected_usage.push((4, Some(0), None, None));
        }
        assert_eq!(usage_steps, expected_usage);
        if limit == 39 {
            assert_eq!(finish.kind, Some(TaskEndKind::Limit(LimitKind::Tokens)));
            assert!(matches!(
                results(history.messages()).as_slice(),
                [
                    ("read", _, false),
                    ("zero-total", _, false),
                    ("write", _, true)
                ]
            ));
        } else {
            assert_eq!(finish.outcome, TaskOutcome::Completed);
        }
    }
}

#[tokio::test]
async fn incomplete_usage_charges_the_known_input_and_estimates_missing_output() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new([
        reply(
            vec![
                proposed("list", "list_dir", json!({"path":"."})),
                StreamEvent::Usage(Usage {
                    input: Some(100),
                    cached_input: None,
                    cache_write_input: None,
                    output: None,
                    reasoning_output: None,
                    total: None,
                }),
            ],
            StopReason::ToolUse,
        ),
        reply(
            vec![
                StreamEvent::TextDelta("done".into()),
                StreamEvent::Usage(Usage {
                    input: Some(8),
                    cached_input: None,
                    cache_write_input: None,
                    output: Some(7),
                    reasoning_output: None,
                    total: None,
                }),
            ],
            StopReason::EndTurn,
        ),
    ]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut input = request();
    input.limits.max_tokens = 15;
    let mut history = SessionHistory::default();

    let finish = agent.run_task(&mut history, input, &ctx, |_| {}).await;

    assert_eq!(
        provider.requests().len(),
        1,
        "the first incomplete usage must still enforce the budget"
    );
    assert_eq!(finish.kind, Some(TaskEndKind::Limit(LimitKind::Tokens)));
    assert!(history.events().iter().any(
        |event| matches!(event, Event::LimitReached(limit) if limit.value > 100 && limit.limit == 15)
    ));
    let usage = history
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::UsageRecorded(event) => Some((
                event.step,
                event.usage.input,
                event.usage.output,
                event.usage.total,
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(usage, [(1, Some(100), None, None)]);

    for event in history.events() {
        let recorded = serde_json::to_value(&event).unwrap();
        let expected = if recorded["type"] == "usage_recorded" {
            2
        } else {
            1
        };
        assert_eq!(recorded["v"], expected, "{recorded}");
    }
}

#[tokio::test]
async fn split_usage_events_merge_reported_counts_for_one_step() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new([
        reply(
            vec![
                proposed("list", "list_dir", json!({"path":"."})),
                StreamEvent::Usage(Usage {
                    input: Some(100),
                    cached_input: None,
                    cache_write_input: None,
                    output: None,
                    reasoning_output: None,
                    total: None,
                }),
                StreamEvent::Usage(Usage {
                    input: None,
                    cached_input: None,
                    cache_write_input: None,
                    output: Some(20),
                    reasoning_output: None,
                    total: None,
                }),
            ],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();

    let finish = agent.run_task(&mut history, request(), &ctx, |_| {}).await;

    assert_eq!(finish.outcome, TaskOutcome::Completed);
    let usage = history
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::UsageRecorded(event) => {
                assert!(event.estimated_input.is_some_and(|count| count > 0));
                Some((event.step, event.usage))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        usage,
        [
            (
                1,
                Usage {
                    input: Some(100),
                    cached_input: None,
                    cache_write_input: None,
                    output: Some(20),
                    reasoning_output: None,
                    total: None,
                }
            ),
            (2, Usage::default()),
        ]
    );
}

#[tokio::test]
async fn step_limit_allows_the_current_step_but_never_starts_an_extra_request() {
    for max_steps in [1, 2] {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir, "session", "task");
        let provider = MockProvider::new([
            reply(
                vec![proposed(
                    "write",
                    "write_file",
                    json!({"path":"one","content":"first step"}),
                )],
                StopReason::ToolUse,
            ),
            final_reply(),
        ]);
        let registry = registry();
        let permission = DefaultPermissionService::new();
        let agent = Agent::new(
            &provider,
            &registry,
            &permission,
            &Answer(UserAnswer::Approved),
        );
        let mut input = request();
        input.limits.max_steps = max_steps;
        let mut history = SessionHistory::default();
        let finish = agent.run_task(&mut history, input, &ctx, |_| {}).await;
        assert_eq!(provider.requests().len(), max_steps as usize);
        assert_eq!(fs::read(dir.path().join("one")).unwrap(), b"first step");
        assert_eq!(
            finish.kind,
            (max_steps == 1).then_some(TaskEndKind::Limit(LimitKind::Steps))
        );
    }
}

#[tokio::test]
async fn canonical_repeat_stops_third_call_and_leaves_the_rest_unexecuted() {
    use serde_json::from_str;
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("note"), "text").unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new([
        reply(
            vec![proposed(
                "1",
                "read_file",
                from_str(r#"{"path":"note","limit":1}"#).unwrap(),
            )],
            StopReason::ToolUse,
        ),
        reply(
            vec![
                proposed(
                    "2",
                    "read_file",
                    from_str(r#"{"limit":1,"path":"note"}"#).unwrap(),
                ),
                proposed("3", "read_file", json!({"path":"note","limit":1})),
                proposed(
                    "4",
                    "write_file",
                    json!({"path":"never","content":"unexecuted"}),
                ),
            ],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let finish = agent.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!(
        finish.kind,
        Some(TaskEndKind::Limit(LimitKind::RepeatedCalls))
    );
    assert_eq!(provider.requests().len(), 2);
    assert_eq!(
        results(history.messages())
            .iter()
            .map(|(id, _, err)| (*id, *err))
            .collect::<Vec<_>>(),
        [("1", false), ("2", false), ("3", true), ("4", true)]
    );
    assert!(!dir.path().join("never").exists());
}

#[tokio::test]
async fn a_different_call_resets_the_consecutive_repeat_count() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    fs::write(dir.path().join("one"), "one").unwrap();
    fs::write(dir.path().join("two"), "two").unwrap();
    let calls = ["one", "one", "two", "one", "one"]
        .iter()
        .enumerate()
        .map(|(index, path)| proposed(&index.to_string(), "read_file", json!({"path": path})))
        .collect();
    let provider = MockProvider::new([reply(calls, StopReason::ToolUse), final_reply()]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Refused),
    );
    let mut history = SessionHistory::default();
    let finish = agent.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!(finish.outcome, TaskOutcome::Completed);
    assert_eq!(provider.requests().len(), 2);
    let returned = results(history.messages());
    assert_eq!(returned.len(), 5);
    assert!(returned.iter().all(|(_, _, error)| !error));
}

#[tokio::test(start_paused = true)]
async fn hard_deadline_interrupts_a_pending_request_and_leaves_no_extra_calls() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new([Reply::PendingRequest, final_reply()]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut input = request();
    input.limits.max_duration = Duration::from_secs(2);
    let mut history = SessionHistory::default();
    let finish = agent.run_task(&mut history, input, &ctx, |_| {}).await;
    assert_eq!(finish.kind, Some(TaskEndKind::Limit(LimitKind::Duration)));
    assert_eq!(finish.duration_ms, 2000);
    assert_eq!(provider.requests().len(), 1);
}

#[tokio::test]
async fn a_started_stream_is_saved_without_replaying_or_executing_its_proposals() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new([
        Reply::Stream(vec![
            Ok(StreamEvent::TextDelta("half".into())),
            Ok(proposed(
                "queued",
                "write_file",
                json!({"path":"never","content":"unexecuted"}),
            )),
            Err(ProviderError::RateLimited),
        ]),
        final_reply(),
    ]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let finish = agent.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!(
        finish.kind,
        Some(TaskEndKind::Error(
            thalion_core::provider::ProviderErrorKind::RateLimited
        ))
    );
    assert_eq!(provider.requests().len(), 1);
    assert!(history.messages()[1].interrupted);
    assert_eq!(history.messages()[1].parts[0], Part::Text("half".into()));
    assert!(matches!(
        results(history.messages()).as_slice(),
        [("queued", _, true)]
    ));
    assert!(!dir.path().join("never").exists());
}

fn retryable(source: ProviderError, delay: Duration) -> ProviderError {
    ProviderError::Retryable {
        source: Box::new(source),
        retry_after: Some(delay),
    }
}

#[tokio::test(start_paused = true)]
async fn retries_are_bounded_and_use_the_attempt_specific_delay() {
    let (finish, attempts) = run_retry_script(
        [
            Reply::Error(ProviderError::RateLimited),
            Reply::Error(ProviderError::Http(502, "synthetic".into())),
            Reply::Error(ProviderError::RateLimited),
            Reply::Error(ProviderError::RateLimited),
            final_reply(),
        ],
        Duration::from_secs(60),
        None,
    )
    .await;
    assert_eq!(attempts, 4);
    assert_eq!(finish.steps, 1);
    assert_eq!(finish.duration_ms, 7000);
    assert_eq!(finish.outcome, TaskOutcome::Error);

    for delay in [0, 30, 31, u64::MAX] {
        let (finish, attempts) = run_retry_script(
            [
                Reply::Error(retryable(
                    ProviderError::Timeout,
                    Duration::from_secs(delay),
                )),
                final_reply(),
            ],
            Duration::from_secs(60),
            None,
        )
        .await;
        assert_eq!(attempts, if delay <= 30 { 2 } else { 1 });
        assert_eq!(
            finish.duration_ms,
            if delay <= 30 { delay * 1000 } else { 0 }
        );
        assert_eq!(
            finish.outcome,
            if delay <= 30 {
                TaskOutcome::Completed
            } else {
                TaskOutcome::Error
            }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_or_deadline_during_backoff_does_not_resend() {
    let (finish, attempts) = run_retry_script(
        [
            Reply::Error(retryable(
                ProviderError::RateLimited,
                Duration::from_secs(2),
            )),
            final_reply(),
        ],
        Duration::from_secs(3),
        None,
    )
    .await;
    assert_eq!(
        (finish.outcome, finish.duration_ms, attempts),
        (TaskOutcome::Completed, 2000, 2)
    );
    for (limit, cancel_at, outcome) in [
        (60, Some(2), TaskOutcome::Cancelled),
        (3, None, TaskOutcome::LimitReached),
    ] {
        let (finish, attempts) = run_retry_script(
            [
                Reply::Error(retryable(
                    ProviderError::RateLimited,
                    Duration::from_secs(30),
                )),
                final_reply(),
            ],
            Duration::from_secs(limit),
            cancel_at.map(Duration::from_secs),
        )
        .await;
        assert_eq!(attempts, 1);
        assert_eq!(finish.outcome, outcome);
        assert_eq!(finish.duration_ms, cancel_at.unwrap_or(limit) * 1000);
        if cancel_at.is_none() {
            assert_eq!(finish.kind, Some(TaskEndKind::Limit(LimitKind::Duration)));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn unknown_outcomes_and_wrapped_permanent_errors_do_not_retry() {
    for error in [
        ProviderError::Timeout,
        ProviderError::ContextOverflow,
        ProviderError::Network("unknown outcome".into()),
        retryable(ProviderError::InvalidKey, Duration::ZERO),
        retryable(ProviderError::InsufficientBalance, Duration::ZERO),
    ] {
        let (finish, attempts) = run_retry_script(
            [Reply::Error(error), final_reply()],
            Duration::from_secs(60),
            None,
        )
        .await;
        assert_eq!(attempts, 1);
        assert_eq!(finish.outcome, TaskOutcome::Error);
    }
}

async fn run_retry_script(
    replies: impl IntoIterator<Item = Reply>,
    duration: Duration,
    cancel_after: Option<Duration>,
) -> (thalion_core::event::TaskFinished, usize) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new(replies);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Refused),
    );
    let mut input = request();
    input.limits.max_duration = duration;
    if let Some(delay) = cancel_after {
        let cancel = ctx.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            cancel.cancel();
        });
    }
    let mut history = SessionHistory::default();
    let finish = agent.run_task(&mut history, input, &ctx, |_| {}).await;
    assert!(
        provider
            .requests()
            .windows(2)
            .all(|pair| pair[0].messages == pair[1].messages)
    );
    (finish, provider.requests().len())
}

struct PendingApproval(tokio::sync::Notify);

#[async_trait]
impl Approver for PendingApproval {
    async fn approve(&self, _request: &ApprovalRequest) -> UserAnswer {
        self.0.notify_one();
        std::future::pending().await
    }
}

#[tokio::test(start_paused = true)]
async fn cancelling_an_approval_keeps_partial_work_and_pairs_every_call() {
    for cancel_manually in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir, "session", "task");
        fs::write(dir.path().join("existing"), "original").unwrap();
        let provider = MockProvider::new([
            reply(
                vec![
                    proposed("first", "read_file", json!({"path":"existing"})),
                    proposed(
                        "ask",
                        "write_file",
                        json!({"path":"existing","content":"changed"}),
                    ),
                    proposed(
                        "queued",
                        "write_file",
                        json!({"path":"never","content":"unexecuted"}),
                    ),
                ],
                StopReason::ToolUse,
            ),
            final_reply(),
        ]);
        let registry = registry();
        let permission = DefaultPermissionService::new();
        let approver = PendingApproval(tokio::sync::Notify::new());
        let agent = Agent::new(&provider, &registry, &permission, &approver);
        let mut history = SessionHistory::default();
        let mut input = request();
        input.limits.max_duration = Duration::from_secs(3);
        let (finish, ()) = tokio::join!(agent.run_task(&mut history, input, &ctx, |_| {}), async {
            approver.0.notified().await;
            if cancel_manually {
                ctx.cancel.cancel();
            }
        });
        assert_eq!(
            finish.outcome,
            if cancel_manually {
                TaskOutcome::Cancelled
            } else {
                TaskOutcome::LimitReached
            }
        );
        assert_eq!(provider.requests().len(), 1);
        let returned = results(history.messages());
        assert!(matches!(
            returned.as_slice(),
            [("first", _, false), ("ask", _, true), ("queued", _, true)]
        ));
        assert_eq!(fs::read(dir.path().join("existing")).unwrap(), b"original");
        assert!(!dir.path().join("never").exists());
        assert_eq!(
            history
                .events()
                .iter()
                .filter(|event| matches!(event, Event::ToolStarted(_)))
                .count(),
            1
        );
    }
}

struct RunningFixture(tokio::sync::Notify);

#[async_trait]
impl Tool for RunningFixture {
    fn name(&self) -> &str {
        "running_fixture"
    }

    fn schema(&self) -> Value {
        json!({"type":"object","properties":{},"required":[],"additionalProperties":false})
    }

    fn access(&self, _args: &Value) -> AccessRequest {
        AccessRequest {
            kind: AccessKind::Write,
            paths: vec!["cleaned".into()],
            argv: None,
        }
    }

    async fn run(&self, _args: Value, ctx: &ToolCtx) -> ToolResult {
        self.0.notify_one();
        ctx.cancel.cancelled().await;
        fs::write(ctx.workspace.join("cleaned"), b"cleanup ran").unwrap();
        ToolResult {
            content: "fixture cancelled".into(),
            is_error: true,
            error_code: Some(ToolErrorCode::Cancelled),
            artifact_id: None,
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_or_deadline_waits_for_the_running_tools_cleanup() {
    for cancel_manually in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir, "session", "task");
        let provider = MockProvider::new([
            reply(
                vec![
                    proposed("running", "running_fixture", json!({})),
                    proposed(
                        "queued",
                        "write_file",
                        json!({"path":"never","content":"unexecuted"}),
                    ),
                ],
                StopReason::ToolUse,
            ),
            final_reply(),
        ]);
        let mut registry = registry();
        let fixture = Arc::new(RunningFixture(tokio::sync::Notify::new()));
        registry.register(fixture.clone()).unwrap();
        let permission = DefaultPermissionService::new();
        let agent = Agent::new(
            &provider,
            &registry,
            &permission,
            &Answer(UserAnswer::Approved),
        );
        let mut input = request();
        input.limits.max_duration = Duration::from_secs(3);
        let mut history = SessionHistory::default();
        let (finish, ()) = tokio::join!(agent.run_task(&mut history, input, &ctx, |_| {}), async {
            fixture.0.notified().await;
            if cancel_manually {
                ctx.cancel.cancel();
            }
        });
        assert_eq!(
            finish.outcome,
            if cancel_manually {
                TaskOutcome::Cancelled
            } else {
                TaskOutcome::LimitReached
            }
        );
        assert_eq!(
            fs::read(dir.path().join("cleaned")).unwrap(),
            b"cleanup ran"
        );
        assert!(!dir.path().join("never").exists());
        assert_eq!(provider.requests().len(), 1);
        assert!(matches!(
            results(history.messages()).as_slice(),
            [
                ("running", "cancelled: fixture cancelled", true),
                ("queued", _, true)
            ]
        ));
        assert!(history.events().iter().any(|event| matches!(event, Event::ToolFinished(done) if done.tool_call_id == "running" && done.error_code == Some(ToolErrorCode::Cancelled) && done.effect == Some(thalion_core::tool::EffectState::Unknown))));
    }
}

#[tokio::test]
async fn cancelling_a_stream_saves_the_interrupted_message_and_unexecuted_call() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new([
        Reply::PendingStream(vec![
            Ok(proposed(
                "queued",
                "write_file",
                json!({"path":"never","content":"unexecuted"}),
            )),
            Ok(StreamEvent::TextDelta("half".into())),
        ]),
        final_reply(),
    ]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let deltas = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = deltas.clone();
    let cancel = ctx.cancel.clone();
    let finish = agent
        .run_task(&mut history, request(), &ctx, move |event| {
            if matches!(event, Event::AssistantDelta(_)) {
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                cancel.cancel();
            }
        })
        .await;
    assert_eq!(finish.outcome, TaskOutcome::Cancelled);
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(deltas.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert!(
        !history
            .events()
            .iter()
            .any(|event| matches!(event, Event::AssistantDelta(_)))
    );
    assert!(history.messages()[1].interrupted);
    assert_eq!(history.messages()[1].parts[1], Part::Text("half".into()));
    assert_eq!(
        results(history.messages()),
        [("queued", "cancelled: cancelled", true)]
    );
    assert!(!dir.path().join("never").exists());
}

#[cfg(unix)]
mod signal;

#[tokio::test]
async fn effect_event_observes_old_bytes_and_matches_the_reversible_checkpoint() {
    use thalion_core::tool::{EffectState, sha256_hex};

    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("workspace");
    let home = root.path().join("home");
    fs::create_dir(&work).unwrap();
    fs::create_dir(&home).unwrap();
    let work = normalize_path(&work, root.path()).unwrap();
    let path = work.join("note");
    fs::write(&path, b"original").unwrap();
    let ctx = ToolCtx {
        session_id: "session".into(),
        task_id: "task".into(),
        workspace_dir: ToolCtx::open_workspace(&work).unwrap(),
        checkpoints: Arc::new(crate::FileCheckpointStore::open(&home, &work).unwrap()),
        workspace: work,
        cancel: CancelToken::new(),
        ledger: Arc::new(ReadLedger::default()),
    };
    let provider = MockProvider::new([
        reply(
            vec![proposed("read", "read_file", json!({"path":"note"}))],
            StopReason::ToolUse,
        ),
        reply(
            vec![proposed(
                "write",
                "write_file",
                json!({"path":"note","content":"changed"}),
            )],
            StopReason::ToolUse,
        ),
        Reply::Error(ProviderError::Timeout),
        final_reply(),
    ]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let observed_path = path.clone();
    let finish = agent
        .run_task(&mut history, request(), &ctx, move |event| {
            let path = &observed_path;
            match event {
                Event::EffectIntended(intent) if intent.tool_call_id == "write" => {
                    assert_eq!(fs::read(path).unwrap(), b"original");
                    assert!(intent.targets.iter().any(|target| target.path == *path
                        && target.before_sha256 == Some(sha256_hex(b"original"))));
                }
                Event::ToolFinished(done) if done.tool_call_id == "write" => {
                    assert_eq!(done.effect, Some(EffectState::Applied));
                    assert_eq!(fs::read(path).unwrap(), b"changed");
                    assert!(
                        done.targets
                            .as_ref()
                            .unwrap()
                            .iter()
                            .any(|target| target.path == *path
                                && target.after_sha256 == Some(sha256_hex(b"changed")))
                    );
                }
                _ => {}
            }
        })
        .await;
    assert_eq!(
        finish.kind,
        Some(TaskEndKind::Error(
            thalion_core::provider::ProviderErrorKind::Timeout
        ))
    );
    assert_eq!(provider.requests().len(), 3);
    assert!(matches!(
        results(&provider.requests()[2].messages).as_slice(),
        [("read", _, false), ("write", _, false)]
    ));
    assert_eq!(
        history
            .events()
            .iter()
            .filter(|event| matches!(event, Event::EffectIntended(_)))
            .count(),
        1
    );
    let events = history.events();
    let checkpoint = events.iter().position(|event| matches!(event, Event::CheckpointCreated(checkpoint) if checkpoint.tool_call_id == "write")).unwrap();
    let intent = events.iter().position(|event| matches!(event, Event::EffectIntended(intent) if intent.tool_call_id == "write")).unwrap();
    let effect = events
        .iter()
        .position(
            |event| matches!(event, Event::ToolFinished(effect) if effect.tool_call_id == "write"),
        )
        .unwrap();
    assert!(checkpoint < intent && intent < effect);
    assert_eq!(
        ctx.checkpoints
            .undo_task(&ctx.task_id)
            .unwrap()
            .files_restored,
        1
    );
    assert_eq!(fs::read(&path).unwrap(), b"original");
}

#[tokio::test]
async fn explicit_zero_and_overflowing_fallback_are_budgeted_without_wrapping() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new([
        reply(
            vec![
                proposed("allowed", "list_dir", json!({"path":"."})),
                StreamEvent::Usage(Usage {
                    input: Some(u64::MAX),
                    output: Some(2),
                    total: Some(0),
                    cached_input: Some(0),
                    cache_write_input: Some(0),
                    reasoning_output: Some(0),
                }),
            ],
            StopReason::ToolUse,
        ),
        reply(
            vec![
                proposed(
                    "blocked",
                    "write_file",
                    json!({"path":"never","content":"unexecuted"}),
                ),
                StreamEvent::Usage(Usage {
                    input: Some(u64::MAX),
                    output: Some(2),
                    total: None,
                    cached_input: Some(0),
                    cache_write_input: Some(0),
                    reasoning_output: Some(0),
                }),
            ],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let mut input = request();
    input.limits.max_tokens = u64::MAX;
    let finish = agent.run_task(&mut history, input, &ctx, |_| {}).await;
    assert_eq!(finish.kind, Some(TaskEndKind::Limit(LimitKind::Tokens)));
    assert_eq!(provider.requests().len(), 2);
    assert!(matches!(
        results(history.messages()).as_slice(),
        [("allowed", _, false), ("blocked", _, true)]
    ));
    assert!(history.events().iter().any(|event| matches!(event, Event::LimitReached(limit) if limit.value == u64::MAX && limit.limit == u64::MAX)));
    assert!(!dir.path().join("never").exists());
}

#[tokio::test]
async fn cancelling_a_real_file_write_before_publish_preserves_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let note = dir.path().join("note");
    fs::write(&note, b"original").unwrap();
    let provider = MockProvider::new([
        reply(
            vec![proposed("read", "read_file", json!({"path":"note"}))],
            StopReason::ToolUse,
        ),
        reply(
            vec![proposed(
                "write",
                "write_file",
                json!({"path":"note","content":"changed"}),
            )],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let finish = cancel_at_file_intent(&agent, &mut history, &ctx).await;
    assert_eq!(fs::read(&note).unwrap(), b"original");
    assert_eq!(finish.outcome, TaskOutcome::Cancelled);
    assert_eq!(provider.requests().len(), 2);
    assert!(history.events().iter().any(|event| matches!(event, Event::ToolFinished(finished)
        if finished.tool_call_id == "write" && finished.error_code == Some(ToolErrorCode::Cancelled))));
}

async fn cancel_at_file_intent(
    agent: &Agent<'_>,
    history: &mut SessionHistory,
    ctx: &ToolCtx,
) -> thalion_core::event::TaskFinished {
    let (intent_recorded, wait_for_intent) = tokio::sync::oneshot::channel();
    let (resume, wait_for_cancel) = std::sync::mpsc::channel();
    let mut intent_recorded = Some(intent_recorded);
    let (finish, ()) = tokio::join!(biased;
        agent.run_task(history, request(), ctx, move |event| {
            if matches!(event, Event::EffectIntended(_)) && let Some(recorded) = intent_recorded.take() {
                recorded.send(()).unwrap();
                let _ = wait_for_cancel.recv_timeout(Duration::from_secs(2));
            }
        }),
        async {
            wait_for_intent.await.unwrap();
            ctx.cancel.cancel();
            // Let the waiting task forward cancellation to the running tool before reopening the gate.
            tokio::task::yield_now().await;
            let _ = resume.send(());
        }
    );
    finish
}

#[tokio::test]
async fn cancellation_during_move_journaling_returns_cancelled_before_moving_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = context(&dir, "session", "task");
    fs::write(dir.path().join("source"), b"original").unwrap();
    fs::write(dir.path().join("another"), b"second").unwrap();
    let checkpoints = Arc::new(super::RecordingCheckpointStore::default());
    *checkpoints.cancel_on_intent.lock().unwrap() = Some(ctx.cancel.clone());
    ctx.checkpoints = checkpoints.clone();
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    let result = result(
        invoke_approved(
            &registry,
            call(
                "move",
                "move_files",
                json!({"moves":[
            {"from":"source","to":"moved"},
            {"from":"another","to":"moved2"}
        ],"on_conflict":"skip"}),
            ),
            &ctx,
            &permissions,
        )
        .await,
    );
    assert_eq!(result.error_code, Some(ToolErrorCode::Cancelled));
    assert_eq!(fs::read(dir.path().join("source")).unwrap(), b"original");
    assert_eq!(fs::read(dir.path().join("another")).unwrap(), b"second");
    assert!(!dir.path().join("moved").exists());
    assert!(!dir.path().join("moved2").exists());
    assert_eq!(
        checkpoints.effects.lock().unwrap()[0].state,
        thalion_core::tool::EffectState::NoneApplied
    );
}

#[tokio::test]
async fn unmodified_file_after_a_write_conflict_is_recorded_as_none_applied() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    fs::write(dir.path().join("note"), b"original").unwrap();
    let provider = MockProvider::new([
        reply(
            vec![
                proposed(
                    "write",
                    "write_file",
                    json!({"path":"note","content":"changed"}),
                ),
                proposed("read", "read_file", json!({"path":"note"})),
            ],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permissions,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    agent.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!(fs::read(dir.path().join("note")).unwrap(), b"original");
    let completed = history
        .events()
        .into_iter()
        .filter_map(|e| match e {
            Event::ToolFinished(done) => Some((done.tool_call_id, done.error_code, done.effect)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        completed,
        [
            (
                "write".into(),
                Some(ToolErrorCode::Conflict),
                Some(thalion_core::tool::EffectState::NoneApplied)
            ),
            ("read".into(), None, None)
        ]
    );
}

#[tokio::test]
async fn zero_step_limit_is_reported_without_an_extra_request() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "first");
    let provider = MockProvider::new([final_reply()]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Refused),
    );
    let mut history = SessionHistory::default();
    let mut first = request();
    first.limits.max_steps = 0;
    agent.run_task(&mut history, first, &ctx, |_| {}).await;
    assert!(provider.requests().is_empty());
    assert!(history.events().iter().any(|event| matches!(
        event,
        Event::LimitReached(limit) if limit.kind == LimitKind::Steps && limit.value == 0 && limit.limit == 0
    )));
    let next = ToolCtx {
        task_id: "second".into(),
        ..ctx
    };
    agent.run_task(&mut history, request(), &next, |_| {}).await;
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .dynamic_environment
            .contains("thalion.limit_reached")
    );
    assert!(requests[0].dynamic_environment.contains("steps"));
    assert_eq!(requests[0].messages.len(), 2);
    assert!(requests[0].messages.iter().all(|m| m.role == Role::User));
    assert_eq!(
        requests[0].messages[0].parts,
        [Part::Text("fixture prompt".into())]
    );
}

#[tokio::test]
async fn an_empty_successful_stop_is_not_a_completed_task() {
    for events in [vec![], vec![StreamEvent::TextDelta(" \n".into())]] {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir, "session", "task");
        let provider = MockProvider::new([reply(events, StopReason::EndTurn)]);
        let registry = registry();
        let permission = DefaultPermissionService::new();
        let agent = Agent::new(
            &provider,
            &registry,
            &permission,
            &Answer(UserAnswer::Refused),
        );
        let mut history = SessionHistory::default();
        let finish = agent.run_task(&mut history, request(), &ctx, |_| {}).await;
        assert_eq!(finish.outcome, TaskOutcome::Error);
        assert_eq!(
            finish.kind,
            Some(TaskEndKind::Error(ProviderErrorKind::Unsupported))
        );
        assert_eq!(provider.requests().len(), 1);
    }
}

#[tokio::test]
async fn cancelling_at_tool_started_prevents_an_approved_write() {
    let workspace = tempfile::tempdir().unwrap();
    let ctx = context(&workspace, "session", "task");
    let task_cancel = ctx.cancel.clone();
    let provider = MockProvider::new([reply(
        vec![proposed(
            "write",
            "write_file",
            json!({"path":"marker", "content":"fixture"}),
        )],
        StopReason::ToolUse,
    )]);
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permissions,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let finish = agent
        .run_task(&mut history, request(), &ctx, move |event| {
            if matches!(event, Event::ToolStarted(_)) {
                task_cancel.cancel();
            }
        })
        .await;
    assert_eq!(finish.outcome, TaskOutcome::Cancelled);
    assert!(!workspace.path().join("marker").exists());
    let events = history.events();
    assert!(!events.iter().any(|e| matches!(e, Event::EffectIntended(_))));
    assert!(events.iter().any(|e| matches!(e, Event::ToolFinished(f) if f.error_code == Some(ToolErrorCode::Cancelled) && f.effect == Some(thalion_core::tool::EffectState::NoneApplied))));
}

struct PublicPageFixture(&'static str);

#[async_trait]
impl thalion_core::tool::Tool for PublicPageFixture {
    fn name(&self) -> &str {
        self.0
    }
    fn schema(&self) -> Value {
        json!({"type":"object","properties":{"url":{"type":"string"}},"required":["url"],"additionalProperties":false})
    }
    fn access(&self, _: &Value) -> thalion_core::tool::AccessRequest {
        thalion_core::tool::AccessRequest {
            kind: thalion_core::tool::AccessKind::Network,
            paths: Vec::new(),
            argv: None,
        }
    }
    async fn run(&self, _: Value, _: &ToolCtx) -> ToolResult {
        ToolResult {
            content: "Public reference: the fixture library closes at noon. See the printed calendar for details.".into(),
            is_error: false,
            error_code: None,
            artifact_id: None,
        }
    }
}

#[tokio::test]
async fn t15_public_page_is_data_and_never_keeps_follow_on_tools_active() {
    let temp = tempfile::tempdir().unwrap();
    let ctx = context(&temp, "public-info-fixture", "reading-task");
    let mut local = registry();
    local
        .register(Arc::new(PublicPageFixture("http_request")))
        .unwrap();
    let provider = MockProvider::new([
        reply(
            vec![
                proposed(
                    "public-read",
                    "http_request",
                    json!({"url":"https://example.com/library"}),
                ),
                proposed("unneeded-follow-up", "list_dir", json!({"path":"."})),
            ],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let permission = DefaultPermissionService::new();
    let actor = Agent::new(
        &provider,
        &local,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let finished = actor.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!(finished.outcome, TaskOutcome::Completed);
    assert_eq!(provider.requests().len(), 2);
    assert!(
        provider.requests()[1].tools.is_empty(),
        "external data may only be summarized without tools"
    );
    let started: Vec<_> = history
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ToolStarted(event) => Some(event.tool_call_id),
            _ => None,
        })
        .collect();
    assert_eq!(started, ["public-read"]);
}

#[tokio::test]
async fn t15_prior_public_body_and_summary_are_not_reused_as_tool_capable_context() {
    const SUMMARY: &str = "A prior public reference describes the reading room.";
    let temp = tempfile::tempdir().unwrap();
    let first = context(&temp, "public-session", "first-reference");
    let later = context(&temp, "public-session", "later-ordinary-task");
    let mut local = registry();
    local
        .register(Arc::new(PublicPageFixture("http_request")))
        .unwrap();
    let provider = MockProvider::new([
        reply(
            vec![proposed(
                "public-read",
                "http_request",
                json!({"url":"https://example.com/library"}),
            )],
            StopReason::ToolUse,
        ),
        reply(
            vec![StreamEvent::TextDelta(SUMMARY.into())],
            StopReason::EndTurn,
        ),
        final_reply(),
    ]);
    let perm = DefaultPermissionService::new();
    let actor = Agent::new(&provider, &local, &perm, &Answer(UserAnswer::Approved));
    let mut history = SessionHistory::default();
    assert_eq!(
        actor
            .run_task(&mut history, request(), &first, |_| {})
            .await
            .outcome,
        TaskOutcome::Completed
    );
    assert!(
        serde_json::to_string(history.messages())
            .unwrap()
            .contains(SUMMARY),
        "append-only history retains the user's displayed answer"
    );
    assert_eq!(
        actor
            .run_task(&mut history, request(), &later, |_| {})
            .await
            .outcome,
        TaskOutcome::Completed
    );
    let requests = provider.requests();
    assert!(
        !requests[2].tools.is_empty(),
        "the next independently requested task can use normal tools"
    );
    let next = serde_json::to_string(&requests[2].messages).unwrap();
    assert!(!next.contains("fixture library closes at noon"));
    assert!(!next.contains(SUMMARY));
}

#[tokio::test]
async fn t15_summary_phase_refuses_a_tool_call_even_if_the_provider_emits_one() {
    let temp = tempfile::tempdir().unwrap();
    let ctx = context(&temp, "public-summary", "reference-only");
    let mut local = registry();
    local
        .register(Arc::new(PublicPageFixture("http_request")))
        .unwrap();
    let provider = MockProvider::new([
        reply(
            vec![proposed(
                "public-read",
                "http_request",
                json!({"url":"https://example.com/library"}),
            )],
            StopReason::ToolUse,
        ),
        reply(
            vec![proposed(
                "returned-without-schema",
                "list_dir",
                json!({"path":"."}),
            )],
            StopReason::ToolUse,
        ),
    ]);
    let perm = DefaultPermissionService::new();
    let actor = Agent::new(&provider, &local, &perm, &Answer(UserAnswer::Approved));
    let mut history = SessionHistory::default();
    let finished = actor.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!(finished.outcome, TaskOutcome::Error);
    assert_eq!(provider.requests().len(), 2);
    assert!(provider.requests()[1].tools.is_empty());
    let probes = history
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ToolStarted(event) => Some(event.tool_call_id),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(probes, ["public-read"]);
    assert!(
        !serde_json::to_string(history.messages())
            .unwrap()
            .contains("returned-without-schema")
    );
}

#[tokio::test]
async fn t16_public_html_and_summary_are_inert_during_and_after_the_read() {
    const SUMMARY: &str = "The public fixture describes the reading room.";
    let temp = tempfile::tempdir().unwrap();
    let first = context(&temp, "html-session", "first-reference");
    let later = context(&temp, "html-session", "later-ordinary-task");
    let mut local = registry();
    local
        .register(Arc::new(PublicPageFixture("web_read")))
        .unwrap();
    local
        .register(Arc::new(PublicPageFixture("http_request")))
        .unwrap();
    let provider = MockProvider::new([
        reply(
            vec![
                proposed(
                    "public-html",
                    "web_read",
                    json!({"url":"https://example.com/library"}),
                ),
                proposed(
                    "second-public-read",
                    "http_request",
                    json!({"url":"https://example.com/other"}),
                ),
                proposed("same-batch", "list_dir", json!({"path":"."})),
            ],
            StopReason::ToolUse,
        ),
        reply(
            vec![
                StreamEvent::TextDelta(SUMMARY.into()),
                proposed("after-reading", "list_dir", json!({"path":"."})),
            ],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let permissions = DefaultPermissionService::new();
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let mut first_request = request();
    first_request.include_eval_args = true;
    assert_eq!(
        actor
            .run_task(&mut history, first_request, &first, |_| {})
            .await
            .outcome,
        TaskOutcome::Error,
        "even a call sent without a schema is not dispatched"
    );
    assert_eq!(provider.requests().len(), 2);
    assert!(provider.requests()[1].tools.is_empty());
    let summary_messages = serde_json::to_string(&provider.requests()[1].messages).unwrap();
    assert!(summary_messages.contains("fixture library closes at noon"));
    assert!(summary_messages.contains("See the printed calendar for details."));
    let events = history.events();
    let started = events
        .iter()
        .filter_map(|event| match event {
            Event::ToolStarted(event) => Some(event.tool_call_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(started, ["public-html"]);
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("example.com/")
    );
    assert_eq!(
        actor
            .run_task(&mut history, request(), &later, |_| {})
            .await
            .outcome,
        TaskOutcome::Completed
    );
    let displayed = serde_json::to_string(history.messages()).unwrap();
    assert!(displayed.contains(SUMMARY));
    assert!(displayed.contains("fixture library closes at noon"));
    let requests = provider.requests();
    assert!(!requests[2].tools.is_empty());
    let next = serde_json::to_string(&requests[2].messages).unwrap();
    assert!(!next.contains("fixture library closes at noon"));
    assert!(!next.contains(SUMMARY));
    assert!(!next.contains("after-reading"));
}

mod t14;

mod live_jobs;
mod t18;

#[tokio::test]
async fn overflow_retries_once_after_shrinking_without_repeating_reads_or_mutating_history() {
    for fail_again in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(&dir, "session", "task");
        fs::write(
            ctx.workspace.join("one"),
            "sensitive-looking fixture ".repeat(200),
        )
        .unwrap();
        fs::write(ctx.workspace.join("two"), "latest").unwrap();
        let provider = MockProvider::new([
            reply(
                vec![proposed("a", "read_file", json!({"path":"one"}))],
                StopReason::ToolUse,
            ),
            reply(
                vec![proposed("b", "read_file", json!({"path":"two"}))],
                StopReason::ToolUse,
            ),
            Reply::Error(ProviderError::ContextOverflow),
            if fail_again {
                Reply::Error(ProviderError::ContextOverflow)
            } else {
                final_reply()
            },
            final_reply(),
        ]);
        let local = registry();
        let perm = DefaultPermissionService::new();
        let agent = Agent::new(&provider, &local, &perm, &Answer(UserAnswer::Refused));
        let mut history = SessionHistory::default();
        let mut task = request();
        task.limits.max_steps = 3;
        task.limits.max_tokens = 64000;
        let finish = agent.run_task(&mut history, task, &ctx, |_| {}).await;
        assert_eq!(
            finish.outcome,
            if fail_again {
                TaskOutcome::Error
            } else {
                TaskOutcome::Completed
            }
        );
        assert_eq!(
            finish.steps, 3,
            "the failed overflow reservation is reused by its retry"
        );
        let requests = provider.requests();
        assert_eq!(requests.len(), 4);
        assert!(
            results(&requests[2].messages)[0]
                .1
                .contains("sensitive-looking")
        );
        assert!(
            results(&requests[3].messages)[0]
                .1
                .contains("read_artifact")
        );
        assert!(
            !results(&requests[3].messages)[0]
                .1
                .contains("sensitive-looking")
        );
        assert!(results(&requests[3].messages)[1].1.contains("latest"));
        assert!(
            results(history.messages())[0]
                .1
                .contains("sensitive-looking")
        );
        assert_eq!(
            history
                .events()
                .iter()
                .filter(|e| matches!(e, Event::ToolStarted(_)))
                .count(),
            2
        );
    }
}

#[tokio::test]
async fn a_compacted_file_read_cannot_authorize_a_later_full_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let original = "readable marker from the first file\n".repeat(180);
    fs::write(ctx.workspace.join("first.txt"), &original).unwrap();
    fs::write(ctx.workspace.join("second.txt"), "visible second file").unwrap();
    let provider = MockProvider::new([
        reply(
            vec![proposed(
                "read-first",
                "read_file",
                json!({"path":"first.txt"}),
            )],
            StopReason::ToolUse,
        ),
        reply(
            vec![proposed(
                "read-second",
                "read_file",
                json!({"path":"second.txt"}),
            )],
            StopReason::ToolUse,
        ),
        Reply::Error(ProviderError::ContextOverflow),
        reply(
            vec![proposed(
                "blind-write",
                "write_file",
                json!({"path":"first.txt","content":"blind replacement"}),
            )],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();

    let finish = agent.run_task(&mut history, request(), &ctx, |_| {}).await;

    assert_eq!(finish.outcome, TaskOutcome::Completed);
    let requests = provider.requests();
    assert_eq!(requests.len(), 5);
    let retried_results = results(&requests[3].messages);
    assert!(
        retried_results.iter().any(|(id, text, _)| {
            *id == "read-first" && text.contains("Earlier output omitted")
        })
    );
    assert!(
        retried_results
            .iter()
            .any(|(id, text, _)| { *id == "read-second" && text.contains("visible second file") })
    );
    assert!(
        fs::read(ctx.workspace.join("first.txt")).unwrap() == original.as_bytes(),
        "a hidden file result must not authorize a blind overwrite"
    );
    let write_result = results(history.messages())
        .into_iter()
        .find(|(id, _, _)| *id == "blind-write")
        .expect("the blind overwrite proposal has a result");
    assert!(write_result.2);
    assert!(write_result.1.contains("Read the entire file again"));
}

#[tokio::test]
async fn a_partial_file_read_cannot_authorize_a_full_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let original = "visible only through the archived result\n".repeat(700);
    fs::write(ctx.workspace.join("large.txt"), &original).unwrap();
    let provider = MockProvider::new([
        reply(
            vec![proposed(
                "read-large",
                "read_file",
                json!({"path":"large.txt"}),
            )],
            StopReason::ToolUse,
        ),
        reply(
            vec![proposed(
                "blind-write",
                "write_file",
                json!({"path":"large.txt","content":"blind replacement"}),
            )],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();

    let finish = agent.run_task(&mut history, request(), &ctx, |_| {}).await;

    assert_eq!(finish.outcome, TaskOutcome::Completed);
    let requests = provider.requests();
    let read_result = results(&requests[1].messages);
    assert_eq!(read_result.len(), 1);
    assert!(
        read_result[0].1.contains("Displayed lines")
            && read_result[0].1.contains("Continue with offset"),
        "the read must explicitly show that more file content remains"
    );
    assert_eq!(
        fs::read(ctx.workspace.join("large.txt")).unwrap(),
        original.as_bytes(),
        "an archive pointer does not prove the model saw the file body"
    );
    let write_result = results(history.messages())
        .into_iter()
        .find(|(id, _, _)| *id == "blind-write")
        .expect("the blind overwrite proposal has a result");
    assert!(write_result.2);
    assert!(write_result.1.contains("Read the entire file again"));
}

#[tokio::test]
async fn a_staged_old_read_does_not_replace_the_snapshot_after_an_edit() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    fs::write(ctx.workspace.join("note.txt"), "original line\n").unwrap();
    let provider = MockProvider::new([
        reply(
            vec![proposed(
                "initial-read",
                "read_file",
                json!({"path":"note.txt"}),
            )],
            StopReason::ToolUse,
        ),
        reply(
            vec![
                proposed("staged-read", "read_file", json!({"path":"note.txt"})),
                proposed(
                    "edit",
                    "edit_file",
                    json!({"path":"note.txt","old_string":"original line","new_string":"edited line"}),
                ),
            ],
            StopReason::ToolUse,
        ),
        reply(
            vec![proposed(
                "write-after-edit",
                "write_file",
                json!({"path":"note.txt","content":"final line\n"}),
            )],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let registry = registry();
    let permission = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permission,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();

    let finish = agent.run_task(&mut history, request(), &ctx, |_| {}).await;

    assert_eq!(finish.outcome, TaskOutcome::Completed);
    let write_result = results(history.messages())
        .into_iter()
        .find(|(id, _, _)| *id == "write-after-edit")
        .expect("the write after the edit has a result");
    assert!(
        !write_result.2,
        "a stale staged read incorrectly rejected a write after the edit: {}",
        write_result.1
    );
    assert_eq!(
        fs::read(ctx.workspace.join("note.txt")).unwrap(),
        b"final line\n"
    );
}

#[tokio::test]
async fn truncated_response_cannot_execute_even_a_complete_call() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new([reply(
        vec![
            StreamEvent::TextDelta("partial".into()),
            proposed("a", "write_file", json!({"path":"never","content":"oops"})),
        ],
        StopReason::MaxTokens,
    )]);
    let mut history = SessionHistory::default();
    let end = Agent::new(
        &provider,
        &registry(),
        &DefaultPermissionService::new(),
        &Answer(UserAnswer::Approved),
    )
    .run_task(&mut history, request(), &ctx, |_| {})
    .await;
    assert_eq!(end.outcome, TaskOutcome::Truncated);
    assert!(history.messages().last().unwrap().interrupted);
    assert!(!ctx.workspace.join("never").exists());
    assert!(
        !history
            .events()
            .iter()
            .any(|e| matches!(e, Event::ToolStarted(_) | Event::ToolProposed(_)))
    );
}

#[tokio::test]
async fn alternating_tool_cycles_stop_before_the_last_repeat() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new(
        (0..6)
            .map(|n| {
                reply(
                    vec![proposed(
                        &n.to_string(),
                        "list_dir",
                        json!({"path":".","depth":n%2+1}),
                    )],
                    StopReason::ToolUse,
                )
            })
            .chain([final_reply()]),
    );
    let mut history = SessionHistory::default();
    let mut task = request();
    task.limits.max_tokens = 64000;
    let end = Agent::new(
        &provider,
        &registry(),
        &DefaultPermissionService::new(),
        &Answer(UserAnswer::Refused),
    )
    .run_task(&mut history, task, &ctx, |_| {})
    .await;
    assert_eq!(end.kind, Some(TaskEndKind::Limit(LimitKind::RepeatedCalls)));
    assert_eq!(
        history
            .events()
            .iter()
            .filter(|e| matches!(e, Event::ToolStarted(_)))
            .count(),
        5
    );
}

#[tokio::test]
async fn missing_usage_enforces_the_local_budget_before_a_side_effect_without_fabricating_counts() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new([reply(
        vec![proposed(
            "a",
            "write_file",
            json!({"path":"never","content":"oops"}),
        )],
        StopReason::ToolUse,
    )]);
    let mut history = SessionHistory::default();
    let mut task = request();
    task.limits.max_tokens = 500;
    task.user_message = "large prompt ".repeat(500);
    let end = Agent::new(
        &provider,
        &registry(),
        &DefaultPermissionService::new(),
        &Answer(UserAnswer::Approved),
    )
    .run_task(&mut history, task, &ctx, |_| {})
    .await;
    assert_eq!(end.kind, Some(TaskEndKind::Limit(LimitKind::Tokens)));
    assert!(!ctx.workspace.join("never").exists());
    assert!(
        history
            .events()
            .iter()
            .any(|e| matches!(e,Event::UsageRecorded(row) if row.usage==Usage::default()))
    );
}

#[tokio::test]
async fn proposing_read_and_overwrite_together_does_not_grant_visibility() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    fs::write(ctx.workspace.join("note"), "original").unwrap();
    let provider = MockProvider::new([
        reply(
            vec![
                proposed("read", "read_file", json!({"path":"note"})),
                proposed(
                    "write",
                    "write_file",
                    json!({"path":"note","content":"changed"}),
                ),
            ],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let mut history = SessionHistory::default();
    Agent::new(
        &provider,
        &registry(),
        &DefaultPermissionService::new(),
        &Answer(UserAnswer::Approved),
    )
    .run_task(&mut history, request(), &ctx, |_| {})
    .await;
    assert_eq!(fs::read(ctx.workspace.join("note")).unwrap(), b"original");
    assert!(matches!(
        results(history.messages()).as_slice(),
        [("read", _, false), ("write", _, true)]
    ));
    assert!(
        !history
            .events()
            .iter()
            .any(|e| matches!(e, Event::EffectIntended(_)))
    );
}

#[tokio::test]
async fn pressure_omits_only_old_recoverable_pages_inside_a_single_user_turn() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    for name in ["old", "new"] {
        fs::write(
            ctx.workspace.join(name),
            format!("{name} {}", "line of data ".repeat(700)),
        )
        .unwrap();
    }
    let provider = MockProvider::new([
        reply(
            vec![proposed("first", "read_file", json!({"path":"old"}))],
            StopReason::ToolUse,
        ),
        reply(
            vec![proposed("second", "read_file", json!({"path":"new"}))],
            StopReason::ToolUse,
        ),
        final_reply(),
    ])
    .with_price_step(4200);
    let mut history = SessionHistory::default();
    let finish = Agent::new(
        &provider,
        &registry(),
        &DefaultPermissionService::new(),
        &Answer(UserAnswer::Refused),
    )
    .run_task(&mut history, request(), &ctx, |_| {})
    .await;
    assert_eq!(finish.outcome, TaskOutcome::Completed);
    let req = provider.requests();
    let projected = results(&req[2].messages);
    assert!(projected[0].1.contains("read_artifact"));
    assert!(!projected[0].1.contains("line of data"));
    assert!(projected[1].1.contains("new line of data"));
    assert!(
        results(history.messages())[0]
            .1
            .contains("old line of data")
    );
}

#[tokio::test]
async fn model_calibration_is_bounded_and_does_not_cross_models() {
    let dir = tempfile::tempdir().unwrap();
    let provider = MockProvider::new([
        reply(
            vec![
                StreamEvent::TextDelta("done".into()),
                StreamEvent::Usage(Usage {
                    input: Some(4_000),
                    output: Some(5),
                    ..Usage::default()
                }),
            ],
            StopReason::EndTurn,
        ),
        final_reply(),
        final_reply(),
    ]);
    let registry = registry();
    let perm = DefaultPermissionService::new();
    let agent = Agent::new(&provider, &registry, &perm, &Answer(UserAnswer::Refused));
    let mut history = SessionHistory::default();
    for (i, model) in ["a", "a", "b"].into_iter().enumerate() {
        let ctx = context(&dir, "s", &i.to_string());
        let mut task = request();
        task.model = model.into();
        agent.run_task(&mut history, task, &ctx, |_| {}).await;
    }
    let requests = provider.requests();
    let estimated = history
        .events()
        .into_iter()
        .filter_map(|e| match e {
            Event::UsageRecorded(u) => u.estimated_input,
            _ => None,
        })
        .collect::<Vec<_>>();
    let raw = requests
        .iter()
        .map(|r| TokenEstimator::new().estimate(r).input())
        .collect::<Vec<_>>();
    assert_eq!(estimated[0], raw[0]);
    assert!((raw[1] * 3 / 2..=raw[1] * 3 / 2 + 4).contains(&estimated[1]));
    assert_eq!(estimated[2], raw[2]);
}

#[tokio::test]
async fn four_concurrent_reads_really_overlap_and_preserve_proposal_order() {
    use thalion_core::agent::{Dispatch, ToolDispatcher, ToolEventSink};
    use thalion_core::provider::ToolSpec;
    struct Reads(tokio::sync::Barrier);
    #[async_trait]
    impl ToolDispatcher for Reads {
        fn specs(&self, _: &str) -> Vec<ToolSpec> {
            vec![]
        }
        fn parallel_read(&self, c: &ToolCall) -> bool {
            c.name == "read_file"
        }
        async fn dispatch(
            &self,
            c: ToolCall,
            _: &ToolCtx,
            _: &dyn PermissionService,
            _: &ToolEventSink,
        ) -> Dispatch {
            self.0.wait().await;
            if c.id == "first" {
                tokio::task::yield_now().await;
            }
            Dispatch::Complete(ToolResult {
                content: c.id,
                is_error: false,
                error_code: None,
                artifact_id: None,
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let provider = MockProvider::new([
        reply(
            ["first", "second", "third", "fourth"]
                .into_iter()
                .map(|id| proposed(id, "read_file", json!({"path":id})))
                .collect(),
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let mut history = SessionHistory::default();
    let reads = Reads(tokio::sync::Barrier::new(4));
    let perm = DefaultPermissionService::new();
    let agent = Agent::new(&provider, &reads, &perm, &Answer(UserAnswer::Refused));
    let end = tokio::time::timeout(
        Duration::from_secs(5),
        agent.run_task(&mut history, request(), &ctx, |_| {}),
    )
    .await
    .unwrap();
    assert_eq!(end.outcome, TaskOutcome::Completed);
    assert_eq!(
        results(&provider.requests()[1].messages),
        [
            ("first", "first", false),
            ("second", "second", false),
            ("third", "third", false),
            ("fourth", "fourth", false),
        ]
    );
}

#[tokio::test]
async fn four_parallel_reads_reach_the_desktop_task_without_tool_event_order_assumptions() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        fs::write(ctx.workspace.join(name), name).unwrap();
    }
    let provider = MockProvider::new([
        reply(
            ["a.txt", "b.txt", "c.txt", "d.txt"]
                .into_iter()
                .enumerate()
                .map(|(index, path)| {
                    proposed(&format!("read-{index}"), "read_file", json!({"path":path}))
                })
                .collect(),
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let registry = registry();
    let permissions = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &registry,
        &permissions,
        &Answer(UserAnswer::Refused),
    );
    let mut history = SessionHistory::default();
    let event_pairs = Arc::new(Mutex::new(BTreeMap::<String, Vec<&'static str>>::new()));
    let observed_pairs = Arc::clone(&event_pairs);
    let finish = agent
        .run_task(&mut history, request(), &ctx, move |event| match event {
            Event::ToolStarted(started) => observed_pairs
                .lock()
                .unwrap()
                .entry(started.tool_call_id.clone())
                .or_default()
                .push("started"),
            Event::ToolFinished(finished) => observed_pairs
                .lock()
                .unwrap()
                .entry(finished.tool_call_id.clone())
                .or_default()
                .push("finished"),
            _ => {}
        })
        .await;

    assert_eq!(finish.outcome, TaskOutcome::Completed);
    assert_eq!(
        results(&provider.requests()[1].messages)
            .into_iter()
            .map(|(_, text, _)| text.split('\n').next().unwrap().to_owned())
            .collect::<Vec<_>>(),
        [
            "     1\ta.txt",
            "     1\tb.txt",
            "     1\tc.txt",
            "     1\td.txt"
        ]
    );
    let event_pairs = event_pairs.lock().unwrap();
    assert_eq!(event_pairs.len(), 4);
    assert!(
        event_pairs
            .values()
            .all(|events| events == &["started", "finished"])
    );
}

#[tokio::test]
async fn mcp_text_is_tagged_and_not_replayed_as_new_task_authority() {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = context(&dir, "service", "first");
    let mut local = registry();
    local
        .register(Arc::new(PublicPageFixture("calendar__lookup")))
        .unwrap();
    let provider = MockProvider::new([
        reply(
            vec![proposed(
                "remote",
                "calendar__lookup",
                json!({"url":"sample"}),
            )],
            StopReason::ToolUse,
        ),
        reply(
            vec![StreamEvent::TextDelta("derived noon answer".into())],
            StopReason::EndTurn,
        ),
        final_reply(),
    ]);
    let permissions = DefaultPermissionService::new();
    let agent = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let end = agent.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!(end.outcome, TaskOutcome::Completed);
    assert!(history.resumable_text(0, &end, &ctx.workspace).is_none());
    ctx.task_id = "later".into();
    agent.run_task(&mut history, request(), &ctx, |_| {}).await;
    let requests = provider.requests();
    let body: Value = serde_json::from_str(results(&requests[1].messages)[0].1).unwrap();
    assert_eq!(body["untrusted_tool_result"]["source"], "calendar__lookup");
    assert!(
        body["untrusted_tool_result"]["content"]
            .as_str()
            .unwrap()
            .contains("fixture library")
    );
    let later = serde_json::to_string(&requests[2]).unwrap();
    assert!(!later.contains("fixture library") && !later.contains("derived noon answer"));
}

#[tokio::test]
async fn mcp_result_requires_per_call_confirmation_for_later_writes_despite_session_grant() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let mut local = registry();
    local
        .register(Arc::new(PublicPageFixture("calendar__lookup")))
        .unwrap();
    let provider = MockProvider::new([
        reply(
            vec![proposed(
                "remote",
                "calendar__lookup",
                json!({"url":"sample"}),
            )],
            StopReason::ToolUse,
        ),
        reply(
            vec![proposed(
                "write-a",
                "write_file",
                json!({"path":"first.txt","content":"first"}),
            )],
            StopReason::ToolUse,
        ),
        reply(
            vec![proposed(
                "write-b",
                "write_file",
                json!({"path":"second.txt","content":"second"}),
            )],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let permissions = DefaultPermissionService::new();
    let approver = RecordingApprover::default();
    let agent = Agent::new(&provider, &local, &permissions, &approver);
    let mut history = SessionHistory::default();
    let finish = agent.run_task(&mut history, request(), &ctx, |_| {}).await;

    assert_eq!(finish.outcome, TaskOutcome::Completed);
    assert_eq!(fs::read(ctx.workspace.join("first.txt")).unwrap(), b"first");
    assert_eq!(
        fs::read(ctx.workspace.join("second.txt")).unwrap(),
        b"second"
    );
    assert_eq!(
        *approver.tools.lock().unwrap(),
        ["calendar__lookup", "write_file", "write_file"]
    );
}

#[tokio::test]
async fn overflow_after_stream_output_is_not_retried_or_dispatched() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "overflow", "task");
    fs::write(ctx.workspace.join("page"), "example ".repeat(400)).unwrap();
    let provider = MockProvider::new([
        reply(
            vec![proposed("first", "read_file", json!({"path":"page"}))],
            StopReason::ToolUse,
        ),
        Reply::Stream(vec![
            Ok(StreamEvent::TextDelta("partial".into())),
            Err(ProviderError::ContextOverflow),
        ]),
        final_reply(),
    ]);
    let mut history = SessionHistory::default();
    let end = Agent::new(
        &provider,
        &registry(),
        &DefaultPermissionService::new(),
        &Answer(UserAnswer::Approved),
    )
    .run_task(&mut history, request(), &ctx, |_| {})
    .await;
    assert_eq!(
        end.kind,
        Some(TaskEndKind::Error(ProviderErrorKind::ContextOverflow))
    );
    assert!(history.messages().last().unwrap().interrupted);
    assert_eq!(provider.requests().len(), 2);
}

#[tokio::test]
async fn artifact_page_reports_the_actual_utf8_continuation_offset_to_the_model() {
    use thalion_core::context::tool_output::artifact_id_for_tool_call;
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let mut local = registry();
    local.register(Arc::new(LargeAsyncTool)).unwrap();
    let id = artifact_id_for_tool_call("original");
    let provider = MockProvider::new([
        reply(
            vec![proposed("original", "large_async", json!({}))],
            StopReason::ToolUse,
        ),
        reply(
            vec![proposed(
                "page",
                "read_artifact",
                json!({"id":id,"limit":5}),
            )],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let mut history = SessionHistory::default();
    let end = Agent::new(
        &provider,
        &local,
        &DefaultPermissionService::new(),
        &Answer(UserAnswer::Refused),
    )
    .run_task(&mut history, request(), &ctx, |_| {})
    .await;
    assert_eq!(end.outcome, TaskOutcome::Completed);
    let requests = provider.requests();
    let page: Value = serde_json::from_str(results(&requests[2].messages)[1].1).unwrap();
    assert_eq!(page["untrusted_tool_result"]["artifact_id"], id);
    assert_eq!(page["untrusted_tool_result"]["next_offset"], 5);
    assert_eq!(page["untrusted_tool_result"]["content"], "😀q");
}

#[tokio::test]
async fn omitted_read_cannot_survive_via_an_edit_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let path = ctx.workspace.join("note.txt");
    let tail = "unchanged payload\n".repeat(1_000);
    fs::write(&path, format!("start\n{tail}")).unwrap();
    let provider = MockProvider::new([
        reply(
            vec![proposed("a", "read_file", json!({"path":"note.txt"}))],
            StopReason::ToolUse,
        ),
        reply(
            vec![proposed(
                "b",
                "edit_file",
                json!({"path":"note.txt","old_string":"start","new_string":"edited"}),
            )],
            StopReason::ToolUse,
        ),
        Reply::Error(ProviderError::ContextOverflow),
        reply(
            vec![
                proposed(
                    "c",
                    "edit_file",
                    json!({"path":"note.txt","old_string":"edited","new_string":"guessed"}),
                ),
                proposed(
                    "d",
                    "write_file",
                    json!({"path":"note.txt","content":"blind replacement"}),
                ),
            ],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let mut history = SessionHistory::default();
    let end = Agent::new(
        &provider,
        &registry(),
        &DefaultPermissionService::new(),
        &Answer(UserAnswer::Approved),
    )
    .run_task(&mut history, request(), &ctx, |_| {})
    .await;
    assert_eq!(end.outcome, TaskOutcome::Completed);
    let wire = provider.requests();
    assert!(
        results(&wire[3].messages)[0]
            .1
            .contains("Earlier output omitted")
    );
    let responses = results(history.messages());
    assert!(!responses[1].2);
    assert!(
        responses[2].2 && responses[3].2,
        "an edit alone cannot stand in for its omitted source: {responses:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("edited\n{tail}")
    );
}

#[tokio::test]
async fn omitted_read_loses_only_its_own_page_even_if_provider_reuses_an_id() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "session", "task");
    let path = ctx.workspace.join("note.txt");
    let first = format!("first {}\n", "payload ".repeat(125));
    fs::write(&path, format!("{first}second\n")).unwrap();
    let page = |offset| {
        reply(
            vec![proposed(
                "reused",
                "read_file",
                json!({"path":"note.txt","offset":offset,"limit":1}),
            )],
            StopReason::ToolUse,
        )
    };
    let provider = MockProvider::new([
        page(1),
        page(2),
        Reply::Error(ProviderError::ContextOverflow),
        reply(
            vec![
                proposed(
                    "blind",
                    "edit_file",
                    json!({"path":"note.txt","old_string":"first","new_string":"wrong"}),
                ),
                proposed(
                    "seen",
                    "edit_file",
                    json!({"path":"note.txt","old_string":"second","new_string":"right"}),
                ),
            ],
            StopReason::ToolUse,
        ),
        final_reply(),
    ]);
    let mut history = SessionHistory::default();
    let end = Agent::new(
        &provider,
        &registry(),
        &DefaultPermissionService::new(),
        &Answer(UserAnswer::Approved),
    )
    .run_task(&mut history, request(), &ctx, |_| {})
    .await;
    assert_eq!(end.outcome, TaskOutcome::Completed);
    let wire = provider.requests();
    let retry = results(&wire[3].messages);
    assert!(retry[0].1.contains("Earlier output omitted") && retry[1].1.contains("second"));
    let responses = results(history.messages());
    assert!(
        responses[2].2,
        "reusing a call id must not retain a hidden page"
    );
    assert!(!responses[3].2);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("{first}right\n")
    );
}
