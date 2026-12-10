use serde_json::json;
use thalion_core::provider::{
    CapabilitySource, ModelInfo, Provider, ProviderError, SelfCheckKind, StopReason, StreamEvent,
    ToolCall, Usage,
};

use crate::mock::{MockProvider, Reply};
use crate::registry::{CapabilityStore, Vendor};
use crate::selfcheck::{run, sort_models_by_mainstream_priority};

use super::LONG_CONTEXT_MARKER;

const MODEL: &str = "mock-model";

async fn scripted_smoke(
    provider: &MockProvider,
    model: &str,
) -> Result<crate::manual_smoke::Receipt, crate::manual_smoke::Failure> {
    crate::manual_smoke::verify(provider, model, &CapabilityStore::default()).await
}

fn passing_replies() -> Vec<Reply> {
    vec![
        Reply::Stream(vec![
            Ok(StreamEvent::ToolCall(ToolCall {
                id: "call-1".to_owned(),
                name: "echo".to_owned(),
                args: json!({"text": "thalion-tools-ok"}),
                provider_state: None,
            })),
            Ok(StreamEvent::Done(StopReason::ToolUse)),
        ]),
        Reply::Stream(vec![
            Ok(StreamEvent::TextDelta("one".to_owned())),
            Ok(StreamEvent::TextDelta("two".to_owned())),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ]),
        Reply::Stream(vec![
            Ok(StreamEvent::TextDelta(LONG_CONTEXT_MARKER.to_owned())),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ]),
        usage_reply(0),
        usage_reply(128),
    ]
}

#[tokio::test]
async fn manual_smoke_measures_the_selected_model_then_checks_a_tool_free_answer() {
    let mut replies = passing_replies();
    replies.push(Reply::Stream(vec![
        Ok(StreamEvent::TextDelta("3".into())),
        Ok(StreamEvent::Done(StopReason::EndTurn)),
    ]));
    let provider = MockProvider::new(replies);
    let receipt = scripted_smoke(&provider, "mock").await.unwrap();
    assert_eq!(
        serde_json::to_value(receipt).unwrap(),
        json!({
            "tools":true, "streaming":true, "long_context":true, "prompt_cache":true, "text_task":true
        })
    );
    let requests = provider.requests();
    assert_eq!(requests.len(), 6);
    assert!(requests.iter().all(|request| request.model == "mock"));
    assert!(requests[5].tools.is_empty());
}

#[tokio::test]
async fn manual_smoke_does_not_probe_an_unlisted_model_or_continue_after_billing_failure() {
    let provider = MockProvider::new([Reply::Error(ProviderError::InsufficientBalance)]);
    assert!(scripted_smoke(&provider, "unknown").await.is_err());
    assert!(provider.requests().is_empty());
    let error = scripted_smoke(&provider, "mock").await.unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap(),
        json!({"stage":"probe","code":"insufficient_balance"})
    );
    assert_eq!(provider.requests().len(), 1);
}

#[tokio::test]
async fn manual_smoke_requires_a_terminal_event_from_each_compatibility_request() {
    for index in 0..5 {
        let mut replies = passing_replies();
        if let Reply::Stream(events) = &mut replies[index] {
            events.retain(|event| !matches!(event, Ok(StreamEvent::Done(_))));
        }
        replies.push(Reply::Stream(vec![
            Ok(StreamEvent::TextDelta("3".into())),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ]));
        let provider = MockProvider::new(replies);
        let outcome = scripted_smoke(&provider, "mock").await;
        assert!(
            matches!(
                outcome,
                Err(crate::manual_smoke::Failure::Probe(
                    thalion_core::provider::ProviderErrorKind::Network
                ))
            ),
            "probe {index}"
        );
        assert_eq!(provider.requests().len(), index + 1);
    }
}

