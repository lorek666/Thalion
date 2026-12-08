use super::*;

async fn completion(response: ResponseTemplate) -> Vec<Result<StreamEvent, ProviderError>> {
    let server = WiremockMockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(response)
        .mount(&server)
        .await;
    let provider = OpenAiCompatibleProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &StaticKeySource::new(TEST_KEY),
    )
    .unwrap();
    let events = match provider.stream(chat_request("fixture")).await {
        Ok(stream) => collect(stream).await,
        Err(error) => vec![Err(error)],
    };
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    events
}

fn calls_response(streaming: bool, calls: Value, reason: &str) -> ResponseTemplate {
    if streaming {
        let chunk = json!({"choices":[{"delta":{"tool_calls":calls},"finish_reason":reason}]});
        ResponseTemplate::new(200).set_body_raw(data(chunk) + done(), "text/event-stream")
    } else {
        ResponseTemplate::new(200).set_body_json(json!({
            "choices":[{"message":{"tool_calls":calls},"finish_reason":reason}]
        }))
    }
}

#[tokio::test]
async fn length_retains_only_finished_calls_in_both_response_formats() {
    let calls = json!([
        {"id":"first","function":{"name":"echo","arguments":"{}"}},
        {"id":"partial","function":{"name":"echo","arguments":"{\"text\":"}},
        {"id":"blank","function":{"name":"echo","arguments":" "}},
        {"id":"missing","function":{"name":"echo"}},
        {"id":"unnamed","function":{"arguments":"{}"}}
    ]);
    for streaming in [false, true] {
        let events = completion(calls_response(streaming, calls.clone(), "length")).await;
        assert_eq!(
            events,
            [
                Ok(StreamEvent::ToolCall(ToolCall {
                    id: "first".into(),
                    name: "echo".into(),
                    args: json!({}),
                    provider_state: None,
                })),
                Ok(StreamEvent::Done(StopReason::MaxTokens))
            ]
        );
    }
}

#[tokio::test]
async fn empty_and_missing_arguments_preserve_call_ids_for_invalid_arguments() {
    let calls = json!([
        {"id":"blank","function":{"name":"echo","arguments":" "}},
        {"id":"missing","function":{"name":"echo"}}
    ]);
    for streaming in [false, true] {
        let events = completion(calls_response(streaming, calls.clone(), "tool_calls")).await;
        assert_eq!(
            events,
            [
                Ok(StreamEvent::ToolCall(ToolCall {
                    id: "blank".into(),
                    name: "echo".into(),
                    args: Value::Null,
                    provider_state: None,
                })),
                Ok(StreamEvent::ToolCall(ToolCall {
                    id: "missing".into(),
                    name: "echo".into(),
                    args: Value::Null,
                    provider_state: None,
                })),
                Ok(StreamEvent::Done(StopReason::ToolUse))
            ]
        );
    }
}

#[tokio::test]
async fn partial_sse_usage_updates_only_reported_counts_including_zero() {
    let frames = data(
        json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":97}}),
    ) + &data(json!({"choices":[],"usage":{"completion_tokens":8}}))
        + &data(json!({"choices":[],"usage":{"total_tokens":17}}))
        + &data(
            json!({"choices":[],"usage":{"completion_tokens":0,"prompt_tokens_details":{"cached_tokens":0}}}),
        )
        + done();
    let events =
        completion(ResponseTemplate::new(200).set_body_raw(frames, "text/event-stream")).await;
    let last_usage = events.iter().rev().find_map(|event| match event {
        Ok(StreamEvent::Usage(usage)) => Some(usage),
        _ => None,
    });
    assert_eq!(
        last_usage,
        Some(&Usage {
            input: Some(97),
            output: Some(0),
            reasoning_output: None,
            cached_input: Some(0),
            cache_write_input: None,
            total: Some(17)
        })
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            Ok(StreamEvent::Usage(Usage {
                input: Some(97),
                output: Some(8),
                ..
            }))
        )),
        "{events:?}"
    );
    assert_eq!(
        events.last(),
        Some(&Ok(StreamEvent::Done(StopReason::EndTurn)))
    );
}

#[tokio::test]
async fn missing_and_null_usage_counts_stay_unknown_in_json_and_sse() {
    let usage = json!({
        "prompt_tokens": null,
        "completion_tokens": 0,
        "total_tokens": null
    });
    for response in [
        ResponseTemplate::new(200).set_body_json(json!({
            "choices":[{"message":{"content":"ok"},"finish_reason":"stop"}],
            "usage": usage.clone()
        })),
        ResponseTemplate::new(200).set_body_raw(
            data(json!({
                "choices":[{"delta":{},"finish_reason":"stop"}],
                "usage": usage
            })) + done(),
            "text/event-stream",
        ),
    ] {
        let events = completion(response).await;
        let reported = events.iter().rev().find_map(|event| match event {
            Ok(StreamEvent::Usage(usage)) => Some(usage),
            _ => None,
        });
        assert_eq!(
            reported,
            Some(&Usage {
                input: None,
                cached_input: None,
                cache_write_input: None,
                output: Some(0),
                reasoning_output: None,
                total: None,
            }),
            "{events:?}"
        );
    }
}

#[tokio::test]
async fn completion_redirects_never_replay_the_post() {
    for status in [307, 308] {
        let events =
            completion(ResponseTemplate::new(status).insert_header("Location", "/redirected"))
                .await;
        assert!(
            matches!(events.as_slice(), [Err(ProviderError::Http(code,_))] if *code==status),
            "{events:?}"
        );
    }
}

#[tokio::test]
async fn malformed_success_envelopes_do_not_finish_a_turn() {
    for response in [
        ResponseTemplate::new(200).set_body_json(json!({"choices":[{"finish_reason":"stop"}]})),
        ResponseTemplate::new(200)
            .set_body_json(json!({"choices":[{"message":{"content":"reply"}}]})),
        ResponseTemplate::new(200).set_body_raw(
            data(json!({"unexpected":true})) + done(),
            "text/event-stream",
        ),
        ResponseTemplate::new(200).set_body_raw(done(), "text/event-stream"),
    ] {
        let events = completion(response).await;
        assert!(
            matches!(events.as_slice(), [Err(ProviderError::Network(_))]),
            "{events:?}"
        );
    }
}
