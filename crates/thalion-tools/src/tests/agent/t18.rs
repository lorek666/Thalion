//! Local app acceptance for the T18 safe-text and one-shot controller entry.
use super::*;
use thalion_core::agent::ManualCompaction;

const SOURCE: &str = "fixture library closes at noon";
const DERIVED: &str = "The fixture schedule has noon as its closing time.";
const KEEP: &str = "Keep the green lamp near the desk.";
const SUMMARY: &str = "## Objective\nKeep the local report open.\n\n## Completed\nListed old planning notes.\n\n## Changed files\n(none)\n\n## Remaining work\nFinish the report.\n\n## Key decisions\nKeep the green lamp near the desk.\n\n## Running background tasks\n(none)";

#[tokio::test]
async fn t18_manual_compaction_and_resumable_text_share_inert_public_source_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let mut local = registry();
    local
        .register(Arc::new(PublicPageFixture("web_read")))
        .unwrap();
    let permissions = DefaultPermissionService::new();
    let provider = MockProvider::new([
        final_reply(),
        reply(
            vec![proposed(
                "fixture-schedule",
                "web_read",
                json!({"url":"https://example.com/library"}),
            )],
            StopReason::ToolUse,
        ),
        reply(
            vec![StreamEvent::TextDelta(DERIVED.into())],
            StopReason::EndTurn,
        ),
        final_reply(),
        final_reply(),
        final_reply(),
    ]);
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Approved),
    );
    let mut history = SessionHistory::default();
    let archive = format!(
        "{KEEP} {}",
        "Earlier ordinary reading room work and local planning. ".repeat(215)
    );
    for (id, prompt) in [
        ("archive", archive.as_str()),
        ("web", "Read the ordinary fixture schedule."),
        ("recent-1", "Continue the first local note."),
        ("recent-2", "Continue the second local note."),
        ("recent-3", "Continue the third local note."),
    ] {
        let ctx = context(&dir, "scope-fixture", id);
        let mut task = request();
        task.user_message = prompt.into();
        let begin = history.messages().len();
        let finish = actor.run_task(&mut history, task, &ctx, |_| {}).await;
        assert_eq!(finish.outcome, TaskOutcome::Completed);
        let saved = history.resumable_text(begin, &finish, &ctx.workspace);
        if id == "web" {
            assert!(
                saved.is_none(),
                "exclude the entire public task, including its answer"
            );
        } else {
            let [user, assistant] = saved.unwrap();
            assert_eq!(user.message.role, Role::User);
            assert_eq!(assistant.message.role, Role::Assistant);
            assert!(matches!(
                assistant.message.parts.as_slice(),
                [Part::Text(_)]
            ));
        }
    }
    let captured = provider.requests();
    let before = history.messages().to_vec();
    let private = serde_json::to_string(&before).unwrap();
    assert!(private.contains(SOURCE) && private.contains(DERIVED));
    assert!(captured[2].tools.is_empty());
    assert!(
        serde_json::to_string(&captured[2])
            .unwrap()
            .contains(SOURCE)
    );

    let manual = MockProvider::new([
        reply(
            vec![
                StreamEvent::Usage(Usage {
                    input: Some(90),
                    cached_input: Some(0),
                    ..Usage::default()
                }),
                StreamEvent::TextDelta(SUMMARY.into()),
            ],
            StopReason::EndTurn,
        ),
        final_reply(),
    ]);
    let control = Agent::new(&manual, &local, &permissions, &Answer(UserAnswer::Refused));
    let target = context(&dir, "scope-fixture", "manual");
    let result = control
        .compact_history(&mut history, &request(), &target, |_| {})
        .await;
    assert!(
        matches!(result, ManualCompaction::Applied {before_tokens, after_tokens} if before_tokens > after_tokens)
    );
    assert_eq!(
        history.messages(),
        before,
        "manual command makes no conversation message"
    );
    let summary = manual.requests();
    assert_eq!(summary.len(), 1);
    assert!(summary[0].tools.is_empty() && summary[0].cache_key.is_none());
    assert!(summary[0].max_output <= 4_000);
    let summary_wire = serde_json::to_string(&summary).unwrap();
    assert!(summary_wire.contains(KEEP));
    assert!(!summary_wire.contains(SOURCE) && !summary_wire.contains(DERIVED));

    let events = history
        .events()
        .into_iter()
        .filter(|event| event.meta().task_id.as_deref() == Some("manual"))
        .collect::<Vec<_>>();
    assert_eq!(events.len(), 2);
    assert!(
        matches!(&events[0], Event::UsageRecorded(record) if record.step == 1 && record.usage.cached_input == Some(0))
    );
    assert!(matches!(events[1], Event::Compacted(_)));
    let durable = serde_json::to_string(&events).unwrap();
    assert!(!durable.contains(SUMMARY) && !durable.contains(KEEP) && !durable.contains(DERIVED));
    let saved = control
        .run_task(
            &mut history,
            request(),
            &context(&dir, "scope-fixture", "next"),
            |_| {},
        )
        .await;
    assert_eq!(saved.outcome, TaskOutcome::Completed);
    let later = manual.requests();
    assert_eq!(later.len(), 2);
    assert!(!later[1].tools.is_empty());
    let later_wire = serde_json::to_string(&later[1]).unwrap();
    assert!(
        later_wire.contains(KEEP) && !later_wire.contains(SOURCE) && !later_wire.contains(DERIVED)
    );
}

