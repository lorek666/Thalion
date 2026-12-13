//! Offline forced-compaction variant of the existing fixtures.

use std::time::Duration;

use anyhow::ensure;
use thalion_core::agent::{Agent, SessionHistory, TaskLimits, TaskRequest};
use thalion_core::event::Event;
use thalion_core::permission::{DefaultPermissionService, UserAnswer};
use thalion_core::provider::ChatRequest;
use thalion_core::session::TaskOutcome;
use thalion_core::tool::{ToolCtx, new_tool_id};
use thalion_providers::mock::{MockProvider, Reply};
use thalion_tools::ToolRegistry;

use super::{EvalApprover, text_reply};

const SOFT_FIXTURE_THRESHOLD: u32 = 7_000;

pub(super) fn provider(replies: Vec<Reply>) -> MockProvider {
    let summary = text_reply(
        "## Objective\nContinue the original synthetic fixture.\n\n         ## Completed\nEarlier local planning only.\n\n         ## Changed files\n(none)\n\n         ## Remaining work\nPerform only the currently requested work.\n\n         ## Key decisions\nKeep the same tool permissions and limits.\n\n         ## Running background tasks\n(none)",
    );
    MockProvider::new(std::iter::once(summary).chain(replies))
        .with_price_step(SOFT_FIXTURE_THRESHOLD)
}

pub(super) async fn prime(
    history: &mut SessionHistory,
    registry: &ToolRegistry,
    permissions: &DefaultPermissionService,
    ctx: &ToolCtx,
) -> anyhow::Result<()> {
    let seed = MockProvider::new([
        text_reply("Noted."),
        text_reply("Noted."),
        text_reply("Noted."),
    ]);
    let actor = Agent::new(
        &seed,
        registry,
        permissions,
        &EvalApprover(UserAnswer::Refused),
    );
    // Seed requests pay the same 8k input budget even without provider usage.
    // The measured task still has to produce its own verified compacted event.
    let earlier = "Older synthetic filing context for this local test only. ".repeat(450);
    for prompt in [
        earlier,
        "Keep the original limits.".into(),
        "Ready for the local fixture.".into(),
    ] {
        let seed_ctx = ToolCtx {
            task_id: new_tool_id(),
            ..ctx.clone()
        };
        let result = actor
            .run_task(
                history,
                TaskRequest {
                    model: "mock".into(),
                    system: "Synthetic fixture setup.".into(),
                    user_message: prompt,
                    dynamic_environment: String::new(),
                    project_memory: String::new(),
                    max_output: 400,
                    limits: TaskLimits {
                        max_steps: 1,
                        max_duration: Duration::from_secs(15),
                        max_tokens: 8_000,
                    },
                    include_eval_args: false,
                },
                &seed_ctx,
                |_| {},
            )
            .await;
        ensure!(
            result.outcome == TaskOutcome::Completed,
            "Synthetic Eval priming did not finish"
        );
    }
    Ok(())
}

pub(super) fn verify(
    requests: &[ChatRequest],
    events: &[Event],
    durable: &[Event],
) -> anyhow::Result<()> {
    let installed = events
        .iter()
        .find_map(|event| match event {
            Event::Compacted(record) => Some(record),
            _ => None,
        })
        .ok_or_else(|| anyhow::anyhow!("Forced Eval did not compact the measured task"))?;
    ensure!(
        installed.after_tokens < installed.before_tokens
            && requests.first().is_some_and(|summary| {
                summary.tools.is_empty()
                    && summary.cache_key.is_none()
                    && summary.max_output <= 2_000
            })
            && requests.get(1).is_some_and(|chat| chat.cache_key.is_some()),
        "Forced Eval did not perform a bounded summary and continuation"
    );
    ensure!(
        durable.iter().any(|event| matches!(
            event, Event::Compacted(saved)
                if saved.meta.id == installed.meta.id
                    && saved.meta.task_id == installed.meta.task_id
                    && saved.context_window_id == installed.context_window_id
                    && saved.before_tokens == installed.before_tokens
                    && saved.after_tokens == installed.after_tokens
        )),
        "Forced Eval compaction metadata was not durably written"
    );
    Ok(())
}
