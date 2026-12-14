// Local T14 preflight fixture. Exercises the real Agent and T15/T16 reference
// classification with the shared MockProvider; there are no network transports.
use futures::stream::BoxStream;
use thalion_core::provider::{
    ChatRequest, ModelCapabilities, ModelInfo, Provider, SelfCheckReport,
};
use thalion_core::{
    context::compactor::BackgroundTask,
    jobs::{JobError, RunningJobsSource},
};

use super::*;

struct BudgetFixture {
    inner: MockProvider,
    window: u32,
    output: u32,
    price_step: Option<u32>,
}

impl BudgetFixture {
    fn new(
        window: u32,
        output: u32,
        price_step: Option<u32>,
        replies: impl IntoIterator<Item = Reply>,
    ) -> Self {
        Self {
            inner: MockProvider::new(replies),
            window,
            output,
            price_step,
        }
    }
}

#[async_trait]
impl Provider for BudgetFixture {
    fn id(&self) -> &str {
        self.inner.id()
    }

    fn capabilities(&self, model: &str) -> ModelCapabilities {
        ModelCapabilities {
            context_window: self.window,
            max_output: self.output,
            price_step: self.price_step,
            ..self.inner.capabilities(model)
        }
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        self.inner.list_models().await
    }

    async fn self_check(&self, model: &str) -> SelfCheckReport {
        self.inner.self_check(model).await
    }

    async fn stream(
        &self,
        request: ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        self.inner.stream(request).await
    }
}

#[tokio::test]
async fn t14_preflight_hard_limit_stops_before_sending_an_uncompressible_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(&dir, "budget-hard", "hard-user-turn");
    let local = registry();
    let permissions = DefaultPermissionService::new();
    let provider = BudgetFixture::new(2_048, 400, None, [final_reply()]);
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Refused),
    );
    let mut history = SessionHistory::default();
    let mut task = request();
    task.user_message = "Ordinary public library hours and services. ".repeat(1_100);
    assert!(TokenEstimator::new().count_text(&task.user_message) > 3_000);
    let finish = actor.run_task(&mut history, task, &ctx, |_| {}).await;
    assert!(
        provider.inner.requests().is_empty(),
        "blocked window with no older turns must not send a chat or a summary"
    );
    assert_ne!(finish.outcome, TaskOutcome::Completed);
    assert!(
        !history
            .events()
            .iter()
            .any(|event| matches!(event, Event::ToolStarted(_)))
    );
}

#[tokio::test]
async fn t14_preflight_d28_caps_the_actual_model_request_and_keeps_lower_user_limit() {
    let dir = tempfile::tempdir().unwrap();
    let local = registry();
    let permissions = DefaultPermissionService::new();
    let provider = BudgetFixture::new(128_000, 80, None, [final_reply(), final_reply()]);
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Refused),
    );
    let mut history = SessionHistory::default();
    let first = context(&dir, "budget-output", "first-turn");
    let second = context(&dir, "budget-output", "second-turn");
    let mut large = request();
    large.max_output = 400;
    let mut small = request();
    small.max_output = 45;
    assert_eq!(
        actor
            .run_task(&mut history, large, &first, |_| {})
            .await
            .outcome,
        TaskOutcome::Completed
    );
    assert_eq!(
        actor
            .run_task(&mut history, small, &second, |_| {})
            .await
            .outcome,
        TaskOutcome::Completed
    );
    let caps = provider
        .inner
        .requests()
        .iter()
        .map(|chat| chat.max_output)
        .collect::<Vec<_>>();
    assert_eq!(
        caps,
        [80, 45],
        "D28 clamps the provider request, not only the estimate"
    );
}