#[tokio::test]
async fn manual_smoke_does_not_guess_that_an_unclassified_http_error_is_a_capability_limit() {
    let mut replies = passing_replies();
    replies[0] = Reply::Error(ProviderError::Http(
        400,
        "private synthetic diagnostic".into(),
    ));
    replies.push(Reply::Stream(vec![
        Ok(StreamEvent::TextDelta("3".into())),
        Ok(StreamEvent::Done(StopReason::EndTurn)),
    ]));
    let provider = MockProvider::new(replies);
    let result = scripted_smoke(&provider, "mock").await;
    assert!(matches!(
        result,
        Err(crate::manual_smoke::Failure::Probe(
            thalion_core::provider::ProviderErrorKind::Http
        ))
    ));
    assert_eq!(provider.requests().len(), 1);
}

#[tokio::test]
async fn manual_smoke_reports_unsupported_separately_and_rejects_wrong_or_incomplete_answers() {
    for (reply, passes) in [
        (
            vec![
                Ok(StreamEvent::TextDelta("3".into())),
                Ok(StreamEvent::Done(StopReason::EndTurn)),
            ],
            true,
        ),
        (
            vec![
                Ok(StreamEvent::TextDelta("4".into())),
                Ok(StreamEvent::Done(StopReason::EndTurn)),
            ],
            false,
        ),
        (vec![Ok(StreamEvent::TextDelta("3".into()))], false),
    ] {
        let mut replies = passing_replies();
        replies[0] = Reply::Error(ProviderError::Unsupported("synthetic detail".into()));
        replies.push(Reply::Stream(reply));
        let outcome = scripted_smoke(&MockProvider::new(replies), "mock").await;
        assert_eq!(outcome.is_ok(), passes);
        if let Ok(receipt) = outcome {
            assert_eq!(serde_json::to_value(receipt).unwrap()["tools"], false);
        }
    }
}

fn usage_reply(cached_input: u64) -> Reply {
    Reply::Stream(vec![
        Ok(StreamEvent::Usage(Usage {
            input: Some(256),
            cached_input: Some(cached_input),
            cache_write_input: Some(0),
            output: Some(1),
            reasoning_output: Some(0),
            total: None,
        })),
        Ok(StreamEvent::Done(StopReason::EndTurn)),
    ])
}

async fn run_with_store(
    provider: &MockProvider,
    capabilities: &CapabilityStore,
) -> thalion_core::provider::SelfCheckReport {
    run(
        provider,
        MODEL,
        provider.capabilities(MODEL),
        |model, result| {
            capabilities.record_self_check(model, result);
        },
    )
    .await
}

#[tokio::test]
async fn shared_self_check_uses_provider_requests_and_records_results_in_order() {
    let provider = MockProvider::new(passing_replies());
    let capabilities = CapabilityStore::new();

    let report = run_with_store(&provider, &capabilities).await;

    assert_eq!(
        report
            .items
            .iter()
            .map(|item| item.kind)
            .collect::<Vec<_>>(),
        vec![
            SelfCheckKind::Tools,
            SelfCheckKind::Streaming,
            SelfCheckKind::LongContext,
            SelfCheckKind::PromptCache,
        ]
    );
    assert_eq!(
        report
            .items
            .iter()
            .map(|item| item.detail_key.as_str())
            .collect::<Vec<_>>(),
        vec![
            "providers.self_check.tools.passed",
            "providers.self_check.streaming.passed",
            "providers.self_check.long_context.passed",
            "providers.self_check.prompt_cache.passed",
        ]
    );
    assert!(report.items.iter().all(|item| item.passed));

    let requests = provider.requests();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0].tools[0].name, "echo");
    assert_eq!(requests[0].cache_key, None);
    assert_eq!(requests[1].tools.len(), 0);
    assert_eq!(requests[2].model, MODEL);
    assert!(requests[2].messages[0].parts.iter().any(|part| {
        matches!(part, thalion_core::session::Part::Text(text) if text.contains(LONG_CONTEXT_MARKER))
    }));
    assert_eq!(
        requests[3].cache_key.as_deref(),
        Some("thalion-self-check-cache")
    );
    assert_eq!(requests[3].system, requests[4].system);
    assert_eq!(requests[3].messages, requests[4].messages);

    let recorded = capabilities.resolve(Vendor::OpenAi, MODEL);
    assert_eq!(recorded.source, CapabilitySource::SelfCheck);
    assert!(recorded.tools);
    assert!(recorded.streaming);
    assert!(recorded.prompt_cache);
    assert_eq!(recorded.context_window, 128_000);
}