#[tokio::test]
async fn t18_empty_cancelled_or_tool_returning_manual_compaction_never_installs() {
    let dir = tempfile::tempdir().unwrap();
    let local = registry();
    let permissions = DefaultPermissionService::new();
    let empty_provider = MockProvider::new([]);
    let empty_actor = Agent::new(
        &empty_provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Refused),
    );
    let ctx = context(&dir, "safe-empty", "empty-manual");
    let mut history = SessionHistory::default();
    assert_eq!(
        empty_actor
            .compact_history(&mut history, &request(), &ctx, |_| {})
            .await,
        ManualCompaction::NoSmallerWindow
    );
    assert!(empty_provider.requests().is_empty() && history.events().is_empty());

    let seed = MockProvider::new([final_reply(), final_reply(), final_reply(), final_reply()]);
    let seeder = Agent::new(&seed, &local, &permissions, &Answer(UserAnswer::Refused));
    for task in ["1", "2", "3", "4"] {
        let ctx = context(&dir, "safe-empty", task);
        let mut prompt = request();
        prompt.user_message = "Ordinary local prose for a shrinkable window. ".repeat(190);
        assert_eq!(
            seeder
                .run_task(&mut history, prompt, &ctx, |_| {})
                .await
                .outcome,
            TaskOutcome::Completed
        );
    }
    let display = history.messages().to_vec();
    let cancelled = context(&dir, "safe-empty", "cancelled-manual");
    cancelled.cancel.cancel();
    assert_eq!(
        empty_actor
            .compact_history(&mut history, &request(), &cancelled, |_| {})
            .await,
        ManualCompaction::Cancelled
    );
    assert!(empty_provider.requests().is_empty());

    let wrong = MockProvider::new([reply(
        vec![proposed("unexpected-read", "list_dir", json!({"path":"."}))],
        StopReason::ToolUse,
    )]);
    let actor = Agent::new(&wrong, &local, &permissions, &Answer(UserAnswer::Refused));
    let wrong_ctx = context(&dir, "safe-empty", "wrong-manual");
    assert_eq!(
        actor
            .compact_history(&mut history, &request(), &wrong_ctx, |_| {})
            .await,
        ManualCompaction::Unavailable
    );
    assert_eq!(wrong.requests().len(), 1);
    assert!(wrong.requests()[0].tools.is_empty());
    assert_eq!(history.messages(), display);
    assert!(
        !history
            .events()
            .iter()
            .any(|event| matches!(event, Event::Compacted(_) | Event::ToolStarted(_)))
    );
}