#[tokio::test]
async fn t14_preflight_safe_compaction_keeps_real_d29_pair_without_old_web_text() {
    const SOURCE: &str = "fixture library closes at noon";
    const PUBLIC_ANSWER: &str = "The fixture public schedule was presented to the user.";
    const STANDING_CONSTRAINT: &str = "Do not change fixture documents.";
    const FIXED_SUMMARY: &str = "## Objective\nKeep the report open.\n\n## Completed\nRead the folder label.\n\n## Changed files\n(none)\n\n## Remaining work\nRecord the final decision.\n\n## Key decisions\nDo not change fixture documents.\n\n## Running background tasks\n(none)";

    let dir = tempfile::tempdir().unwrap();
    let mut local = registry();
    // A tool-shaped fixture only, and not the production HTTPS registrar.
    local
        .register(Arc::new(PublicPageFixture("web_read")))
        .unwrap();
    let permissions = DefaultPermissionService::new();
    let answer = Answer(UserAnswer::Approved);
    let mut original_call = call("opaque-gemini-pair", "list_dir", json!({"path":"."}));
    original_call.provider_state = Some(json!({
        "functionCall": {
            "id": "opaque-gemini-pair",
            "name": "list_dir",
            "args": {"path":"."}
        },
        "thoughtSignature": "ordinary-fixture-part"
    }));

    let seed_provider = MockProvider::new([
        final_reply(),
        reply(
            vec![proposed(
                "plain-page",
                "web_read",
                json!({"url":"https://example.com/reading"}),
            )],
            StopReason::ToolUse,
        ),
        reply(
            vec![StreamEvent::TextDelta(PUBLIC_ANSWER.into())],
            StopReason::EndTurn,
        ),
        final_reply(),
        reply(
            vec![StreamEvent::ToolCall(original_call.clone())],
            StopReason::ToolUse,
        ),
        final_reply(),
        final_reply(),
    ]);
    let mut history = SessionHistory::default();
    let seed = Agent::new(&seed_provider, &local, &permissions, &answer);
    let archive = format!(
        "{STANDING_CONSTRAINT} {}",
        "Earlier ordinary library planning notes stay here. ".repeat(1_100)
    );
    assert!(TokenEstimator::new().count_text(&archive) > 5_000);
    for (id, prompt) in [
        ("old-work", archive.as_str()),
        ("old-reference", "Summarize the public reading room hours."),
        ("middle-work", "Keep the report open."),
        ("recent-tool", "Read the fixture directory."),
        ("recent-normal", "Keep the last decision pending."),
    ] {
        let ctx = context(&dir, "safe-window", id);
        let mut task = request();
        task.user_message = prompt.into();
        assert_eq!(
            seed.run_task(&mut history, task, &ctx, |_| {})
                .await
                .outcome,
            TaskOutcome::Completed
        );
    }
    let seed_requests = seed_provider.requests();
    assert_eq!(seed_requests.len(), 7);
    let permitted_reference_request = serde_json::to_string(&seed_requests[2].messages).unwrap();
    assert!(permitted_reference_request.contains(SOURCE));
    assert!(seed_requests[2].tools.is_empty());
    assert!(
        serde_json::to_string(history.messages())
            .unwrap()
            .contains(PUBLIC_ANSWER)
    );

    let provider = BudgetFixture::new(
        128_000,
        400,
        Some(2_500),
        [
            reply(
                vec![StreamEvent::TextDelta(FIXED_SUMMARY.into())],
                StopReason::EndTurn,
            ),
            final_reply(),
        ],
    );
    let next = Agent::new(&provider, &local, &permissions, &answer);
    let ctx = context(&dir, "safe-window", "next-task");
    let mut task = request();
    task.user_message = "Finish the fixture report after checking constraints.".into();
    task.project_memory = "Orange folder reference".into();
    task.limits.max_steps = 1;
    let done = next.run_task(&mut history, task, &ctx, |_| {}).await;
    let requests = provider.inner.requests();
    let serialized = serde_json::to_string(&requests).unwrap();
    assert!(!serialized.contains(SOURCE));
    assert!(!serialized.contains(PUBLIC_ANSWER));
    assert_eq!(
        requests.len(),
        2,
        "one safe summary then the real continuation"
    );
    assert_eq!(done.outcome, TaskOutcome::Completed);
    assert_eq!(
        done.steps, 1,
        "internal compaction never spends a fixture tool step"
    );
    assert!(requests[0].tools.is_empty());
    assert!(requests[0].cache_key.is_none());
    assert_eq!(
        requests[0].max_output, 400,
        "the actual summary must obey the model cap"
    );
    let summary_input = serde_json::to_string(&requests[0].messages).unwrap();
    assert!(summary_input.contains(STANDING_CONSTRAINT));
    assert!(!summary_input.contains("opaque-gemini-pair"));
    assert!(!summary_input.contains("Orange folder reference"));
    assert_eq!(requests[1].cache_key.as_deref(), Some("safe-window"));
    let outgoing = serde_json::to_string(&requests[1].messages).unwrap();
    assert!(outgoing.contains(STANDING_CONSTRAINT));
    assert!(outgoing.contains("Keep the last decision pending."));
    assert_eq!(outgoing.matches("Orange folder reference").count(), 1);
    assert!(
        !serde_json::to_string(history.messages())
            .unwrap()
            .contains("Orange folder reference")
    );
    let kept = requests[1]
        .messages
        .iter()
        .flat_map(|message| &message.parts)
        .find_map(|part| match part {
            Part::ToolCall(actual) if actual.id == original_call.id => Some(actual),
            _ => None,
        });
    assert_eq!(
        kept,
        Some(&original_call),
        "D29 retained Part must not be reconstructed"
    );
    assert_eq!(
        results(&requests[1].messages)
            .iter()
            .filter(|(call_id, _, error)| *call_id == original_call.id && !error)
            .count(),
        1,
        "one ToolResult must remain paired with the exact retained ToolCall"
    );
    assert!(
        serde_json::to_string(history.messages())
            .unwrap()
            .contains(PUBLIC_ANSWER)
    );
    let events = history.events();
    let compacted = events
        .iter()
        .filter(|event| matches!(event, Event::Compacted(_)))
        .collect::<Vec<_>>();
    assert_eq!(compacted.len(), 1);
    let event_text = serde_json::to_string(&compacted).unwrap();
    for private in [
        SOURCE,
        PUBLIC_ANSWER,
        "ordinary-fixture-part",
        "Orange folder reference",
        STANDING_CONSTRAINT,
    ] {
        assert!(!event_text.contains(private));
    }
}