#[tokio::test]
async fn failed_tool_probe_disables_tool_calls() {
    let mut replies = passing_replies();
    replies[0] = Reply::Stream(vec![
        Ok(StreamEvent::TextDelta("no tool call".to_owned())),
        Ok(StreamEvent::Done(StopReason::EndTurn)),
    ]);
    let provider = MockProvider::new(replies);
    let capabilities = CapabilityStore::new();

    let report = run_with_store(&provider, &capabilities).await;

    assert!(!report.items[0].passed);
    assert_eq!(
        report.items[0].detail_key,
        "providers.self_check.tools.failed"
    );
    assert!(!capabilities.resolve(Vendor::OpenAi, MODEL).tools);
}

#[tokio::test]
async fn failed_streaming_probe_disables_streaming() {
    let mut replies = passing_replies();
    replies[1] = Reply::Stream(vec![
        Ok(StreamEvent::TextDelta("only one chunk".to_owned())),
        Ok(StreamEvent::Done(StopReason::EndTurn)),
    ]);
    let provider = MockProvider::new(replies);
    let capabilities = CapabilityStore::new();

    let report = run_with_store(&provider, &capabilities).await;

    assert!(!report.items[1].passed);
    assert_eq!(
        report.items[1].detail_key,
        "providers.self_check.streaming.failed"
    );
    assert!(!capabilities.resolve(Vendor::OpenAi, MODEL).streaming);
}

#[tokio::test]
async fn failed_long_context_probe_lowers_context_window_to_32k() {
    let mut replies = passing_replies();
    replies[2] = Reply::Stream(vec![
        Ok(StreamEvent::TextDelta("wrong marker".to_owned())),
        Ok(StreamEvent::Done(StopReason::EndTurn)),
    ]);
    let provider = MockProvider::new(replies);
    let capabilities = CapabilityStore::new();

    let report = run_with_store(&provider, &capabilities).await;

    assert!(!report.items[2].passed);
    assert_eq!(
        report.items[2].detail_key,
        "providers.self_check.long_context.failed"
    );
    assert_eq!(
        capabilities.resolve(Vendor::OpenAi, MODEL).context_window,
        32_000
    );
}

#[tokio::test]
async fn failed_prompt_cache_probe_disables_prompt_cache() {
    let mut replies = passing_replies();
    replies[4] = usage_reply(0);
    let provider = MockProvider::new(replies);
    let capabilities = CapabilityStore::new();

    let report = run_with_store(&provider, &capabilities).await;

    assert!(!report.items[3].passed);
    assert_eq!(
        report.items[3].detail_key,
        "providers.self_check.prompt_cache.failed"
    );
    assert!(!capabilities.resolve(Vendor::OpenAi, MODEL).prompt_cache);
}

#[tokio::test]
async fn streaming_probe_fails_when_provider_times_out_before_stream_starts() {
    let mut replies = passing_replies();
    replies[1] = Reply::Error(ProviderError::Timeout);
    let provider = MockProvider::new(replies);
    let capabilities = CapabilityStore::new();

    let report = run_with_store(&provider, &capabilities).await;

    assert!(!report.items[1].passed);
    assert_eq!(
        report.items[1].detail_key,
        "providers.self_check.streaming.failed"
    );
}