const WARM_SUMMARY: &str = "## Objective\nContinue the local exercise.\n\n## Completed\nEarlier safe planning.\n\n## Changed files\n(none)\n\n## Remaining work\nFollow the current request.\n\n## Key decisions\nKeep limits unchanged.\n\n## Running background tasks\n(none)";

struct FixtureRunningJobs;

#[async_trait]
impl RunningJobsSource for FixtureRunningJobs {
    async fn running_jobs(&self) -> Result<Vec<BackgroundTask>, JobError> {
        Ok(vec![BackgroundTask::new(
            "scheduled-fixture-id",
            "scheduled",
            "45%",
        )])
    }
}

fn warm_summary() -> Reply {
    reply(
        vec![StreamEvent::TextDelta(WARM_SUMMARY.into())],
        StopReason::EndTurn,
    )
}

async fn seed_for_warming(
    dir: &TempDir,
    local: &ToolRegistry,
    permissions: &DefaultPermissionService,
) -> SessionHistory {
    let provider = MockProvider::new([final_reply(), final_reply(), final_reply()]);
    let actor = Agent::new(&provider, local, permissions, &Answer(UserAnswer::Refused));
    let mut history = SessionHistory::default();
    for id in ["seed-one", "seed-two", "seed-three"] {
        let ctx = context(dir, "background-fixture", id);
        let mut task = request();
        if id == "seed-one" {
            task.user_message = "Earlier synthetic timeline and open items. ".repeat(165);
        }
        assert_eq!(
            actor
                .run_task(&mut history, task, &ctx, |_| {})
                .await
                .outcome,
            TaskOutcome::Completed
        );
    }
    history
}

#[tokio::test]
async fn t14_warm_partial_usage_is_charged_before_any_side_effect() {
    let dir = tempfile::tempdir().unwrap();
    let local = registry();
    let permissions = DefaultPermissionService::new();
    let mut history = seed_for_warming(&dir, &local, &permissions).await;
    let provider = BudgetFixture::new(
        50_000,
        400,
        None,
        [
            Reply::PendingStream(vec![Ok(StreamEvent::Usage(Usage {
                total: Some(70),
                ..Usage::default()
            }))]),
            reply(
                vec![proposed(
                    "fixture-write",
                    "write_file",
                    json!({"path":"never.txt","content":"ordinary fixture only"}),
                )],
                StopReason::ToolUse,
            ),
        ],
    );
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Approved),
    );
    let ctx = context(&dir, "background-fixture", "warm-charged");
    let mut task = request();
    task.limits.max_tokens = 70;
    let done = actor.run_task(&mut history, task, &ctx, |_| {}).await;
    assert_eq!(done.kind, Some(TaskEndKind::Limit(LimitKind::Tokens)));
    assert_eq!(done.steps, 1);
    assert!(!dir.path().join("never.txt").exists());
    assert_eq!(provider.inner.requests().len(), 2);
    assert!(provider.inner.requests()[0].tools.is_empty());
    let own_events = history
        .events()
        .into_iter()
        .filter(|event| event.meta().task_id.as_deref() == Some("warm-charged"))
        .collect::<Vec<_>>();
    assert!(
        !own_events
            .iter()
            .any(|event| matches!(event, Event::ToolStarted(_) | Event::Compacted(_)))
    );
    let mut usage = own_events
        .iter()
        .filter_map(|event| match event {
            Event::UsageRecorded(record) => Some((record.step, record.usage.total)),
            _ => None,
        })
        .collect::<Vec<_>>();
    usage.sort();
    assert_eq!(usage, [(1, Some(70)), (2, None)]);
}

#[tokio::test]
async fn t14_warmed_window_installs_once_and_keeps_the_newly_completed_tool_pair() {
    let dir = tempfile::tempdir().unwrap();
    let local = registry();
    let permissions = DefaultPermissionService::new();
    let mut history = seed_for_warming(&dir, &local, &permissions).await;
    let provider = BudgetFixture::new(
        50_000,
        400,
        None,
        [
            warm_summary(),
            reply(
                vec![proposed("newly-read", "list_dir", json!({"path":"."}))],
                StopReason::ToolUse,
            ),
            reply(
                vec![proposed("second-read", "list_dir", json!({"path":"."}))],
                StopReason::ToolUse,
            ),
            final_reply(),
        ],
    );
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Approved),
    )
    .with_running_jobs_source(&FixtureRunningJobs);
    let ctx = context(&dir, "background-fixture", "warm-adopted");
    let done = actor.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!(done.outcome, TaskOutcome::Completed);
    assert_eq!(done.steps, 3);
    let requests = provider.inner.requests();
    assert_eq!(requests.len(), 4);
    assert!(requests[0].tools.is_empty());
    let warm_request = serde_json::to_string(&requests[0].messages).unwrap();
    assert!(warm_request.contains("scheduled-fixture-id"));
    assert!(warm_request.contains("scheduled") && warm_request.contains("45%"));
    for request in &requests[2..] {
        let installed = serde_json::to_string(&request.messages).unwrap();
        assert!(installed.contains("## Running background tasks\\n- id: scheduled-fixture-id | kind: scheduled | progress: 45%"));
    }
    assert_eq!(requests[2].cache_key, requests[1].cache_key);
    assert!(
        thalion_core::prompt::layout::cache_prefix_mismatch(&requests[1], &requests[2]).is_some()
    );
    thalion_core::prompt::layout::assert_cache_prefix_stable(&requests[2], &requests[3]);
    assert!(
        serde_json::to_string(&requests[2].messages)
            .unwrap()
            .contains("Earlier safe planning.")
    );
    assert_eq!(
        results(&requests[2].messages)
            .iter()
            .filter(|(id, ..)| *id == "newly-read")
            .count(),
        1
    );
    let events = history.events();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::Compacted(_)))
            .count(),
        1
    );
    assert_eq!(events.iter().filter(|event| matches!(event, Event::ToolStarted(start) if start.tool_call_id == "newly-read")).count(), 1);
}