#[tokio::test]
async fn streaming_probe_fails_when_stream_disconnects_after_two_chunks() {
    let mut replies = passing_replies();
    // Returning after the second delta would incorrectly count this as passed.
    replies[1] = Reply::Stream(vec![
        Ok(StreamEvent::TextDelta("one".to_owned())),
        Ok(StreamEvent::TextDelta("two".to_owned())),
        Err(ProviderError::Network("stream disconnected".to_owned())),
    ]);
    let provider = MockProvider::new(replies);
    let capabilities = CapabilityStore::new();

    let report = run_with_store(&provider, &capabilities).await;

    assert!(!report.items[1].passed);
}

#[tokio::test]
async fn tool_probe_fails_when_stream_disconnects_after_matching_tool_call() {
    let mut replies = passing_replies();
    // Returning as soon as the matching call arrives would hide the disconnect.
    replies[0] = Reply::Stream(vec![
        Ok(StreamEvent::ToolCall(ToolCall {
            id: "call-1".to_owned(),
            name: "echo".to_owned(),
            args: json!({"text": "thalion-tools-ok"}),
            provider_state: None,
        })),
        Err(ProviderError::Network("stream disconnected".to_owned())),
    ]);
    let provider = MockProvider::new(replies);
    let capabilities = CapabilityStore::new();

    let report = run_with_store(&provider, &capabilities).await;

    assert!(!report.items[0].passed);
}

#[tokio::test]
async fn streaming_probe_fails_when_stream_times_out_after_two_chunks() {
    let mut replies = passing_replies();
    replies[1] = Reply::Stream(vec![
        Ok(StreamEvent::TextDelta("one".to_owned())),
        Ok(StreamEvent::TextDelta("two".to_owned())),
        Err(ProviderError::Timeout),
    ]);
    let provider = MockProvider::new(replies);
    let capabilities = CapabilityStore::new();

    let report = run_with_store(&provider, &capabilities).await;

    assert!(!report.items[1].passed);
}

#[tokio::test]
async fn streaming_probe_does_not_pass_when_stream_ends_without_done() {
    let mut replies = passing_replies();
    replies[1] = Reply::Stream(vec![
        Ok(StreamEvent::TextDelta("one".to_owned())),
        Ok(StreamEvent::TextDelta("two".to_owned())),
    ]);
    let provider = MockProvider::new(replies);
    let capabilities = CapabilityStore::new();

    let report = run_with_store(&provider, &capabilities).await;

    assert!(!report.items[1].passed);
}

#[tokio::test]
async fn self_check_writeback_does_not_override_user_capabilities() {
    let provider = MockProvider::new(passing_replies());
    let capabilities = CapabilityStore::new();
    let mut override_value = provider.capabilities(MODEL);
    override_value.context_window = 64_000;
    override_value.tools = false;
    override_value.streaming = false;
    override_value.prompt_cache = false;
    override_value.source = CapabilitySource::UserOverride;
    capabilities
        .set_override(MODEL, override_value)
        .expect("set override");

    let _report = run_with_store(&provider, &capabilities).await;

    let resolved = capabilities.resolve(Vendor::OpenAi, MODEL);
    assert_eq!(resolved.source, CapabilitySource::UserOverride);
    assert_eq!(resolved.context_window, 64_000);
    assert!(!resolved.tools);
    assert!(!resolved.streaming);
    assert!(!resolved.prompt_cache);
}

#[test]
fn mainstream_model_priority_is_vendor_neutral_for_openai_anthropic_and_gemini() {
    let mut models = vec![
        ModelInfo {
            id: "other-model".to_owned(),
            context_window: None,
        },
        ModelInfo {
            id: "gemini-2.5-pro".to_owned(),
            context_window: None,
        },
        ModelInfo {
            id: "claude-sonnet-4".to_owned(),
            context_window: None,
        },
        ModelInfo {
            id: "gpt-4o-mini".to_owned(),
            context_window: None,
        },
    ];

    sort_models_by_mainstream_priority(&mut models);

    assert_eq!(
        models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "gpt-4o-mini",
            "claude-sonnet-4",
            "gemini-2.5-pro",
            "other-model",
        ]
    );
}