#[tokio::test]
async fn t14_current_public_reference_discards_a_warmed_window_without_reenabling_tools() {
    const SOURCE: &str = "fixture library closes at noon";
    const ANSWER: &str = "The current public reading-room schedule was summarized.";
    let dir = tempfile::tempdir().unwrap();
    let mut local = registry();
    local
        .register(Arc::new(PublicPageFixture("web_read")))
        .unwrap();
    let permissions = DefaultPermissionService::new();
    let mut history = seed_for_warming(&dir, &local, &permissions).await;
    let provider = BudgetFixture::new(
        50_000,
        400,
        None,
        [
            warm_summary(),
            reply(
                vec![
                    proposed(
                        "allowed-page",
                        "web_read",
                        json!({"url":"https://example.com/reading"}),
                    ),
                    proposed("unneeded-same-batch", "list_dir", json!({"path":"."})),
                ],
                StopReason::ToolUse,
            ),
            reply(
                vec![StreamEvent::TextDelta(ANSWER.into())],
                StopReason::EndTurn,
            ),
        ],
    );
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Approved),
    );
    let ctx = context(&dir, "background-fixture", "warm-then-public");
    let done = actor.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!(done.outcome, TaskOutcome::Completed);
    let calls = provider.inner.requests();
    assert_eq!(calls.len(), 3);
    assert!(calls[0].tools.is_empty());
    assert!(!serde_json::to_string(&calls[0]).unwrap().contains(SOURCE));
    assert!(calls[2].tools.is_empty());
    assert!(
        serde_json::to_string(&calls[2].messages)
            .unwrap()
            .contains(SOURCE)
    );
    assert!(
        !serde_json::to_string(&calls[2].messages)
            .unwrap()
            .contains("Earlier safe planning.")
    );
    let events = history.events();
    assert!(!events.iter().any(|e| matches!(e, Event::Compacted(_))));
    assert!(!events.iter().any(
        |e| matches!(e, Event::ToolStarted(start) if start.tool_call_id == "unneeded-same-batch")
    ));

    let later_provider = MockProvider::new([final_reply()]);
    let later = Agent::new(
        &later_provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Approved),
    );
    let ctx = context(&dir, "background-fixture", "warm-later-independent");
    assert_eq!(
        later
            .run_task(&mut history, request(), &ctx, |_| {})
            .await
            .outcome,
        TaskOutcome::Completed
    );
    let display = serde_json::to_string(history.messages()).unwrap();
    assert!(display.contains(SOURCE) && display.contains(ANSWER));
    let next = later_provider.requests();
    assert!(!next[0].tools.is_empty());
    let text = serde_json::to_string(&next).unwrap();
    assert!(!text.contains(SOURCE));
    assert!(!text.contains(ANSWER));
}

#[tokio::test]
async fn t14_required_compaction_exhausts_after_three_without_sending_a_foreground_call() {
    let dir = tempfile::tempdir().unwrap();
    let local = registry();
    let permissions = DefaultPermissionService::new();
    let mut history = seed_for_warming(&dir, &local, &permissions).await;
    let provider = BudgetFixture::new(
        128_000,
        400,
        Some(100),
        [warm_summary(), warm_summary(), warm_summary()],
    );
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Approved),
    );
    let ctx = context(&dir, "background-fixture", "three-compactions");
    let finish = actor.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!(
        finish.kind,
        Some(TaskEndKind::Limit(LimitKind::CompactionExhausted))
    );
    assert_eq!(finish.steps, 0);
    let summaries = provider.inner.requests();
    assert_eq!(summaries.len(), 3);
    assert!(
        summaries
            .iter()
            .all(|chat| chat.tools.is_empty() && chat.cache_key.is_none())
    );
    let ids = history
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Compacted(compacted) => Some(compacted.context_window_id.to_string()),
            _ => None,
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(ids.len(), 3);
}

#[tokio::test]
async fn t14_cancellation_of_a_required_summary_does_not_install_a_window() {
    let dir = tempfile::tempdir().unwrap();
    let local = registry();
    let permissions = DefaultPermissionService::new();
    let mut history = seed_for_warming(&dir, &local, &permissions).await;
    let provider = BudgetFixture::new(
        128_000,
        400,
        Some(100),
        [Reply::PendingStream(vec![Ok(StreamEvent::Usage(Usage {
            input: Some(7),
            ..Usage::default()
        }))])],
    );
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Approved),
    );
    let ctx = context(&dir, "background-fixture", "cancel-compaction");
    let (finish, ()) = tokio::join!(biased;
        actor.run_task(&mut history, request(), &ctx, |_| {}),
        async {
            while provider.inner.requests().is_empty() {
                tokio::task::yield_now().await;
            }
            ctx.cancel.cancel();
        },
    );
    assert_eq!(finish.outcome, TaskOutcome::Cancelled);
    let events = history.events();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Compacted(_)))
    );
    assert!(events.iter().any(|event| matches!(event, Event::UsageRecorded(record)
        if record.meta.task_id.as_deref() == Some("cancel-compaction") && record.usage.input == Some(7)
    )));
}

#[tokio::test]
async fn t14_never_sends_a_compaction_request_whose_actual_prefix_does_not_fit() {
    let dir = tempfile::tempdir().unwrap();
    let local = registry();
    let permissions = DefaultPermissionService::new();
    let mut history = seed_for_warming(&dir, &local, &permissions).await;
    let provider = BudgetFixture::new(520, 400, None, [warm_summary(), final_reply()]);
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Refused),
    );
    let ctx = context(&dir, "background-fixture", "oversized-summary-request");
    let done = actor.run_task(&mut history, request(), &ctx, |_| {}).await;
    assert_eq!(
        done.kind,
        Some(TaskEndKind::Error(ProviderErrorKind::ContextOverflow))
    );
    assert!(provider.inner.requests().is_empty());
    assert!(
        !history
            .events()
            .iter()
            .any(|event| matches!(event, Event::Compacted(_)))
    );
}

#[tokio::test]
async fn t14_completed_warm_budget_blocks_a_not_yet_started_foreground_request() {
    let dir = tempfile::tempdir().unwrap();
    let local = registry();
    let permissions = DefaultPermissionService::new();
    let mut history = seed_for_warming(&dir, &local, &permissions).await;
    let provider = BudgetFixture::new(
        50_000,
        400,
        None,
        [
            reply(
                vec![
                    StreamEvent::Usage(Usage {
                        total: Some(70),
                        ..Usage::default()
                    }),
                    StreamEvent::TextDelta(WARM_SUMMARY.into()),
                ],
                StopReason::EndTurn,
            ),
            final_reply(),
        ],
    );
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Refused),
    );
    let ctx = context(&dir, "background-fixture", "fully-warm-budget");
    let mut task = request();
    task.limits.max_tokens = 70;
    let done = actor.run_task(&mut history, task, &ctx, |_| {}).await;
    assert_eq!(done.kind, Some(TaskEndKind::Limit(LimitKind::Tokens)));
    assert_eq!(
        provider.inner.requests().len(),
        1,
        "the exhausted budget is known before the foreground is first polled"
    );
    assert_eq!(done.steps, 0, "never sent a foreground request");
}
